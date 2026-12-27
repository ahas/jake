// What the person at the PC sees of the controllers, apart from how a system draws it: the panel's words and
// places, what a press on it orders, and the colours controllers are told apart by.

use std::sync::LazyLock;

use serde::Deserialize;

use crate::input::persons_own;

/// Who is at work on the PC and who is cut off, as the screen shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Standing {
  pub visible: bool,
  /// Each controller attached, its key and name.
  pub attached: Vec<(String, String)>,
  /// Each controller cut one by one, its key and name.
  pub cut: Vec<(String, String)>,
  /// Whether everybody is cut.
  pub all: bool,
  /// A cut or a return that could not be written down.
  pub unsaved: bool,
  /// Each check for a person waiting for their yes, its id and who came upon it.
  pub checks: Vec<(String, String)>,
  /// Each check only the person can do.
  pub handed: Vec<(String, String)>,
}

/// What the person orders on the PC's own screen. No request makes one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Order {
  Cut {
    key: String,
    label: String,
  },
  /// Press the box of the check `id`, once.
  Approve {
    id: String,
  },
  CutAll,
  Allow {
    key: String,
  },
  AllowAll,
}

/// Left, top, width and height within the panel.
pub type Rect = [i32; 4];

#[derive(Debug, PartialEq, Eq)]
pub struct Text {
  pub rect: Rect,
  pub words: String,
  /// The colour of the controller the line names.
  pub mark: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Button {
  pub rect: Rect,
  pub words: &'static str,
  pub order: Order,
  /// Whether it stops work rather than lets it on.
  pub stops: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Layout {
  pub size: [i32; 2],
  pub texts: Vec<Text>,
  pub buttons: Vec<Button>,
}

const WIDTH: i32 = 320;
const PAD: i32 = 12;
const ROW: i32 = 32;
const GAP: i32 = 8;
const BUTTON: i32 = 88;
const LINE: i32 = 20;

/// The words of a check for a person, and of what the person's own remote debugging switch opens.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Words {
  tray: String,
  cut_all: String,
  allow_all: String,
  check: String,
  approve: String,
  handed: String,
  debugging: Vec<String>,
}

static WORDS: LazyLock<Words> = LazyLock::new(|| {
  serde_json::from_str(include_str!("../words/panel.json")).expect("words/panel.json reads")
});

/// The notification icon's name, and its menu: the same two orders as the app's tray, under the same words.
pub fn tray() -> (&'static str, [(&'static str, Order); 2]) {
  let items = [(WORDS.cut_all.as_str(), Order::CutAll), (WORDS.allow_all.as_str(), Order::AllowAll)];
  (WORDS.tray.as_str(), items)
}

/// The colour of the `at`th controller, each read under white words; written red, green, blue.
pub fn colour(at: usize) -> u32 {
  const COLOURS: [u32; 8] =
    [0x1967d2, 0xb3261e, 0x137333, 0x8430ce, 0x9a5300, 0x00696e, 0xa50e6e, 0x4e5b92];
  COLOURS[at % COLOURS.len()]
}

/// The panel at 100% scale; `marks` gives the colour a controller's cursor has.
pub fn layout(standing: &Standing, marks: impl Fn(&str) -> Option<u32>) -> Layout {
  let mut layout = Layout::default();
  let mut top = PAD;
  let mut row = |words: String, mark: Option<u32>, button: Option<(&'static str, Order, bool)>| {
    let width = WIDTH - 2 * PAD - if button.is_some() { BUTTON + GAP } else { 0 };
    layout.texts.push(Text {
      rect: [PAD, top, width, ROW],
      words,
      mark,
    });
    if let Some((words, order, stops)) = button {
      layout.buttons.push(Button {
        rect: [WIDTH - PAD - BUTTON, top, BUTTON, ROW],
        words,
        order,
        stops,
      });
    }
    top += ROW + GAP;
  };
  for (id, label) in &standing.checks {
    let order = Order::Approve { id: id.clone() };
    row(format!("{} · {label}", WORDS.check), None, Some((WORDS.approve.as_str(), order, false)));
  }
  for (_, label) in &standing.handed {
    row(format!("{} · {label}", WORDS.handed), None, None);
  }
  for (key, label) in &standing.attached {
    let order = Order::Cut {
      key: key.clone(),
      label: label.clone(),
    };
    row(label.clone(), marks(key), Some(("끊기", order, true)));
  }
  if standing.all {
    row("모든 조작 끊김".to_owned(), None, Some(("다시 허락", Order::AllowAll, false)));
  } else {
    for (key, label) in &standing.cut {
      let order = Order::Allow { key: key.clone() };
      row(format!("{label} · 끊김"), None, Some(("다시 허락", order, false)));
    }
  }
  if standing.unsaved {
    row("저장하지 못했습니다".to_owned(), None, None);
  }
  if !standing.all {
    layout.buttons.push(Button {
      rect: [PAD, top, WIDTH - 2 * PAD, ROW],
      words: "모두 끊기",
      order: Order::CutAll,
      stops: true,
    });
    top += ROW + GAP;
  }
  for words in &WORDS.debugging {
    layout.texts.push(Text {
      rect: [PAD, top - GAP / 2, WIDTH - 2 * PAD, LINE],
      words: words.clone(),
      mark: None,
    });
    top += LINE;
  }
  layout.size = [WIDTH, top + PAD];
  layout
}

/// One end of a press as a mouse hook hears it: the flags the system gave, `made` the one it marks a program's
/// input with, and the place within the panel at 100% scale.
#[derive(Clone, Copy, Debug)]
pub struct Press {
  pub flags: u32,
  pub made: u32,
  pub at: [i32; 2],
}

impl Layout {
  pub fn button_at(&self, at: [i32; 2]) -> Option<usize> {
    self.buttons.iter().position(|button| {
      let [left, top, width, height] = button.rect;
      (left..left + width).contains(&at[0]) && (top..top + height).contains(&at[1])
    })
  }

  /// What a press and its release order: only where both are the person's own and on the same button.
  pub fn pressed(&self, down: Press, up: Press) -> Option<Order> {
    if !persons_own(down.flags, down.made) || !persons_own(up.flags, up.made) {
      return None;
    }
    let at = self.button_at(down.at)?;
    (self.button_at(up.at) == Some(at)).then(|| self.buttons[at].order.clone())
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn input_a_program_made_neither_cuts_nor_lets_back() {
    let standing = Standing {
      visible: true,
      attached: vec![("a".into(), "Alpha".into())],
      cut: vec![("b".into(), "Bravo".into())],
      checks: vec![("check-1".into(), "Alpha".into())],
      ..Standing::default()
    };
    let layout = layout(&standing, |_| None);
    assert_eq!(layout.buttons.len(), 4);
    for button in &layout.buttons {
      let at = [button.rect[0] + 1, button.rect[1] + 1];
      let own = Press {
        flags: 0,
        made: 0x01,
        at,
      };
      let made = Press { flags: 0x01, ..own };
      assert_eq!(layout.pressed(own, own).as_ref(), Some(&button.order));
      assert_eq!(layout.pressed(made, made), None);
      assert_eq!(layout.pressed(own, made), None);
      assert_eq!(layout.pressed(made, own), None);
      assert_eq!(layout.pressed(own, Press { at: [0, 0], ..own }), None);
    }
  }
}
