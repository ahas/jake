// A page's "are you a person" check: how one is recognised, and what may be done about it. It is the person's to
// answer: one yes of theirs presses one box on one page once, and everything else is handed to them.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use crate::controls::{address_bar, element, rows, text};
use crate::platform::Refusal;
use crate::wire::{Code, Controller, Rect};

/// How long a box just pressed may stand while the page verifies, before it counts as come back.
const VERIFIES: Duration = Duration::from_secs(10);
/// How long a page whose check was pressed takes no further yes for one.
const SPENT: Duration = Duration::from_secs(600);

/// The words a check is recognised by, in the languages the app is used in.
#[derive(Deserialize)]
struct Words {
  /// What the checkbox of reCAPTCHA, Turnstile and hCaptcha is called.
  boxes: Vec<String>,
  /// The frame Turnstile stands in, whose box carries no name of its own in some browsers.
  frame: String,
  /// What a picture puzzle asks.
  puzzles: Vec<String>,
  /// What the frame of a puzzle names, without which the same words are only a page's own.
  challenges: Vec<String>,
}

static WORDS: LazyLock<Words> = LazyLock::new(|| {
  serde_json::from_str(include_str!("../words/check.json")).expect("words/check.json reads")
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
  Box,
  Puzzle,
}

/// A check a window shows: the page it stands on and its place in the window's picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
  pub page: String,
  pub rect: Rect,
  pub kind: Kind,
}

/// The check the window state holds, the picture's top left at `origin` on the screen. Only what a web page
/// shows counts; a box already ticked is no check.
pub fn find(state: &Value, origin: [i32; 2]) -> Option<Found> {
  let page = address_bar(state).unwrap_or_default();
  let web = || {
    rows(state, "elements")
      .chain(rows(state, "observations"))
      .filter(|row| row["in_web_content"] == true)
  };
  let says = |row: &Value, phrases: &[String]| {
    let label = text(row, "label").to_lowercase();
    phrases.iter().any(|phrase| label.contains(phrase))
  };
  let found = |row: &Value, kind| {
    let rect = element(row, String::new(), origin)?.rect;
    Some(Found {
      page: page.clone(),
      rect,
      kind,
    })
  };
  let challenged = web().any(|row| row["role"] == "Document" && says(row, &WORDS.challenges));
  if challenged && let Some(puzzle) = web().find(|row| says(row, &WORDS.puzzles)) {
    return found(puzzle, Kind::Puzzle).or(Some(Found {
      page: page.clone(),
      rect: [0; 4],
      kind: Kind::Puzzle,
    }));
  }
  let framed = web().any(|row| says(row, std::slice::from_ref(&WORDS.frame)));
  web()
    .filter(|row| row["role"] == "CheckBox" && row["checked"] != true)
    .filter(|row| says(row, &WORDS.boxes) || framed && text(row, "label").is_empty())
    .find_map(|row| found(row, Kind::Box))
}

/// Where a check stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
  /// It waits for the person's yes.
  Waiting,
  /// It was pressed, or is being pressed, on their yes.
  Pressed,
  /// It is the person's own to do: a puzzle, or a check that came back.
  Person,
}

/// A check as an answer tells of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Shown {
  pub id: String,
  pub state: Stage,
  pub rect: Rect,
}

/// One check held on a window.
#[derive(Clone, Debug)]
pub struct Held {
  pub window: String,
  pub shown: Shown,
  /// Who came upon it, whose cursor stands on it.
  pub finder: Controller,
  page: String,
  seen: Instant,
  pressed: Option<Instant>,
}

#[derive(Default)]
struct State {
  held: HashMap<String, Held>,
  // The pages a box was pressed on, by window.
  spent: Vec<(String, String, Instant)>,
  // The person's messages a yes was already taken from.
  used: HashSet<String>,
  count: u64,
}

// The address without its query and fragment, which a page changes as it asks again.
fn address(page: &str) -> &str {
  page.split(['?', '#']).next().unwrap_or_default()
}

/// The checks standing on the PC's windows.
#[derive(Default)]
pub struct Checks(Mutex<State>);

/// The words a refusal or an answer says of a check at this stage.
pub fn refusal(stage: Stage) -> Refusal {
  let message = match stage {
    Stage::Waiting => {
      "The window asks whether a person is there. It is theirs to answer: tell them, with the picture, and press \
       nothing until they say yes, on the PC's panel or in the room (approve)."
    }
    Stage::Pressed => "The box was pressed on the person's yes and the page is verifying: wait, then look.",
    Stage::Person => {
      "The window asks for something only the person does: a picture puzzle, or a check that came back. Hand it \
       to them as it stands."
    }
  };
  Refusal::coded(Code::HumanCheck, message)
}

impl Checks {
  fn state(&self) -> MutexGuard<'_, State> {
    self.0.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// Take in what a read of `window` found: the check as it now stands, and whether it is new.
  pub fn see(&self, window: &str, found: Option<Found>, finder: &Controller) -> Option<(Shown, bool)> {
    let mut state = self.state();
    let Some(found) = found else {
      state.held.remove(window);
      return None;
    };
    state.spent.retain(|(.., at)| at.elapsed() < SPENT);
    let spent = state.spent.iter().any(|(on, page, _)| on == window && page == address(&found.page));
    let held = state.held.get(window).filter(|held| held.page == found.page);
    let fresh = held.is_none();
    let pressed = held.and_then(|held| held.pressed);
    let stage = match found.kind {
      Kind::Puzzle => Stage::Person,
      // Being pressed, or pressed a moment ago and still verifying.
      Kind::Box
        if held.is_some_and(|held| held.shown.state == Stage::Pressed)
          && pressed.is_none_or(|at| at.elapsed() < VERIFIES) =>
      {
        Stage::Pressed
      }
      Kind::Box if spent => Stage::Person,
      Kind::Box => Stage::Waiting,
    };
    let seen = held.map(|held| held.seen);
    let id = match held {
      Some(held) => held.shown.id.clone(),
      None => {
        state.count += 1;
        format!("check-{}", state.count)
      }
    };
    let shown = Shown {
      id,
      state: stage,
      rect: found.rect,
    };
    let held = Held {
      window: window.to_owned(),
      shown: shown.clone(),
      finder: finder.clone(),
      page: found.page,
      seen: seen.unwrap_or_else(Instant::now),
      pressed,
    };
    state.held.insert(window.to_owned(), held);
    Some((shown, fresh))
  }

  /// Bring the check held on `window` up to a read nobody asked for. A check of another page is dropped rather
  /// than held, so that the next caller to meet it brings it before the person.
  pub fn refresh(&self, window: &str, found: Option<Found>) {
    let held = self.state().held.get(window).map(|held| (held.page.clone(), held.finder.clone()));
    match (held, found) {
      (Some((page, finder)), Some(found)) if found.page == page => {
        self.see(window, Some(found), &finder);
      }
      _ => self.close(window),
    }
  }

  /// The check held on the window.
  pub fn on(&self, window: &str) -> Option<Shown> {
    self.state().held.get(window).map(|held| held.shown.clone())
  }

  pub fn get(&self, id: &str) -> Option<Held> {
    self.state().held.values().find(|held| held.shown.id == id).cloned()
  }

  pub fn all(&self) -> Vec<Held> {
    let mut all: Vec<Held> = self.state().held.values().cloned().collect();
    all.sort_by(|a, b| a.shown.id.cmp(&b.shown.id));
    all
  }

  /// Forget the check of a window that closed.
  pub fn close(&self, window: &str) {
    self.state().held.remove(window);
  }

  /// Take the yes the person gave in the message `message`, sent `ago`, for the check `id`: the window it is on.
  /// A message answers one check, and only one that was shown before it was sent.
  pub fn said(&self, id: &str, message: &str, ago: Duration) -> Result<String, Refusal> {
    let mut state = self.state();
    let held = state.held.values().find(|held| held.shown.id == id);
    let Some((window, seen, stage)) = held.map(|held| (held.window.clone(), held.seen, held.shown.state))
    else {
      return Err(Refusal::coded(Code::Stale, format!("No check {id} stands now.")));
    };
    if stage != Stage::Waiting {
      return Err(refusal(stage));
    }
    if ago >= seen.elapsed() {
      let message = "That message was sent before this check was shown, so it is no yes to it.";
      return Err(Refusal::coded(Code::HumanCheck, message));
    }
    if !state.used.insert(message.to_owned()) {
      let message = "That message already answered a check; one yes is for one check.";
      return Err(Refusal::coded(Code::HumanCheck, message));
    }
    Ok(window)
  }

  /// Give the yes of `message` back, where nothing was pressed on it.
  pub fn unsaid(&self, message: &str) {
    self.state().used.remove(message);
  }

  /// Start the one press a yes gives: the box's place. Nothing else starts one for this check meanwhile.
  pub fn press(&self, id: &str) -> Result<(Rect, Pressing<'_>), Refusal> {
    let mut state = self.state();
    let Some(held) = state.held.values_mut().find(|held| held.shown.id == id) else {
      return Err(Refusal::coded(
        Code::Stale,
        "The page or its check changed, so the yes no longer holds.",
      ));
    };
    if held.shown.state != Stage::Waiting {
      return Err(refusal(held.shown.state));
    }
    held.shown.state = Stage::Pressed;
    held.pressed = None;
    let rect = held.shown.rect;
    let pressing = Pressing {
      checks: self,
      window: held.window.clone(),
      id: held.shown.id.clone(),
      page: address(&held.page).to_owned(),
      pressed: true,
    };
    // Counted before the click: the box may be gone, or another page shown, by the time it ends.
    let spent = (pressing.window.clone(), pressing.page.clone(), Instant::now());
    state.spent.push(spent);
    Ok((rect, pressing))
  }

  fn done(&self, press: &Pressing<'_>) {
    let mut state = self.state();
    if !press.pressed {
      state.spent.retain(|(on, page, _)| *on != press.window || *page != press.page);
    }
    let Some(held) = state.held.get_mut(&press.window).filter(|held| held.shown.id == press.id) else {
      return;
    };
    if press.pressed {
      held.pressed = Some(Instant::now());
    } else {
      held.shown.state = Stage::Waiting;
    }
  }
}

/// A press under way. One dropped unfinished, cut or left by its caller, may have reached the box, so it counts
/// as made.
pub struct Pressing<'a> {
  checks: &'a Checks,
  window: String,
  id: String,
  page: String,
  pressed: bool,
}

impl Pressing<'_> {
  /// The press was refused before it reached the box: the check waits for another yes.
  pub fn refused(mut self) {
    self.pressed = false;
  }
}

impl Drop for Pressing<'_> {
  fn drop(&mut self) {
    self.checks.done(self);
  }
}

#[cfg(test)]
mod tests {
  use serde_json::json;

  use super::*;
  use crate::wire::Role;

  fn row(role: &str, label: &str) -> Value {
    json!({ "role": role, "label": label, "in_web_content": true,
      "frame": { "x": 110, "y": 220, "w": 30, "h": 30 } })
  }

  fn found(rows: &[Value]) -> Option<Kind> {
    find(&json!({ "elements": rows }), [100, 200]).map(|found| found.kind)
  }

  #[test]
  fn a_check_is_a_web_pages_unticked_box_or_its_puzzle() {
    assert_eq!(found(&[row("CheckBox", "Verify you are human")]), Some(Kind::Box));
    let framed = [
      row("Document", "Widget containing a Cloudflare security challenge"),
      row("CheckBox", ""),
    ];
    assert_eq!(found(&framed), Some(Kind::Box));
    let asks = row("Text", "Select all images with buses");
    let frame = row("Document", "recaptcha challenge expires in two minutes");
    assert_eq!(found(&[frame, asks.clone()]), Some(Kind::Puzzle));
    // A gallery's own button of those words is no puzzle.
    assert_eq!(found(&[asks]), None);
    let mut ticked = row("CheckBox", "I'm not a robot");
    ticked["checked"] = json!(true);
    let mut app = row("CheckBox", "I am human");
    app["in_web_content"] = json!(false);
    assert_eq!(found(&[ticked, app, row("CheckBox", "Remember me")]), None);
  }

  fn check(page: &str) -> Option<Found> {
    Some(Found {
      page: page.into(),
      rect: [1, 2, 3, 4],
      kind: Kind::Box,
    })
  }

  fn finder() -> Controller {
    Controller {
      key: "a".into(),
      label: "A".into(),
      role: Role::Supervisor,
    }
  }

  #[tokio::test(start_paused = true)]
  async fn one_yes_presses_one_page_once_and_a_check_that_comes_back_is_the_persons() {
    let checks = Checks::default();
    let (shown, fresh) = checks.see("w", check("page"), &finder()).unwrap();
    assert!(fresh && shown.state == Stage::Waiting);
    let second = Duration::from_secs(1);
    // Said before the check was shown, it is no yes to it.
    assert!(checks.said(&shown.id, "1", second).is_err());
    tokio::time::sleep(2 * second).await;
    assert_eq!(checks.said(&shown.id, "2", second).unwrap(), "w");
    assert!(checks.said(&shown.id, "2", second).is_err());

    let (_, pressing) = checks.press(&shown.id).unwrap();
    assert!(checks.press(&shown.id).is_err());
    drop(pressing);
    let stage = |page| checks.see("w", check(page), &finder()).unwrap().0.state;
    assert_eq!(stage("page"), Stage::Pressed);
    tokio::time::sleep(VERIFIES).await;
    assert_eq!(stage("page"), Stage::Person);
    // Gone and back on the same page, it still takes no yes.
    assert!(checks.see("w", None, &finder()).is_none());
    assert_eq!(stage("page"), Stage::Person);
    // Another page's check is another one, and the old yes and id are void for it.
    let (other, fresh) = checks.see("w", check("other"), &finder()).unwrap();
    assert!(fresh && other.state == Stage::Waiting && other.id != shown.id);
    assert!(checks.press(&shown.id).is_err());

    // A box gone while it is pressed and back again is the person's, however its query reads.
    let (shown, _) = checks.see("v", check("form?try=1"), &finder()).unwrap();
    let (_, pressing) = checks.press(&shown.id).unwrap();
    assert!(checks.see("v", None, &finder()).is_none());
    drop(pressing);
    let back = checks.see("v", check("form?try=2"), &finder()).unwrap().0;
    assert_eq!(back.state, Stage::Person);
  }
}
