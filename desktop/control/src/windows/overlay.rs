// The virtual cursors: a small window for each controller whose mouse is in use, its arrow and name tag, which
// clicks pass through and which moves to a place before anything is pressed there.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use windows_sys::Win32::UI::WindowsAndMessaging::{
  WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};

use super::screen::{self, Window};
use crate::draw;
use crate::panel::colour;

const MOVE_LEAST: Duration = Duration::from_millis(40);
const MOVE_MOST: Duration = Duration::from_millis(160);
const PRESSED: Duration = Duration::from_millis(200);
/// How long a cursor nothing moves stays on the screen.
const REST: Duration = Duration::from_secs(5);

struct Cursor {
  /// Up only while the mouse is in use.
  window: Option<Window>,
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
  drawn: Option<Drawn>,
  /// Kept up however long it rests.
  stays: bool,
}

/// The picture a cursor's window holds.
#[derive(Clone, Copy)]
struct Drawn {
  // The scale it is drawn at, and whether with the ring of a press.
  of: (f64, bool),
  spot: [i32; 2],
  size: [i32; 2],
}

#[derive(Default)]
pub struct Cursors {
  held: HashMap<String, Cursor>,
}

impl Cursors {
  /// Register the controller's name and colour, drawing nothing; whether it was not registered before.
  pub fn join(&mut self, key: String, label: String) -> bool {
    if self.held.contains_key(&key) {
      return false;
    }
    let turn = (0..).find(|turn| self.held.values().all(|held| held.turn != *turn)).unwrap_or_default();
    let cursor = Cursor {
      window: None,
      label,
      turn,
      from: [0; 2],
      to: [0; 2],
      at: [0; 2],
      moved: Instant::now(),
      takes: Duration::ZERO,
      press: false,
      pressed: None,
      arrived: None,
      drawn: None,
      stays: false,
    };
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
    if let Some(cursor) = self.held.get_mut(key) {
      cursor.glide(to, press, done);
    }
  }

  /// Keep the controller's cursor up until it moves again or `unstay` is called.
  pub fn stay(&mut self, key: &str) {
    if let Some(cursor) = self.held.get_mut(key) {
      cursor.stays = true;
    }
  }

  pub fn unstay(&mut self) {
    for cursor in self.held.values_mut() {
      cursor.stays = false;
    }
  }

  pub fn moving(&self) -> bool {
    self.held.values().any(Cursor::moving)
  }

  /// How long until the next cursor has rested long enough to go.
  pub fn rests(&self) -> Option<Duration> {
    self
      .held
      .values()
      .filter(|cursor| cursor.window.is_some() && !cursor.stays)
      .map(|cursor| REST.saturating_sub(cursor.moved.elapsed()))
      .min()
  }

  pub fn step(&mut self) {
    for cursor in self.held.values_mut() {
      cursor.step();
    }
  }
}

impl Cursor {
  fn glide(&mut self, to: [i32; 2], press: bool, done: Option<oneshot::Sender<()>>) {
    let fresh = self.window.is_none();
    if fresh {
      self.at = to;
    }
    let far = f64::from(to[0] - self.at[0]).hypot(f64::from(to[1] - self.at[1]));
    self.from = self.at;
    self.to = to;
    self.moved = Instant::now();
    self.takes = if fresh {
      // One that comes up stands as long as the longest move, to be seen before the press.
      MOVE_MOST
    } else {
      Duration::from_millis((far / 6.0) as u64).clamp(MOVE_LEAST, MOVE_MOST)
    };
    self.press = press;
    self.pressed = None;
    self.arrived = done;
    self.stays = false;
    if fresh {
      let style = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
      self.window = Window::new(style);
      self.show();
    }
  }

  fn moving(&self) -> bool {
    self.at != self.to || self.arrived.is_some() || self.pressed.is_some()
  }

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
    if !self.stays && !self.moving() && self.moved.elapsed() >= REST {
      self.window = None;
      self.drawn = None;
    }
    self.show();
  }

  fn show(&mut self) {
    let Some(window) = &self.window else {
      return;
    };
    let of = (screen::scale_at(self.at), self.pressed.is_some());
    if self.drawn.is_none_or(|drawn| drawn.of != of)
      && let Some(drawn) = self.redraw(window, of)
    {
      self.drawn = Some(drawn);
    }
    if let Some(Drawn { spot, size, .. }) = self.drawn {
      window.place([self.at[0] - spot[0], self.at[1] - spot[1], size[0], size[1]]);
    }
  }

  fn redraw(&self, window: &Window, of: (f64, bool)) -> Option<Drawn> {
    let (scale, pressed) = of;
    let draw::Cursor { pixels, spot } =
      draw::cursor(&self.label, colour(self.turn), scale, pressed, &screen::Gdi)?;
    let corner = [0, 1].map(|side| self.at[side] - spot[side]);
    let size = [pixels.width() as i32, pixels.height() as i32];
    window.picture(corner, &pixels).then_some(Drawn { of, spot, size })
  }
}
