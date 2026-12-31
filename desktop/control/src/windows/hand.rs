// The real mouse moved and pressed by made input, at pixels of the whole desktop.

use std::time::Duration;

use tokio::time::sleep;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
  MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
  MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT,
  SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN,
  SM_YVIRTUALSCREEN, WHEEL_DELTA,
};

use super::release::{self, Owed};
use crate::input::{Turn, absolute, path};
use crate::text::Key;
use crate::wire::Button;

// How far the pointer goes at once while a button is held, and how long the window is given for each place.
const STRIDE: i32 = 8;
const PACE: Duration = Duration::from_millis(8);
// How long a key or button stays down: a program that reads them once a frame misses one let go at once.
const HELD: Duration = Duration::from_millis(50);

// Keys held down in the order pressed; dropped, however they were held, they come up, the last first.
struct Keys(Vec<Owed>);

impl Keys {
  fn down(keys: &[Key]) -> Self {
    let mut held = Self(Vec::new());
    for key in keys {
      let up = Owed::key(*key);
      release::owe(up);
      up.press();
      held.0.push(up);
    }
    held
  }
}

impl Drop for Keys {
  fn drop(&mut self) {
    self.0.iter().rev().for_each(|up| release::pay(*up));
  }
}

/// Press the keys together, hold them a moment and let them go.
pub async fn press(keys: &[Key]) {
  let _held = Keys::down(keys);
  sleep(HELD).await;
}

/// A button held down; dropped, however it was held, it comes up.
pub struct Pressed(Owed);

impl Pressed {
  pub fn new(button: Button) -> Self {
    let left = (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP);
    let right = (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP);
    // Made input names the button the hand has, so a swapped mouse's main one is its right.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let (down, up) = match button {
      Button::Left if swapped => right,
      Button::Right if swapped => left,
      Button::Left => left,
      Button::Right => right,
      Button::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
    };
    let up = Owed::Button(up);
    release::owe(up);
    mouse([0, 0], down, 0);
    Self(up)
  }
}

impl Drop for Pressed {
  fn drop(&mut self) {
    release::pay(self.0);
  }
}

fn mouse([dx, dy]: [i32; 2], flags: MOUSE_EVENT_FLAGS, turned: i32) {
  let input = INPUT {
    r#type: INPUT_MOUSE,
    Anonymous: INPUT_0 {
      mi: MOUSEINPUT {
        dx,
        dy,
        mouseData: turned as u32,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
      },
    },
  };
  unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
}

pub fn move_to(at: [i32; 2]) {
  let desk = [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN]
    .map(|metric| unsafe { GetSystemMetrics(metric) });
  let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
  mouse(absolute(at, desk), flags, 0);
}

/// Take the mouse along the lines between the points from the first, where it stands.
pub async fn trace(points: &[[i32; 2]]) {
  for at in path(points, STRIDE) {
    sleep(PACE).await;
    move_to(at);
  }
  sleep(PACE).await;
}

/// Give the window under the mouse its time to take what was done.
pub async fn paced() {
  sleep(PACE).await;
}

/// Hold the main button along the points.
pub async fn stroke(points: &[[i32; 2]]) {
  let Some(first) = points.first() else {
    return;
  };
  move_to(*first);
  paced().await;
  let _pressed = Pressed::new(Button::Left);
  trace(points).await;
}

/// Drag along the points over a window that fills its monitor, the button down a while before it moves.
pub async fn drag(points: &[[i32; 2]]) {
  let Some(first) = points.first() else {
    return;
  };
  move_to(*first);
  sleep(HELD).await;
  let _pressed = Pressed::new(Button::Left);
  sleep(HELD).await;
  trace(points).await;
}

/// Press and release where the mouse stands, `count` times; over a window that fills its monitor, each wait is
/// long enough for it to read.
pub async fn click(button: Button, count: u8, filling: bool) {
  let wait = if filling { HELD } else { PACE };
  for _ in 0..count {
    sleep(wait).await;
    let _pressed = Pressed::new(button);
    sleep(wait).await;
  }
}

/// Turn the wheel where the mouse stands, a notch at a time.
pub async fn wheel(turns: &[Turn]) {
  for turn in turns {
    let flags = if turn.horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL };
    for _ in 0..turn.notches {
      paced().await;
      mouse([0, 0], flags, turn.sign() * WHEEL_DELTA as i32);
    }
  }
  paced().await;
}
