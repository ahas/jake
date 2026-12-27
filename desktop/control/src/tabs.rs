// Which browser tab the tool may close: one it opened itself, told apart beyond doubt. The person's are never.

use serde_json::Value;

use crate::controls::address_bar;
use crate::open::{same_page, web_address};

fn rows(state: &Value) -> impl Iterator<Item = &Value> {
  state["elements"].as_array().into_iter().flatten()
}

fn tabs(state: &Value) -> impl Iterator<Item = &Value> {
  rows(state).filter(|row| row["role"] == "TabItem" && row["in_web_content"] != true)
}

/// The name of the tab a browser window shows.
pub fn shown(state: &Value) -> Option<String> {
  let name = tabs(state).find(|tab| tab["selected"] == true)?["label"].as_str()?;
  (!name.is_empty()).then(|| name.to_owned())
}

/// A tab the tool opened: its name and the page it opened it on.
#[derive(Clone, Debug)]
pub struct Opened {
  pub name: String,
  pub address: String,
}

/// Whether the tab a window shows now is still the one the tool opened there, by its name and its page: a name
/// alone could be any tab's.
pub fn still_shown(state: &Value, opened: &Opened) -> bool {
  let page = |text: &str| web_address(text).ok();
  let at = address_bar(state).and_then(|shown| page(&shown));
  shown(state).is_some_and(|name| name == opened.name)
    && at.zip(page(&opened.address)).is_some_and(|(at, asked)| same_page(&at, &asked))
}

/// The close button of the tab named `opened`, a tab the tool opened: none where two tabs carry the name, the
/// tab is the one shown, or its button cannot be told from another.
pub fn close_button(state: &Value, opened: &str) -> Option<String> {
  let mut named = tabs(state).filter(|tab| tab["label"] == opened);
  let tab = named.next().filter(|tab| tab["selected"] != true)?;
  if named.next().is_some() {
    return None;
  }
  let index = tab["element_index"].as_u64()?;
  let mut buttons =
    rows(state).filter(|row| row["role"] == "Button" && row["parent_index"].as_u64() == Some(index));
  let button = buttons.next()?;
  if buttons.next().is_some() {
    return None;
  }
  button["element_token"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
  use serde_json::json;

  use super::*;

  fn tab(index: u64, label: &str, selected: bool) -> [Value; 2] {
    [
      json!({ "element_index": index, "role": "TabItem", "label": label, "selected": selected }),
      json!({ "element_index": index + 1, "role": "Button", "parent_index": index,
        "element_token": format!("close {index}") }),
    ]
  }

  fn state(tabs: &[[Value; 2]]) -> Value {
    json!({ "elements": tabs.concat() })
  }

  #[test]
  fn only_the_tab_the_tool_opened_is_closed_and_never_one_that_could_be_the_persons() {
    let strip = state(&[tab(0, "Mail", false), tab(2, "Docs", false), tab(4, "News", true)]);
    assert_eq!(shown(&strip).as_deref(), Some("News"));
    assert_eq!(close_button(&strip, "Docs").as_deref(), Some("close 2"));
    // Gone, or the person went on in it and its name changed.
    assert_eq!(close_button(&strip, "Search"), None);
    // The one on screen.
    assert_eq!(close_button(&strip, "News"), None);
    // The person has a tab of the same name.
    let twice = state(&[tab(0, "Docs", false), tab(2, "Docs", false)]);
    assert_eq!(close_button(&twice, "Docs"), None);
  }

  #[test]
  fn a_tab_is_the_tools_own_only_while_its_name_and_its_page_both_stand() {
    let opened = Opened {
      name: "Docs".into(),
      address: "https://docs.example/a".into(),
    };
    let showing = |name: &str, address: &str| {
      let mut strip = state(&[tab(0, name, true)]);
      let bar = json!({ "role": "Edit", "value": address });
      strip["elements"].as_array_mut().unwrap().push(bar);
      still_shown(&strip, &opened)
    };
    assert!(showing("Docs", "docs.example/a"));
    // The person's tab of the same name, on another page.
    assert!(!showing("Docs", "docs.example/b"));
    assert!(!showing("Mail", "docs.example/a"));
  }
}
