// The virtual cursors: one small window for each controller, its arrow and name tag, which clicks pass through
// and which moves to a place before anything is pressed there.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{
  CreatePen, CreateSolidBrush, DeleteObject, Ellipse, GetStockObject, HDC, NULL_BRUSH, PS_SOLID, Polygon,
  SelectObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  LWA_COLORKEY, SetLayeredWindowAttributes, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
  WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use super::screen::{self, Type, Window, scaled};
use crate::panel::colour;

/// What is left unpainted shows the screen behind.
const CLEAR: u32 = 0xff00ff;
/// The room around the arrow's tip for the ring of a press.
const TIP: i32 = 16;
const TAG: i32 = 24;
const ARROW: [[i32; 2]; 7] = [[0, 0], [0, 20], [5, 15], [9, 23], [13, 21], [9, 14], [15, 14]];
const MOVE_LEAST: Duration = Duration::from_millis(40);
const MOVE_MOST: Duration = Duration::from_millis(160);
const PRESSED: Duration = Duration::from_millis(200);

struct Cursor {
  window: Window,
  label: String,
  turn: usize,
  from: [i32; 2],
  to: [i32; 2],
  at: [i32; 2],
  moved: Instant,
  takes: Duration,
  press: bool,
  pressed: Option<Instant>,
  arrived: Option<oneshot::Sender<()>>,
  // The scale the window is drawn at, and whether with the ring of a press.
  drawn: Option<(f64, bool)>,
}

#[derive(Default)]
pub struct Cursors {
  held: HashMap<String, Cursor>,
}

impl Cursors {
  /// Whether a cursor came that was not there.
  pub fn appear(&mut self, key: String, label: String, at: [i32; 2]) -> bool {
    if self.held.contains_key(&key) {
      return false;
    }
    let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    let Some(window) = Window::new(style) else {
      return false;
    };
    unsafe { SetLayeredWindowAttributes(window.handle(), screen::colour(CLEAR), 0, LWA_COLORKEY) };
    let turn = (0..).find(|turn| self.held.values().all(|held| held.turn != *turn)).unwrap_or_default();
    let mut cursor = Cursor {
      window,
      label,
      turn,
      from: at,
      to: at,
      at,
      moved: Instant::now(),
      takes: Duration::ZERO,
      press: false,
      pressed: None,
      arrived: None,
      drawn: None,
    };
    cursor.show();
    self.held.insert(key, cursor);
    true
  }

  pub fn leave(&mut self, key: &str) {
    self.held.remove(key);
  }

  pub fn mark(&self, key: &str) -> Option<u32> {
    self.held.get(key).map(|cursor| colour(cursor.turn))
  }

  pub fn glide(&mut self, key: &str, to: [i32; 2], press: bool, done: Option<oneshot::Sender<()>>) {
    let Some(cursor) = self.held.get_mut(key) else {
      return;
    };
    let far = f64::from(to[0] - cursor.at[0]).hypot(f64::from(to[1] - cursor.at[1]));
    cursor.from = cursor.at;
    cursor.to = to;
    cursor.moved = Instant::now();
    cursor.takes = Duration::from_millis((far / 6.0) as u64).clamp(MOVE_LEAST, MOVE_MOST);
    cursor.press = press;
    cursor.pressed = None;
    cursor.arrived = done;
  }

  pub fn moving(&self) -> bool {
    self
      .held
      .values()
      .any(|cursor| cursor.at != cursor.to || cursor.arrived.is_some() || cursor.pressed.is_some())
  }

  pub fn step(&mut self) {
    for cursor in self.held.values_mut() {
      cursor.step();
    }
  }
}

impl Cursor {
  fn step(&mut self) {
    let moving = self.at != self.to || self.arrived.is_some();
    if moving {
      let part = (self.moved.elapsed().as_secs_f64() / self.takes.as_secs_f64().max(0.001)).min(1.0);
      // Fast at first and slowing into the place, as a hand does.
      let eased = 1.0 - (1.0 - part).powi(3);
      self.at = [0, 1]
        .map(|side| self.from[side] + (f64::from(self.to[side] - self.from[side]) * eased).round() as i32);
      if part >= 1.0 {
        self.at = self.to;
        if std::mem::take(&mut self.press) {
          self.pressed = Some(Instant::now());
        }
        if let Some(arrived) = self.arrived.take() {
          let _ = arrived.send(());
        }
      }
    } else if self.pressed.is_some_and(|since| since.elapsed() >= PRESSED) {
      self.pressed = None;
    }
    self.show();
  }

  fn show(&mut self) {
    let scale = screen::scale_at(self.at);
    let set = Type {
      size: scaled(14, scale),
      bold: true,
      rgb: 0xffffff,
    };
    let tag = screen::width(&self.label, set).min(scaled(240, scale)) + scaled(16, scale);
    let size = [scaled(TIP + 16, scale) + tag, scaled(TIP + 24 + TAG, scale)];
    let drawn = (scale, self.pressed.is_some());
    if self.drawn != Some(drawn) {
      self.drawn = Some(drawn);
      let (label, rgb, pressed) = (self.label.clone(), colour(self.turn), drawn.1);
      self.window.draw(move |dc| paint(dc, size, scale, rgb, &label, set, pressed));
    }
    let tip = scaled(TIP, scale);
    self.window.place([self.at[0] - tip, self.at[1] - tip, size[0], size[1]]);
  }
}

fn paint(dc: HDC, size: [i32; 2], scale: f64, rgb: u32, label: &str, set: Type, pressed: bool) {
  screen::fill(dc, [0, 0, size[0] + 1, size[1] + 1], 0, CLEAR);
  let tip = scaled(TIP, scale);
  if pressed {
    ring(dc, tip, scaled(12, scale), scaled(3, scale), rgb);
  }
  let arrow = ARROW.map(|[x, y]| POINT {
    x: tip + scaled(x, scale),
    y: tip + scaled(y, scale),
  });
  unsafe {
    let brush = CreateSolidBrush(screen::colour(rgb));
    let pen = CreatePen(PS_SOLID, scaled(2, scale), screen::colour(0xffffff));
    let before = (SelectObject(dc, brush), SelectObject(dc, pen));
    Polygon(dc, arrow.as_ptr(), arrow.len() as i32);
    SelectObject(dc, before.0);
    SelectObject(dc, before.1);
    DeleteObject(brush);
    DeleteObject(pen);
  }
  let left = tip + scaled(12, scale);
  let tag = [left, scaled(TIP + 24, scale), size[0] - left, scaled(TAG, scale)];
  screen::fill(dc, tag, scaled(4, scale), rgb);
  let pad = scaled(8, scale);
  screen::write(dc, label, set, [tag[0] + pad, tag[1], tag[2] - 2 * pad + 1, tag[3]], false);
}

fn ring(dc: HDC, centre: i32, radius: i32, thick: i32, rgb: u32) {
  unsafe {
    let pen = CreatePen(PS_SOLID, thick, screen::colour(rgb));
    let before = (SelectObject(dc, GetStockObject(NULL_BRUSH)), SelectObject(dc, pen));
    Ellipse(dc, centre - radius, centre - radius, centre + radius, centre + radius);
    SelectObject(dc, before.0);
    SelectObject(dc, before.1);
    DeleteObject(pen);
  }
}
