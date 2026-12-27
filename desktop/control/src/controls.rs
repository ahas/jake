// The window state the engine reads through UI Automation, as the controls a caller is answered with.

use serde_json::Value;

use crate::open::web_address;
use crate::wire::Element;

fn rows<'a>(state: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
  state[key].as_array().into_iter().flatten()
}

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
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

fn element(row: &Value, id: String, origin: [i32; 2]) -> Option<Element> {
  let frame = |key: &str| row["frame"][key].as_f64().map(|at| at.round() as i32);
  let (width, height) = (frame("w")?, frame("h")?);
  (width > 0 && height > 0).then_some(Element {
    id,
    role: text(row, "role").to_owned(),
    name: name(row),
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
    .filter_map(|(at, row)| element(row, format!("{generation}.text{at}"), origin));
  controls.chain(texts).collect()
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
