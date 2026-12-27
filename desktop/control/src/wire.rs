// One request and one answer, a line of JSON each, as `bmo/pc` sends and reads them.

use serde::{Deserialize, Serialize};

/// The version of the request this app reads.
const VERSION: u32 = 1;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
  version: u32,
  pub controller: Controller,
  pub actions: Vec<Action>,
  pub wait_ms: u64,
  #[serde(default)]
  pub whole_if_no_controls: bool,
}

impl Request {
  /// The request a line holds; every action is read before any is carried out.
  pub fn read(line: &[u8]) -> Result<Self, String> {
    let request: Self =
      serde_json::from_slice(line).map_err(|error| format!("The request does not read: {error}."))?;
    if request.version != VERSION {
      return Err(format!("This app reads version {VERSION} of the request, not {}.", request.version));
    }
    Ok(request)
  }
}

/// Who is at the controls, as the tool names them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Controller {
  pub key: String,
  pub label: String,
  pub role: Role,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
  Supervisor,
  Worker,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Action {
  Windows,
  View,
  Wait,
  Done,
  Window {
    id: String,
  },
  Open(Target),
  #[serde(untagged)]
  Input(Input),
}

/// What the mouse and the keyboard are asked to do.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Input {
  Move {
    #[serde(flatten)]
    at: Spot,
  },
  Click {
    #[serde(flatten)]
    at: Spot,
    #[serde(default)]
    button: Button,
    #[serde(default = "once")]
    count: u8,
  },
  Wheel {
    #[serde(flatten)]
    at: Spot,
    #[serde(default)]
    dx: i32,
    #[serde(default)]
    dy: i32,
  },
  Drag {
    from: Spot,
    to: Spot,
  },
  Type {
    text: String,
  },
  Keys {
    keys: Vec<String>,
  },
}

fn once() -> u8 {
  1
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
  #[default]
  Left,
  Right,
  Middle,
}

/// A place in the chosen window: a control an earlier answer named, or a point of its picture.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Named")]
pub enum Spot {
  Control(String),
  Point { x: i32, y: i32 },
}

#[derive(Deserialize)]
struct Named {
  control: Option<String>,
  x: Option<i32>,
  y: Option<i32>,
}

impl TryFrom<Named> for Spot {
  type Error = &'static str;

  fn try_from(named: Named) -> Result<Self, Self::Error> {
    match (named.control, named.x, named.y) {
      (Some(control), None, None) => Ok(Self::Control(control)),
      (None, Some(x), Some(y)) => Ok(Self::Point { x, y }),
      _ => Err("a place is a control, or x and y"),
    }
  }
}

/// What `open` asks for: a program, or an address.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
  Program(String),
  Address(String),
}

/// Why the PC refused, as the caller's program reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Code {
  WindowBusy,
  Cut,
  PersonActive,
  BorrowBusy,
  Covered,
  Minimized,
  BlockedByDialog,
  Elevated,
  Stale,
  Locked,
  SecureDesktop,
  NoticeNotShown,
  UnsupportedPlatform,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Window {
  pub id: String,
  pub program: String,
  pub title: String,
  pub monitor: u32,
  pub minimized: bool,
  pub covered: bool,
  pub elevated: bool,
  /// The dialog that holds the window off, where one does.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub blocked_by: Option<String>,
}

/// A rectangle of a window's picture: x, y, width and height in its pixels.
pub type Rect = [i32; 4];

/// A button, field or text the system reports in a window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Element {
  pub id: String,
  pub role: String,
  pub name: String,
  pub rect: Rect,
}

/// One place that changed, cut from the picture before and after; both base64 JPEG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change {
  pub rect: Rect,
  pub before: String,
  pub after: String,
}

/// A window somebody works, and who.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Holder {
  pub window: String,
  #[serde(flatten)]
  pub controller: Controller,
}

#[derive(Debug, Default, Serialize)]
pub struct Answer {
  pub ok: bool,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub code: Option<Code>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub message: Option<String>,
  /// How many actions were carried out.
  pub did: usize,
  pub windows: Vec<Window>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub window: Option<Window>,
  pub controls: Vec<Element>,
  /// The window's whole picture, base64 JPEG.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub whole: Option<String>,
  pub changes: Vec<Change>,
  pub holders: Vec<Holder>,
}
