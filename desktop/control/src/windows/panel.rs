// The panel at the screen's edge and the notice that the real mouse and keyboard are borrowed. The panel is
// pressed only through the mouse hook, which tells the person's press from one a program made.

use tokio::sync::mpsc;
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::DwmFlush;
use windows_sys::Win32::Graphics::Gdi::{
  GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  GetCursorPos, IsWindowVisible, LLMHF_INJECTED, LWA_ALPHA, SPI_GETWORKAREA, SetLayeredWindowAttributes,
  SystemParametersInfoW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
  WS_EX_TRANSPARENT, WindowFromPoint,
};

use super::screen::{self, Type, Window, scaled};
use crate::panel::{Layout, Order, Press, Standing, layout};

const GROUND: u32 = 0x202124;
const WORDS: u32 = 0xffffff;
const HINT: u32 = 0xf2f2f2;
// Rest, hover and press of a button that lets work on, and of one that stops it.
const LETS: [u32; 3] = [0x3c4043, 0x4a4e51, 0x5f6368];
const STOPS: [u32; 3] = [0xb3261e, 0xc5362d, 0x8c1d18];
const NOTICE: [i32; 2] = [440, 72];
const EDGE: i32 = 8;

pub struct Panel {
  ordered: mpsc::UnboundedSender<Order>,
  standing: Standing,
  window: Option<Window>,
  layout: Layout,
  place: [i32; 4],
  scale: f64,
  // At the left edge, where a target stood under it at the right.
  left: bool,
  hover: Option<usize>,
  down: Option<Press>,
  notice: Option<Window>,
}

impl Panel {
  pub fn new(ordered: mpsc::UnboundedSender<Order>) -> Self {
    Self {
      ordered,
      standing: Standing::default(),
      window: None,
      layout: Layout::default(),
      place: [0; 4],
      scale: 1.0,
      left: false,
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
    if !self.standing.visible {
      self.window = None;
      self.down = None;
      return;
    }
    self.layout = layout(&self.standing, &mark);
    // A button under the pointer may have become another.
    self.down = None;
    self.hover = None;
    if self.window.is_none() {
      self.window = Window::new(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
    }
    self.draw();
  }

  fn draw(&mut self) {
    let Some(window) = &self.window else {
      return;
    };
    let area = work_area();
    self.scale = screen::scale_at([area[0], area[1]]);
    let [width, height] = self.layout.size.map(|length| scaled(length, self.scale));
    let edge = scaled(EDGE, self.scale);
    let left = if self.left { area[0] + edge } else { area[2] - edge - width };
    let top = area[1] + (area[3] - area[1] - height).max(0) / 2;
    self.place = [left, top, width, height];
    let (scale, hover, pressed) =
      (self.scale, self.hover, self.down.and_then(|down| self.layout.button_at(down.at)));
    let size = move |rect: [i32; 4]| rect.map(|length| scaled(length, scale));
    let set = move |rgb, bold| Type {
      size: scaled(14, scale),
      bold,
      rgb,
    };
    let texts: Vec<_> = self
      .layout
      .texts
      .iter()
      .map(|text| (size(text.rect), text.words.clone(), text.mark))
      .collect();
    let buttons: Vec<_> = self
      .layout
      .buttons
      .iter()
      .enumerate()
      .map(|(at, button)| {
        let shades = if button.stops { STOPS } else { LETS };
        let shade = if pressed == Some(at) { 2 } else { usize::from(hover == Some(at)) };
        (size(button.rect), button.words, shades[shade])
      })
      .collect();
    window.draw(move |dc| {
      screen::fill(dc, [0, 0, width + 1, height + 1], 0, GROUND);
      for (rect, words, mark) in &texts {
        let [mut left, top, mut room, tall] = *rect;
        if let Some(mark) = mark {
          let dot = scaled(8, scale);
          screen::fill(dc, [left, top + (tall - dot) / 2, dot, dot], dot / 2, *mark);
          left += 2 * dot;
          room -= 2 * dot;
        }
        screen::write(dc, words, set(WORDS, false), [left, top, room, tall], false);
      }
      for (rect, words, shade) in &buttons {
        screen::fill(dc, *rect, scaled(6, scale), *shade);
        screen::write(dc, words, set(WORDS, true), *rect, true);
      }
    });
    window.place(self.place);
  }

  /// Move to the other edge where `at`, a place about to be pressed, lies under the panel.
  pub fn clear_of(&mut self, at: [i32; 2]) {
    let [left, top, width, height] = self.place;
    let under = (left..left + width).contains(&at[0]) && (top..top + height).contains(&at[1]);
    if self.window.is_some() && under {
      self.left = !self.left;
      self.draw();
    }
  }

  // A place on the screen within the panel at 100% scale.
  fn within(&self, at: [i32; 2]) -> [i32; 2] {
    [0, 1].map(|side| (f64::from(at[side] - self.place[side]) / self.scale) as i32)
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
    let over =
      at.and_then(|at| self.layout.button_at(at.map(|length| (f64::from(length) / self.scale) as i32)));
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
    unsafe { SetLayeredWindowAttributes(window.handle(), 0, 242, LWA_ALPHA) };
    let mut pointer = POINT { x: 0, y: 0 };
    unsafe { GetCursorPos(&mut pointer) };
    let scale = screen::scale_at([pointer.x, pointer.y]);
    let area = monitor_area(pointer);
    let [width, height] = NOTICE.map(|length| scaled(length, scale));
    let words = format!("{label} · 마우스와 키보드 사용 중");
    window.draw(move |dc| {
      screen::fill(dc, [0, 0, width + 1, height + 1], 0, STOPS[0]);
      let (pad, line) = (scaled(12, scale), scaled(24, scale));
      let title = Type {
        size: scaled(18, scale),
        bold: true,
        rgb: WORDS,
      };
      screen::write(dc, &words, title, [pad, pad, width - 2 * pad, line], true);
      let hint = Type {
        size: scaled(14, scale),
        bold: false,
        rgb: HINT,
      };
      screen::write(
        dc,
        "마우스나 키보드를 만지면 바로 중지됩니다",
        hint,
        [pad, pad + line, width - 2 * pad, line],
        true,
      );
    });
    window.place([area[0] + (area[2] - area[0] - width) / 2, area[1] + scaled(EDGE, scale), width, height]);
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

fn work_area() -> [i32; 4] {
  let mut area = RECT {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
  };
  unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut area).cast(), 0) };
  [area.left, area.top, area.right, area.bottom]
}

fn monitor_area(at: POINT) -> [i32; 4] {
  let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
  info.cbSize = size_of::<MONITORINFO>() as u32;
  unsafe { GetMonitorInfoW(MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST), &mut info) };
  let area = info.rcWork;
  [area.left, area.top, area.right, area.bottom]
}
