// The PC's controls behind an installed agent (docs/architecture.md, 「Carrying a byte stream」): every stream
// to their port is carried by one relay kept up, of the version the PC was last laid with.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::json;
use tokio::io::{
  AsyncBufRead, AsyncBufReadExt as _, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
  DuplexStream,
};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{OnceCell, mpsc};
use tokio::time::timeout;

use crate::platform::Platform;

/// The port the PC's controls answer on.
pub const PORT: u16 = 7575;

/// How long Windows' PowerShell is given to name the person's folder.
const ASK_MOST: Duration = Duration::from_secs(30);
/// How long a caller is given to send its request.
const REQUEST_WAIT: Duration = Duration::from_secs(30);
const REQUEST_MOST: u64 = 1024 * 1024;
/// What every line of a live call but its last starts with (`desktop/control/src/wire.rs`).
const LIVE_LINE: &[u8] = b"{\"live\":";
/// How long a started relay is given to say it is ready.
const READY_MOST: Duration = Duration::from_secs(60);
/// How long a relay whose input closed is given to end by itself, so a start it has under way is cleared up.
const END_MOST: Duration = Duration::from_secs(60);

struct Relays {
  /// Windows' PowerShell where this host is a Linux under WSL; none on Windows itself.
  powershell: Option<String>,
  folder: OnceCell<PathBuf>,
  kept: tokio::sync::Mutex<Option<Relay>>,
  numbered: AtomicU64,
}

/// The relay kept up, as its callers reach it. Its input closes once nobody holds a way to it.
#[derive(Clone)]
struct Relay {
  program: PathBuf,
  calls: mpsc::UnboundedSender<Call>,
}

enum Call {
  Asks(u64, Vec<u8>, mpsc::UnboundedSender<Vec<u8>>),
  /// A further line of a call under way.
  Says(u64, Vec<u8>),
  Left(u64),
}

/// Why no relay takes a request, none of which has reached the PC.
enum Unready {
  Absent,
  Outdated,
  Failed(String),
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
    kept: tokio::sync::Mutex::new(None),
    numbered: AtomicU64::new(0),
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
    let (from, mut to) = tokio::io::split(stream);
    // One reader to the end, so nothing read ahead of the request is lost.
    let mut from = BufReader::new(from);
    // Read before a relay is looked for, so the caller's sending does not fail on a stream already closed.
    let Some(request) = request_line(&mut from).await else {
      return;
    };
    match self.relay().await {
      Ok(relay) => {
        let number = self.numbered.fetch_add(1, Ordering::Relaxed);
        ask(&relay, number, request, &mut from, &mut to).await;
      }
      Err(Unready::Absent) => refuse(&mut to, "engine-absent", "The PC holds no control engine.").await,
      Err(Unready::Outdated) => {
        let message = "The PC's control engine is an older one; nothing was done.";
        refuse(&mut to, "engine-outdated", message).await;
      }
      Err(Unready::Failed(why)) => {
        let message = format!("The control engine did not start: {why}");
        refuse(&mut to, "engine-not-started", &message).await;
      }
    }
  }

  // The kept relay where it is of the version `current.txt` names, else one started now.
  async fn relay(&self) -> Result<Relay, Unready> {
    let mut kept = self.kept.lock().await;
    let program = self.program().await.map_err(Unready::Failed)?.ok_or(Unready::Absent)?;
    if let Some(relay) = kept.as_ref()
      && relay.program == program
      && !relay.calls.is_closed()
    {
      return Ok(relay.clone());
    }
    *kept = None;
    let relay = start(program).await?;
    *kept = Some(relay.clone());
    Ok(relay)
  }

  // The relay `current.txt` names; none where the PC holds no engine.
  async fn program(&self) -> Result<Option<PathBuf>, String> {
    let root = self.folder.get_or_try_init(|| self.shared_folder()).await?;
    let version = match tokio::fs::read_to_string(root.join("current.txt")).await {
      Ok(version) => version,
      Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
      Err(error) => return Err(format!("current.txt cannot be read: {error}")),
    };
    let relay = root.join(version.trim()).join("BMO-Specter-Link.exe");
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

// A relay that ends without saying it is ready is one from before it served many requests.
async fn start(program: PathBuf) -> Result<Relay, Unready> {
  let mut child = spawn(&program).map_err(Unready::Failed)?;
  let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
    return Err(Unready::Failed("The relay has no input or output.".to_owned()));
  };
  let mut stdout = BufReader::new(stdout);
  let mut said = Vec::new();
  match timeout(READY_MOST, stdout.read_until(b'\n', &mut said)).await {
    Ok(Ok(_)) if said == b"@@ready\n" => {}
    Ok(Ok(_)) => return Err(Unready::Outdated),
    Ok(Err(error)) => return Err(Unready::Failed(error.to_string())),
    Err(_) => return Err(Unready::Failed("The relay did not come up in time.".to_owned())),
  }
  let (calls, taken) = mpsc::unbounded_channel();
  tokio::spawn(keep(child, stdin, stdout, taken));
  Ok(Relay { program, calls })
}

fn spawn(relay: &Path) -> Result<Child, String> {
  let mut command = Command::new(relay);
  command
    .arg("--serve")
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

// Carries the calls to one relay and its answers back, until it ends or nobody holds a way to it. A relay that
// ends leaves what it was asked without an answer, since what ran is not known.
async fn keep(
  mut child: Child,
  mut stdin: ChildStdin,
  mut stdout: BufReader<ChildStdout>,
  mut calls: mpsc::UnboundedReceiver<Call>,
) {
  let waiting = Arc::new(Mutex::new(HashMap::<u64, mpsc::UnboundedSender<Vec<u8>>>::new()));
  let asked = Arc::clone(&waiting);
  let taken = async move {
    while let Some(call) = calls.recv().await {
      let line = match call {
        Call::Asks(number, request, back) => {
          asked.lock().unwrap_or_else(PoisonError::into_inner).insert(number, back);
          [format!("{number} ").into_bytes(), request].concat()
        }
        Call::Says(number, line) => {
          if !asked.lock().unwrap_or_else(PoisonError::into_inner).contains_key(&number) {
            continue;
          }
          [format!("{number} ").into_bytes(), line].concat()
        }
        Call::Left(number) => {
          asked.lock().unwrap_or_else(PoisonError::into_inner).remove(&number);
          format!("{number}\n").into_bytes()
        }
      };
      if stdin.write_all(&line).await.is_err() || stdin.flush().await.is_err() {
        break;
      }
    }
  };
  let answered = async move {
    loop {
      let mut line = Vec::new();
      let read = stdout.read_until(b'\n', &mut line).await;
      if read.is_err() || !line.ends_with(b"\n") {
        break;
      }
      let space = line.iter().position(|byte| *byte == b' ');
      let digits = &line[..space.unwrap_or(line.len() - 1)];
      let Some(number) = std::str::from_utf8(digits).ok().and_then(|digits| digits.parse().ok()) else {
        break;
      };
      // A number with nothing after it has no answer, which dropping the way back tells.
      let said = space.map(|space| line.split_off(space + 1));
      let mut waiting = waiting.lock().unwrap_or_else(PoisonError::into_inner);
      match said {
        Some(said) if said.starts_with(LIVE_LINE) => {
          if let Some(back) = waiting.get(&number) {
            let _ = back.send(said);
          }
        }
        said => {
          if let (Some(back), Some(said)) = (waiting.remove(&number), said) {
            let _ = back.send(said);
          }
        }
      }
    }
  };
  tokio::select! {
    () = taken => {}
    () = answered => {}
  }
  let _ = timeout(END_MOST, child.wait()).await;
}

// One call over the relay: the caller's lines go to it and its lines back, until the answer that is not live.
async fn ask(
  relay: &Relay,
  number: u64,
  request: Vec<u8>,
  from: &mut (impl AsyncBufRead + Unpin),
  to: &mut (impl AsyncWrite + Unpin),
) {
  // A caller that left while the relay came up has nothing sent for it.
  tokio::select! {
    biased;
    true = async { from.fill_buf().await.map_or(true, <[u8]>::is_empty) } => return,
    () = std::future::ready(()) => {}
  }
  let (back, mut answers) = mpsc::unbounded_channel();
  if relay.calls.send(Call::Asks(number, request, back)).is_err() {
    let _ = to.shutdown().await;
    return;
  }
  // Resolves once the caller has left: it closed, or sent what is no whole line.
  let said = async {
    loop {
      let mut line = Vec::new();
      let read = (&mut *from).take(REQUEST_MOST).read_until(b'\n', &mut line).await;
      if read.is_err() || !line.ends_with(b"\n") {
        return;
      }
      // A relay that ended takes nothing more, which the channel of its answers tells.
      let _ = relay.calls.send(Call::Says(number, line));
    }
  };
  let answered = async {
    while let Some(answer) = answers.recv().await {
      let sent = match to.write_all(&answer).await {
        Ok(()) => to.flush().await,
        failed => failed,
      };
      if sent.is_err() {
        return false;
      }
      if !answer.starts_with(LIVE_LINE) {
        break;
      }
    }
    let _ = to.shutdown().await;
    true
  };
  let answered = tokio::select! {
    biased;
    answered = answered => answered,
    () = said => false,
  };
  if !answered {
    let _ = relay.calls.send(Call::Left(number));
  }
}

async fn request_line(from: &mut (impl AsyncBufRead + Unpin)) -> Option<Vec<u8>> {
  let mut request = Vec::new();
  let mut bounded = from.take(REQUEST_MOST);
  let read = timeout(REQUEST_WAIT, bounded.read_until(b'\n', &mut request)).await;
  (matches!(read, Ok(Ok(_))) && request.ends_with(b"\n")).then_some(request)
}

async fn refuse(to: &mut (impl AsyncWrite + Unpin), code: &str, message: &str) {
  let answer = json!({ "ok": false, "code": code, "message": message, "did": 0 });
  if to.write_all(format!("{answer}\n").as_bytes()).await.is_ok() {
    let _ = to.shutdown().await;
  }
}
