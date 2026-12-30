// The real mouse and keyboard lent: hearing the person's own input apart from made input, holding theirs off,
// bringing a window to the front, and putting back what was held and where the cursor was.

use std::collections::{BTreeSet, HashMap};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, oneshot};
use tokio::time::{Instant, sleep};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
  GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
  MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTUP, MOUSEINPUT, SendInput, VK_LBUTTON,
  VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1,
};
use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CallNextHookEx, EVENT_SYSTEM_FOREGROUND, GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow,
  GetMessageW, GetSystemMetrics, HHOOK, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, MSG,
  MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SM_SWAPBUTTON, SetCursorPos,
  SetForegroundWindow, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
  WINEVENT_OUTOFCONTEXT, WM_APP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
  WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
  WindowFromPoint,
};

use super::release;
use super::{hand, input, windows};
use crate::hold::{Event, Hold, Verdict};
use crate::input::{Hand, persons_own};
use crate::listed::{self, Choice, Debt};
use crate::platform::Refusal;
use crate::text::{Key, key};
use crate::wire::{Button, Code, Input};

// The extra word Windows puts on a mouse event it makes of a touch or a pen.
const TOUCH_MASK: usize = 0xffff_ff00;
const TOUCH_MARK: usize = 0xff51_5700;

/// How long the person is waited for to let go of what they hold down, and how often that is looked at.
const LET_GO_MOST: Duration = Duration::from_secs(5);
const LET_GO_POLL: Duration = Duration::from_millis(50);
// The Korean keyboard's Hangul and Hanja keys, which many tell no release of.
const UNRELEASED: [u16; 2] = [0x15, 0x19];
// How often, and how many times, a window asked to the front is looked for there.
const FRONT_POLL: Duration = Duration::from_millis(50);
const FRONT_LOOKS: u32 = 10;
const GIVE_ASKS: u32 = 3;
// Of the looks at a waiting front, the one in this many that reads the windows.
const WINDOWS_EVERY: u32 = 5;

static HOOKED: AtomicBool = AtomicBool::new(false);
// The hooks' thread, and who waits for it to have set them anew.
static HOOK_THREAD: AtomicU32 = AtomicU32::new(0);
static REHOOKED: Mutex<Vec<oneshot::Sender<bool>>> = Mutex::new(Vec::new());
const REHOOK: u32 = WM_APP;
/// How long the hooks' thread is given to set them anew.
const REHOOK_MOST: Duration = Duration::from_secs(1);
static DRAGGING: AtomicBool = AtomicBool::new(false);
static HOLD: Mutex<Hold> = Mutex::new(Hold::new());
static CHOICE: Mutex<Choice> = Mutex::new(Choice::new());
// The window this program last asked to the front, whose coming there is no choice of the person's.
static ASKED: AtomicU64 = AtomicU64::new(0);
// A virtual key no keyboard has and no program reads.
const UNASSIGNED: u16 = 0xE8;
static TAKEN_BACK: Notify = Notify::const_new();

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
  listening();
}

// The hooks, installed at the first need of them.
fn listening() {
  static LISTENING: OnceLock<()> = OnceLock::new();
  LISTENING.get_or_init(|| {
    let (ready, installed) = std::sync::mpsc::channel();
    std::thread::spawn(move || listen(ready));
    HOOKED.store(installed.recv().unwrap_or(false), Ordering::Release);
    // What they are working in as the hearing starts is theirs, though they have chosen nothing yet.
    let front = choosable(foreground());
    if front != 0 {
      choice().seed(front, std::time::Instant::now());
    }
  });
}

// The keyboard's and the mouse's hooks, none where either could not be set.
fn hooks() -> Option<[HHOOK; 2]> {
  let keyboard = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), null_mut(), 0) };
  let mouse = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), null_mut(), 0) };
  if keyboard.is_null() || mouse.is_null() {
    unhook([keyboard, mouse]);
    return None;
  }
  Some([keyboard, mouse])
}

fn unhook(hooks: [HHOOK; 2]) {
  for hook in hooks.into_iter().filter(|hook| !hook.is_null()) {
    unsafe { UnhookWindowsHookEx(hook) };
  }
}

// Low-level hooks are called on the thread that set them, while it pumps messages.
fn listen(ready: std::sync::mpsc::Sender<bool>) {
  let mut message: MSG = unsafe { std::mem::zeroed() };
  // The thread has its message queue before anybody can post to it.
  unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
  HOOK_THREAD.store(unsafe { GetCurrentThreadId() }, Ordering::Release);
  let mut set = hooks();
  // Without it a window the person switches to is known by their clicks and keys alone.
  unsafe {
    SetWinEventHook(
      EVENT_SYSTEM_FOREGROUND,
      EVENT_SYSTEM_FOREGROUND,
      null_mut(),
      Some(on_front),
      0,
      0,
      WINEVENT_OUTOFCONTEXT,
    );
  }
  let _ = ready.send(set.is_some());
  while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
    if message.message != REHOOK {
      continue;
    }
    // No hook is called while this thread is here, so no event falls between the old pair and the new.
    let anew = hooks();
    let done = anew.is_some();
    if let Some(old) = anew.and_then(|anew| set.replace(anew)) {
      unhook(old);
    }
    for waiting in REHOOKED.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
      let _ = waiting.send(done);
    }
  }
}

/// Set the hooks anew, ahead of any a program set since: it would else be asked first and could keep Esc to
/// itself, and Windows drops a hook that once answered late without a word. Refused where they cannot be.
pub async fn rehook() -> Result<(), Refusal> {
  listening();
  let (done, set) = oneshot::channel();
  REHOOKED.lock().unwrap_or_else(PoisonError::into_inner).push(done);
  let posted = unsafe { PostThreadMessageW(HOOK_THREAD.load(Ordering::Acquire), REHOOK, 0, 0) } != 0;
  if HOOKED.load(Ordering::Acquire)
    && posted
    && matches!(tokio::time::timeout(REHOOK_MOST, set).await, Ok(Ok(true)))
  {
    return Ok(());
  }
  let message = "The person's mouse and keyboard cannot be held here, so they are not borrowed.";
  Err(Refusal::coded(Code::PersonActive, message))
}

fn choice() -> MutexGuard<'static, Choice> {
  CHOICE.lock().unwrap_or_else(PoisonError::into_inner)
}

// The window as one the person can have chosen, or 0.
fn choosable(hwnd: u64) -> u64 {
  let theirs = windows::pid(hwnd) != std::process::id() && listed::choosable(&windows::class(hwnd));
  if theirs { hwnd } else { 0 }
}

fn chose(event: Event, at: u64) {
  choice().heard(event, at, std::time::Instant::now());
}

// The top-level window a button pressed at this point lands on.
fn root_at(at: POINT) -> u64 {
  let window = unsafe { WindowFromPoint(at) };
  unsafe { GetAncestor(window, GA_ROOT) as usize as u64 }
}

unsafe extern "system" fn on_front(_: HWINEVENTHOOK, _: u32, window: HWND, _: i32, _: i32, _: u32, _: u32) {
  let window = window as usize as u64;
  if ASKED.compare_exchange(window, 0, Ordering::AcqRel, Ordering::Relaxed).is_ok()
    || choosable(window) == 0
  {
    return;
  }
  choice().fronted(window, std::time::Instant::now());
}

fn hold_state() -> MutexGuard<'static, Hold> {
  HOLD.lock().unwrap_or_else(PoisonError::into_inner)
}

// Whether the person's event is kept from every window.
fn eaten(event: Event) -> bool {
  let verdict = hold_state().judge(event, false, std::time::Instant::now());
  if verdict == Verdict::TakeBack {
    TAKEN_BACK.notify_waiters();
  }
  verdict != Verdict::Pass
}

unsafe extern "system" fn on_key(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  if code >= 0 {
    let key = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
    if persons_own(key.flags, LLKHF_INJECTED) {
      let code = key.vkCode as u16;
      let event = if key.flags & LLKHF_UP == 0 { Event::Press(code) } else { Event::Release(code) };
      if eaten(event) {
        return 1;
      }
      let at = match event {
        Event::Release(_) => choosable(foreground()),
        _ => 0,
      };
      chose(event, at);
    }
  }
  unsafe { CallNextHookEx(null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  if code >= 0 {
    let event = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
    // A press made of a touch or a pen carries no sure mark of who made it.
    let touch = event.dwExtraInfo & TOUCH_MASK == TOUCH_MARK;
    if persons_own(event.flags, LLMHF_INJECTED) && !(touch && behind().under_way > 0) {
      let heard = mouse_event(wparam as u32, event.mouseData);
      if heard.is_some_and(eaten) {
        return 1;
      }
      if let Some(heard) = heard {
        let at = match heard {
          Event::Press(_) => choosable(root_at(event.pt)),
          _ => 0,
        };
        chose(heard, at);
      }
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

// A button is named by the virtual key of the hand's own button, as the hook hears it.
fn mouse_event(message: u32, data: u32) -> Option<Event> {
  // Which of the two side buttons it is stands in the high word, counting from one.
  let side = || VK_XBUTTON1 + ((data >> 16) as u16).saturating_sub(1);
  Some(match message {
    WM_MOUSEMOVE => Event::Move,
    WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Event::Wheel,
    WM_LBUTTONDOWN => Event::Press(VK_LBUTTON),
    WM_LBUTTONUP => Event::Release(VK_LBUTTON),
    WM_RBUTTONDOWN => Event::Press(VK_RBUTTON),
    WM_RBUTTONUP => Event::Release(VK_RBUTTON),
    WM_MBUTTONDOWN => Event::Press(VK_MBUTTON),
    WM_MBUTTONUP => Event::Release(VK_MBUTTON),
    WM_XBUTTONDOWN => Event::Press(side()),
    WM_XBUTTONUP => Event::Release(side()),
    _ => return None,
  })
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
    listening();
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

/// The person's mouse and keyboard held; dropped, they are theirs again.
pub struct Held(());

impl Drop for Held {
  fn drop(&mut self) {
    hold_state().end();
  }
}

/// Hold the person's own input once they hold nothing down.
pub async fn hold() -> Result<Held, Refusal> {
  let refused = |message| Err(Refusal::coded(Code::PersonActive, message));
  rehook().await?;
  if let Err(error) = release::guard() {
    let message = format!("What would be held down could not be guarded, so nothing is borrowed: {error}.");
    return Err(Refusal::plain(message));
  }
  let until = Instant::now() + LET_GO_MOST;
  loop {
    {
      // Looked at and begun under one lock, so no press is judged in between.
      let mut hold = hold_state();
      if !(1..=254).any(|key| !UNRELEASED.contains(&key) && down(key)) {
        hold.begin(std::time::Instant::now());
        return Ok(Held(()));
      }
    }
    if Instant::now() >= until {
      return refused("The person kept a key or a mouse button down.");
    }
    sleep(LET_GO_POLL).await;
  }
}

/// Whether the person chose this window last.
pub fn chose_last(hwnd: u64) -> bool {
  listening();
  // Unheard, whatever stands in front may be what they are working in.
  if !HOOKED.load(Ordering::Acquire) {
    return input::in_front(hwnd);
  }
  let last = choice().last();
  last.is_some_and(|last| input::owners(last as usize as HWND).contains(&hwnd))
}

/// Resolves where Esc takes a hold back, listening from this call on.
pub fn taken_back() -> impl Future<Output = ()> + Send {
  TAKEN_BACK.notified()
}

/// A full-screen game draws over everything, a notice included, so nothing is borrowed or seen under it; `notice`
/// says what would be hidden.
pub fn refuse_on_full_screen(notice: &str) -> Result<(), Refusal> {
  let mut state = 0;
  let asked = unsafe { SHQueryUserNotificationState(&mut state) };
  if asked == 0 && state != QUNS_RUNNING_D3D_FULL_SCREEN {
    return Ok(());
  }
  let message = format!("A full-screen program would hide the notice {notice}.");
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

// Windows lets only a program whose input came last move the front, so a key is held while it is asked: one
// that means nothing, where alt would turn what the person is typing into shortcuts.
fn ask_front(window: u64) {
  ASKED.store(window, Ordering::Release);
  key_down(UNASSIGNED);
  unsafe { SetForegroundWindow(window as usize as HWND) };
  key_up(UNASSIGNED);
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

/// Where the real pointer stands.
pub fn pointer() -> Option<[i32; 2]> {
  let mut at = POINT { x: 0, y: 0 };
  (unsafe { GetCursorPos(&mut at) } != 0).then_some([at.x, at.y])
}

/// What the person had in front, and since when.
#[derive(Clone, Copy)]
pub struct Had {
  window: u64,
  at: std::time::Instant,
}

/// A window something of a controller's put, or may yet put, in front of the person's.
#[derive(Clone)]
struct Brought {
  debt: Debt<BTreeSet<u64>>,
  /// The program whose other windows that come forward are the controller's doing too; empty where only the
  /// window itself is.
  program: String,
  turn: u64,
  watched: bool,
}

#[derive(Default)]
struct Standing {
  /// Brought to stay until the controller leaves.
  kept: HashMap<String, Brought>,
  /// To give back where they come to stand in front.
  owed: HashMap<String, Brought>,
  turns: u64,
}

enum Owed {
  Give(u64),
  /// A menu or popup has the front for now.
  Stays,
  Nothing,
}

// The person's window where `front` is what stands there: the one they chose last where it is none they can.
fn theirs(front: u64) -> u64 {
  match choosable(front) {
    0 => choice().last().unwrap_or(0),
    window => window,
  }
}

impl Standing {
  fn record(&mut self, debt: Debt<BTreeSet<u64>>, program: String) -> Brought {
    self.turns += 1;
    Brought {
      debt,
      program,
      turn: self.turns,
      watched: false,
    }
  }

  fn owe(&mut self, controller: &str, debt: Debt<BTreeSet<u64>>, program: String) {
    let debt = debt.after(self.owed.get(controller).map(|one| one.debt.clone()));
    let brought = self.record(debt, program);
    self.owed.insert(controller.to_owned(), brought);
  }

  // The one that brought `front`, whose person's window is then the one had before it.
  fn brought(&self, front: u64) -> Option<Had> {
    let mut all = self.kept.values().chain(self.owed.values());
    all.find(|one| one.debt.window == front).map(|one| Had {
      window: one.debt.had,
      at: one.debt.since,
    })
  }

  // What a controller brought to stay holds the front until the person chooses another window. Its record
  // outlives that, since a later press may bring the window up over their choice again.
  fn staying(&self) -> impl Iterator<Item = &Brought> {
    let held = |one: &&Brought| !listed::lapsed(one.debt.window, choice().since(one.debt.since));
    self.kept.values().filter(held)
  }

  // `any` takes whatever stands in front for the controller's doing, as after a watching.
  fn look(&self, brought: &Brought, any: bool) -> Owed {
    let debt = &brought.debt;
    let front = foreground();
    // What a controller brought to stay, this one's too, and its dialogs stay where they are.
    let staying = self.staying().any(|one| input::in_front(one.debt.window));
    let ours = !staying
      && choosable(front) != 0
      && (any
        || input::in_front(debt.window)
        || !brought.program.is_empty() && windows::program_path(front) == brought.program);
    let chosen = choice().since(debt.since);
    let Some(theirs) = listed::returns(front, ours, debt.had, chosen) else {
      return Owed::Nothing;
    };
    if input::in_front(theirs) {
      return Owed::Nothing;
    }
    let waits = debt.before.as_ref().is_some_and(|before| {
      let popup = !windows::popups(front).is_subset(before);
      listed::stays(popup, debt.latest.elapsed(), choice().pressed_since(debt.latest))
    });
    match waits {
      true => Owed::Stays,
      false if windows::returnable(theirs) => Owed::Give(theirs),
      false => Owed::Nothing,
    }
  }
}

// Windows may refuse at first, as while a menu is up.
async fn give(window: u64) {
  for _ in 0..GIVE_ASKS {
    ask_front(window);
    sleep(FRONT_POLL).await;
    if foreground() == window {
      return;
    }
  }
}

/// The windows brought to the front, by controller.
#[derive(Clone, Default)]
pub struct Fronts(Arc<Mutex<Standing>>);

impl Fronts {
  fn standing(&self) -> MutexGuard<'_, Standing> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// What the person has in front, taken ahead of what may change it.
  pub fn had(&self) -> Had {
    listening();
    let front = foreground();
    self.standing().brought(front).unwrap_or_else(|| Had {
      window: theirs(front),
      at: std::time::Instant::now(),
    })
  }

  /// Bring the window to the front to stay, or where `lent` for one borrowed input.
  pub async fn bring(&self, controller: &str, window: u64, lent: bool) -> Result<(), Refusal> {
    listening();
    let front = foreground();
    let now = std::time::Instant::now();
    let asked = {
      let mut standing = self.standing();
      // What stands in front is the person's own choice unless a controller brought it, or they have chosen
      // nothing since this one did.
      let earlier = standing.brought(front).or_else(|| {
        let owed = if lent && front != window { standing.owed.get(controller) } else { None };
        let own = standing.kept.get(controller).or(owed);
        let own = own.filter(|one| choice().since(one.debt.since).is_none());
        own.map(|one| Had {
          window: one.debt.had,
          at: one.debt.since,
        })
      });
      // One brought to stay is not given back after an input into it.
      let staying = lent && standing.staying().any(|one| one.debt.window == window);
      let mine = front == window && earlier.is_none();
      // Recorded before the front moves, so a cancelled wait leaves nothing unowed. One brought to stay is
      // recorded though it stood there already: a press in it may bring another up.
      let record = !lent || !staying && !mine;
      if record {
        let had = earlier.unwrap_or_else(|| Had {
          window: theirs(front),
          at: now,
        });
        let debt = Debt {
          window,
          had: had.window,
          since: had.at,
          latest: now,
          before: None,
        };
        if lent {
          standing.owe(controller, debt, windows::program_path(window));
        } else {
          let brought = standing.record(debt, String::new());
          standing.kept.insert(controller.to_owned(), brought);
        }
      }
      record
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
    }
    // Read once the window is in front, so what its activation draws counts as standing already.
    if lent && asked {
      let popups = windows::popups(window);
      if let Some(owed) = self.standing().owed.get_mut(controller) {
        owed.debt.before.get_or_insert(popups);
      }
    }
    Ok(())
  }

  /// A window of `program`, `window` of it worked in where one is known, may come forward over what the person
  /// had.
  pub fn owe(
    &self,
    controller: &str,
    had: Had,
    window: u64,
    program: String,
    popups: Option<BTreeSet<u64>>,
  ) {
    let debt = Debt {
      window,
      had: had.window,
      since: had.at,
      latest: std::time::Instant::now(),
      before: popups,
    };
    self.standing().owe(controller, debt, program);
  }

  /// Give back what is owed the person. Where `again`, it stays owed for a window that comes forward later.
  pub async fn settle(&self, controller: &str, again: bool) {
    let given = {
      let mut standing = self.standing();
      let Some(brought) = standing.owed.get(controller).cloned() else {
        return;
      };
      let owed = standing.look(&brought, false);
      match owed {
        Owed::Stays => {
          if !brought.watched
            && let Some(brought) = standing.owed.get_mut(controller)
          {
            brought.watched = true;
            tokio::spawn(self.clone().watch(controller.to_owned(), brought.turn));
          }
          None
        }
        owed => {
          if !again {
            standing.owed.remove(controller);
          }
          match owed {
            Owed::Give(theirs) => Some(theirs),
            _ => None,
          }
        }
      }
    };
    if let Some(theirs) = given {
      give(theirs).await;
    }
  }

  // Until the menu or popup has gone or had its time, or the person presses something.
  async fn watch(self, controller: String, turn: u64) {
    for look in 1_u32.. {
      sleep(LET_GO_POLL).await;
      let given = {
        let standing = self.standing();
        let Some(brought) = standing.owed.get(&controller).filter(|one| one.turn == turn).cloned() else {
          return;
        };
        // A press is looked for every time, the windows less often.
        if look % WINDOWS_EVERY != 0 && !choice().pressed_since(brought.debt.latest) {
          continue;
        }
        match standing.look(&brought, false) {
          Owed::Stays => continue,
          Owed::Give(theirs) => theirs,
          Owed::Nothing => return,
        }
      };
      return give(given).await;
    }
  }

  /// Give the person their window back where the one brought to stay is still in front, no other controller has
  /// taken it over and they have chosen no other since.
  pub fn give_back(&self, controller: &str) {
    if let Some(theirs) = self.kept_back(controller, false) {
      ask_front(theirs);
    }
  }

  /// Give it back as a live call ends, from whatever window its presses left in front too.
  pub async fn release(&self, controller: &str) {
    if let Some(theirs) = self.kept_back(controller, true) {
      give(theirs).await;
    }
  }

  // The window to give the person back for one brought to stay, which is brought no longer.
  fn kept_back(&self, controller: &str, watched: bool) -> Option<u64> {
    let mut standing = self.standing();
    let brought = standing.kept.remove(controller)?;
    match standing.look(&brought, watched) {
      Owed::Give(theirs) => Some(theirs),
      _ => None,
    }
  }

  /// Give the person their window back where `window` is the one brought for the controller.
  pub fn give_back_from(&self, controller: &str, window: u64) {
    if self
      .standing()
      .kept
      .get(controller)
      .is_some_and(|brought| brought.debt.window == window)
    {
      self.give_back(controller);
    }
  }

  /// Owe the person nothing: what stands before them now is there for them to see.
  pub fn excuse(&self, controller: &str) {
    let mut standing = self.standing();
    standing.owed.remove(controller);
    standing.kept.remove(controller);
  }
}

/// One borrowing. Dropped, however it ended, it lets go of what the input may have left held.
pub struct Lent {
  keys: Vec<Key>,
  button: Option<(u16, u32)>,
  /// Where the cursor stood, where it goes back to.
  home: Option<[i32; 2]>,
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
      Input::Keys { keys } => keys.iter().filter_map(|name| key(&name.trim().to_lowercase())).collect(),
      _ => Vec::new(),
    };
    LENT.fetch_add(1, Ordering::AcqRel);
    LENDINGS.fetch_add(1, Ordering::AcqRel);
    let lent = Self {
      keys,
      button,
      home: None,
    };
    // The engine presses these itself, and would leave them down if the program died under it.
    lent.owed().for_each(release::owe);
    lent
  }

  fn owed(&self) -> impl Iterator<Item = release::Owed> {
    let keys = self.keys.iter().map(|key| release::Owed::key(*key));
    keys.chain(self.button.map(|(_, up)| release::Owed::Button(up)))
  }

  /// Take the cursor back, once the borrowing ends, to where it stands now.
  pub fn returning(mut self) -> Self {
    self.home = pointer();
    self
  }
}

impl Drop for Lent {
  fn drop(&mut self) {
    self
      .keys
      .iter()
      .filter(|key| down(key.code))
      .for_each(|key| release::Owed::key(*key).send());
    if let Some((_, up)) = self.button.filter(|(key, _)| down(*key)) {
      button_up(up);
    }
    self.owed().for_each(release::forget);
    // Moved by made input once the button is up, which stays behind that release as `SetCursorPos` does not.
    if let Some(home) = self.home {
      hand::move_to(home);
    }
    // An input from behind still under way goes on from where the borrowing leaves the cursor.
    if let Some(cursor) = self.home.or_else(pointer) {
      behind().hand = Hand::at(cursor);
    }
    LENT.fetch_sub(1, Ordering::AcqRel);
  }
}
