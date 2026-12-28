// The real mouse moved and pressed by made input, at pixels of the whole desktop.

use std::time::Duration;

use tokio::time::sleep;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
  MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
  MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, SendInput,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON, SM_XVIRTUALSCREEN,
  SM_YVIRTUALSCREEN,
};

use crate::input::{absolute, path};

// How far the pointer goes at once while a button is held, and how long the window is given for each place.
const STRIDE: i32 = 8;
const PACE: Duration = Duration::from_millis(8);

/// The main button held down; dropped, however the stroke ended, it comes up.
struct Pressed(MOUSE_EVENT_FLAGS);

impl Pressed {
  fn new() -> Self {
    // Made input names the button the hand has, so a swapped mouse's main one is its right.
    let (down, up) = match unsafe { GetSystemMetrics(SM_SWAPBUTTON) } {
      0 => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
      _ => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
    };
    mouse([0, 0], down);
    Self(up)
  }
}

impl Drop for Pressed {
  fn drop(&mut self) {
    mouse([0, 0], self.0);
  }
}

fn mouse([dx, dy]: [i32; 2], flags: MOUSE_EVENT_FLAGS) {
  let input = INPUT {
    r#type: INPUT_MOUSE,
    Anonymous: INPUT_0 {
      mi: MOUSEINPUT {
        dx,
        dy,
        mouseData: 0,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
      },
    },
  };
  unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
}

fn move_to(at: [i32; 2]) {
  let desk = [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN]
    .map(|metric| unsafe { GetSystemMetrics(metric) });
  mouse(absolute(at, desk), MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK);
}

/// Hold the main button along the points.
pub async fn stroke(points: &[[i32; 2]]) {
  let Some(first) = points.first() else {
    return;
  };
  move_to(*first);
  sleep(PACE).await;
  let _pressed = Pressed::new();
  for at in path(points, STRIDE) {
    sleep(PACE).await;
    move_to(at);
  }
  sleep(PACE).await;
}
