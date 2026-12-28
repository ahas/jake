// The panel and the notice that the real mouse and keyboard are borrowed. The panel is pressed only through the
// mouse hook, which tells the person's press from one a program made.

use std::collections::HashMap;

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
  EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
  MONITORINFOEXW, MonitorFromPoint,
};
use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetCursorPos, IsWindowVisible, LLMHF_INJECTED, MONITORINFOF_PRIMARY, WS_EX_LAYERED, WS_EX_NOACTIVATE,
  WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WindowFromPoint,
};

use super::screen::{self, Window, scaled};
use super::shared_folder;
use crate::draw::{self, Theme};
use crate::panel::{Layout, Order, Press, Standing, borrowing, layout};
use crate::place::{self, Kept, Monitor};

// Between the notice and the screen's top, at 100% scale.
const EDGE: i32 = 8;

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
  notice: Option<Window>,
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
      notice: None,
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
      self.aside = place::aside(&monitors(), |scale| self.size(scale), at);
      self.arrange();
    }
  }

  // A place on the screen as a place within the panel.
  fn within(&self, at: [i32; 2]) -> [i32; 2] {
    [0, 1].map(|side| at[side] - self.place[side])
  }

  pub fn pointer(&mut self, down: bool, at: [i32; 2], flags: u32) {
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
      self.down = over.then_some(press);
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
    let over = at.and_then(|at| self.layout.button_at(at));
    if over != self.hover {
      self.hover = over;
      self.draw();
    }
  }

  /// Put the notice up over the monitor the person's pointer is on; whether it is on the screen.
  pub fn borrowing(&mut self, label: &str) -> bool {
    let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let Some(window) = Window::new(style) else {
      return false;
    };
    let mut pointer = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pointer) };
    let scale = screen::scale_at([pointer.x, pointer.y]);
    let area = monitor_area(pointer);
    let (words, hint) = borrowing(label);
    let Some(picture) = draw::notice(&words, hint, scale, &screen::Gdi) else {
      return false;
    };
    let [width, height] = [picture.width() as i32, picture.height() as i32];
    let corner = [area[0] + (area[2] - area[0] - width) / 2, area[1] + scaled(EDGE, scale)];
    if !window.picture(corner, &picture) {
      return false;
    }
    window.place([corner[0], corner[1], width, height]);
    let shown = unsafe { DwmFlush() } == 0 && unsafe { IsWindowVisible(window.handle()) } != 0;
    self.notice = shown.then_some(window);
    shown
  }

  pub fn returned(&mut self) {
    self.notice = None;
  }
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
  let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
  info.cbSize = size_of::<MONITORINFO>() as u32;
  unsafe { GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info) };
  let area = info.rcWork;
  [area.left, area.top, area.right, area.bottom]
}
