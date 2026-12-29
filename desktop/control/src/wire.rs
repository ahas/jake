// One request and one answer, a line of JSON each, as `bmo/pc` sends and reads them.

use std::ops::RangeInclusive;

use serde::{Deserialize, Serialize};

use crate::check::Shown;

/// The version of the request this app reads.
const VERSION: u32 = 1;
const WAIT_MOST_MS: u64 = 600_000;
const STROKE_POINTS: RangeInclusive<usize> = 2..=200;
const LIVE_MOST_SECONDS: u64 = 600;
/// What every line of a live call but its last starts with, which is all a relay reads of one.
pub const LIVE_LINE: &str = "{\"live\":";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
  version: u32,
  pub controller: Controller,
  pub actions: Vec<Action>,
  pub wait_ms: u64,
  #[serde(default)]
  pub whole_if_no_controls: bool,
  /// The engine version the caller wants; the app, which has none, does not look.
  #[serde(default)]
  pub engine: Option<String>,
  /// Asks to watch the screen and act on it over the one connection, after a request of no actions.
  #[serde(default)]
  pub live: Option<Live>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub struct Live {
  /// The longest the watching lasts.
  pub seconds: u64,
  /// The widest a picture of the screen is sent.
  pub width: u32,
}

/// A line the PC sends while it is watched.
#[derive(Debug, Serialize)]
#[serde(tag = "live", rename_all = "lowercase")]
pub enum PcLine {
  Frame {
    #[serde(flatten)]
    shot: Shot,
    /// The mouse, in the picture's pixels.
    pointer: [i32; 2],
    /// The window in front.
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<Window>,
  },
  /// What came of an `act`; `code` and `message` where it was refused. A `message` with no `code` may also say the
  /// act was stopped or another took its place.
  Did {
    id: u64,
    ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<Code>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
  },
}

/// A picture of the screen, numbered from 1: the whole of it, or the places that changed since the last one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Shot {
  pub n: u64,
  /// The width and height of the picture, in whose pixels the call names every place.
  pub size: [u32; 2],
  #[serde(skip_serializing_if = "Option::is_none")]
  pub whole: Option<String>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub changes: Vec<Patch>,
}

/// One changed place as it now looks, base64 JPEG.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Patch {
  pub rect: Rect,
  pub after: String,
}

/// A line the tool sends while it watches.
#[derive(Debug, Deserialize)]
#[serde(tag = "live", rename_all = "lowercase")]
pub enum ToolLine {
  /// An input, `front` or `back`, chosen by what the picture numbered `frame` showed. A stroke that comes while
  /// one is drawn takes the place of the points left.
  Act {
    id: u64,
    frame: u64,
    action: Action,
  },
  /// The last picture that arrived. Said again it shows the tool still watches, which a still screen leaves it
  /// no other way to show.
  Seen {
    frame: u64,
  },
  /// Stop the stroke or typing under way and go on watching.
  Stop,
  End,
}

impl ToolLine {
  pub fn read(line: &[u8]) -> Result<Self, String> {
    let read: Self =
      serde_json::from_slice(line).map_err(|error| format!("The line does not read: {error}."))?;
    if let Self::Act { action, .. } = &read {
      match action {
        Action::Input(input) => {
          input.bounded()?;
          if !input.spots().iter().all(|spot| matches!(spot, Spot::Point { .. })) {
            return Err("A live call names its places by x and y.".to_owned());
          }
        }
        Action::Front { .. } | Action::Back { .. } => {}
        _ => return Err("A live call acts by an input, front or back.".to_owned()),
      }
    }
    Ok(read)
  }
}

/// The line that asks a resident engine to leave the pipe to another program.
pub const YIELD: &str = "{\"version\":1,\"yield\":true}\n";

/// Whether the line is `YIELD`.
pub fn yields(line: &[u8]) -> bool {
  #[derive(Deserialize)]
  struct Yield {
    version: u32,
    r#yield: bool,
  }
  serde_json::from_slice::<Yield>(line).is_ok_and(|asked| asked.version == VERSION && asked.r#yield)
}

impl Request {
  /// The request a line holds; every action is read before any is carried out.
  pub fn read(line: &[u8]) -> Result<Self, String> {
    let request: Self =
      serde_json::from_slice(line).map_err(|error| format!("The request does not read: {error}."))?;
    if request.version != VERSION {
      return Err(format!("This app reads version {VERSION} of the request, not {}.", request.version));
    }
    if request.wait_ms > WAIT_MOST_MS {
      return Err(format!("waitMs is at most {WAIT_MOST_MS}."));
    }
    if let Some(live) = request.live {
      if !request.actions.is_empty() {
        return Err("A live request carries no actions.".to_owned());
      }
      if !(1..=LIVE_MOST_SECONDS).contains(&live.seconds) || live.width == 0 {
        return Err(format!("live takes 1 to {LIVE_MOST_SECONDS} seconds and a width above 0."));
      }
    }
    for action in &request.actions {
      if let Action::Input(input) = action {
        input.bounded()?;
        // Outside a live call either would leave the button down, or look for it there.
        if matches!(input, Input::Release | Input::Stroke { hold: true, .. }) {
          return Err("release and a held stroke are for a live call alone.".to_owned());
        }
      }
    }
    let spots = || {
      request.actions.iter().flat_map(|action| match action {
        Action::Input(input) => input.spots(),
        _ => Vec::new(),
      })
    };
    if spots().any(|spot| matches!(spot, Spot::Named { name, .. } if name.is_empty())) {
      return Err("A control's name is not empty.".to_owned());
    }
    // A name is looked for in a new read, which numbers the controls anew.
    if spots().any(|spot| matches!(spot, Spot::Control(_)))
      && spots().any(|spot| matches!(spot, Spot::Named { .. }))
    {
      return Err("One request names its controls by control or by name, not both.".to_owned());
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
  /// The person's yes for one check, given in the room: the message it was said in and how long ago.
  Approve {
    check: String,
    message: String,
    #[serde(rename = "agoMs")]
    ago_ms: u64,
  },
  Window {
    id: String,
  },
  /// Bring the window to the front, where it stays chosen.
  Front {
    id: String,
  },
  /// Send the window behind the others.
  Back {
    id: String,
  },
  Open(Target),
  #[serde(untagged)]
  Input(Input),
}

/// What the mouse and the keyboard are asked to do.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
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
  /// The main button held along the points, in their order.
  Stroke {
    points: Vec<Spot>,
    /// Whether the button stays down at the end, for the next stroke to go on without lifting it.
    #[serde(default)]
    hold: bool,
  },
  /// Let go of the button a held stroke left down.
  Release,
  Type {
    text: String,
  },
  Keys {
    keys: Vec<String>,
  },
}

impl Input {
  fn bounded(&self) -> Result<(), String> {
    match self {
      Self::Click { count, .. } if !(1..=3).contains(count) => Err("A click's count is 1 to 3.".to_owned()),
      Self::Keys { keys } if keys.is_empty() => Err("keys names at least one key.".to_owned()),
      Self::Stroke { points, .. } if !STROKE_POINTS.contains(&points.len()) => {
        Err("A stroke has 2 to 200 points.".to_owned())
      }
      _ => Ok(()),
    }
  }

  /// The places the input names, in the order it names them.
  pub fn spots(&self) -> Vec<&Spot> {
    match self {
      Self::Move { at } | Self::Click { at, .. } | Self::Wheel { at, .. } => vec![at],
      Self::Drag { from, to } => vec![from, to],
      Self::Stroke { points, .. } => points.iter().collect(),
      Self::Release | Self::Type { .. } | Self::Keys { .. } => Vec::new(),
    }
  }

  pub fn spots_mut(&mut self) -> Vec<&mut Spot> {
    match self {
      Self::Move { at } | Self::Click { at, .. } | Self::Wheel { at, .. } => vec![at],
      Self::Drag { from, to } => vec![from, to],
      Self::Stroke { points, .. } => points.iter_mut().collect(),
      Self::Release | Self::Type { .. } | Self::Keys { .. } => Vec::new(),
    }
  }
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

/// A place in the chosen window: a control an earlier answer named, the one control that bears a name (and a
/// role, where given) once the input's turn comes, or a point of its picture.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Place")]
pub enum Spot {
  Control(String),
  Named { name: String, role: Option<String> },
  Point { x: i32, y: i32 },
}

#[derive(Deserialize)]
struct Place {
  control: Option<String>,
  name: Option<String>,
  role: Option<String>,
  x: Option<i32>,
  y: Option<i32>,
}

impl TryFrom<Place> for Spot {
  type Error = &'static str;

  fn try_from(place: Place) -> Result<Self, Self::Error> {
    match (place.control, place.name, place.role, place.x, place.y) {
      (Some(control), None, None, None, None) => Ok(Self::Control(control)),
      (None, Some(name), role, None, None) => Ok(Self::Named { name, role }),
      (None, None, None, Some(x), Some(y)) => Ok(Self::Point { x, y }),
      _ => Err("a place is a control, a name with or without its role, or x and y"),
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

/// Whether `open` started a new window or went on in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Opening {
  New,
  Reused,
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
  HumanCheck,
  EngineOutdated,
  SignedOut,
  OtherPerson,
  EngineNotStarted,
  /// An input was sent and the window showed nothing of it.
  NoEffect,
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
  /// Whether it lies over a whole monitor and is no program's ordinary window.
  pub overlay: bool,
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
  /// What a field is called, without what it holds.
  #[serde(skip)]
  pub label: String,
  /// A text the window only shows, which takes nothing.
  #[serde(skip)]
  pub text: bool,
  /// Whether it has an action of its own that presses it.
  #[serde(skip)]
  pub acts: bool,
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

/// Which mouse and keyboard carried an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Road {
  Virtual,
  /// The real ones, borrowed from the person.
  Real,
}

/// One action's time, one that failed too.
#[derive(Debug, Serialize)]
pub struct Acted {
  pub ms: u64,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub input: Option<Road>,
  /// Whether the window showed anything of the input; none where it cannot tell, or nothing was judged.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub effect: Option<bool>,
}

/// The milliseconds each segment of a call took. The controls are read while the screen settles.
#[derive(Debug, Default, Serialize)]
pub struct Took {
  pub actions: Vec<Acted>,
  /// The list of windows.
  pub windows: u64,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub controls: Option<u64>,
  /// The wait for the screen to stand still.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub settle: Option<u64>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub pictures: Option<u64>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub live: Option<Lived>,
}

/// What a live call came to: how long it watched, and how many pictures it sent and actions it took.
#[derive(Debug, Serialize)]
pub struct Lived {
  pub ms: u64,
  pub frames: u64,
  pub actions: u64,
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
  /// How the last `open` of the request came by its window.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub opened: Option<Opening>,
  pub windows: Vec<Window>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub window: Option<Window>,
  pub controls: Vec<Element>,
  /// The window's whole picture, base64 JPEG.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub whole: Option<String>,
  pub changes: Vec<Change>,
  /// The check for a person the chosen window shows.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub check: Option<Shown>,
  #[serde(skip_serializing_if = "Vec::is_empty")]
  pub notes: Vec<String>,
  pub holders: Vec<Holder>,
  /// None for a request refused before it ran.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub took: Option<Took>,
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::{Value, json};

  fn read(action: Value, wait: u64) -> Result<Request, String> {
    let request = json!({
      "version": 1,
      "controller": { "key": "a", "label": "A", "role": "worker" },
      "actions": [action],
      "waitMs": wait,
    });
    Request::read(request.to_string().as_bytes())
  }

  #[test]
  fn each_action_the_tool_sends_reads_and_one_past_its_bounds_does_not() {
    let point = || Spot::Point { x: 1, y: 2 };
    let named = || Spot::Control("c".into());
    let called = |role: Option<&str>| Spot::Named {
      name: "OK".into(),
      role: role.map(Into::into),
    };
    let input = |input| format!("{:?}", Action::Input(input));
    let sent = [
      (json!({ "kind": "windows" }), format!("{:?}", Action::Windows)),
      (json!({ "kind": "view" }), format!("{:?}", Action::View)),
      (json!({ "kind": "wait" }), format!("{:?}", Action::Wait)),
      (json!({ "kind": "done" }), format!("{:?}", Action::Done)),
      (json!({ "kind": "front", "id": "w" }), format!("{:?}", Action::Front { id: "w".into() })),
      (json!({ "kind": "back", "id": "w" }), format!("{:?}", Action::Back { id: "w".into() })),
      (
        json!({ "kind": "stroke", "points": [{ "x": 1, "y": 2 }, { "control": "c" }] }),
        input(Input::Stroke {
          points: vec![point(), named()],
          hold: false,
        }),
      ),
      (
        json!({ "kind": "window", "id": "w" }),
        format!("{:?}", Action::Window { id: "w".into() }),
      ),
      (
        json!({ "kind": "open", "program": "editor" }),
        format!("{:?}", Action::Open(Target::Program("editor".into()))),
      ),
      (
        json!({ "kind": "open", "address": "example.com" }),
        format!("{:?}", Action::Open(Target::Address("example.com".into()))),
      ),
      (
        json!({ "kind": "approve", "check": "c", "message": "7", "agoMs": 5 }),
        format!(
          "{:?}",
          Action::Approve {
            check: "c".into(),
            message: "7".into(),
            ago_ms: 5,
          }
        ),
      ),
      (json!({ "kind": "move", "control": "c" }), input(Input::Move { at: named() })),
      (json!({ "kind": "move", "name": "OK" }), input(Input::Move { at: called(None) })),
      (
        json!({ "kind": "drag", "from": { "name": "OK", "role": "Button" }, "to": { "x": 1, "y": 2 } }),
        input(Input::Drag {
          from: called(Some("Button")),
          to: point(),
        }),
      ),
      (
        json!({ "kind": "click", "x": 1, "y": 2 }),
        input(Input::Click {
          at: point(),
          button: Button::Left,
          count: 1,
        }),
      ),
      (
        json!({ "kind": "click", "control": "c", "button": "right", "count": 3 }),
        input(Input::Click {
          at: named(),
          button: Button::Right,
          count: 3,
        }),
      ),
      (
        json!({ "kind": "wheel", "x": 1, "y": 2, "dy": -3 }),
        input(Input::Wheel {
          at: point(),
          dx: 0,
          dy: -3,
        }),
      ),
      (
        json!({ "kind": "drag", "from": { "x": 1, "y": 2 }, "to": { "control": "c" } }),
        input(Input::Drag {
          from: point(),
          to: named(),
        }),
      ),
      (
        json!({ "kind": "type", "text": "hello" }),
        input(Input::Type {
          text: "hello".into(),
        }),
      ),
      (
        json!({ "kind": "keys", "keys": ["ctrl", "l"] }),
        input(Input::Keys {
          keys: vec!["ctrl".into(), "l".into()],
        }),
      ),
    ];
    for (action, expected) in sent {
      let request = read(action.clone(), 600_000).unwrap_or_else(|why| panic!("{action}: {why}"));
      assert_eq!(format!("{:?}", request.actions[0]), expected, "{action}");
    }

    for action in [
      json!({ "kind": "click", "x": 1, "y": 2, "count": 0 }),
      json!({ "kind": "click", "x": 1, "y": 2, "count": 4 }),
      json!({ "kind": "click", "x": 1, "y": 2, "control": "c" }),
      json!({ "kind": "click", "name": "OK", "control": "c" }),
      json!({ "kind": "click", "x": 1, "y": 2, "role": "Button" }),
      json!({ "kind": "click", "name": "" }),
      json!({ "kind": "drag", "from": { "control": "c" }, "to": { "name": "OK" } }),
      json!({ "kind": "keys", "keys": [] }),
      json!({ "kind": "stroke", "points": [{ "x": 1, "y": 2 }] }),
      json!({ "kind": "stroke", "points": vec![json!({ "x": 1, "y": 2 }); 201] }),
      json!({ "kind": "open" }),
      json!({ "kind": "release" }),
      json!({ "kind": "stroke", "points": vec![json!({ "x": 1, "y": 2 }); 2], "hold": true }),
    ] {
      assert!(read(action.clone(), 0).is_err(), "{action}");
    }
    assert!(read(json!({ "kind": "view" }), 600_001).is_err());

    let mixed = json!({
      "version": 1,
      "controller": { "key": "a", "label": "A", "role": "worker" },
      "actions": [{ "kind": "click", "control": "c" }, { "kind": "click", "name": "OK" }],
      "waitMs": 0,
    });
    assert!(Request::read(mixed.to_string().as_bytes()).is_err());
  }

  #[test]
  fn a_live_request_carries_no_actions_and_a_live_line_acts_only_within_bounds() {
    let request = |actions: Value, seconds: u64, width: u32| {
      let request = json!({
        "version": 1,
        "controller": { "key": "a", "label": "A", "role": "worker" },
        "actions": actions,
        "waitMs": 0,
        "live": { "seconds": seconds, "width": width },
      });
      Request::read(request.to_string().as_bytes())
    };
    let live = request(json!([]), 600, 1280).unwrap().live;
    assert_eq!(
      live,
      Some(Live {
        seconds: 600,
        width: 1280
      })
    );
    assert!(request(json!([{ "kind": "view" }]), 600, 1280).is_err());
    assert!(request(json!([]), 0, 1280).is_err());
    assert!(request(json!([]), 601, 1280).is_err());
    assert!(request(json!([]), 600, 0).is_err());

    let act = |action: Value| json!({ "live": "act", "id": 1, "frame": 2, "action": action }).to_string();
    let held = json!({ "kind": "stroke", "points": vec![json!({ "x": 1, "y": 2 }); 2], "hold": true });
    let at = || json!({ "x": 1, "y": 2 });
    for action in [
      held,
      json!({ "kind": "release" }),
      json!({ "kind": "front", "id": "w" }),
      json!({ "kind": "click", "x": 1, "y": 2 }),
      json!({ "kind": "drag", "from": at(), "to": at() }),
      json!({ "kind": "type", "text": "a" }),
    ] {
      let line = act(action);
      let read = ToolLine::read(line.as_bytes());
      assert!(
        matches!(
          read,
          Ok(ToolLine::Act {
            id: 1,
            frame: 2,
            ..
          })
        ),
        "{line}"
      );
    }
    for action in [
      json!({ "kind": "view" }),
      json!({ "kind": "click", "control": "c" }),
      json!({ "kind": "click", "x": 1, "y": 2, "count": 4 }),
      json!({ "kind": "stroke", "points": [{ "x": 1, "y": 2 }] }),
    ] {
      let line = act(action);
      assert!(ToolLine::read(line.as_bytes()).is_err(), "{line}");
    }
    assert!(matches!(
      ToolLine::read(br#"{"live":"seen","frame":3}"#),
      Ok(ToolLine::Seen { frame: 3 })
    ));
    assert!(matches!(ToolLine::read(br#"{"live":"stop"}"#), Ok(ToolLine::Stop)));
    assert!(matches!(ToolLine::read(br#"{"live":"end"}"#), Ok(ToolLine::End)));
  }

  #[test]
  fn every_line_of_a_live_call_starts_as_one_and_its_last_answer_does_not() {
    let shot = Shot {
      n: 1,
      size: [1280, 720],
      whole: Some("picture".into()),
      changes: Vec::new(),
    };
    let frame = PcLine::Frame {
      shot,
      pointer: [1, 2],
      window: None,
    };
    let did = PcLine::Did {
      id: 1,
      ms: 2,
      code: Some(Code::Stale),
      message: None,
    };
    for line in [frame, did] {
      let line = serde_json::to_string(&line).unwrap();
      assert!(line.starts_with(LIVE_LINE), "{line}");
    }
    let lived = Lived {
      ms: 1,
      frames: 2,
      actions: 3,
    };
    let answer = Answer {
      ok: true,
      took: Some(Took {
        live: Some(lived),
        ..Took::default()
      }),
      ..Answer::default()
    };
    let last = serde_json::to_string(&answer).unwrap();
    assert!(!last.starts_with(LIVE_LINE), "{last}");
  }
}
