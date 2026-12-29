// What the person at the PC sees of the controllers, apart from how a system draws it: the panel's words and
// places, what a press on it orders, and the colours controllers are told apart by.

use std::sync::LazyLock;

use serde::Deserialize;

use crate::draw::{Face, Letters, scaled};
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

/// Left, top, width and height within the panel, in the screen's pixels.
pub type Rect = [i32; 4];

#[derive(Debug, PartialEq, Eq)]
pub struct Text {
  pub rect: Rect,
  pub words: String,
  /// The colour of the controller the line names.
  pub mark: Option<u32>,
  /// What more there is to say of the line, a sentence's part to each; most lines have none.
  pub description: &'static [String],
}

/// What a button shows in place of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shows {
  Name,
  Unplug,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Button {
  pub rect: Rect,
  pub name: &'static str,
  pub shows: Shows,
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

// Lengths at 100% scale.
const WIDTH_LEAST: i32 = 120;
const WIDTH_MOST: i32 = 320;
const ROW: i32 = 36;
const SIDE: i32 = 12;
const GAP: i32 = 8;
const DOT: i32 = 8;
const BUTTON: i32 = 28;
const BUTTON_PAD: i32 = 10;

/// The program's name: the Korean one, and the one every other language shows.
#[derive(Deserialize)]
struct Name {
  korean: String,
  other: String,
}

/// The words the screen shows.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Words {
  check: String,
  approve: String,
  handed: String,
  cut: String,
  cut_everybody: String,
  cut_one: String,
  everybody_cut: String,
  unsaved: String,
  name: Name,
  cut_all: String,
  allow_all: String,
  borrowing: String,
  borrowing_hint: String,
  watching: String,
  seeing: String,
  seeing_hint: String,
  /// What the person's own remote debugging switch opens.
  debugging: Vec<String>,
}

static WORDS: LazyLock<Words> = LazyLock::new(|| {
  serde_json::from_str(include_str!("../words/panel.json")).expect("words/panel.json reads")
});

/// The program's name in the system's language.
pub fn name() -> &'static str {
  let language = sys_locale::get_locale().unwrap_or_default().to_ascii_lowercase();
  if language.starts_with("ko") { &WORDS.name.korean } else { &WORDS.name.other }
}

/// The notification icon's name, and its menu: the same two orders as the app's tray, under the same words.
pub fn tray() -> (&'static str, [(&'static str, Order); 2]) {
  let items = [(WORDS.cut_all.as_str(), Order::CutAll), (WORDS.allow_all.as_str(), Order::AllowAll)];
  (name(), items)
}

/// The colour of the `at`th controller, each read under white words; written red, green, blue.
pub fn colour(at: usize) -> u32 {
  const COLOURS: [u32; 8] =
    [0x1967d2, 0xb3261e, 0x137333, 0x8430ce, 0x9a5300, 0x00696e, 0xa50e6e, 0x4e5b92];
  COLOURS[at % COLOURS.len()]
}

/// What the notice says while the controller named `label` borrows the mouse and keyboard, and what stops it.
pub fn borrowing(label: &str, watching: bool) -> (String, &'static str) {
  let words = if watching { &WORDS.watching } else { &WORDS.borrowing };
  (words.replace("{name}", label), WORDS.borrowing_hint.as_str())
}

/// What the notice says while the controller named `label` only sees the screen, and what stops it.
pub fn seeing(label: &str) -> (String, &'static str) {
  (WORDS.seeing.replace("{name}", label), WORDS.seeing_hint.as_str())
}

/// How the panel's words are set.
pub fn face(scale: f64) -> Face {
  Face {
    size: scaled(14, scale),
    bold: false,
  }
}

struct Row {
  words: String,
  mark: Option<u32>,
  description: &'static [String],
  button: Option<(&'static str, Shows, Order, bool)>,
}

impl Row {
  fn saying(words: String) -> Self {
    Self {
      words,
      mark: None,
      description: &[],
      button: None,
    }
  }

  fn with(mut self, name: &'static str, shows: Shows, order: Order, stops: bool) -> Self {
    self.button = Some((name, shows, order, stops));
    self
  }
}

fn rows(standing: &Standing, marks: impl Fn(&str) -> Option<u32>) -> Vec<Row> {
  let mut rows = Vec::new();
  for (id, label) in &standing.checks {
    let order = Order::Approve { id: id.clone() };
    let row = Row::saying(format!("{} · {label}", WORDS.check));
    rows.push(row.with(&WORDS.approve, Shows::Name, order, false));
  }
  for (_, label) in &standing.handed {
    rows.push(Row::saying(format!("{} · {label}", WORDS.handed)));
  }
  for (key, label) in &standing.attached {
    let order = Order::Cut {
      key: key.clone(),
      label: label.clone(),
    };
    let row = Row {
      mark: marks(key),
      description: &WORDS.debugging,
      ..Row::saying(label.clone())
    };
    rows.push(row.with(&WORDS.cut, Shows::Unplug, order, true));
  }
  if standing.all {
    let row = Row::saying(WORDS.everybody_cut.clone());
    rows.push(row.with(&WORDS.allow_all, Shows::Name, Order::AllowAll, false));
  } else {
    for (key, label) in &standing.cut {
      let order = Order::Allow { key: key.clone() };
      let row = Row::saying(WORDS.cut_one.replace("{name}", label));
      rows.push(row.with(&WORDS.allow_all, Shows::Name, order, false));
    }
  }
  if standing.unsaved {
    rows.push(Row::saying(WORDS.unsaved.clone()));
  }
  rows
}

/// The panel on a screen at `scale`, as wide as what it says; `marks` gives the colour a controller's cursor has.
/// Empty where there is nothing to say, and none where the words cannot be set.
pub fn layout(
  standing: &Standing,
  marks: impl Fn(&str) -> Option<u32>,
  scale: f64,
  letters: &impl Letters,
) -> Option<Layout> {
  let at = |length| scaled(length, scale);
  let (height, side, gap, button) = (at(ROW), at(SIDE), at(GAP), at(BUTTON));
  let inset = (height - button) / 2;
  let widest = at(WIDTH_MOST);
  let inked = |words: &str| Some(letters.line(words, face(scale), widest)?.width as i32);
  let named = |name: &str| Some(inked(name)? + 2 * at(BUTTON_PAD));
  // Each row with what stands left of its words, how wide its button is and what stands from the words on.
  let mut measured = Vec::new();
  let mut width = 0;
  for row in rows(standing, marks) {
    let lead = side + if row.mark.is_some() { at(DOT) + gap } else { 0 };
    let wide = match &row.button {
      Some((name, Shows::Name, ..)) => named(name)?,
      Some((_, Shows::Unplug, ..)) => button,
      None => 0,
    };
    let trail = if row.button.is_some() { gap + wide + inset } else { side };
    width = width.max(lead + inked(&row.words)? + trail);
    measured.push((row, lead, wide, trail));
  }
  let all = (standing.attached.len() >= 2 && !standing.all).then_some(WORDS.cut_everybody.as_str());
  if let Some(name) = all {
    width = width.max(named(name)? + 2 * inset);
  }
  if measured.is_empty() {
    return Some(Layout::default());
  }
  let width = width.clamp(at(WIDTH_LEAST), widest);
  let mut layout = Layout::default();
  let mut top = 0;
  for (row, lead, wide, trail) in measured {
    layout.texts.push(Text {
      rect: [lead, top, width - lead - trail, height],
      words: row.words,
      mark: row.mark,
      description: row.description,
    });
    if let Some((name, shows, order, stops)) = row.button {
      layout.buttons.push(Button {
        rect: [width - inset - wide, top + inset, wide, button],
        name,
        shows,
        order,
        stops,
      });
    }
    top += height;
  }
  if let Some(name) = all {
    layout.buttons.push(Button {
      rect: [inset, top + inset, width - 2 * inset, button],
      name,
      shows: Shows::Name,
      order: Order::CutAll,
      stops: true,
    });
    top += height;
  }
  layout.size = [width, top];
  Some(layout)
}

/// One end of a press as a mouse hook hears it: the flags the system gave, `made` the one it marks a program's
/// input with, and the place within the panel in the screen's pixels.
#[derive(Clone, Copy, Debug)]
pub struct Press {
  pub flags: u32,
  pub made: u32,
  pub at: [i32; 2],
}

impl Layout {
  /// Whether this press takes hold of the panel to move it: the person's own, on the panel and on no button.
  pub fn grabbed(&self, press: Press) -> bool {
    let [width, height] = self.size;
    let [x, y] = press.at;
    persons_own(press.flags, press.made)
      && (0..width).contains(&x)
      && (0..height).contains(&y)
      && self.button_at(press.at).is_none()
  }

  /// What there is to say of the thing at the place, and where that thing stands: an icon button's name, or what
  /// more there is of a line.
  pub fn tip(&self, [x, y]: [i32; 2]) -> Option<(Rect, Vec<&'static str>)> {
    let holds = |[left, top, width, height]: Rect| {
      (left..left + width).contains(&x) && (top..top + height).contains(&y)
    };
    let icon = self.buttons.iter().find(|button| button.shows != Shows::Name && holds(button.rect));
    if let Some(button) = icon {
      return Some((button.rect, vec![button.name]));
    }
    // The line with what stands left of its words.
    let line = |text: &Text| [0, text.rect[1], text.rect[0] + text.rect[2], text.rect[3]];
    let text = self.texts.iter().find(|text| !text.description.is_empty() && holds(line(text)))?;
    Some((line(text), text.description.iter().map(String::as_str).collect()))
  }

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
