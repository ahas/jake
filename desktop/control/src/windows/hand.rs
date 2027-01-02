// The real mouse moved and pressed by made input, at pixels of the whole desktop, and the real keyboard.

use std::ptr::null_mut;
use std::time::Duration;

use tokio::time::{Instant, sleep, sleep_until};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::Ime::{IMC_SETCONVERSIONMODE, IME_CMODE_NATIVE, ImmGetDefaultIMEWnd};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  GetKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_MOUSE, MOUSE_EVENT_FLAGS,
  MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
  MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
  MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, ToUnicodeEx,
  VK_CAPITAL, VkKeyScanExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetSystemMetrics, GetWindowThreadProcessId, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_SWAPBUTTON,
  SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WHEEL_DELTA, WM_IME_CONTROL,
};

use super::input;
use super::release::{self, Owed};
use crate::input::{Turn, absolute, path};
use crate::platform::Refusal;
use crate::text::{Chord, Key, Stroke, composed, key, stroke_of};
use crate::wire::{Button, Code};

// How far the pointer goes at once while a button is held, and how long the window is given for each place.
const STRIDE: i32 = 8;
const PACE: Duration = Duration::from_millis(8);
// How long a key or button stays down: a program that reads them once a frame misses one let go at once.
const HELD: Duration = Duration::from_millis(50);

// The least a key typed stays down or up where the system woke late.
const LEAST: Duration = Duration::from_millis(35);
// How long a window's input method is waited for.
const IME_MOST_MS: u32 = 100;
// The request `windows-sys` does not name.
const IMC_GETCONVERSIONMODE: usize = 1;
// The flag that has `ToUnicodeEx` leave the keyboard's state as it is.
const UNCHANGED: u32 = 4;

// Keys held down in the order pressed; dropped, however they were held, they come up, the last first.
struct Keys(Vec<Owed>);

impl Keys {
  fn down(keys: &[Owed]) -> Self {
    let mut held = Self(Vec::new());
    for up in keys {
      release::owe(*up);
      up.press();
      held.0.push(*up);
    }
    held
  }
}

impl Drop for Keys {
  fn drop(&mut self) {
    self.0.iter().rev().for_each(|up| release::pay(*up));
  }
}

// The layout the window's thread types by, as a number a future can carry.
fn layout_of(hwnd: u64) -> usize {
  let thread = unsafe { GetWindowThreadProcessId(hwnd as usize as HWND, null_mut()) };
  unsafe { GetKeyboardLayout(thread) as usize }
}

fn scanned(keys: &[Key], layout: usize) -> Vec<Owed> {
  keys.iter().map(|key| Owed::scanned(*key, layout as HKL)).collect()
}

fn stroke_on(one: char, layout: usize) -> Stroke {
  let layout = layout as HKL;
  let dead = |code: u16, state: u8| {
    let mut keys = [0u8; 256];
    for (bit, held) in [(1, 0x10), (2, 0x11), (4, 0x12)] {
      if state & bit != 0 {
        keys[held] = 0x80;
      }
    }
    let mut typed = [0u16; 8];
    let (code, keys) = (u32::from(code), keys.as_ptr());
    unsafe { ToUnicodeEx(code, 0, keys, typed.as_mut_ptr(), typed.len() as i32, UNCHANGED, layout) < 0 }
  };
  stroke_of(one, |unit| unsafe { VkKeyScanExW(unit, layout) }, dead)
}

// A thread's own key state moves only as it reads input, and a new thread's starts from the keyboard's.
fn caps_lock_on() -> bool {
  let read = std::thread::spawn(|| unsafe { GetKeyState(i32::from(VK_CAPITAL)) } & 1 != 0);
  read.join().is_ok_and(|on| on)
}

fn ime(window: u64, command: usize, value: usize) -> Option<usize> {
  let mut result = 0;
  let sent = unsafe {
    SendMessageTimeoutW(
      window as usize as HWND,
      WM_IME_CONTROL,
      command,
      value as isize,
      SMTO_ABORTIFHUNG,
      IME_MOST_MS,
      &mut result,
    )
  };
  (sent != 0).then_some(result)
}

// Caps Lock and the input method's own script off while text is typed; dropped, both are as they were.
struct Latched {
  layout: usize,
  caps: bool,
  // The input method's window and the mode it had.
  mode: Option<(u64, usize)>,
}

impl Latched {
  fn off(hwnd: u64, layout: usize) -> Self {
    let caps = caps_lock_on();
    if caps {
      Self::caps_lock(layout);
    }
    let window = unsafe { ImmGetDefaultIMEWnd(hwnd as usize as HWND) } as usize as u64;
    let native = IME_CMODE_NATIVE as usize;
    let mode = (window != 0)
      .then(|| ime(window, IMC_GETCONVERSIONMODE, 0))
      .flatten()
      .filter(|mode| mode & native != 0);
    if let Some(mode) = mode {
      ime(window, IMC_SETCONVERSIONMODE as usize, mode & !native);
    }
    Self {
      layout,
      caps,
      mode: mode.map(|mode| (window, mode)),
    }
  }

  fn caps_lock(layout: usize) {
    let caps = Key {
      code: VK_CAPITAL,
      extended: false,
      numpad: false,
    };
    drop(Keys::down(&scanned(&[caps], layout)));
  }
}

impl Drop for Latched {
  fn drop(&mut self) {
    if let Some((window, mode)) = self.mode {
      ime(window, IMC_SETCONVERSIONMODE as usize, mode);
    }
    if self.caps {
      Self::caps_lock(self.layout);
    }
  }
}

// Waits to the next beat, counted from the last one so that a late wake is not added up.
async fn beat(due: &mut Instant) {
  *due = (*due + HELD).max(Instant::now() + LEAST);
  sleep_until(*due).await;
}

async fn tap(keys: &[Owed], due: &mut Instant) {
  {
    let _held = Keys::down(keys);
    beat(due).await;
  }
  beat(due).await;
}

/// Type the text into the window in front a key at a time, as a program that reads the keyboard itself takes it;
/// nothing is waited for to have read it.
pub async fn type_text(hwnd: u64, text: &str) -> Result<(), Refusal> {
  let layout = layout_of(hwnd);
  let _latched = Latched::off(hwnd, layout);
  let mut due = Instant::now();
  for (typed, one) in composed(text).chars().enumerate() {
    if !input::in_front(hwnd) {
      let message =
        format!("The window left the front, so typing stopped {typed} characters into this part.");
      return Err(Refusal::coded(Code::Covered, message));
    }
    match stroke_on(one, layout) {
      Stroke::Key { mut held, key } => {
        held.push(key);
        tap(&scanned(&held, layout), &mut due).await;
      }
      // Both units of a character beyond the first plane go in one beat.
      Stroke::Units(units) => tap(&units.into_iter().map(Owed::Unit).collect::<Vec<_>>(), &mut due).await,
    }
  }
  Ok(())
}

// The keys that make the shortcut on the layout; a character none makes goes as itself, and takes no modifier.
fn shortcut_keys(chord: &Chord, layout: usize) -> Result<Vec<Owed>, Refusal> {
  let mut held: Vec<Key> = chord.modifiers.iter().filter_map(|name| key(name)).collect();
  if let Some(main) = key(&chord.key) {
    held.push(main);
    return Ok(scanned(&held, layout));
  }
  let unknown = || Refusal::plain(format!("No key of the window's keyboard makes {}.", chord.key));
  let one = chord.key.chars().next().ok_or_else(unknown)?;
  // A dead key is pressed as the key it is: only text has to get its character from it.
  let scan = |unit| unsafe { VkKeyScanExW(unit, layout as HKL) };
  match stroke_of(one, scan, |_, _| false) {
    Stroke::Key { held: more, key } => {
      for one in more {
        if !held.contains(&one) {
          held.push(one);
        }
      }
      held.push(key);
      Ok(scanned(&held, layout))
    }
    Stroke::Units(units) if held.is_empty() => Ok(units.into_iter().map(Owed::Unit).collect()),
    Stroke::Units(_) => Err(unknown()),
  }
}

/// Press the shortcut in the window in front, hold it a moment and let it go.
pub async fn shortcut(hwnd: u64, chord: &Chord) -> Result<(), Refusal> {
  if !input::in_front(hwnd) {
    let message = "The window is not in front, so no key was pressed.";
    return Err(Refusal::coded(Code::Covered, message));
  }
  let keys = shortcut_keys(chord, layout_of(hwnd))?;
  let _held = Keys::down(&keys);
  sleep(HELD).await;
  Ok(())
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
