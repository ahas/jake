// One engine process per controller runs Cua's tools, so that a cut is the end of a process, and one more stands
// ready for whoever next needs one. Cua is called from this file alone.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::os::windows::io::RawHandle;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use cua_driver_core::protocol::Content;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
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

use super::{press, release, wheel};
use crate::input::{Failure, Surface, button_name, turns};
use crate::wire::{Button, Rect};

const ENGINE_ARG: &str = "--control-engine";
/// The tools this app asks Cua for; the engine runs no other.
const ALLOWED: [&str; 10] = [
  "browser_cdp",
  "browser_prepare",
  "click",
  "drag",
  "get_browser_state",
  "get_window_state",
  "launch_app",
  "press_key",
  "set_value",
  "type_text",
];
/// The engine's own order, no tool of Cua's: a wheel turned through UI Automation.
const ROLL: &str = "uia_scroll";
/// And the two presses the driver would send with a pen where they fail or are dropped.
const PRESS: &str = "uia_press";
const POST: &str = "post_click";

#[derive(Serialize, Deserialize)]
struct Roll {
  hwnd: u64,
  at: [i32; 2],
  dx: i32,
  dy: i32,
}

#[derive(Serialize, Deserialize)]
struct Press {
  hwnd: u64,
  at: Rect,
  role: String,
}

#[derive(Serialize, Deserialize)]
struct Post {
  hwnd: u64,
  at: [i32; 2],
  button: String,
  count: usize,
}

/// The longest one tool call may take before its engine is given up.
const CALL_MOST: Duration = Duration::from_secs(20);
/// The browser waits for its person to allow a connection.
const PROMPT_MOST: Duration = Duration::from_secs(130);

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
  let argument = std::env::args_os().nth(1);
  if argument.as_ref().is_some_and(|arg| arg == release::ARG) {
    release::run();
    return Some(0);
  }
  if argument.is_none_or(|arg| arg != ENGINE_ARG) {
    return None;
  }
  Some(if serve().is_ok() { 0 } else { 1 })
}

// Orders on standard input, a line each, until the app closes it.
fn serve() -> std::io::Result<()> {
  unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
  platform_windows::keep_mta_alive().map_err(std::io::Error::other)?;
  // The one grant: attaching to the browser the person already has open, once they turned debugging on.
  cua_driver_core::authorization::configure_launch_grants(&["existing-profile".to_owned()])
    .map_err(std::io::Error::other)?;
  let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
  let registry = {
    let _inside = runtime.enter();
    platform_windows::register_tools()
  };
  let mut out = std::io::stdout();
  for line in std::io::stdin().lock().lines() {
    let order: Order = serde_json::from_str(&line?)?;
    let reply = if order.tool == ROLL {
      rolled(serde_json::from_value(order.args)?)
    } else if order.tool == PRESS {
      pressed(serde_json::from_value(order.args)?)
    } else if order.tool == POST {
      posted(serde_json::from_value(order.args)?)
    } else if ALLOWED.contains(&order.tool.as_str()) {
      // Places are pixels of the window itself, not of a screenshot the engine took.
      let result = runtime.block_on(registry.invoke_with_native_window_pixels(&order.tool, order.args));
      let text = result.content.iter().filter_map(|content| match content {
        Content::Text { text, .. } => Some(text.as_str()),
        Content::Image { .. } => None,
      });
      Reply {
        ok: result.is_error != Some(true)
          && result.structured_content.as_ref().is_none_or(|answer| answer["status"] != "refused"),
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

// Scrolling may make a XAML or Chromium window put itself forward, which Cua's shield holds off. The shield
// disables the window, and an engine ended meanwhile leaves it so: it is held around the steps alone.
fn rolled(Roll { hwnd, at, dx, dy }: Roll) -> Reply {
  let (turns, _) = turns(dx, dy);
  let shield = |steps: &mut dyn FnMut()| {
    platform_windows::uia::fg_bypass::run_with_uwp_bypass(hwnd as isize, steps);
  };
  let moved = wheel::roll(hwnd, at, &turns, &shield);
  match moved {
    Ok(moved) => Reply {
      ok: true,
      structured: json!({ "moved": moved }),
      text: String::new(),
    },
    Err(error) => Reply {
      ok: false,
      structured: Value::Null,
      text: format!("The window could not be scrolled: {error}."),
    },
  }
}

// A control that is not found is one the real mouse alone reaches.
fn pressed(Press { hwnd, at, role }: Press) -> Reply {
  let failed = |structured, text| Reply {
    ok: false,
    structured,
    text,
  };
  match press::press(hwnd, at, &role) {
    Ok(true) => Reply {
      ok: true,
      structured: Value::Null,
      text: String::new(),
    },
    Ok(false) => failed(json!({ "code": "background_unavailable" }), String::new()),
    Err(why) => failed(Value::Null, why),
  }
}

// The driver's own posting of a click, asked without the tool that may choose a pen instead. Its words are
// passed on as they are, which tell an elevated window apart.
fn posted(
  Post {
    hwnd,
    at: [x, y],
    button,
    count,
  }: Post,
) -> Reply {
  let posted = platform_windows::input::post_click_screen(hwnd, x, y, count, &button);
  Reply {
    ok: posted.is_ok(),
    structured: Value::Null,
    text: posted.err().map(|error| error.to_string()).unwrap_or_default(),
  }
}

/// What the window does with input from behind, as the driver would judge it.
pub fn surface(hwnd: u64) -> Surface {
  use platform_windows::input::delivery::{EventKind, would_be_silently_dropped};
  Surface {
    chromium: platform_windows::input::is_chromium_target_window(hwnd),
    click_dropped: would_be_silently_dropped(hwnd, EventKind::MouseClick),
    drag_dropped: would_be_silently_dropped(hwnd, EventKind::MouseMove),
  }
}

/// Whether the window is WPF's, which takes no posted wheel.
pub fn wpf(hwnd: u64) -> bool {
  platform_windows::input::delivery::is_wpf_target_window(hwnd)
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
  child: Child,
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
      child,
    })
  }

  fn running(&mut self) -> bool {
    matches!(self.child.try_wait(), Ok(None))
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
struct Ready {
  engine: Option<Engine>,
  starting: bool,
}

/// The engine started ahead of need, so no caller waits for a program to load.
#[derive(Clone, Default)]
struct Spare(Arc<Mutex<Ready>>);

impl Spare {
  fn ready(&self) -> std::sync::MutexGuard<'_, Ready> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }

  // The engine standing ready, else one started now; another is started behind it.
  fn take(&self) -> std::io::Result<Engine> {
    let standing = self.ready().engine.take().and_then(|mut engine| engine.running().then_some(engine));
    let engine = match standing {
      Some(engine) => engine,
      None => Engine::start()?,
    };
    self.refill();
    Ok(engine)
  }

  fn refill(&self) {
    let mut ready = self.ready();
    if ready.engine.is_some() || ready.starting {
      return;
    }
    ready.starting = true;
    let spare = self.clone();
    // Off the runtime's threads: Windows may take seconds to load the program.
    tokio::task::spawn_blocking(move || {
      // One that does not start is told of by the call that then starts its own.
      let started = Engine::start().ok();
      let mut ready = spare.ready();
      ready.starting = false;
      ready.engine = started;
    });
  }
}

#[derive(Default)]
struct Slot {
  stopped: watch::Sender<bool>,
  engine: Arc<tokio::sync::Mutex<Option<Engine>>>,
}

#[derive(Default)]
pub struct Engines {
  slots: Mutex<HashMap<String, Arc<Slot>>>,
  spare: Spare,
}

// One order to the engine held, taken from the spare where none runs. It is taken out while it works: an engine
// left with a reply unread is dropped, never asked again.
async fn exchange(
  held: &mut Option<Engine>,
  spare: &Spare,
  tool: &str,
  args: Value,
) -> Result<(u64, Value), Failure> {
  let failed = |message: String| Failure {
    message,
    ..Failure::default()
  };
  let mut engine = match held.take() {
    Some(engine) => engine,
    None => spare.take().map_err(|error| failed(format!("The engine did not start: {error}.")))?,
  };
  let order = Order {
    tool: tool.to_owned(),
    args,
  };
  let most = if tool == "browser_prepare" { PROMPT_MOST } else { CALL_MOST };
  let reply = match timeout(most, engine.ask(&order)).await {
    Ok(Ok(reply)) => reply,
    Ok(Err(error)) => return Err(failed(format!("The engine stopped answering: {error}."))),
    Err(_) => return Err(failed(format!("{tool} did not end in time."))),
  };
  let generation = engine.generation;
  *held = Some(engine);
  if reply.ok {
    Ok((generation, reply.structured))
  } else {
    Err(Failure {
      structured: reply.structured,
      message: reply.text,
    })
  }
}

impl Engines {
  /// Turn a wheel at `at` of the screen through UI Automation, in the controller's engine: whether it moved.
  pub async fn roll(
    &self,
    controller: &str,
    hwnd: u64,
    at: [i32; 2],
    [dx, dy]: [i32; 2],
  ) -> Result<bool, Failure> {
    let args = json!(Roll { hwnd, at, dx, dy });
    let (_, answer) = self.call(controller, ROLL, args, None).await?;
    Ok(answer["moved"] == true)
  }

  /// Press the control that stands in `at` of the screen, in the controller's engine.
  pub async fn press(&self, controller: &str, hwnd: u64, at: Rect, role: &str) -> Result<(), Failure> {
    let role = role.to_owned();
    self.call(controller, PRESS, json!(Press { hwnd, at, role }), None).await.map(drop)
  }

  /// Post a click at `at` of the screen as window messages, in the controller's engine.
  pub async fn post(
    &self,
    controller: &str,
    hwnd: u64,
    at: [i32; 2],
    button: Button,
    count: u8,
  ) -> Result<(), Failure> {
    let button = button_name(button).to_owned();
    let args = json!(Post {
      hwnd,
      at,
      button,
      count: usize::from(count),
    });
    self.call(controller, POST, args, None).await.map(drop)
  }

  /// Start the spare engine where none stands.
  pub fn prepare(&self) {
    self.spare.refill();
  }

  fn slot(&self, key: &str) -> Arc<Slot> {
    let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(slots.entry(key.to_owned()).or_default())
  }

  /// Run `tool` in the controller's engine: the engine's generation and what the tool answered. With
  /// `generation`, only that engine is asked: another one numbers its controls anew.
  pub async fn call(
    &self,
    controller: &str,
    tool: &str,
    args: Value,
    generation: Option<u64>,
  ) -> Result<(u64, Value), Failure> {
    let slot = self.slot(controller);
    let mut stopped = slot.stopped.subscribe();
    let mut held = slot.engine.lock().await;
    if generation.is_some_and(|wanted| held.as_ref().is_none_or(|engine| engine.generation != wanted)) {
      return Err(Failure {
        structured: json!({ "code": "stale_element_token" }),
        message: "That control was read by an engine that has ended; look again.".to_owned(),
      });
    }
    tokio::select! {
      biased;
      _ = stopped.wait_for(|stopped| *stopped) => Err(Failure {
        message: "The controller was stopped.".to_owned(),
        ..Failure::default()
      }),
      done = exchange(&mut held, &self.spare, tool, args) => done,
    }
  }

  /// Run `tool` in an engine several callers share. A caller that leaves while it waits its turn sends nothing;
  /// an order already sent runs to its end, so the engine and what it holds open stay.
  pub async fn call_shared(&self, key: &str, tool: &'static str, args: Value) -> Result<Value, Failure> {
    let mut held = Arc::clone(&self.slot(key).engine).lock_owned().await;
    let spare = self.spare.clone();
    let sent = tokio::spawn(async move { exchange(&mut held, &spare, tool, args).await });
    match sent.await {
      Ok(done) => done.map(|(_, answer)| answer),
      Err(error) => Err(Failure {
        message: format!("The shared engine did not answer: {error}."),
        ..Failure::default()
      }),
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
