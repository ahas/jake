// One engine process per controller runs Cua's tools, so that a cut is the end of a process. Cua is called from
// this file alone.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::os::windows::io::RawHandle;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use cua_driver_core::protocol::Content;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::watch;
use tokio::time::timeout;
use windows_sys::Win32::System::JobObjects::{
  AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
  JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
  JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use crate::platform::Refusal;

const ENGINE_ARG: &str = "--control-engine";
/// The tools this app asks Cua for; the engine runs no other.
const ALLOWED: [&str; 2] = ["get_window_state", "launch_app"];
/// The longest one tool call may take before its engine is given up.
const CALL_MOST: Duration = Duration::from_secs(20);

#[derive(Serialize, Deserialize)]
struct Order {
  tool: String,
  args: Value,
}

#[derive(Serialize, Deserialize)]
struct Reply {
  ok: bool,
  structured: Value,
  text: String,
}

/// What this process is when the app started it to run Cua rather than itself: the exit code to end with.
pub fn engine_process() -> Option<i32> {
  if let Some(code) = platform_windows::standard_user_launch::run_shell_launch_helper_if_requested() {
    return Some(code);
  }
  if std::env::args_os().nth(1).is_none_or(|arg| arg != ENGINE_ARG) {
    return None;
  }
  Some(if serve().is_ok() { 0 } else { 1 })
}

// Orders on standard input, a line each, until the app closes it.
fn serve() -> std::io::Result<()> {
  unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
  platform_windows::keep_mta_alive().map_err(std::io::Error::other)?;
  let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
  let registry = {
    let _inside = runtime.enter();
    platform_windows::register_tools()
  };
  let mut out = std::io::stdout();
  for line in std::io::stdin().lock().lines() {
    let order: Order = serde_json::from_str(&line?)?;
    let reply = if ALLOWED.contains(&order.tool.as_str()) {
      let result = runtime.block_on(registry.invoke(&order.tool, order.args));
      let text = result.content.iter().filter_map(|content| match content {
        Content::Text { text, .. } => Some(text.as_str()),
        Content::Image { .. } => None,
      });
      Reply {
        ok: result.is_error != Some(true),
        text: text.collect::<Vec<_>>().join("\n"),
        structured: result.structured_content.unwrap_or_default(),
      }
    } else {
      Reply {
        ok: false,
        structured: Value::Null,
        text: format!("{} is not a tool this app runs.", order.tool),
      }
    };
    serde_json::to_writer(&mut out, &reply)?;
    out.write_all(b"\n")?;
    out.flush()?;
  }
  Ok(())
}

// Every engine joins this job, so the system ends them with the app; what an engine starts stays outside it.
fn join_job(process: RawHandle) -> bool {
  static JOB: OnceLock<usize> = OnceLock::new();
  let job = *JOB.get_or_init(|| unsafe {
    let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
    limits.BasicLimitInformation.LimitFlags =
      JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
    let size = size_of_val(&limits) as u32;
    let limited =
      SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size);
    if limited == 0 { 0 } else { job as usize }
  });
  job != 0 && unsafe { AssignProcessToJobObject(job as _, process as _) } != 0
}

struct Engine {
  generation: u64,
  orders: ChildStdin,
  replies: Lines<BufReader<ChildStdout>>,
  // Ends with the value: a dropped engine is a killed one.
  _child: Child,
}

impl Engine {
  fn start() -> std::io::Result<Self> {
    static GENERATION: AtomicU64 = AtomicU64::new(1);
    let mut command = Command::new(std::env::current_exe()?);
    command
      .arg(ENGINE_ARG)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .creation_flags(CREATE_NO_WINDOW)
      .kill_on_drop(true);
    // Cua takes its permissions from these; the engine runs on its defaults whatever the person has set.
    for (name, _) in std::env::vars_os() {
      if name.to_string_lossy().to_ascii_uppercase().starts_with("CUA_") {
        command.env_remove(name);
      }
    }
    let mut child = command.spawn()?;
    if !child.raw_handle().is_some_and(join_job) {
      return Err(std::io::Error::other("the engine could not be tied to the app"));
    }
    let (Some(orders), Some(replies)) = (child.stdin.take(), child.stdout.take()) else {
      return Err(std::io::Error::other("the engine has no pipes"));
    };
    Ok(Self {
      generation: GENERATION.fetch_add(1, Ordering::Relaxed),
      orders,
      replies: BufReader::new(replies).lines(),
      _child: child,
    })
  }

  async fn ask(&mut self, order: &Order) -> std::io::Result<Reply> {
    let mut line = serde_json::to_vec(order)?;
    line.push(b'\n');
    self.orders.write_all(&line).await?;
    self.orders.flush().await?;
    let reply = self.replies.next_line().await?.ok_or(std::io::ErrorKind::UnexpectedEof)?;
    Ok(serde_json::from_str(&reply)?)
  }
}

#[derive(Default)]
struct Slot {
  stopped: watch::Sender<bool>,
  engine: tokio::sync::Mutex<Option<Engine>>,
}

#[derive(Default)]
pub struct Engines {
  slots: Mutex<HashMap<String, Arc<Slot>>>,
}

impl Engines {
  /// Run `tool` in the controller's engine: the engine's generation and what the tool answered.
  pub async fn call(&self, controller: &str, tool: &str, args: Value) -> Result<(u64, Value), Refusal> {
    let slot = {
      let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
      Arc::clone(slots.entry(controller.to_owned()).or_default())
    };
    let mut stopped = slot.stopped.subscribe();
    let mut held = slot.engine.lock().await;
    // Taken out while it works: an engine left with a reply unread is dropped, never asked again.
    let mut engine = match held.take() {
      Some(engine) => engine,
      None => {
        Engine::start().map_err(|error| Refusal::plain(format!("The engine did not start: {error}.")))?
      }
    };
    let order = Order {
      tool: tool.to_owned(),
      args,
    };
    let reply = tokio::select! {
      biased;
      _ = stopped.wait_for(|stopped| *stopped) => return Err(Refusal::plain("The controller was stopped.")),
      reply = timeout(CALL_MOST, engine.ask(&order)) => reply,
    };
    let reply = match reply {
      Ok(Ok(reply)) => reply,
      Ok(Err(error)) => return Err(Refusal::plain(format!("The engine stopped answering: {error}."))),
      Err(_) => return Err(Refusal::plain(format!("{tool} did not end in time."))),
    };
    let generation = engine.generation;
    *held = Some(engine);
    if reply.ok {
      Ok((generation, reply.structured))
    } else {
      Err(Refusal::plain(reply.text))
    }
  }

  /// End the controller's engine, in the middle of a call too.
  pub fn stop(&self, controller: &str) {
    let slot = self.slots.lock().unwrap_or_else(PoisonError::into_inner).remove(controller);
    if let Some(slot) = slot {
      slot.stopped.send_replace(true);
    }
  }
}
