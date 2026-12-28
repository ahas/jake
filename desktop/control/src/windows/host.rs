// The relay on Windows: the pipe, the sessions, and the engine started through a task of the person's that runs
// once.

use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use tokio::io::{AsyncWriteExt as _, BufReader};
use tokio::net::TcpListener;
use tokio::net::windows::named_pipe::NamedPipeClient;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

use super::resident::START_FAILURE;
use super::{pipe, sessions, shared_folder};
use crate::former;
use crate::platform::Refusal;
use crate::relay::{Host, Session, admit, carry, own_version, serve};
use crate::wire::Code;

/// How long a pipe whose holder listens no more is waited for.
const BUSY_MOST: Duration = Duration::from_secs(45);
/// How long a started engine is given to hold the pipe.
const UP_MOST: Duration = Duration::from_secs(20);
/// How long a run of PowerShell is given.
const SCRIPT_MOST: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(200);

struct Pc {
  name: String,
  user: String,
  engine: PathBuf,
  folder: PathBuf,
}

/// Run the relay as its arguments ask, and answer its exit code.
pub fn relay_main() -> i32 {
  let arguments: Vec<String> = std::env::args().skip(1).collect();
  let done = tokio::runtime::Builder::new_current_thread().enable_all().build().and_then(|runtime| {
    let done = runtime.block_on(relay(&arguments));
    // A read of the standard input still waiting would hold the runtime's end.
    runtime.shutdown_background();
    done
  });
  match done {
    Ok(()) => 0,
    Err(error) => {
      eprintln!("{error}");
      1
    }
  }
}

async fn relay(arguments: &[String]) -> io::Result<()> {
  let user = pipe::user()?;
  let version = own_version()?;
  let pc = Pc {
    name: pipe::name()?,
    user,
    engine: std::env::current_exe()?.with_file_name("BMO-Specter.exe"),
    folder: shared_folder()?,
  };
  if let Some(own) = pc.engine.parent() {
    former::beside(own);
  }
  match arguments {
    [] => carry(&pc, &version, BufReader::new(tokio::io::stdin()), tokio::io::stdout()).await,
    [flag] if flag == "--serve" => {
      let input = BufReader::new(tokio::io::stdin());
      serve(Arc::new(pc), &version, input, tokio::io::stdout()).await?;
    }
    [flag, port, token] if flag == "--listen" => {
      let port: u16 = port.parse().map_err(io::Error::other)?;
      let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
      let mut out = tokio::io::stdout();
      out.write_all(b"@@ready\n").await?;
      out.flush().await?;
      if let Some((caller, back)) = admit(listener, token).await {
        carry(&pc, &version, caller, back).await;
      }
    }
    _ => return Err(io::Error::other("usage: BMO-Specter-Link [--serve | --listen <port> <token>]")),
  }
  Ok(())
}

fn unstarted(why: impl std::fmt::Display) -> Refusal {
  Refusal::coded(Code::EngineNotStarted, format!("The control engine did not start: {why}"))
}

impl Host for Pc {
  type Link = NamedPipeClient;

  async fn open(&self) -> Result<Option<NamedPipeClient>, Refusal> {
    let until = Instant::now() + BUSY_MOST;
    loop {
      match pipe::open(&self.name) {
        Ok(link) => return Ok(Some(link)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
          if Instant::now() >= until {
            return Err(unstarted("the one before it is still finishing its work; ask again."));
          }
        }
        Err(error) => return Err(unstarted(format!("the PC's pipe cannot be opened: {error}."))),
      }
      sleep(POLL).await;
    }
  }

  fn sessions(&self) -> Result<Vec<Session>, Refusal> {
    sessions::signed_in(&self.user)
      .map_err(|error| unstarted(format!("who is signed in cannot be read: {error}.")))
  }

  async fn start(&self) -> Result<NamedPipeClient, Refusal> {
    let failure = self.folder.join(START_FAILURE);
    // One that stays from an earlier start would be told as this one's.
    match std::fs::remove_file(&failure) {
      Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(unstarted(error)),
      _ => {}
    }
    let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let task = format!("BMO-Specter-{}-{stamp}", std::process::id());
    let started = match run(&register(&self.engine, &self.user, &task)).await {
      Ok(()) => self.up().await,
      Err(why) => Err(unstarted(why)),
    };
    // With its own task go those a link under a former name left behind.
    let removed = format!(
      "Unregister-ScheduledTask -TaskName '{task}' -Confirm:$false
Get-ScheduledTask -TaskName 'BMO-PC-Control-*', 'bmo-control-*' | Unregister-ScheduledTask -Confirm:$false"
    );
    // A task that stays has no trigger and never runs again.
    let _ = run(&removed).await;
    started.map_err(|refusal| match std::fs::read_to_string(&failure) {
      Ok(why) => unstarted(why),
      Err(_) => refusal,
    })
  }
}

impl Pc {
  async fn up(&self) -> Result<NamedPipeClient, Refusal> {
    let until = Instant::now() + UP_MOST;
    loop {
      if let Some(link) = self.open().await? {
        return Ok(link);
      }
      if Instant::now() >= until {
        return Err(unstarted("it did not come up in time."));
      }
      sleep(POLL).await;
    }
  }
}

// A string as PowerShell takes it between single quotes, of which it knows several.
fn quoted(words: &str) -> String {
  let mut quoted = String::from("'");
  for letter in words.chars() {
    if matches!(letter, '\'' | '\u{2018}'..='\u{201b}') {
      quoted.push(letter);
    }
    quoted.push(letter);
  }
  quoted.push('\'');
  quoted
}

// The task runs in the person's own session, never at their highest run level, at the priority of a program
// they start.
fn register(engine: &Path, user: &str, task: &str) -> String {
  let engine = quoted(&engine.to_string_lossy());
  format!(
    "$action = New-ScheduledTaskAction -Execute {engine} -Argument '--launch'
$principal = New-ScheduledTaskPrincipal -UserId '{user}' -LogonType Interactive -RunLevel Limited
$settings = New-ScheduledTaskSettingsSet -Priority 4 -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries
Register-ScheduledTask -TaskName '{task}' -Action $action -Principal $principal -Settings $settings | Out-Null
Start-ScheduledTask -TaskName '{task}'"
  )
}

// Runs the script in a PowerShell with no window and none of the relay's streams; why it failed, in its words.
async fn run(script: &str) -> Result<(), String> {
  let script = format!(
    "$ProgressPreference = 'SilentlyContinue'
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.Encoding]::UTF8
try {{
{script}
}} catch {{ [Console]::Out.Write($_.Exception.Message); exit 1 }}"
  );
  let encoded = STANDARD.encode(script.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>());
  let system = std::env::var_os("SystemRoot").ok_or("the system's folder is not named")?;
  let powershell = Path::new(&system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
  let ran = Command::new(powershell)
    .args([
      "-NoProfile",
      "-NonInteractive",
      "-ExecutionPolicy",
      "Bypass",
      "-EncodedCommand",
      &encoded,
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW)
    .kill_on_drop(true)
    .output();
  match timeout(SCRIPT_MOST, ran).await {
    Ok(Ok(output)) if output.status.success() => Ok(()),
    Ok(Ok(output)) => Err(String::from_utf8_lossy(&output.stdout).into_owned()),
    Ok(Err(error)) => Err(error.to_string()),
    Err(_) => Err("PowerShell did not end in time.".to_owned()),
  }
}
