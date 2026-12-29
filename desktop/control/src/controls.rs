// The window state the engine reads through UI Automation, as the controls a caller is answered with.

use std::collections::HashSet;

use serde_json::Value;

use crate::input::Pressable;
use crate::open::web_address;
use crate::wire::{Element, Rect, Spot};

pub(crate) fn rows<'a>(state: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
  state[key].as_array().into_iter().flatten()
}

pub(crate) fn text<'a>(row: &'a Value, key: &str) -> &'a str {
  row[key].as_str().unwrap_or_default().trim()
}

// What a field is called and what it holds; a password's content is never handed on.
fn name(row: &Value) -> String {
  let label = text(row, "label");
  let value = if row["is_password"] == true { "" } else { text(row, "value") };
  match (label, value) {
    (label, "") => label.to_owned(),
    ("", value) => value.to_owned(),
    (label, value) if label == value => label.to_owned(),
    (label, value) => format!("{label}: {value}"),
  }
}

pub(crate) fn element(row: &Value, id: String, origin: [i32; 2]) -> Option<Element> {
  let frame = |key: &str| row["frame"][key].as_f64().map(|at| at.round() as i32);
  let (width, height) = (frame("w")?, frame("h")?);
  (width > 0 && height > 0).then_some(Element {
    id,
    role: text(row, "role").to_owned(),
    name: name(row),
    label: text(row, "label").to_owned(),
    text: false,
    acts: rows(row, "actions")
      .any(|action| matches!(action.as_str(), Some("invoke" | "toggle" | "select" | "expand"))),
    rect: [frame("x")? - origin[0], frame("y")? - origin[1], width, height],
  })
}

/// The controls and texts of a window, placed in the pixels of its picture, whose top left is `origin` on the
/// screen. An id names the engine that read it, `generation`, since another engine numbers its own anew.
pub fn elements(state: &Value, origin: [i32; 2], generation: u64) -> Vec<Element> {
  let controls = rows(state, "elements").filter_map(|row| {
    let token = row["element_token"].as_str()?;
    element(row, format!("{generation}.{token}"), origin)
  });
  let texts = rows(state, "observations")
    .enumerate()
    .filter_map(|(at, row)| element(row, format!("{generation}.text{at}"), origin))
    .map(|one| Element { text: true, ..one });
  // Nothing a caller is told sets two controls of one role, name and place apart.
  let mut told = HashSet::new();
  controls
    .chain(texts)
    .filter(|one| told.insert((one.role.clone(), one.name.clone(), one.rect)))
    .collect()
}

// The roles of controls that are pressed like a button.
const PRESSED_ROLES: [&str; 7] =
  ["Button", "CheckBox", "Hyperlink", "MenuItem", "RadioButton", "SplitButton", "TabItem"];

/// The button-like control with an action that a click at `at` presses: the one named, else the smallest control
/// there, where a button's own caption or icon is none.
pub fn pressable(read: &[Element], at: &Spot) -> Option<Pressable> {
  let area = |element: &&Element| i64::from(element.rect[2]) * i64::from(element.rect[3]);
  let found = match at {
    Spot::Control(id) => read.iter().find(|element| element.id == *id),
    Spot::Point { x, y } => read
      .iter()
      .filter(|element| !element.text && !matches!(element.role.as_str(), "Text" | "Image"))
      .filter(|element| {
        let [left, top, width, height] = element.rect;
        (left..left + width).contains(x) && (top..top + height).contains(y)
      })
      .min_by_key(area),
    Spot::Named { .. } => None,
  };
  let found = found.filter(|element| element.acts)?;
  let role = PRESSED_ROLES.into_iter().find(|role| *role == found.role)?;
  Some(Pressable {
    rect: found.rect,
    role,
  })
}

// Parts every window has or is, none of them a control of what it shows.
const FRAME_ROLES: [&str; 3] = ["Window", "Pane", "TitleBar"];

/// Whether a window reports no control within its inside, `client` as left, top, right and bottom on the screen,
/// as a game's window does; none where the read cannot tell.
pub fn bare(state: &Value, client: [i32; 4]) -> Option<bool> {
  let empty = text(state, "degraded_reason").starts_with("ax_tree_empty");
  if state["degraded"] == true && !empty {
    return None;
  }
  let [left, top, right, bottom] = client.map(f64::from);
  // A control that says nothing of its place is taken to stand inside.
  let inside = |row: &Value| {
    let side = |key: &str| row["frame"][key].as_f64();
    let middle = side("x").zip(side("w")).zip(side("y").zip(side("h")));
    middle.is_none_or(|((x, width), (y, height))| {
      (left..right).contains(&(x + width / 2.0)) && (top..bottom).contains(&(y + height / 2.0))
    })
  };
  Some(!rows(state, "elements").any(|row| !FRAME_ROLES.contains(&text(row, "role")) && inside(row)))
}

/// Whether the window shows a web document, as far as the read tells.
pub fn web_document(state: &Value) -> bool {
  rows(state, "elements").any(|row| row["in_web_content"] == true)
}

/// A field UI Automation can set: its token and its place in the window's picture.
#[derive(Debug, PartialEq, Eq)]
pub struct Field {
  pub token: String,
  pub rect: Rect,
}

/// The empty field at `at` of the picture, whose top left is `origin` on the screen; where fields nest, the
/// smallest. Setting a value replaces what a field holds, so only an empty one is given, and never a password's.
pub fn empty_field(state: &Value, origin: [i32; 2], at: [i32; 2]) -> Option<Field> {
  let holds =
    |[x, y, width, height]: Rect| (x..x + width).contains(&at[0]) && (y..y + height).contains(&at[1]);
  rows(state, "elements")
    .filter(|row| matches!(text(row, "role"), "Edit" | "ComboBox"))
    .filter(|row| rows(row, "actions").any(|action| action == "set_value"))
    .filter(|row| row["is_password"] != true && text(row, "value").is_empty())
    .filter_map(|row| {
      let token = row["element_token"].as_str()?.to_owned();
      let rect = element(row, String::new(), origin)?.rect;
      holds(rect).then_some(Field { token, rect })
    })
    .min_by_key(|field| i64::from(field.rect[2]) * i64::from(field.rect[3]))
}

/// The address a browser window shows: its own field, not one of the page's, that holds a web address.
pub fn address_bar(state: &Value) -> Option<String> {
  rows(state, "elements")
    .filter(|row| row["role"] == "Edit" && row["in_web_content"] != true && row["is_password"] != true)
    .map(|row| text(row, "value"))
    // A bare word would read as a host; an address bar's host has a dot, or comes with a port.
    .find(|value| value.contains(['.', ':']) && !value.contains(' ') && web_address(value).is_ok())
    .map(str::to_owned)
}

#[cfg(test)]
mod tests {
  use serde_json::json;

  use super::*;

  #[test]
  fn a_window_with_only_its_frame_is_bare_and_one_that_does_not_read_is_not_judged() {
    let at = |role: &str, y: i32| json!({ "role": role, "frame": { "x": 10, "y": y, "w": 20, "h": 20 } });
    let bare_of = |state: Value| bare(&state, [0, 30, 800, 600]);
    // The title bar's buttons stand above the inside, and the surface itself is no control.
    let game = json!({ "elements": [at("Button", 5), at("Pane", 100)] });
    assert_eq!(bare_of(game), Some(true));
    assert_eq!(
      bare_of(json!({ "degraded": true, "degraded_reason": "ax_tree_empty: none" })),
      Some(true)
    );
    assert_eq!(bare_of(json!({ "elements": [at("Button", 100)] })), Some(false));
    assert_eq!(
      bare_of(json!({ "degraded": true, "degraded_reason": "the provider did not answer" })),
      None
    );
  }

  #[test]
  fn only_an_empty_field_that_is_no_password_is_set_and_the_innermost_of_those_at_the_place() {
    let field = |token: &str, value: &str, password: bool, side: i32| {
      json!({ "element_token": token, "role": "Edit", "value": value, "is_password": password,
        "actions": ["set_value"], "frame": { "x": 100, "y": 200, "w": side, "h": side } })
    };
    let state = json!({ "elements": [
      field("outer", "", false, 90),
      field("held", "text", false, 40),
      field("secret", "", true, 30),
      field("inner", "", false, 50),
    ] });
    let found = |at| empty_field(&state, [100, 200], at).map(|field| field.token);
    assert_eq!(found([5, 5]).as_deref(), Some("inner"));
    assert_eq!(found([70, 70]).as_deref(), Some("outer"));
    assert_eq!(found([95, 5]), None);
  }

  #[test]
  fn a_click_presses_the_smallest_button_there_that_acts_and_never_one_behind_a_field() {
    let row = |token: &str, role: &str, actions: &[&str], side: i32| {
      json!({ "element_token": token, "role": role, "actions": actions,
        "frame": { "x": 0, "y": 0, "w": side, "h": side } })
    };
    let state = json!({ "elements": [
      row("menu", "MenuItem", &["invoke"], 90),
      row("field", "Edit", &["set_value"], 60),
      row("button", "Button", &["invoke"], 40),
      row("caption", "Text", &["text"], 30),
      row("dead", "Button", &[], 10),
      { "element_token": "item", "role": "ListItem", "actions": ["select"],
        "frame": { "x": 100, "y": 0, "w": 20, "h": 20 } },
      { "element_token": "filling", "role": "Button", "actions": ["invoke"],
        "frame": { "x": 100, "y": 0, "w": 20, "h": 19 } },
    ] });
    let read = elements(&state, [0, 0], 1);
    let at = |place: i32| pressable(&read, &Spot::Point { x: place, y: place });
    let pressed = |role, side| {
      Some(Pressable {
        rect: [0, 0, side, side],
        role,
      })
    };
    assert_eq!(at(20), pressed("Button", 40));
    // A button that fills its list item is told from it by its role.
    let filling = pressable(&read, &Spot::Point { x: 110, y: 10 });
    assert_eq!(filling.map(|control| control.role), Some("Button"));
    // Under a field or a button with no action, what lies behind is not pressed in its place.
    assert_eq!((at(50), at(5)), (None, None));
    assert_eq!(at(70), pressed("MenuItem", 90));
    assert_eq!(pressable(&read, &Spot::Control("1.button".into())), pressed("Button", 40));
  }

  #[test]
  fn controls_alike_in_role_name_and_place_are_told_once() {
    let row = |token: &str, role: &str, x: i32| json!({ "element_token": token, "role": role, "label": "OK", "frame": { "x": x, "y": 0, "w": 9, "h": 9 } });
    let state = json!({ "elements": [
      row("a", "Button", 0), row("b", "Button", 0), row("c", "Button", 20), row("d", "Text", 0),
    ] });
    let told: Vec<_> = elements(&state, [0, 0], 1).into_iter().map(|one| one.id).collect();
    assert_eq!(told, ["1.a", "1.c", "1.d"]);
  }

  #[test]
  fn controls_are_placed_in_the_picture_keep_passwords_and_the_address_is_the_browsers_own() {
    let frame = json!({ "x": 110, "y": 220, "w": 30, "h": 10 });
    let state = json!({
      "elements": [
        { "element_token": "s1:0", "role": "Edit", "value": "page.example", "in_web_content": true },
        { "element_token": "s1:1", "role": "Edit", "label": "PIN", "value": "1234", "is_password": true,
          "frame": frame },
        { "element_token": "s1:2", "role": "Edit", "label": "Address", "value": "docs.example/a" },
      ],
      "observations": [{ "role": "Text", "label": "Ready", "frame": frame }],
    });
    let found = elements(&state, [100, 200], 7);
    let read: Vec<_> = found.iter().map(|one| (one.id.as_str(), one.name.as_str(), one.rect)).collect();
    assert_eq!(read, [("7.s1:1", "PIN", [10, 20, 30, 10]), ("7.text0", "Ready", [10, 20, 30, 10])]);
    assert_eq!(address_bar(&state).as_deref(), Some("docs.example/a"));
  }
}
