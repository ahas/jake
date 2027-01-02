// A second process of the program lets go of the made input held down where the first one dies.

use std::io::{self, BufRead as _, Write as _};
use std::os::windows::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP,
  KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MOUSEINPUT, MapVirtualKeyExW, MapVirtualKeyW,
  SendInput,
};

use crate::text::Key;

/// The argument that makes this program the one that lets go.
pub const ARG: &str = "--control-release";

/// A release owed: of a key, or of a button by its made-input flag.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Owed {
  Key {
    code: u16,
    scan: u16,
    extended: bool,
    /// Whether the scan code alone is sent, for a program that reads the keyboard itself.
    by_scan: bool,
  },
  /// A UTF-16 unit sent as itself.
  Unit(u16),
  Button(u32),
}

impl Owed {
  pub fn key(key: Key) -> Self {
    let scan = unsafe { MapVirtualKeyW(u32::from(key.code), MAPVK_VK_TO_VSC) } as u16;
    Self::Key {
      code: key.code,
      scan,
      extended: key.extended,
      by_scan: false,
    }
  }

  /// The key as a keyboard of `layout` sends it: by its scan code, but for the number pad's, whose scan codes
  /// mean another key while NumLock is off.
  pub fn scanned(key: Key, layout: HKL) -> Self {
    let scan = unsafe { MapVirtualKeyExW(u32::from(key.code), MAPVK_VK_TO_VSC, layout) } as u16;
    Self::Key {
      code: key.code,
      scan,
      extended: key.extended,
      by_scan: scan != 0 && !key.numpad,
    }
  }

  /// Put the key down; a button's press is the hand's own.
  pub fn press(self) {
    if !matches!(self, Self::Button(_)) {
      self.made(0);
    }
  }

  /// Let go.
  pub fn send(self) {
    self.made(KEYEVENTF_KEYUP);
  }

  fn made(self, up: u32) {
    match self {
      Self::Key {
        code,
        scan,
        extended,
        by_scan,
      } => {
        let extended = if extended { KEYEVENTF_EXTENDEDKEY } else { 0 };
        // The scan code goes with the virtual key, for a program that reads the one or the other.
        let (code, by_scan) = if by_scan { (0, KEYEVENTF_SCANCODE) } else { (code, 0) };
        keyboard(code, scan, extended | by_scan | up);
      }
      Self::Unit(unit) => keyboard(0, unit, KEYEVENTF_UNICODE | up),
      Self::Button(flags) => send(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
          mi: MOUSEINPUT {
            dx: 0,
            dy: 0,
            mouseData: 0,
            dwFlags: flags,
            time: 0,
            dwExtraInfo: 0,
          },
        },
      }),
    }
  }
}

fn keyboard(code: u16, scan: u16, flags: u32) {
  send(INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT {
        wVk: code,
        wScan: scan,
        dwFlags: flags,
        time: 0,
        dwExtraInfo: 0,
      },
    },
  });
}
fn send(input: INPUT) {
  unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
}

struct Standing {
  releaser: Option<Child>,
  owed: Vec<Owed>,
}

static STANDING: Mutex<Standing> = Mutex::new(Standing {
  releaser: None,
  owed: Vec::new(),
});

fn standing() -> std::sync::MutexGuard<'static, Standing> {
  STANDING.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Standing {
  // The whole of what is owed, so the last line alone counts. One that cannot be told is gone, and the next
  // borrowing starts another.
  fn tell(&mut self) {
    let Some(releaser) = &mut self.releaser else {
      return;
    };
    let told = serde_json::to_vec(&self.owed).map_err(io::Error::from).and_then(|mut line| {
      line.push(b'\n');
      releaser.stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.write_all(&line)
    });
    if told.is_err() {
      self.releaser = None;
    }
  }
}

/// Have the releasing process standing before anything is held down.
pub fn guard() -> io::Result<()> {
  let mut standing = standing();
  if standing.releaser.as_mut().is_some_and(|one| matches!(one.try_wait(), Ok(None))) {
    return Ok(());
  }
  // Outside the engines' job, so it outlives this program.
  let releaser = Command::new(std::env::current_exe()?)
    .arg(ARG)
    .stdin(Stdio::piped())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW)
    .spawn()?;
  standing.releaser = Some(releaser);
  standing.tell();
  Ok(())
}

/// Note a release ahead of the press it answers.
pub fn owe(up: Owed) {
  let mut standing = standing();
  standing.owed.push(up);
  standing.tell();
}

/// Let go of what was owed.
pub fn pay(up: Owed) {
  up.send();
  forget(up);
}

/// Owe a release no more.
pub fn forget(up: Owed) {
  let mut standing = standing();
  if let Some(at) = standing.owed.iter().rposition(|one| *one == up) {
    standing.owed.remove(at);
  }
  standing.tell();
}

/// The releasing process: it reads what is owed until the pipe closes, which the other program's end does, and
/// lets go of what was owed last.
pub fn run() {
  let mut owed: Vec<Owed> = Vec::new();
  for line in io::stdin().lock().lines() {
    let Ok(line) = line else {
      break;
    };
    if let Ok(now) = serde_json::from_str(&line) {
      owed = now;
    }
  }
  owed.into_iter().rev().for_each(Owed::send);
}
