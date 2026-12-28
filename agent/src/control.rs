// The PC's controls behind an installed agent (docs/architecture.md, 「Carrying a byte stream」): each stream
// to their port is carried by a relay of its own, the one the PC was last laid with.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tokio::io::{
  AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
  DuplexStream,
};
use tokio::process::{Child, Command};
use tokio::sync::{OnceCell, mpsc};
use tokio::time::timeout;

use crate::platform::Platform;

/// The port the PC's controls answer on.
pub const PORT: u16 = 7575;

/// How long Windows' PowerShell is given to name the person's folder.
const ASK_MOST: Duration = Duration::from_secs(30);
/// How long a caller is given to send its request where no relay takes it.
const REQUEST_WAIT: Duration = Duration::from_secs(30);
const REQUEST_MOST: u64 = 1024 * 1024;
/// How long a relay whose caller left is given to end by itself, so a start it has under way is cleared up.
const END_MOST: Duration = Duration::from_secs(60);

struct Relays {
  /// Windows' PowerShell where this host is a Linux under WSL; none on Windows itself.
  powershell: Option<String>,
  folder: OnceCell<PathBuf>,
}

/// Where streams to `PORT` are handed, on a host with a Windows behind it; none elsewhere. Called on the
/// agent's runtime.
pub fn served() -> Option<mpsc::UnboundedSender<DuplexStream>> {
  let powershell = crate::exec::wsl_powershell();
  if Platform::HOST != Platform::Windows && powershell.is_none() {
    return None;
  }
  let relays = Arc::new(Relays {
    powershell,
    folder: OnceCell::new(),
  });
  let (handed, mut streams) = mpsc::unbounded_channel();
  tokio::spawn(async move {
    while let Some(stream) = streams.recv().await {
      let relays = Arc::clone(&relays);
      tokio::spawn(async move { relays.carry(stream).await });
    }
  });
  Some(handed)
}

impl Relays {
  async fn carry(&self, stream: DuplexStream) {
    let (mut from, mut to) = tokio::io::split(stream);
    let started = match self.relay().await {
      Ok(Some(relay)) => start(&relay).map(Some),
      Ok(None) => Ok(None),
      Err(why) => Err(why),
    };
    match started {
      Ok(Some(child)) => join(child, from, to).await,
      Ok(None) => refuse(&mut from, &mut to, "engine-absent", "The PC holds no control engine.").await,
      Err(why) => {
        let message = format!("The control engine did not start: {why}");
        refuse(&mut from, &mut to, "engine-not-started", &message).await;
      }
    }
  }

  // The relay `current.txt` names; none where the PC holds no engine.
  async fn relay(&self) -> Result<Option<PathBuf>, String> {
    let root = self.folder.get_or_try_init(|| self.shared_folder()).await?;
    let version = match tokio::fs::read_to_string(root.join("current.txt")).await {
      Ok(version) => version,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
      Err(error) => return Err(format!("current.txt cannot be read: {error}")),
    };
    let relay = root.join(version.trim()).join("bmo-control-relay.exe");
    let stands = tokio::fs::try_exists(&relay).await.map_err(|error| error.to_string())?;
    Ok(stands.then_some(relay))
  }

  // `bmo\control` in the person's local application data, as this host names it.
  async fn shared_folder(&self) -> Result<PathBuf, String> {
    let local = match &self.powershell {
      None => std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or("LOCALAPPDATA is not set")?,
      Some(powershell) => local_from_wsl(powershell).await?,
    };
    Ok(local.join("bmo").join("control"))
  }
}

async fn local_from_wsl(powershell: &str) -> Result<PathBuf, String> {
  let script = "[Console]::OutputEncoding = New-Object Text.UTF8Encoding $false\n\
                [Console]::Out.Write([Environment]::GetFolderPath('LocalApplicationData'))";
  let argv = [
    powershell,
    "-NoProfile",
    "-NonInteractive",
    "-EncodedCommand",
    &crate::exec::encode_powershell_script(script),
  ]
  .map(str::to_owned);
  let said = crate::command::output(&argv, ASK_MOST)
    .await
    .map_err(|unanswered| format!("Windows did not name the person's folder: {unanswered:?}"))?;
  let named = String::from_utf8_lossy(&said);
  let named = named.trim();
  if !crate::transfer::is_windows_absolute(named) {
    return Err(format!("Windows named no folder of the person's: {named:?}"));
  }
  crate::transfer::mapped(named).await
}

fn start(relay: &Path) -> Result<Child, String> {
  let mut command = Command::new(relay);
  command
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
  #[cfg(windows)]
  command.creation_flags(crate::command::CHILD_CREATION_FLAGS);
  let spawned = command.spawn();
  // A drive mounted with `metadata` keeps Linux modes, and a file sent there carries no execute one.
  #[cfg(unix)]
  let spawned = match spawned {
    Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
      allow_execution(relay)?;
      command.spawn()
    }
    spawned => spawned,
  };
  spawned.map_err(|error| format!("{}: {error}", relay.display()))
}

#[cfg(unix)]
fn allow_execution(relay: &Path) -> Result<(), String> {
  use std::os::unix::fs::PermissionsExt as _;

  let allowed = std::fs::metadata(relay).and_then(|metadata| {
    let mut permissions = metadata.permissions();
    permissions.set_mode(permissions.mode() | 0o111);
    std::fs::set_permissions(relay, permissions)
  });
  allowed.map_err(|error| format!("{} cannot be given execute permission: {error}", relay.display()))
}

// The relay reads the end of its input as the caller leaving, so it stays open while the stream does.
async fn join(mut child: Child, mut from: impl AsyncRead + Unpin, mut to: impl AsyncWrite + Unpin) {
  let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
    return;
  };
  let left = {
    let sent = async {
      // A relay that takes no more has answered or is ending, which the other side tells.
      if tokio::io::copy(&mut from, &mut stdin).await.is_err() {
        std::future::pending::<()>().await;
      }
    };
    let answered = async {
      let _ = tokio::io::copy(&mut stdout, &mut to).await;
      let _ = to.shutdown().await;
    };
    tokio::select! {
      () = sent => true,
      () = answered => false,
    }
  };
  if left {
    drop(stdin);
    let _ = timeout(END_MOST, child.wait()).await;
  }
}

// The request is read first, so the caller's sending does not fail on a stream already closed.
async fn refuse(
  from: &mut (impl AsyncRead + Unpin),
  to: &mut (impl AsyncWrite + Unpin),
  code: &str,
  message: &str,
) {
  let mut request = Vec::new();
  let mut bounded = BufReader::new(from).take(REQUEST_MOST);
  let read = timeout(REQUEST_WAIT, bounded.read_until(b'\n', &mut request)).await;
  if !matches!(read, Ok(Ok(_))) || !request.ends_with(b"\n") {
    return;
  }
  let answer = json!({ "ok": false, "code": code, "message": message, "did": 0 });
  if to.write_all(format!("{answer}\n").as_bytes()).await.is_ok() {
    let _ = to.shutdown().await;
  }
}
