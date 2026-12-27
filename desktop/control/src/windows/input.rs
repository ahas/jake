// An input on a window: what bars it, the place it goes to, and the engine's calls that carry it out.

use serde_json::{Map, Value, json};
use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GA_ROOT, GUITHREADINFO, GW_OWNER, GetAncestor, GetForegroundWindow, GetGUIThreadInfo, GetWindow,
  GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE,
  SWP_NOSIZE, SetWindowPos, WM_CANCELMODE, WM_LBUTTONUP, WM_MBUTTONUP, WM_RBUTTONUP, WindowFromPoint,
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
  if one.window.elevated {
    let message = "The window runs as administrator; only the person can work it.";
    return Err(Refusal::coded(Code::Elevated, message));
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
  }
}

/// The places a pointer input names, resolved against the controls the controller was last answered.
pub fn places(input: &Input, read: &[Element], tokens: bool) -> Result<Vec<Place>, Refusal> {
  let spots = match input {
    Input::Move { at } | Input::Click { at, .. } | Input::Wheel { at, .. } => vec![at],
    Input::Drag { from, to } => vec![from, to],
    Input::Type { .. } | Input::Keys { .. } => Vec::new(),
  };
  let resolved = spots.into_iter().map(|spot| place(spot, read));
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

fn shows_at(hwnd: HWND, point: POINT) -> bool {
  let top = unsafe { WindowFromPoint(point) };
  if top.is_null() {
    return false;
  }
  let mut window = unsafe { GetAncestor(top, GA_ROOT) };
  while !window.is_null() {
    if window == hwnd {
      return true;
    }
    window = unsafe { GetWindow(window, GW_OWNER) };
  }
  false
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
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    unsafe {
      SetWindowPos(window, HWND_TOPMOST, 0, 0, 0, 0, flags);
      SetWindowPos(window, HWND_NOTOPMOST, 0, 0, 0, 0, flags);
    }
    if shows_at(window, point) {
      return Ok(());
    }
  }
  let message = "The window is covered there, and raising it would cover the person's.";
  Err(Refusal::coded(Code::Covered, message))
}
