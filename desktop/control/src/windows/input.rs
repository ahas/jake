// An input on a window: what bars it, the place it goes to, and the engine's calls that carry it out.

use std::time::Duration;

use serde_json::{Map, Value, json};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GA_ROOT, GUITHREADINFO, GW_OWNER, GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetWindow,
  GetWindowThreadProcessId, PostMessageW, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_CANCELMODE,
  WM_LBUTTONUP, WM_MBUTTONUP, WM_NULL, WM_RBUTTONUP, WindowFromPoint,
};

use super::windows::{self, Open};
use crate::input::Place;
use crate::platform::Refusal;
use crate::wire::{Button, Code, Element, Input, Spot};

/// The window an input is for, once nothing about it bars the input.
pub fn target(window: &str) -> Result<Open, Refusal> {
  let mut open = windows::list()?;
  let Some(at) = open.iter().position(|one| one.window.id == window) else {
    return Err(Refusal::coded(Code::Stale, format!("No window {window} is open now.")));
  };
  let one = open.swap_remove(at);
  if let Some(bar) = one.bar {
    return Err(Refusal::coded(Code::Elevated, bar.message()));
  }
  if let Some(title) = &one.window.blocked_by {
    let dialog = open.iter().find(|other| other.pid == one.pid && other.window.title == *title);
    let dialog = dialog.map_or(title.as_str(), |other| other.window.id.as_str());
    let message = format!("A dialog holds the window off: work the window {dialog} first.");
    return Err(Refusal::coded(Code::BlockedByDialog, message));
  }
  if one.window.minimized {
    return Err(Refusal::coded(Code::Minimized, "The window is minimized; open brings it back."));
  }
  Ok(one)
}

/// How long each answer of a window's thread is waited for.
const ANSWER_MOST_MS: u32 = 250;

/// How long the window's thread is left to pick up the input between the two answers.
const PICKS_UP: Duration = Duration::from_millis(30);

/// Gives the window's thread time to take the input before the next one. A thread answers a sent message ahead of
/// the input posted to it, so one answer tells nothing of the input: after a pause the second one waits out the
/// handler then running. A pace, not a proof; a hung window is not waited for.
pub async fn taken(hwnd: u64) {
  let answered = tokio::task::spawn_blocking(move || {
    let answer = || {
      let window = hwnd as usize as HWND;
      let mut result = 0;
      unsafe {
        SendMessageTimeoutW(window, WM_NULL, 0, 0, SMTO_ABORTIFHUNG, ANSWER_MOST_MS, &mut result);
      }
    };
    answer();
    std::thread::sleep(PICKS_UP);
    answer();
  });
  // A wait that could not be made leaves the input as it is: sent.
  let _ = answered.await;
}

/// The names the engine takes for the window.
pub fn named(open: &Open) -> Map<String, Value> {
  Map::from_iter([("pid".to_owned(), json!(open.pid)), ("window_id".to_owned(), json!(open.hwnd))])
}

/// An id's engine generation and the engine's own token; a text's id has no token.
pub fn parts(id: &str) -> Option<(u64, Option<&str>)> {
  let (generation, token) = id.split_once('.')?;
  Some((generation.parse().ok()?, Some(token).filter(|token| !token.starts_with("text"))))
}

fn place(spot: &Spot, read: &[Element]) -> Result<Place, Refusal> {
  match spot {
    Spot::Point { x, y } => Ok(Place {
      at: [*x, *y],
      token: None,
    }),
    Spot::Control(id) => {
      let stale = || Refusal::coded(Code::Stale, format!("No control {id} is in the last answer."));
      let element = read.iter().find(|element| element.id == *id).ok_or_else(stale)?;
      let [x, y, width, height] = element.rect;
      Ok(Place {
        at: [x + width / 2, y + height / 2],
        token: parts(id).and_then(|(_, token)| token).map(str::to_owned),
      })
    }
    Spot::Named { name, .. } => Err(Refusal::plain(format!("No control {name:?} was looked for."))),
  }
}

/// The places a pointer input names, resolved against the controls the controller was last answered.
pub fn places(input: &Input, read: &[Element], tokens: bool) -> Result<Vec<Place>, Refusal> {
  let resolved = input.spots().into_iter().map(|spot| place(spot, read));
  resolved
    .map(|place| {
      place.map(|place| Place {
        token: place.token.filter(|_| tokens),
        ..place
      })
    })
    .collect()
}

/// The element a left click named, kept for typing into a window that takes text only by element.
pub fn clicked(input: &Input) -> Option<(u64, String)> {
  let Input::Click {
    at: Spot::Control(id),
    button: Button::Left,
    ..
  } = input
  else {
    return None;
  };
  parts(id).and_then(|(generation, token)| Some((generation, token?.to_owned())))
}

/// The top-level window a press at this point of the desktop reaches, with the windows that own it after it.
pub fn chain_at([x, y]: [i32; 2]) -> Vec<u64> {
  let top = unsafe { WindowFromPoint(POINT { x, y }) };
  if top.is_null() {
    return Vec::new();
  }
  owners(unsafe { GetAncestor(top, GA_ROOT) })
}

/// The window and those that own it, the window first.
pub fn owners(mut window: HWND) -> Vec<u64> {
  let mut chain = Vec::new();
  while !window.is_null() {
    chain.push(window as usize as u64);
    window = unsafe { GetWindow(window, GW_OWNER) };
  }
  chain
}

fn shows_at(hwnd: HWND, point: POINT) -> bool {
  let top = unsafe { WindowFromPoint(point) };
  if top.is_null() {
    return false;
  }
  owned_by(unsafe { GetAncestor(top, GA_ROOT) }, hwnd)
}

// Whether `window` is `owner` or one it owns.
fn owned_by(window: HWND, owner: HWND) -> bool {
  owners(window).contains(&(owner as usize as u64))
}

/// Whether the window in front is this one or one it owns.
pub fn in_front(hwnd: u64) -> bool {
  owned_by(unsafe { GetForegroundWindow() }, hwnd as usize as HWND)
}

/// A background drag under way. Dropped before it is done, a cut's doing, it lets the window's button go.
pub struct Dragging {
  window: HWND,
  pub done: bool,
}

// A window handle is a name the system reads, usable from any thread.
unsafe impl Send for Dragging {}

impl Dragging {
  pub fn new(hwnd: u64) -> Self {
    Self {
      window: hwnd as usize as HWND,
      done: false,
    }
  }
}

impl Drop for Dragging {
  fn drop(&mut self) {
    if self.done {
      return;
    }
    unsafe {
      let mut thread: GUITHREADINFO = std::mem::zeroed();
      thread.cbSize = size_of::<GUITHREADINFO>() as u32;
      let read = GetGUIThreadInfo(GetWindowThreadProcessId(self.window, std::ptr::null_mut()), &mut thread);
      // The window that holds the mouse is the one the button went down in.
      let held = if read != 0 && !thread.hwndCapture.is_null() {
        thread.hwndCapture
      } else {
        self.window
      };
      for up in [WM_LBUTTONUP, WM_RBUTTONUP, WM_MBUTTONUP, WM_CANCELMODE] {
        PostMessageW(held, up, 0, 0);
      }
    }
  }
}

/// Make sure the window is what is seen at `at`, raising it without the keyboard only where that covers nothing
/// of the window the person works in.
pub fn uncover(hwnd: u64, at: [i32; 2]) -> Result<(), Refusal> {
  let [left, top, ..] = windows::bounds(hwnd);
  let point = POINT {
    x: left + at[0],
    y: top + at[1],
  };
  let window = hwnd as usize as HWND;
  if shows_at(window, point) {
    return Ok(());
  }
  let front = unsafe { GetForegroundWindow() };
  let theirs = !front.is_null()
    && front != window
    && windows::overlap(windows::bounds(front as usize as u64), windows::bounds(hwnd));
  if !theirs {
    windows::raise(hwnd);
    if shows_at(window, point) {
      return Ok(());
    }
  }
  let message = "The window is covered there, and raising it would cover the person's.";
  Err(Refusal::coded(Code::Covered, message))
}
