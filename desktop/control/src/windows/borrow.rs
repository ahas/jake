// The real mouse and keyboard lent: hearing the person's own input apart from made input, bringing a window to
// the front for them, and putting back what was held and where the person was.

use std::collections::HashMap;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
  GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, GetLastInputInfo, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
  KEYEVENTF_KEYUP, LASTINPUTINFO, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTUP,
  MOUSEINPUT, SendInput, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_LBUTTON, VK_LEFT, VK_MBUTTON, VK_MENU,
  VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CallNextHookEx, GetCursorPos, GetForegroundWindow, GetMessageW, GetSystemMetrics, KBDLLHOOKSTRUCT,
  LLKHF_INJECTED, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, SM_SWAPBUTTON, SetCursorPos, SetForegroundWindow,
  SetWindowsHookExW, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
  WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use super::windows;
use crate::input::{Hand, persons_own};
use crate::platform::Refusal;
use crate::wire::{Button, Code, Input};

// The extra word Windows puts on a mouse event it makes of a touch or a pen.
const TOUCH_MASK: usize = 0xffff_ff00;
const TOUCH_MARK: usize = 0xff51_5700;

// The path of the real pointer while it is lent.
const STEPS: i32 = 20;
const STEP: Duration = Duration::from_millis(12);
// How often, and how many times, a window asked to the front is looked for there.
const FRONT_POLL: Duration = Duration::from_millis(50);
const FRONT_LOOKS: u32 = 10;

static HOOKED: AtomicBool = AtomicBool::new(false);
static DRAGGING: AtomicBool = AtomicBool::new(false);

/// What the main button or, while something is dragged, the pointer did.
#[derive(Clone, Copy)]
pub enum Act {
  Down,
  Up,
  Move,
}

/// The inputs from behind under way, and where the person's hand has the pointer through them.
struct Behind {
  under_way: usize,
  hand: Hand,
}

static BEHIND: Mutex<Behind> = Mutex::new(Behind {
  under_way: 0,
  hand: Hand::at([0, 0]),
});
// The borrowings standing, and all there have been.
static LENT: AtomicUsize = AtomicUsize::new(0);
static LENDINGS: AtomicUsize = AtomicUsize::new(0);

fn behind() -> MutexGuard<'static, Behind> {
  BEHIND.lock().unwrap_or_else(PoisonError::into_inner)
}

type Tap = Box<dyn Fn(Act, [i32; 2], u32) + Send + Sync>;
static TAP: OnceLock<Tap> = OnceLock::new();

/// Have the pointer's moves handed to the tap too, or no longer.
pub fn dragging(on: bool) {
  DRAGGING.store(on, Ordering::Relaxed);
}

/// Have every press and release of the main button handed to `tap`, the made ones too, with the system's flags.
/// `tap` runs on the hook's thread and so does nothing that waits.
pub fn tap(tap: impl Fn(Act, [i32; 2], u32) + Send + Sync + 'static) {
  let _ = TAP.set(Box::new(tap));
  heard();
}

fn heard() -> &'static watch::Sender<Instant> {
  static HEARD: OnceLock<watch::Sender<Instant>> = OnceLock::new();
  HEARD.get_or_init(|| {
    let (ready, installed) = std::sync::mpsc::channel();
    std::thread::spawn(move || listen(ready));
    HOOKED.store(installed.recv().unwrap_or(false), Ordering::Release);
    watch::Sender::new(Instant::now() - idle())
  })
}

// The system's own count, which made input resets too; it stands only until the hooks hear the person.
fn idle() -> Duration {
  let mut last = LASTINPUTINFO {
    cbSize: size_of::<LASTINPUTINFO>() as u32,
    dwTime: 0,
  };
  if unsafe { GetLastInputInfo(&mut last) } == 0 {
    return Duration::ZERO;
  }
  Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(last.dwTime)))
}

// Low-level hooks are called on the thread that set them, while it pumps messages.
fn listen(ready: std::sync::mpsc::Sender<bool>) {
  let set = unsafe {
    let keyboard = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), null_mut(), 0);
    let mouse = SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), null_mut(), 0);
    !keyboard.is_null() && !mouse.is_null()
  };
  let _ = ready.send(set);
  let mut message: MSG = unsafe { std::mem::zeroed() };
  while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {}
}

fn person() {
  heard().send_replace(Instant::now());
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  if code >= 0 && persons_own(unsafe { (*(lparam as *const KBDLLHOOKSTRUCT)).flags }, LLKHF_INJECTED) {
    person();
  }
  unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  if code >= 0 {
    let event = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
    // A press made of a touch or a pen carries no sure mark of who made it.
    let touch = event.dwExtraInfo & TOUCH_MASK == TOUCH_MARK;
    if persons_own(event.flags, LLMHF_INJECTED) && !(touch && behind().under_way > 0) {
      person();
      if wparam as u32 == WM_MOUSEMOVE {
        carry([event.pt.x, event.pt.y]);
      }
    }
    // The hook hears the buttons as the hand has them, swapped or not.
    let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
    let (down, up) = if swapped { (WM_RBUTTONDOWN, WM_RBUTTONUP) } else { (WM_LBUTTONDOWN, WM_LBUTTONUP) };
    let act = match wparam as u32 {
      button if button == down => Some(Act::Down),
      button if button == up => Some(Act::Up),
      WM_MOUSEMOVE if DRAGGING.load(Ordering::Relaxed) => Some(Act::Move),
      _ => None,
    };
    if let Some((tap, act)) = TAP.get().zip(act) {
      // One of unsure making counts as made.
      let flags = if touch { event.flags | LLMHF_INJECTED } else { event.flags };
      tap(act, [event.pt.x, event.pt.y], flags);
    }
  }
  unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

// The cursor still stands where it did ahead of the move heard here.
fn carry(to: [i32; 2]) {
  let mut behind = behind();
  if behind.under_way > 0
    && let Some(from) = pointer()
  {
    behind.hand.carry(from, to, on_screens);
  }
}

// The place held to the screen nearest it, as the system holds the cursor.
fn on_screens([x, y]: [i32; 2]) -> [i32; 2] {
  let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
  info.cbSize = size_of::<MONITORINFO>() as u32;
  let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
  if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
    return [x, y];
  }
  let area = info.rcMonitor;
  [x.clamp(area.left, area.right - 1), y.clamp(area.top, area.bottom - 1)]
}

/// The person's cursor kept while an input goes in from behind. Dropped, however the input ended, it puts back
/// a cursor something else moved.
pub struct PointerKept {
  lent: bool,
  lendings: usize,
}

impl PointerKept {
  pub fn begin() -> Self {
    // Without the hooks the hand is not followed, and nothing is put back.
    heard();
    let mut behind = behind();
    if behind.under_way == 0
      && let Some(cursor) = pointer()
    {
      behind.hand = Hand::at(cursor);
    }
    behind.under_way += 1;
    Self {
      lent: LENT.load(Ordering::Acquire) > 0,
      lendings: LENDINGS.load(Ordering::Acquire),
    }
  }

  /// Take the cursor back to where the hand has it: whether it had been moved. A borrowing meanwhile moves it
  /// by right.
  pub fn put_back(&self) -> bool {
    let borrowed = self.lent || LENDINGS.load(Ordering::Acquire) != self.lendings;
    if borrowed || !HOOKED.load(Ordering::Acquire) {
      return false;
    }
    // Read under the lock, so no move of the person's comes between the hand and the cursor but the one the
    // hand allows for.
    let (cursor, home) = {
      let behind = behind();
      let cursor = pointer();
      (cursor, cursor.and_then(|cursor| behind.hand.astray(cursor)))
    };
    let Some([x, y]) = home else {
      return false;
    };
    unsafe { SetCursorPos(x, y) };
    pointer() != cursor
  }
}

impl Drop for PointerKept {
  fn drop(&mut self) {
    self.put_back();
    behind().under_way -= 1;
  }
}

/// How long the person's own mouse and keyboard have been still; not at all where they cannot be heard.
pub fn still_for() -> Duration {
  let heard = heard();
  if HOOKED.load(Ordering::Acquire) { heard.borrow().elapsed() } else { Duration::ZERO }
}

/// Resolves at the person's next own input, listening from this call on.
pub fn touched() -> impl Future<Output = ()> + Send {
  let mut next = heard().subscribe();
  async move {
    let _ = next.changed().await;
  }
}

/// A full-screen game draws over everything, a notice included, so nothing is borrowed for it.
pub fn refuse_on_full_screen() -> Result<(), Refusal> {
  let mut state = 0;
  let asked = unsafe { SHQueryUserNotificationState(&mut state) };
  if asked == 0 && state != QUNS_RUNNING_D3D_FULL_SCREEN {
    return Ok(());
  }
  let message = "A full-screen program would hide the notice that the mouse and keyboard are borrowed.";
  Err(Refusal::coded(Code::NoticeNotShown, message))
}

fn send(input: INPUT) {
  unsafe { SendInput(1, &input, size_of::<INPUT>() as i32) };
}

fn key_up(key: u16) {
  send(INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT {
        wVk: key,
        wScan: 0,
        dwFlags: KEYEVENTF_KEYUP,
        time: 0,
        dwExtraInfo: 0,
      },
    },
  });
}

fn key_down(key: u16) {
  send(INPUT {
    r#type: INPUT_KEYBOARD,
    Anonymous: INPUT_0 {
      ki: KEYBDINPUT {
        wVk: key,
        wScan: 0,
        dwFlags: 0,
        time: 0,
        dwExtraInfo: 0,
      },
    },
  });
}

fn foreground() -> u64 {
  unsafe { GetForegroundWindow() as usize as u64 }
}

// Windows lets only a program whose input came last move the front, so alt is held while it is asked.
fn ask_front(window: u64) {
  key_down(VK_MENU);
  unsafe { SetForegroundWindow(window as usize as HWND) };
  key_up(VK_MENU);
}

fn button_up(flags: u32) {
  send(INPUT {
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
  });
}

fn down(key: u16) -> bool {
  unsafe { GetAsyncKeyState(i32::from(key)) < 0 }
}

// The virtual key of a chord's main key, as far as one can be left held.
fn main_key(name: &str) -> Option<u16> {
  match name {
    "enter" | "return" => Some(VK_RETURN),
    "tab" => Some(VK_TAB),
    "space" => Some(VK_SPACE),
    "backspace" => Some(VK_BACK),
    "delete" | "del" => Some(VK_DELETE),
    "left" => Some(VK_LEFT),
    "up" => Some(VK_UP),
    "right" => Some(VK_RIGHT),
    "down" => Some(VK_DOWN),
    one if one.len() == 1 && one.as_bytes()[0].is_ascii_alphanumeric() => {
      Some(u16::from(one.as_bytes()[0].to_ascii_uppercase()))
    }
    _ => None,
  }
}

/// Where the real pointer stands.
pub fn pointer() -> Option<[i32; 2]> {
  let mut at = POINT { x: 0, y: 0 };
  (unsafe { GetCursorPos(&mut at) } != 0).then_some([at.x, at.y])
}

/// Take the real pointer to `to` along a path the person can follow, leaving it where something else moves it.
pub async fn travel(to: [i32; 2]) {
  let Some(from) = pointer().filter(|from| *from != to) else {
    return;
  };
  let mut at = from;
  for step in 1..=STEPS {
    if pointer() != Some(at) {
      return;
    }
    at = [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * step / STEPS);
    unsafe { SetCursorPos(at[0], at[1]) };
    sleep(STEP).await;
  }
}

/// The window the person has in front, kept while a program is asked to show something: dropped, it gives the
/// front back where a window of that program has taken it.
pub struct Front {
  person: u64,
  program: String,
}

impl Front {
  pub fn keep(program: &str) -> Self {
    Self {
      person: unsafe { GetForegroundWindow() } as usize as u64,
      program: program.to_owned(),
    }
  }
}

impl Drop for Front {
  fn drop(&mut self) {
    let front = unsafe { GetForegroundWindow() } as usize as u64;
    if front != self.person && self.person != 0 && windows::program_path(front) == self.program {
      unsafe { SetForegroundWindow(self.person as usize as HWND) };
    }
  }
}

/// The window brought to the front for a controller, and the one the person had there.
struct Brought {
  window: u64,
  person: u64,
  at: Instant,
}

/// The windows brought to the front, by controller.
#[derive(Default)]
pub struct Fronts(Mutex<HashMap<String, Brought>>);

impl Fronts {
  fn brought(&self) -> MutexGuard<'_, HashMap<String, Brought>> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }

  pub async fn bring(&self, controller: &str, window: u64) -> Result<(), Refusal> {
    let front = foreground();
    // What stands in front is the person's own choice unless a controller brought it, or it came up while the
    // person touched nothing.
    let earlier = {
      let brought = self.brought();
      let of_front = brought.values().find(|one| one.window == front).map(|one| one.person);
      let untouched = brought.get(controller).filter(|one| *heard().borrow() < one.at);
      of_front.or(untouched.map(|one| one.person))
    };
    if front != window {
      ask_front(window);
      let mut looks = 0;
      while foreground() != window {
        if looks == FRONT_LOOKS {
          let message = "The window could not be brought to the front.";
          return Err(Refusal::coded(Code::Covered, message));
        }
        looks += 1;
        sleep(FRONT_POLL).await;
      }
    } else if earlier.is_none() {
      return Ok(());
    }
    let brought = Brought {
      window,
      person: earlier.unwrap_or(front),
      at: Instant::now(),
    };
    self.brought().insert(controller.to_owned(), brought);
    Ok(())
  }

  /// Give the person their window back, where the one brought is still in front, no other controller has taken
  /// it over and the person has touched nothing since.
  pub fn give_back(&self, controller: &str) {
    let mut fronts = self.brought();
    let Some(brought) = fronts.remove(controller) else {
      return;
    };
    let shared = fronts.values().any(|other| other.window == brought.window);
    drop(fronts);
    let touched = *heard().borrow() >= brought.at;
    if brought.person != 0 && !shared && !touched && foreground() == brought.window {
      ask_front(brought.person);
    }
  }

  /// Give the person their window back where `window` is the one brought for the controller.
  pub fn give_back_from(&self, controller: &str, window: u64) {
    if self.brought().get(controller).is_some_and(|brought| brought.window == window) {
      self.give_back(controller);
    }
  }

  /// Leave the front as it is: the person has taken over.
  pub fn forget(&self, controller: &str) {
    self.brought().remove(controller);
  }
}

/// One borrowing. Dropped, however it ended, it lets go of what the input may have left held.
pub struct Lent {
  keys: Vec<u16>,
  button: Option<(u16, u32)>,
}

impl Lent {
  pub fn new(input: &Input) -> Self {
    let button = match input {
      Input::Click {
        button: Button::Right,
        ..
      } => Some((VK_RBUTTON, MOUSEEVENTF_RIGHTUP)),
      Input::Click {
        button: Button::Middle,
        ..
      } => Some((VK_MBUTTON, MOUSEEVENTF_MIDDLEUP)),
      Input::Click { .. } | Input::Drag { .. } => Some((VK_LBUTTON, MOUSEEVENTF_LEFTUP)),
      _ => None,
    };
    let keys = match input {
      Input::Keys { keys } => keys
        .iter()
        .filter_map(|key| match key.to_lowercase().as_str() {
          "ctrl" | "control" => Some(VK_CONTROL),
          "shift" => Some(VK_SHIFT),
          "alt" => Some(VK_MENU),
          other => main_key(other),
        })
        .collect(),
      _ => Vec::new(),
    };
    LENT.fetch_add(1, Ordering::AcqRel);
    LENDINGS.fetch_add(1, Ordering::AcqRel);
    Self { keys, button }
  }
}

impl Drop for Lent {
  fn drop(&mut self) {
    self.keys.iter().copied().filter(|key| down(*key)).for_each(key_up);
    if let Some((_, up)) = self.button.filter(|(key, _)| down(*key)) {
      button_up(up);
    }
    // An input from behind still under way goes on from where the borrowing left the cursor.
    if let Some(cursor) = pointer() {
      behind().hand = Hand::at(cursor);
    }
    LENT.fetch_sub(1, Ordering::AcqRel);
  }
}
