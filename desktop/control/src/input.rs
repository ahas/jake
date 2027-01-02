// The order an input is tried in: the engine's background delivery first, and the real mouse and keyboard only
// where the engine says a window takes nothing else.

use serde_json::{Map, Value, json};

use crate::level;
use crate::platform::{Refusal, Sent, Unperformed};
use crate::wire::{Button, Code, Element, Input, Rect, Spot};

/// Why the engine did not do what it was asked: its structured answer and its words.
#[derive(Debug, Default)]
pub struct Failure {
  pub structured: Value,
  pub message: String,
}

impl Failure {
  pub fn code(&self) -> Option<&str> {
    self.structured["code"].as_str().or_else(|| self.structured["refusal"]["code"].as_str())
  }

  /// Whether the browser answered that its remote debugging is off.
  pub fn debugging_off(&self) -> bool {
    self.structured["refusal"]["detail"]["reason"] == "remote_debugging_off"
  }
}

impl From<Failure> for Refusal {
  fn from(failure: Failure) -> Self {
    let code = match failure.code() {
      Some("background_occluded" | "element_not_visible") => Some(Code::Covered),
      Some("background_uipi_blocked" | "uia_uipi_blocked") => Some(Code::Elevated),
      Some("window_minimized") => Some(Code::Minimized),
      Some("stale_element_token") => Some(Code::Stale),
      _ if failure.message.starts_with("UIPI:") => Some(Code::Elevated),
      _ => None,
    };
    // The engine's words on this ask for it to be run with more rights, which is nothing a caller may do.
    let message = if code == Some(Code::Elevated) { level::BLOCKED.to_owned() } else { failure.message };
    Refusal { code, message }
  }
}

/// Whether an input a hook heard is the person's own: the system marks the ones a program made with a flag.
pub fn persons_own(flags: u32, made: u32) -> bool {
  flags & made == 0
}

/// The pointer as the person's hand has it while an input goes in from behind, whatever else moves the cursor.
#[derive(Clone, Copy, Debug)]
pub struct Hand {
  at: [i32; 2],
  // Where it stood ahead of their last move, which the system tells of before the cursor makes it.
  before: [i32; 2],
}

impl Hand {
  pub const fn at(cursor: [i32; 2]) -> Self {
    Self {
      at: cursor,
      before: cursor,
    }
  }

  /// A move of the person's that takes the cursor from `from` to `to` carries the hand as far; `held` keeps a
  /// place on the screens.
  pub fn carry(&mut self, from: [i32; 2], to: [i32; 2], held: impl Fn([i32; 2]) -> [i32; 2]) {
    let to = held(to);
    self.before = self.at;
    self.at = held([0, 1].map(|axis| self.at[axis] + to[axis] - from[axis]));
  }

  /// Where the cursor goes back to; none where it stands with the hand.
  pub fn astray(&self, cursor: [i32; 2]) -> Option<[i32; 2]> {
    (cursor != self.at && cursor != self.before).then_some(self.at)
  }
}

/// What a window does with input from behind.
#[derive(Clone, Copy, Debug, Default)]
pub struct Surface {
  pub chromium: bool,
  /// Whether it drops a posted click, or a posted drag, which the driver would then send as pen or touch.
  pub click_dropped: bool,
  pub drag_dropped: bool,
}

/// A button-like control, told apart from another in the same place by its role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pressable {
  pub rect: Rect,
  pub role: &'static str,
}

/// How a pointer input goes in from behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way {
  /// As the driver sends it.
  Driver,
  /// As a window message, at its place.
  Message,
  /// By the own action of this control, its rectangle one of the picture.
  Press(Pressable),
}

/// The way an input goes into a window, none where only the real mouse takes it without pen or touch. `control`
/// is the button-like control with an action at its place, and `strayed` whether the window has moved the
/// person's cursor.
pub fn way(input: &Input, surface: Surface, control: Option<Pressable>, strayed: bool) -> Option<Way> {
  match input {
    Input::Drag { .. } => (!surface.drag_dropped).then_some(Way::Driver),
    Input::Click { at, button, count } => {
      let single_left = *button == Button::Left && *count == 1;
      if surface.chromium {
        Some(if single_left { Way::Driver } else { Way::Message })
      } else if surface.click_dropped {
        control.filter(|_| *count == 1 && *button != Button::Right).map(Way::Press)
      } else if strayed && single_left && matches!(at, Spot::Point { .. }) {
        Some(Way::Message)
      } else {
        Some(Way::Driver)
      }
    }
    _ => Some(Way::Driver),
  }
}

/// What a failed background delivery means: only the engine's own word that the window cannot be reached from
/// behind asks for the real mouse and keyboard.
pub fn unperformed(failure: Failure) -> Unperformed {
  if failure.code() == Some("background_unavailable") {
    Unperformed::NeedsRealInput
  } else {
    Unperformed::Refused(failure.into())
  }
}

/// Whether the engine's word on a pressed key is that it went in whole and only its reading went unconfirmed,
/// as with a program that reads the keyboard itself.
pub fn already_in(failure: &Failure) -> bool {
  failure.code() == Some("input_delivery_stalled")
}

/// How the engine says an input went: the paths of the system's interfaces for programs work a control, and
/// every other one, or none named, posts the input to the window.
pub fn sent(path: Option<&str>) -> Sent {
  match path {
    Some("ax" | "uia" | "msaa") => Sent::Acted,
    _ => Sent::Posted,
  }
}

/// Refused where a place lies outside the window of this width and height.
pub fn within(
  places: impl IntoIterator<Item = [i32; 2]>,
  [width, height]: [i32; 2],
) -> Result<(), Refusal> {
  let inside = |[x, y]: [i32; 2]| (0..width).contains(&x) && (0..height).contains(&y);
  if places.into_iter().all(inside) {
    return Ok(());
  }
  Err(Refusal::plain("The place lies outside the window."))
}

/// The pixels from one pointer place to the next that draw the lines between `points`, `most` apart at most;
/// the first point is not among them.
pub fn path(points: &[[i32; 2]], most: i32) -> Vec<[i32; 2]> {
  points
    .windows(2)
    .flat_map(|pair| {
      let (from, to) = (pair[0], pair[1]);
      let longest = (to[0] - from[0]).abs().max((to[1] - from[1]).abs());
      let steps = (longest + most - 1) / most;
      (1..=steps).map(move |step| [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * step / steps))
    })
    .collect()
}

/// A pixel of the desktop, which spans `[left, top, width, height]`, as the 65536 steps an absolute mouse move
/// counts each way; rounded up, so the system's rounding down lands on the pixel.
pub fn absolute([x, y]: [i32; 2], [left, top, width, height]: [i32; 4]) -> [i32; 2] {
  let steps = |at: i32, size: i32| {
    let (at, size) = (i64::from(at), i64::from(size.max(1)));
    i32::try_from((at * 65_536 + size - 1) / size).unwrap_or(0)
  };
  [steps(x - left, width), steps(y - top, height)]
}

/// The input with each name it gives turned into the control of `read` that bears it; none while a name is not
/// there. A field also answers to its label alone, and a text the window only shows answers only where no control
/// does. A name several of those bear is refused, since either could be meant.
pub fn resolved(input: &Input, read: &[Element]) -> Result<Option<Input>, Refusal> {
  let mut resolved = input.clone();
  for spot in resolved.spots_mut() {
    let Spot::Named { name, role } = spot else {
      continue;
    };
    let mut found: Vec<&Element> = read
      .iter()
      .filter(|element| element.name == *name || element.label == *name)
      .filter(|element| role.as_ref().is_none_or(|role| element.role == *role))
      .collect();
    if found.iter().any(|element| !element.text) {
      found.retain(|element| !element.text);
    }
    match found[..] {
      [] => return Ok(None),
      [one] => *spot = Spot::Control(one.id.clone()),
      _ => {
        let roles: Vec<&str> = found.iter().map(|element| element.role.as_str()).collect();
        let message = format!(
          "{} controls are named {name:?} ({}): give a role that tells them apart, or name one by control.",
          found.len(),
          roles.join(", ")
        );
        return Err(Refusal::plain(message));
      }
    }
  }
  Ok(Some(resolved))
}

/// A place resolved: the pixel of the window's picture, and the engine's name of the control there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
  pub at: [i32; 2],
  pub token: Option<String>,
}

// The engine's picture of a window begins one pixel inside the one the controllers see.
fn inside(at: i32) -> i32 {
  (at - 1).max(0)
}

fn pointed(args: &mut Map<String, Value>, place: &Place) {
  match &place.token {
    Some(token) => {
      args.insert("element_token".into(), json!(token));
    }
    None => {
      args.insert("x".into(), json!(inside(place.at[0])));
      args.insert("y".into(), json!(inside(place.at[1])));
    }
  }
}

/// The most notches one input turns a wheel along an axis.
pub const NOTCHES_MOST: u32 = 100;

/// The notches of a wheel along one axis; `forward` is down or to the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Turn {
  pub horizontal: bool,
  pub forward: bool,
  pub notches: u32,
}

impl Turn {
  /// The sign of one notch as Windows counts a wheel: turned down backward, turned right forward.
  pub fn sign(self) -> i32 {
    if self.horizontal == self.forward { 1 } else { -1 }
  }
}

/// A wheel's turns, the vertical first, and whether it asked for more than one input turns.
pub fn turns(dx: i32, dy: i32) -> (Vec<Turn>, bool) {
  let asked = [(dy, false), (dx, true)];
  let turns = asked
    .into_iter()
    .filter(|(notches, _)| *notches != 0)
    .map(|(notches, horizontal)| Turn {
      horizontal,
      forward: notches > 0,
      notches: notches.unsigned_abs().min(NOTCHES_MOST),
    })
    .collect();
  (turns, asked.into_iter().any(|(notches, _)| notches.unsigned_abs() > NOTCHES_MOST))
}

// Window classes of XAML, which takes no posted wheel.
const XAML_CLASSES: [&str; 4] = [
  "ApplicationFrameWindow",
  "Windows.UI.Core.CoreWindow",
  "Windows.UI.Input.InputSite.WindowClass",
  "WinUIDesktopWin32WindowClass",
];

pub fn xaml(class: &str) -> bool {
  XAML_CLASSES.contains(&class)
}

pub fn button_name(button: Button) -> &'static str {
  match button {
    Button::Left => "left",
    Button::Right => "right",
    Button::Middle => "middle",
  }
}

/// The engine's call that carries out a click or a drag on the window `target` names, with `places` in the order
/// the input names them. A move is the cursor's alone and a wheel is turned without the engine's tools.
pub fn pointer_call(
  input: &Input,
  target: &Map<String, Value>,
  places: &[Place],
) -> Option<(&'static str, Map<String, Value>)> {
  let mut args = target.clone();
  match (input, places) {
    (Input::Click { button, count, .. }, [place]) => {
      pointed(&mut args, place);
      args.insert("button".into(), json!(button_name(*button)));
      args.insert("count".into(), json!(count));
      Some(("click", args))
    }
    (Input::Drag { .. }, [from, to]) => {
      for (name, at) in
        [("from_x", from.at[0]), ("from_y", from.at[1]), ("to_x", to.at[0]), ("to_y", to.at[1])]
      {
        args.insert(name.into(), json!(inside(at)));
      }
      Some(("drag", args))
    }
    _ => None,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn failed(structured: Value) -> Unperformed {
    unperformed(Failure {
      structured,
      message: "refused".into(),
    })
  }

  #[test]
  fn input_a_program_made_is_not_taken_for_the_persons() {
    // The made-input flags of the keyboard and of the mouse hook.
    for made in [0x10, 0x01] {
      assert!(persons_own(0x80, made));
      assert!(!persons_own(0x80 | made, made));
    }
  }

  #[test]
  fn a_field_answers_to_its_label_and_a_shown_text_only_where_no_control_does() {
    let one = |id: &str, name: &str, label: &str, text: bool| Element {
      id: id.into(),
      role: if text { "Text" } else { "Edit" }.into(),
      name: name.into(),
      rect: [0; 4],
      label: label.into(),
      text,
      acts: false,
    };
    let read = [
      one("field", "Width: 33", "Width", false),
      one("caption", "Width", "Width", true),
      one("note", "Done", "Done", true),
    ];
    let found = |name: &str| {
      let at = Spot::Named {
        name: name.into(),
        role: None,
      };
      resolved(&Input::Move { at }, &read).unwrap()
    };
    let on = |id: &str| {
      Some(Input::Move {
        at: Spot::Control(id.into()),
      })
    };
    assert_eq!(found("Width"), on("field"));
    assert_eq!(found("Width: 33"), on("field"));
    assert_eq!(found("Done"), on("note"));
    assert_eq!(found("Height"), None);
  }

  #[test]
  fn only_the_interfaces_for_programs_work_a_control_themselves() {
    for path in ["ax", "uia", "msaa"] {
      assert_eq!(sent(Some(path)), Sent::Acted, "{path}");
    }
    for path in [Some("post_message"), Some("pixel"), None] {
      assert_eq!(sent(path), Sent::Posted, "{path:?}");
    }
  }

  #[test]
  fn a_wheel_turns_each_axis_its_own_way_and_no_further_than_a_hundred_notches() {
    let turn = |horizontal, forward, notches| Turn {
      horizontal,
      forward,
      notches,
    };
    assert_eq!(turns(0, 3), (vec![turn(false, true, 3)], false));
    assert_eq!(turns(0, -3), (vec![turn(false, false, 3)], false));
    assert_eq!(turns(-2, 0), (vec![turn(true, false, 2)], false));
    assert_eq!(turns(5, -100), (vec![turn(false, false, 100), turn(true, true, 5)], false));
    assert_eq!(turns(i32::MIN, 101), (vec![turn(false, true, 100), turn(true, false, 100)], true));
  }

  #[test]
  fn the_cursor_goes_back_to_where_the_hand_went_however_far_it_was_taken() {
    let screen = |[x, y]: [i32; 2]| [x.clamp(0, 999), y.clamp(0, 999)];
    let mut hand = Hand::at([100, 100]);
    assert_eq!(hand.astray([100, 100]), None);
    assert_eq!(hand.astray([900, 900]), Some([100, 100]));
    // The person moves on from where the cursor was taken to.
    hand.carry([900, 900], [910, 905], screen);
    assert_eq!(hand.astray([910, 905]), Some([110, 105]));
    // A move told of before the cursor made it strays nowhere, and one past the edge stops there.
    let mut hand = Hand::at([990, 5]);
    hand.carry([990, 5], [1200, -3], screen);
    assert_eq!((hand.astray([990, 5]), hand.astray([999, 0])), (None, None));
  }

  #[test]
  fn no_input_is_left_for_the_driver_to_send_as_pen_or_touch() {
    let click = |button, count| Input::Click {
      at: Spot::Point { x: 1, y: 1 },
      button,
      count,
    };
    let posted = Surface::default();
    let chromium = Surface {
      chromium: true,
      click_dropped: true,
      drag_dropped: true,
    };
    let dropping = Surface {
      chromium: false,
      ..chromium
    };
    let button = Pressable {
      rect: [0, 0, 9, 9],
      role: "Button",
    };
    let control = Some(button);
    let press = Some(Way::Press(button));
    let (left, right, middle) = (Button::Left, Button::Right, Button::Middle);
    for (button, count, on_chromium, on_dropping) in [
      (left, 1, Way::Driver, press),
      (middle, 1, Way::Message, press),
      (right, 1, Way::Message, None),
      (left, 2, Way::Message, None),
    ] {
      let input = click(button, count);
      assert_eq!(way(&input, posted, control, false), Some(Way::Driver), "{button:?} {count}");
      assert_eq!(way(&input, chromium, control, false), Some(on_chromium), "{button:?} {count}");
      assert_eq!(way(&input, dropping, control, false), on_dropping, "{button:?} {count}");
      assert_eq!(way(&input, dropping, None, false), None, "{button:?} {count}");
    }
    // A window that moved the cursor takes a left click at a point as a message, where it takes one.
    assert_eq!(way(&click(left, 1), posted, None, true), Some(Way::Message));
    assert_eq!(way(&click(right, 1), posted, None, true), Some(Way::Driver));
    assert_eq!(way(&click(left, 1), dropping, control, true), press);
    let named = Input::Click {
      at: Spot::Control("1.a".into()),
      button: left,
      count: 1,
    };
    assert_eq!(way(&named, posted, control, true), Some(Way::Driver));
    let drag = Input::Drag {
      from: Spot::Point { x: 1, y: 1 },
      to: Spot::Point { x: 2, y: 2 },
    };
    assert_eq!(way(&drag, posted, None, false), Some(Way::Driver));
    assert_eq!(way(&drag, dropping, None, false), None);
  }

  #[test]
  fn nothing_outside_the_window_is_reached() {
    assert!(within([[0, 0], [9, 4]], [10, 5]).is_ok());
    for outside in [[10, 0], [0, 5], [-1, 0]] {
      assert!(within([[0, 0], outside], [10, 5]).is_err(), "{outside:?}");
    }
  }

  #[test]
  fn an_absolute_move_lands_on_its_pixel_of_a_desktop_that_begins_left_of_zero() {
    let desk = [-1920, 0, 4480, 1440];
    for at in [[-1920, 0], [-1, 1], [0, 719], [2559, 1439]] {
      let steps = absolute(at, desk);
      let back = [0, 1].map(|axis| {
        let pixels = i64::from(steps[axis]) * i64::from(desk[axis + 2]) / 65_536;
        desk[axis] + i32::try_from(pixels).unwrap()
      });
      assert_eq!(back, at);
    }
    assert_eq!(path(&[[0, 0], [10, 0], [10, 4]], 5), [[5, 0], [10, 0], [10, 4]]);
  }

  #[test]
  fn an_input_windows_holds_off_never_asks_for_more_rights() {
    let refusal = Refusal::from(Failure {
      structured: Value::Null,
      message: "UIPI: run the daemon as administrator".into(),
    });
    assert_eq!((refusal.code, refusal.message.as_str()), (Some(Code::Elevated), level::BLOCKED));
  }

  #[test]
  fn only_a_key_that_went_in_whole_is_not_taken_for_a_failure() {
    let said = |code: &str| {
      already_in(&Failure {
        structured: json!({ "code": code }),
        message: String::new(),
      })
    };
    assert!(said("input_delivery_stalled"));
    for code in ["text_delivery_stalled", "foreground_unavailable", "foreground_changed"] {
      assert!(!said(code), "{code}");
    }
  }

  #[test]
  fn the_real_mouse_and_keyboard_are_asked_for_on_one_code_alone() {
    assert_eq!(failed(json!({ "code": "background_unavailable" })), Unperformed::NeedsRealInput);
    for (code, means) in [
      ("background_occluded", Some(Code::Covered)),
      ("background_uipi_blocked", Some(Code::Elevated)),
      ("window_minimized", Some(Code::Minimized)),
      ("element_disabled", None),
      ("app_unresponsive", None),
    ] {
      let Unperformed::Refused(refusal) = failed(json!({ "code": code })) else {
        panic!("{code} borrows");
      };
      assert_eq!(refusal.code, means, "{code}");
    }
    assert!(matches!(failed(Value::Null), Unperformed::Refused(_)));
  }
}
