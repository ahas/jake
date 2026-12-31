// The panel and the notices that the real mouse and keyboard are borrowed or the screen seen. The panel is
// pressed only through the mouse hook, which tells the person's press from one a program made.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
  EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
  MONITORINFOEXW, MonitorFromPoint,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetCursorPos, GetForegroundWindow, IsWindowVisible, KillTimer, LLMHF_INJECTED, MONITORINFOF_PRIMARY,
  SetTimer, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
  WindowFromPoint,
};

use super::borrow::{self, Act};
use super::screen::{self, Window, scaled};
use super::{exclusive, shared_folder, windows};
use crate::draw::{self, Theme};
use crate::input::persons_own;
use crate::panel::{Layout, Order, Press, Rect, Standing, borrowing, layout, seeing};
use crate::place::{self, Kept, Monitor};

// Between the notice and the screen's top, and between a tip and what it names, at 100% scale.
const EDGE: i32 = 8;
// The notice stands at least this long, however short the borrowing was.
const NOTICE_LEAST: Duration = Duration::from_secs(1);
// How far the pointer goes before a press on the panel is a drag, at 100% scale.
const SLACK: i32 = 4;

// The person's hold on the panel while its button is down.
#[derive(Clone, Copy)]
struct Drag {
  // Where the hold is within the panel, and where on the screen it began.
  grab: [i32; 2],
  from: [i32; 2],
  moved: bool,
}

pub struct Panel {
  ordered: mpsc::UnboundedSender<Order>,
  standing: Standing,
  // The colour of each attached controller's cursor.
  marks: HashMap<String, u32>,
  // The window each controller works, left, top, right and bottom.
  works: HashMap<String, [i32; 4]>,
  window: Option<Window>,
  layout: Layout,
  place: [i32; 4],
  scale: f64,
  // Where the person moved the panel, and where it stepped aside to from a target; both as of its coming up.
  saved: Option<Kept>,
  aside: Option<Kept>,
  hover: Option<usize>,
  down: Option<Press>,
  drag: Option<Drag>,
  // The tip on screen and what it names, within the panel.
  tip: Option<(Rect, Window)>,
  notice: Option<Window>,
  /// The notice of each controller that only sees the screen, by its key, and the place it stands in, counted
  /// down from the borrowing's, which is the first.
  seen: Vec<(String, i32, Window)>,
  /// When the notice went up, and the timer that takes it down where that was asked too soon.
  noticed: Instant,
  leaving: usize,
}

impl Panel {
  pub fn new(ordered: mpsc::UnboundedSender<Order>) -> Self {
    Self {
      ordered,
      standing: Standing::default(),
      marks: HashMap::new(),
      works: HashMap::new(),
      window: None,
      layout: Layout::default(),
      place: [0; 4],
      scale: 1.0,
      saved: None,
      aside: None,
      hover: None,
      down: None,
      drag: None,
      tip: None,
      notice: None,
      seen: Vec::new(),
      noticed: Instant::now(),
      leaving: 0,
    }
  }

  pub fn show(&mut self, standing: Standing, mark: impl Fn(&str) -> Option<u32>) {
    self.standing = standing;
    self.refresh(mark);
  }

  /// Draw the panel again, a controller's colour having come or gone.
  pub fn refresh(&mut self, mark: impl Fn(&str) -> Option<u32>) {
    self.marks = self
      .standing
      .attached
      .iter()
      .filter_map(|(key, _)| Some((key.clone(), mark(key)?)))
      .collect();
    // A button under the pointer may have become another.
    self.down = None;
    self.hover = None;
    self.arrange();
  }

  /// Note the window the controller works, or none where it left; whether that changed.
  pub fn works(&mut self, key: String, window: Option<[i32; 4]>) -> bool {
    match window {
      Some(window) => self.works.insert(key, window) != Some(window),
      None => self.works.remove(&key).is_some(),
    }
  }

  fn laid(&self, scale: f64) -> Option<Layout> {
    layout(&self.standing, |key| self.marks.get(key).copied(), scale, &screen::Gdi)
  }

  fn size(&self, scale: f64) -> [i32; 2] {
    self.laid(scale).map_or([0; 2], |layout| layout.size)
  }

  /// Lay the panel out and put it where it belongs now.
  pub fn arrange(&mut self) {
    if !self.standing.visible {
      self.take_down();
      return;
    }
    // One the person holds stays in their hand, and is laid out again once let go.
    if self.drag.is_some() {
      return;
    }
    self.tip = None;
    if self.window.is_none() {
      self.aside = None;
      self.saved = saved();
    }
    let monitors = monitors();
    let works: Vec<_> = self.works.values().copied().collect();
    let kept = [&self.aside, &self.saved].into_iter().flatten();
    let placed = place::place(&monitors, |scale| self.size(scale), kept, &works);
    let laid = placed.and_then(|placed| Some((self.laid(placed.scale)?, placed)));
    let Some((layout, placed)) = laid.filter(|(layout, _)| !layout.texts.is_empty()) else {
      self.take_down();
      return;
    };
    if self.place != placed.rect {
      self.down = None;
    }
    self.layout = layout;
    self.place = placed.rect;
    self.scale = placed.scale;
    if self.window.is_none() {
      self.window = Window::new(WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
    }
    self.draw();
  }

  fn take_down(&mut self) {
    self.window = None;
    self.down = None;
    self.tip = None;
    self.release();
  }

  // The drag over, without a word of where it ended.
  fn release(&mut self) -> Option<Drag> {
    borrow::dragging(false);
    self.drag.take()
  }

  fn dragged(&mut self, at: [i32; 2]) {
    let Some(drag) = &mut self.drag else {
      return;
    };
    let slack = scaled(SLACK, self.scale);
    drag.moved |= (0..2).any(|side| (at[side] - drag.from[side]).abs() > slack);
    if !drag.moved {
      return;
    }
    let [x, y] = [0, 1].map(|side| at[side] - drag.grab[side]);
    self.place = [x, y, self.place[2], self.place[3]];
    self.down = None;
    if let Some(window) = &self.window {
      window.place(self.place);
    }
  }

  fn dropped(&mut self) {
    let moved = self.release().is_some_and(|drag| drag.moved);
    if let Some(kept) = moved.then(|| place::keep(&monitors(), self.place)).flatten() {
      if let Err(error) = keep(&kept) {
        eprintln!("The panel's place could not be written: {error}");
      }
      self.aside = None;
      self.saved = Some(kept);
    }
    self.arrange();
  }

  fn draw(&self) {
    let Some(window) = &self.window else {
      return;
    };
    let pressed = self.down.and_then(|down| self.layout.button_at(down.at));
    let Some(picture) = draw::panel(&self.layout, theme(), self.scale, self.hover, pressed, &screen::Gdi)
    else {
      return;
    };
    let [left, top, ..] = self.place;
    if window.picture([left, top], &picture) {
      window.place(self.place);
    }
  }

  /// Step aside where `at`, a place about to be pressed, lies under the panel.
  pub fn clear_of(&mut self, at: [i32; 2]) {
    if self.window.is_some() && place::holds(self.place, at) {
      // A target the panel is carried over ends the drag.
      self.release();
      self.down = None;
      self.aside = place::aside(&monitors(), |scale| self.size(scale), at);
      self.arrange();
    }
  }

  // A place on the screen as a place within the panel.
  fn within(&self, at: [i32; 2]) -> [i32; 2] {
    [0, 1].map(|side| at[side] - self.place[side])
  }

  pub fn pointer(&mut self, act: Act, at: [i32; 2], flags: u32) {
    let own = persons_own(flags, LLMHF_INJECTED);
    if self.drag.is_some() {
      match act {
        Act::Move if own => self.dragged(at),
        Act::Up if own => self.dropped(),
        // A press of the person's while one holds says the release was never heard.
        Act::Down if own => self.dropped(),
        _ => {}
      }
      if !matches!(act, Act::Down) || !own {
        return;
      }
    }
    if matches!(act, Act::Move) {
      return;
    }
    let down = matches!(act, Act::Down);
    let Some(window) = &self.window else {
      return;
    };
    let over = under(at) == window.handle();
    let press = Press {
      flags,
      made: LLMHF_INJECTED,
      at: self.within(at),
    };
    let held = self.down.is_some();
    if down {
      self.tip = None;
      self.down = over.then_some(press);
      if over && self.layout.grabbed(press) {
        self.drag = Some(Drag {
          grab: press.at,
          from: at,
          moved: false,
        });
        borrow::dragging(true);
      }
    } else if let Some(order) =
      self.down.take().filter(|_| over).and_then(|down| self.layout.pressed(down, press))
    {
      // The app has gone where nobody takes it.
      let _ = self.ordered.send(order);
    }
    if held || self.down.is_some() {
      self.draw();
    }
  }

  pub fn hover(&mut self, window: isize, at: Option<[i32; 2]>) {
    if self.window.as_ref().is_none_or(|panel| panel.handle() as isize != window) {
      return;
    }
    // The system gives the place from the window's corner.
    let named = at.and_then(|at| self.layout.tip(at)).map(|(anchor, _)| anchor);
    if self.tip.as_ref().is_some_and(|(anchor, _)| named != Some(*anchor)) {
      self.tip = None;
    }
    let over = at.and_then(|at| self.layout.button_at(at));
    if over != self.hover {
      self.hover = over;
      self.draw();
    }
  }

  /// Name what the pointer rests on, by the panel or else below it.
  pub fn rest(&mut self, window: isize, at: [i32; 2]) {
    if self.drag.is_some() || self.window.as_ref().is_none_or(|panel| panel.handle() as isize != window) {
      return;
    }
    let Some((anchor, lines)) = self.layout.tip(at) else {
      return;
    };
    if self.tip.as_ref().is_some_and(|(shown, _)| *shown == anchor) {
      return;
    }
    let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let Some(tip) = Window::new(style) else {
      return;
    };
    let Some(picture) = draw::tip(&lines, theme(), self.scale, &screen::Gdi) else {
      return;
    };
    let [left, top, width, height] = self.place;
    let size = [picture.width() as i32, picture.height() as i32];
    let area = monitor_area(POINT {
      x: left + width / 2,
      y: top + height / 2,
    });
    let by = [left + anchor[0], top, anchor[2], height];
    let [x, y] = place::beside(area, by, size, scaled(EDGE, self.scale));
    if tip.picture([x, y], &picture) {
      tip.place([x, y, size[0], size[1]]);
      self.tip = Some((anchor, tip));
    }
  }

  /// Put the notice up where the person sees it; whether that could be done.
  pub fn borrowing(&mut self, label: &str, watching: bool) -> bool {
    let (words, hint) = borrowing(label, watching);
    let shown = notice(&words, hint, 0);
    self.stays();
    let up = shown.is_some();
    self.notice = shown;
    self.noticed = Instant::now();
    up
  }

  /// Put up the controller's notice that it sees the screen, under the borrowing's and those of others; whether
  /// it is on the screen. One already up stays where the new one cannot be shown.
  pub fn seeing(&mut self, key: String, label: &str) -> bool {
    let own = self.seen.iter().find(|(by, ..)| *by == key).map(|&(_, place, _)| place);
    let free = || (1..).find(|at| self.seen.iter().all(|(_, place, _)| place != at)).unwrap_or(1);
    let place = own.unwrap_or_else(free);
    let (words, hint) = seeing(label);
    let Some(window) = notice(&words, hint, place) else {
      return false;
    };
    self.unseeing(&key);
    self.seen.push((key, place, window));
    true
  }

  pub fn unseeing(&mut self, key: &str) {
    self.seen.retain(|(by, ..)| by != key);
  }

  /// Whether the borrowing notice, where one is up, is still in the person's sight.
  pub fn noticed_in_sight(&self) -> bool {
    self.notice.as_ref().is_none_or(in_sight)
  }

  /// Take the notice down, once it has been up long enough to be read.
  pub fn returned(&mut self) {
    self.stays();
    let left = NOTICE_LEAST.saturating_sub(self.noticed.elapsed());
    if self.notice.is_some() && !left.is_zero() {
      self.leaving = unsafe { SetTimer(std::ptr::null_mut(), 0, left.as_millis() as u32, None) };
    }
    if self.leaving == 0 {
      self.notice = None;
    }
  }

  /// Whether the timer of this id was the notice's, which then comes down.
  pub fn expired(&mut self, timer: usize) -> bool {
    if timer == 0 || timer != self.leaving {
      return false;
    }
    self.stays();
    self.notice = None;
    true
  }

  // No take-down stays asked for.
  fn stays(&mut self) {
    if self.leaving != 0 {
      unsafe { KillTimer(std::ptr::null_mut(), self.leaving) };
      self.leaving = 0;
    }
  }
}

// Whether the person sees the notice: no program holds its monitor, it is on the screen and no window lies over
// it.
fn in_sight(window: &Window) -> bool {
  let hwnd = window.handle() as usize as u64;
  let shown = unsafe { IsWindowVisible(window.handle()) } != 0;
  shown && !exclusive::held(windows::monitor_of(hwnd)) && !windows::covered(hwnd)
}

// The monitors in the order a notice is tried on them: that of a full-screen window in front, the pointer's,
// then the rest.
fn seats() -> Vec<HMONITOR> {
  let front = unsafe { GetForegroundWindow() } as usize as u64;
  let full = (front != 0 && windows::fills(front)).then(|| windows::monitor_of(front));
  let mut pointer = POINT { x: 0, y: 0 };
  unsafe { GetCursorPos(&mut pointer) };
  let pointed = unsafe { MonitorFromPoint(pointer, MONITOR_DEFAULTTONEAREST) };
  let mut seats = Vec::new();
  for monitor in full.into_iter().chain([pointed]).chain(windows::monitors()) {
    if !seats.contains(&monitor) {
      seats.push(monitor);
    }
  }
  seats
}

// A notice at the top of a monitor, below `over` others, on the first one where the person sees it; none where
// none shows it. A held monitor is not drawn on, which could take it from the program.
fn notice(words: &str, hint: &str, over: i32) -> Option<Window> {
  let free = seats().into_iter().filter(|&monitor| !exclusive::held(monitor));
  free.into_iter().find_map(|monitor| notice_on(monitor, words, hint, over))
}

fn notice_on(monitor: HMONITOR, words: &str, hint: &str, over: i32) -> Option<Window> {
  let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
  let window = Window::new(style)?;
  let scale = screen::scale_of(monitor);
  let area = work_area(monitor);
  let picture = draw::notice(words, hint, scale, &screen::Gdi)?;
  let [width, height] = [picture.width() as i32, picture.height() as i32];
  let edge = scaled(EDGE, scale);
  let corner = [area[0] + (area[2] - area[0] - width) / 2, area[1] + edge + over * (height + edge)];
  if !window.picture(corner, &picture) {
    return None;
  }
  window.place([corner[0], corner[1], width, height]);
  let drawn = unsafe { DwmFlush() } == 0;
  (drawn && in_sight(&window)).then_some(window)
}

fn under([x, y]: [i32; 2]) -> HWND {
  unsafe { WindowFromPoint(POINT { x, y }) }
}

// The person's choice of light or dark for the system, light where none is written, as Windows itself has it.
fn theme() -> Theme {
  let key = screen::wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
  let name = screen::wide("SystemUsesLightTheme");
  let mut light = 1u32;
  let mut size = size_of::<u32>() as u32;
  let read = unsafe {
    RegGetValueW(
      HKEY_CURRENT_USER,
      key.as_ptr(),
      name.as_ptr(),
      RRF_RT_REG_DWORD,
      std::ptr::null_mut(),
      (&raw mut light).cast(),
      &mut size,
    )
  };
  if read == 0 && light == 0 { Theme::Dark } else { Theme::Light }
}

// A place that cannot be read is none: the panel stands where it would had nobody moved it.
fn saved() -> Option<Kept> {
  place::read(&shared_folder().ok()?.join(place::FILE)).ok()?
}

fn keep(kept: &Kept) -> std::io::Result<()> {
  place::write(&shared_folder()?.join(place::FILE), kept)
}

unsafe extern "system" fn found(monitor: HMONITOR, _: HDC, _: *mut RECT, into: LPARAM) -> i32 {
  // SAFETY: `into` is the list `monitors` holds while the system calls this.
  unsafe { &mut *(into as *mut Vec<HMONITOR>) }.push(monitor);
  1
}

fn monitors() -> Vec<Monitor> {
  let mut handles: Vec<HMONITOR> = Vec::new();
  let into = (&raw mut handles) as LPARAM;
  unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(found), into) };
  handles
    .into_iter()
    .filter_map(|monitor| {
      let mut info: MONITORINFOEXW = unsafe { std::mem::zeroed() };
      info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
      if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) } == 0 {
        return None;
      }
      let area = info.monitorInfo.rcWork;
      let name: Vec<u16> = info.szDevice.into_iter().take_while(|&unit| unit != 0).collect();
      Some(Monitor {
        name: String::from_utf16_lossy(&name),
        work: [area.left, area.top, area.right, area.bottom],
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        scale: screen::scale_of(monitor),
      })
    })
    .collect()
}

fn monitor_area(at: POINT) -> [i32; 4] {
  work_area(unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) })
}

fn work_area(monitor: HMONITOR) -> [i32; 4] {
  let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
  info.cbSize = size_of::<MONITORINFO>() as u32;
  unsafe { GetMonitorInfoW(monitor, &mut info) };
  let area = info.rcWork;
  [area.left, area.top, area.right, area.bottom]
}
