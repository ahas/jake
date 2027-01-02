// The PC on Windows: windows from Win32, controls and starting programs from the engine, pictures from Windows
// Graphics Capture.

mod borrow;
mod browser;
mod capture;
mod engine;
mod exclusive;
mod folder;
mod hand;
mod host;
mod input;
mod live;
mod overlay;
mod panel;
pub mod pipe;
mod press;
mod release;
mod resident;
mod screen;
pub(crate) mod session;
mod sessions;
mod shell;
mod text;
mod tray;
mod wheel;
#[allow(clippy::module_inception)]
mod windows;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep, timeout};
use url::Url;

pub use engine::engine_process;
pub use folder::shared_folder;
pub use host::relay_main;
pub use resident::engine_main;

use crate::changes::{Desk, Feed, Kept, Watch, effect};
use crate::check;
use crate::controls::{address_bar, bare, elements, pressable, web_document};
use crate::input::{
  NOTCHES_MOST, Place, Pressable, Turn, Way, pointer_call, sent, turns, unperformed, way, within, xaml,
};
use crate::open::{self, Candidate, Launch};
use crate::panel::{Order, Standing};
use crate::platform::{
  Contents, Cursors, Desktop, Effect, Hands, Monitor, Opened, Person, Pictures, Reading, Refusal, Screen,
  Sent, Unperformed,
};
use crate::tabs;
use crate::wire::{Button, Code, Controller, Element, Input, Rect, Spot, Target, Window};

/// How long a program just started is given to show its window.
const WINDOW_MOST: Duration = Duration::from_secs(15);
/// How long a browser handed an address is watched for the window that takes it.
const TAB_MOST: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(200);
/// How often the windows are looked at while an input's effect is waited for.
const DESK_POLL: Duration = Duration::from_millis(100);
/// How long a minimized window is given to come back.
const RESTORE_MOST: Duration = Duration::from_secs(2);
/// How long a cursor's move and the borrowing notice are waited for.
const DRAWN_MOST: Duration = Duration::from_secs(1);
/// How often the borrowing notice is looked at while it stands.
const NOTICE_POLL: Duration = Duration::from_millis(200);
/// The key of the engine that reads a window to judge it: the app's own, so no controller's controls are
/// numbered anew. No controller's key holds a NUL.
const JUDGE: &str = "\0judge";
/// The host of packaged apps' windows, which only their titles tell apart.
const FRAME_HOST: &str = "ApplicationFrameHost.exe";

// What the engine answered of a window, with the engine's generation.
type Read = (u64, Value);

#[derive(Default)]
pub struct Windows {
  engines: Arc<engine::Engines>,
  streams: capture::Streams,
  browsers: browser::Browsers,
  screen: screen::Screen,
  fronts: borrow::Fronts,
  /// The button each controller's held stroke left down.
  held: Mutex<HashMap<String, hand::Pressed>>,
  /// The last read of a window by each controller, keyed by the two, reused while the window looks as it did.
  kept: Mutex<HashMap<(String, String), Kept<Read>>>,
  /// The window and controls each controller was last answered: an input names a control by its id.
  read: Mutex<HashMap<String, (String, Vec<Element>)>>,
  /// The element each controller clicked last, by window.
  focus: Mutex<HashMap<String, (String, u64, String)>>,
  /// The place of each controller's last left click, by window: where its text goes.
  pointed: Mutex<HashMap<String, (String, [i32; 2])>>,
  notes: Mutex<HashMap<String, Vec<String>>>,
  /// The controllers and windows where an input moved the person's cursor.
  strayed: Mutex<HashSet<(String, String)>>,
}

fn locked<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
  held.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Windows {
  /// A PC with no desktop app: its screen carries the notification icon the app's tray would.
  pub fn with_tray(mut self) -> Self {
    self.screen.carry_tray();
    self
  }

  fn note(&self, controller: &str, note: &str) {
    let mut notes = locked(&self.notes);
    let notes = notes.entry(controller.to_owned()).or_default();
    if !notes.iter().any(|one| one == note) {
      notes.push(note.to_owned());
    }
  }

  fn forget(&self, controller: &str) {
    locked(&self.held).remove(controller);
    self.engines.stop(controller);
    self.streams.forget(controller);
    // The judge's reads go too, so none is left behind for a window nobody works any more.
    locked(&self.kept).retain(|(by, _), _| by != controller && by != JUDGE);
    locked(&self.read).remove(controller);
    locked(&self.focus).remove(controller);
    locked(&self.pointed).remove(controller);
    locked(&self.notes).remove(controller);
  }

  // Run an input that goes in from behind, the person's cursor left where their hand has it, and give the
  // window time to take it.
  async fn keeping<T, E>(
    &self,
    controller: &str,
    open: &windows::Open,
    act: impl Future<Output = Result<T, E>>,
  ) -> Result<T, E> {
    // Owed ahead of the input, so one cancelled part way leaves nothing unowed.
    let (had, popups) = (self.fronts.had(), windows::popups(open.hwnd));
    let program = windows::program_path(open.hwnd);
    self.fronts.owe(controller, had, open.hwnd, program, Some(popups));
    let kept = borrow::PointerKept::begin();
    let done = act.await;
    let mut moved = kept.put_back();
    if done.is_ok() {
      input::taken(open.hwnd).await;
      moved |= kept.put_back();
    }
    if moved {
      locked(&self.strayed).insert((controller.to_owned(), open.window.id.clone()));
      self.note(
        controller,
        "An input moved the person's cursor; it was put back where their hand had it.",
      );
    }
    done
  }

  // The way a pointer input goes into the window from behind.
  fn way(&self, controller: &str, open: &windows::Open, input: &Input) -> Option<Way> {
    let control = match (input, locked(&self.read).get(controller)) {
      (Input::Click { at, .. }, Some((window, read))) if *window == open.window.id => pressable(read, at),
      _ => None,
    };
    let strayed = locked(&self.strayed).contains(&(controller.to_owned(), open.window.id.clone()));
    way(input, engine::surface(open.hwnd), control, strayed)
  }

  // The window's feed; the program's own drawings are kept out of a picture of the monitor under it.
  async fn feed(&self, window: &str, hwnd: u64) -> Result<Arc<Feed>, Refusal> {
    self.streams.feed(window, hwnd, || self.screen.unseen()).await
  }

  /// The window's current tab over the debugging protocol, noting where the person has that off.
  async fn tab(&self, controller: &str, window: &windows::Open) -> Result<Option<browser::Tab>, Refusal> {
    if !browser::debuggable(&window.window.program) {
      return Ok(None);
    }
    let tab = self.browsers.current(&self.engines, window).await?;
    if tab.is_none() {
      self.note(
        controller,
        "Remote debugging is off in this browser, so its tabs are worked from outside. The person turns it on at \
         chrome://inspect/#remote-debugging.",
      );
    }
    Ok(tab)
  }

  // The tab the tool opened in the window before, where it is still on screen as the tool left it: the only tab
  // that may be closed once another takes its place.
  async fn own_shown(&self, controller: &str, window: &str) -> Option<String> {
    let opened = self.browsers.opened(window)?;
    let (_, state) = self.state(controller, window).await.ok()?;
    tabs::still_shown(&state, &opened).then_some(opened.name)
  }

  // The tab now shown is one the tool opened on `address`; the one named `before` is closed.
  async fn retire(&self, controller: &str, window: &str, before: Option<String>, address: &Url) {
    let Ok((generation, state)) = self.state(controller, window).await else {
      return;
    };
    let Some(name) = tabs::shown(&state) else {
      return;
    };
    let address = address.to_string();
    self.browsers.remember(window, tabs::Opened { name, address });
    let (Some(before), Ok((hwnd, pid))) = (before, windows::parse(window)) else {
      return;
    };
    let Some(button) = tabs::close_button(&state, &before) else {
      return;
    };
    let Some(token) = button["element_token"].as_str() else {
      return;
    };
    let middle = |from: &str, side: &str| {
      let frame = &button["frame"];
      Some((frame[from].as_f64()? + frame[side].as_f64()? / 2.0).round() as i32)
    };
    if let (Some(x), Some(y)) = (middle("x", "w"), middle("y", "h")) {
      self.glide(controller, [x, y], true).await;
    }
    let args = json!({ "pid": pid, "window_id": hwnd, "element_token": token });
    if self.engines.call(controller, "click", args, Some(generation)).await.is_err() {
      self.note(controller, "The tab the tool opened before could not be closed and stays open.");
    }
  }

  // The places of a pointer input in the window's picture, held to the window.
  fn places(
    &self,
    controller: &str,
    open: &windows::Open,
    input: &Input,
    foreground: bool,
  ) -> Result<Vec<Place>, Refusal> {
    let (window, read) = locked(&self.read).get(controller).cloned().unwrap_or_default();
    // Without its own window's controls, an input resolves only where it names none.
    if window != open.window.id && input::places(input, &[], false).is_err() {
      let message = "That control was read in another window; look at this one first.";
      return Err(Refusal::coded(Code::Stale, message));
    }
    // LibreOffice's controls are clicked by moving the person's cursor, so it is given places alone.
    let tokens = !windows::class(open.hwnd).starts_with("SAL");
    let places = input::places(input, &read, tokens)?;
    // The real mouse would press whatever stands outside the window.
    let [left, top, right, bottom] = windows::bounds(open.hwnd);
    // A control the engine acts on by name may stand scrolled out of the window; a wheel goes to a pixel.
    let wheel = matches!(input, Input::Wheel { .. });
    let pointed = places.iter().filter(|place| place.token.is_none() || foreground || wheel);
    within(pointed.map(|place| place.at), [right - left, bottom - top])?;
    Ok(places)
  }

  // Take the cursor to a wheel's place, ahead of either way of turning it: that place on the screen.
  async fn aim(&self, controller: &str, open: &windows::Open, input: &Input) -> Result<[i32; 2], Refusal> {
    let places = self.places(controller, open, input, false)?;
    let (Some(place), Input::Wheel { dx, dy, .. }) = (places.first(), input) else {
      return Err(Refusal::plain("A wheel turns at one place."));
    };
    locked(&self.focus).remove(controller);
    locked(&self.pointed).remove(controller);
    self.note_capped(controller, [*dx, *dy]);
    let [left, top, ..] = windows::bounds(open.hwnd);
    let at = [left + place.at[0], top + place.at[1]];
    self.glide(controller, at, true).await;
    Ok(at)
  }

  fn note_capped(&self, controller: &str, [dx, dy]: [i32; 2]) {
    if turns(dx, dy).1 {
      let note = format!("A wheel turns at most {NOTCHES_MOST} notches at once; the rest was not turned.");
      self.note(controller, &note);
    }
  }

  // Post the wheel to the window where it takes a posted one: whether it was posted.
  fn posted(&self, hwnd: u64, at: [i32; 2], turned: &[Turn]) -> Result<bool, Refusal> {
    let child = wheel::innermost(hwnd, at);
    let dropped = [hwnd, child].iter().any(|one| xaml(&windows::class(*one)))
      || engine::wpf(hwnd)
      || hidden_browser(hwnd, windows::desk(hwnd).1);
    if !dropped {
      wheel::post(child, at, turned)?;
    }
    Ok(!dropped)
  }

  // Post a wheel to the window at its place.
  async fn turn(&self, controller: &str, open: &windows::Open, input: &Input) -> Result<Sent, Unperformed> {
    let at = self.aim(controller, open, input).await.map_err(Unperformed::Refused)?;
    let Input::Wheel { dx, dy, .. } = input else {
      return Ok(Sent::Posted);
    };
    match self.posted(open.hwnd, at, &turns(*dx, *dy).0).map_err(Unperformed::Refused)? {
      true => Ok(Sent::Posted),
      false => Err(Unperformed::NeedsRealInput),
    }
  }

  // Carry a click, a drag or a move out as the engine's call, in the delivery `mode` names.
  async fn point(
    &self,
    controller: &str,
    open: &windows::Open,
    input: &Input,
    mode: &str,
  ) -> Result<Sent, Unperformed> {
    let foreground = mode == "foreground";
    let places = self.places(controller, open, input, foreground).map_err(Unperformed::Refused)?;
    // The real mouse goes as the driver sends it; from behind, nothing is sent that the driver would pen.
    let way = match foreground {
      true => Way::Driver,
      false => self.way(controller, open, input).ok_or(Unperformed::NeedsRealInput)?,
    };
    let [left, top, right, bottom] = windows::bounds(open.hwnd);
    let tokens = places.iter().any(|place| place.token.is_some());
    // A control is asked of the engine that read it, and of no other.
    let generation = match input {
      Input::Click {
        at: Spot::Control(id),
        ..
      } if tokens => {
        input::parts(id).filter(|(_, token)| token.is_some()).map(|(generation, _)| generation)
      }
      _ => None,
    };
    locked(&self.focus).remove(controller);
    locked(&self.pointed).remove(controller);
    let shown = |[x, y]: [i32; 2]| [(left + x).clamp(left, right), (top + y).clamp(top, bottom)];
    let on_screen: Vec<[i32; 2]> = places.iter().map(|place| shown(place.at)).collect();
    if let Some(first) = on_screen.first() {
      let press = !matches!(input, Input::Move { .. });
      self.glide(controller, *first, press).await;
    }
    if let (Input::Drag { .. }, Some(to)) = (input, on_screen.get(1)) {
      // The cursor travels while the engine drags.
      let (key, at) = (controller.to_owned(), *to);
      self.screen.send(screen::Command::Glide {
        key,
        at,
        press: false,
        done: None,
      });
    }
    let filling = foreground && windows::fills(open.hwnd);
    let by = match (way, input) {
      (_, Input::Click { button, count, .. }) if filling => {
        input::uncover(open.hwnd, places[0].at).map_err(Unperformed::Refused)?;
        hand::move_to(on_screen[0]);
        hand::click(*button, *count, true).await;
        Sent::Posted
      }
      (_, Input::Drag { .. }) if filling => {
        input::uncover(open.hwnd, places[0].at).map_err(Unperformed::Refused)?;
        hand::drag(&on_screen).await;
        Sent::Posted
      }
      (Way::Message, Input::Click { button, count, .. }) => {
        // A control may stand scrolled out of the window, where a message would press its edge.
        let size = [right - left, bottom - top];
        within(places.iter().map(|place| place.at), size).map_err(Unperformed::Refused)?;
        let posted = self.engines.post(controller, open.hwnd, on_screen[0], *button, *count);
        posted.await.map_err(unperformed)?;
        Sent::Posted
      }
      (
        Way::Press(Pressable {
          rect: [x, y, width, height],
          role,
        }),
        _,
      ) => {
        let at = [left + x, top + y, width, height];
        let pressed = self.engines.press(controller, open.hwnd, at, role);
        pressed.await.map_err(unperformed)?;
        Sent::Acted
      }
      _ => self.drive(controller, open, input, mode, &places, generation).await?,
    };
    if let (
      Input::Click {
        button: Button::Left,
        ..
      },
      Some(place),
    ) = (input, places.first())
    {
      let pointed = (open.window.id.clone(), place.at);
      locked(&self.pointed).insert(controller.to_owned(), pointed);
    }
    if let Some((generation, token)) = input::clicked(input) {
      let focus = (open.window.id.clone(), generation, token);
      locked(&self.focus).insert(controller.to_owned(), focus);
    }
    Ok(by)
  }

  // Carry a click or a drag out as the driver's own tool.
  async fn drive(
    &self,
    controller: &str,
    open: &windows::Open,
    input: &Input,
    mode: &str,
    places: &[Place],
    generation: Option<u64>,
  ) -> Result<Sent, Unperformed> {
    let [left, top, ..] = windows::bounds(open.hwnd);
    // The engine counts a place from the window's frame, which the picture of a monitor need not begin at.
    let [frame_left, frame_top, ..] = windows::frame(open.hwnd);
    let framed: Vec<Place> = places
      .iter()
      .map(|place| Place {
        at: [place.at[0] + left - frame_left, place.at[1] + top - frame_top],
        token: place.token.clone(),
      })
      .collect();
    let mut target = input::named(open);
    target.insert("delivery_mode".to_owned(), json!(mode));
    let mut dragging = matches!(input, Input::Drag { .. }).then(|| input::Dragging::new(open.hwnd));
    let mut by = Sent::Posted;
    if let Some((tool, args)) = pointer_call(input, &target, &framed) {
      let args = Value::Object(args);
      let mut done =
        self.engines.call(controller, tool, args.clone(), generation).await.map_err(unperformed);
      // Only an input that must be seen is refused for being covered: then the window is raised, once.
      let covered =
        matches!(&done, Err(Unperformed::Refused(refusal)) if refusal.code == Some(Code::Covered));
      if let Some(first) = places.first().filter(|_| covered) {
        input::uncover(open.hwnd, first.at).map_err(Unperformed::Refused)?;
        done = self.engines.call(controller, tool, args, generation).await.map_err(unperformed);
      }
      by = sent(done?.1["path"].as_str());
    }
    if let Some(dragging) = &mut dragging {
      dragging.done = true;
    }
    Ok(by)
  }

  // The real mouse held along the points, none of which lies outside the window.
  async fn stroke(&self, controller: &str, open: &windows::Open, input: &Input) -> Result<(), Unperformed> {
    let places = self.places(controller, open, input, true).map_err(Unperformed::Refused)?;
    let [left, top, ..] = windows::bounds(open.hwnd);
    locked(&self.focus).remove(controller);
    locked(&self.pointed).remove(controller);
    let points: Vec<[i32; 2]> =
      places.iter().map(|place| [left + place.at[0], top + place.at[1]]).collect();
    let (Some(first), Some(last)) = (places.first(), points.last()) else {
      return Ok(());
    };
    self.glide(controller, points[0], true).await;
    input::uncover(open.hwnd, first.at).map_err(Unperformed::Refused)?;
    hand::stroke(&points).await;
    self.glide(controller, *last, false).await;
    Ok(())
  }

  // The real wheel, turned over its place in the window.
  async fn roll_real(
    &self,
    controller: &str,
    open: &windows::Open,
    input: &Input,
  ) -> Result<(), Unperformed> {
    let at = self.aim(controller, open, input).await.map_err(Unperformed::Refused)?;
    let Input::Wheel { dx, dy, .. } = input else {
      return Ok(());
    };
    let [left, top, ..] = windows::bounds(open.hwnd);
    input::uncover(open.hwnd, [at[0] - left, at[1] - top]).map_err(Unperformed::Refused)?;
    hand::move_to(at);
    hand::wheel(&turns(*dx, *dy).0).await;
    Ok(())
  }

  // The cursor gets there before anything is done there; a cursor that cannot be drawn holds nothing up.
  async fn glide(&self, controller: &str, at: [i32; 2], press: bool) {
    let (done, arrived) = oneshot::channel();
    self.screen.send(screen::Command::Glide {
      key: controller.to_owned(),
      at,
      press,
      done: Some(done),
    });
    let _ = timeout(DRAWN_MOST, arrived).await;
  }

  // What was read of a window holds no longer once something is done to it.
  fn drop_kept(&self, window: &str) {
    locked(&self.kept).retain(|(_, of), _| of != window);
  }

  // A read of the window that still holds, by `controller` or, where none is named, by any.
  fn held(&self, controller: Option<&str>, window: &str, hwnd: u64, feed: &Feed) -> Option<Read> {
    if windows::minimized(hwnd) {
      return None;
    }
    let picture = feed.current()?;
    let bounds = windows::bounds(hwnd);
    // A window the list does not name is taken as covered: its picture may stand still.
    let covered = windows::list().map_or(true, |open| {
      open.iter().find(|one| one.window.id == window).is_none_or(|one| one.window.covered)
    });
    locked(&self.kept)
      .iter()
      .filter(|((by, of), _)| of == window && controller.is_none_or(|controller| by == controller))
      .find(|(_, kept)| kept.holds(&picture, bounds, covered))
      .map(|(_, kept)| kept.read.clone())
  }

  // The window read anew, and kept where its picture stood behind the read.
  async fn read_beside(
    &self,
    controller: &str,
    window: &str,
    hwnd: u64,
    feed: Option<&Feed>,
  ) -> Result<Read, Refusal> {
    let picture = feed.filter(|_| !windows::minimized(hwnd)).and_then(Feed::current);
    let bounds = windows::bounds(hwnd);
    let at = Instant::now();
    let read = self.state(controller, window).await?;
    // A read that does not tell the window's controls is not held to.
    if let Some(picture) = picture.filter(|_| bare(&read.1, windows::inside(hwnd)).is_some()) {
      let kept = Kept::new(read.clone(), picture, bounds, web(hwnd, &read.1), at);
      locked(&self.kept).insert((controller.to_owned(), window.to_owned()), kept);
    }
    Ok(read)
  }

  async fn state(&self, controller: &str, window: &str) -> Result<(u64, Value), Refusal> {
    let (hwnd, pid) = windows::parse(window)?;
    // The engine numbers the controls anew, so what it read of this window before is gone.
    locked(&self.kept).remove(&(controller.to_owned(), window.to_owned()));
    let args = json!({
      "pid": pid,
      "window_id": hwnd,
      "include_screenshot": false,
      // Cua's default, 250, cuts an ordinary page short.
      "max_elements": 1000,
      "tree_format": "elements",
    });
    Ok(self.engines.call(controller, "get_window_state", args, None).await?)
  }

  async fn candidate(&self, controller: &str, open: windows::Open, addressed: bool) -> Candidate {
    let windows::Open {
      window,
      description,
      ..
    } = open;
    let address = if addressed && !window.minimized && open::is_browser(&window.program) {
      // A browser that cannot be read is still one to hand the address to.
      self.address(controller, &window.id).await
    } else {
      None
    };
    let title = (window.program == FRAME_HOST).then_some(window.title);
    Candidate {
      window: window.id,
      names: [Some(window.program), description, title].into_iter().flatten().collect(),
      address,
    }
  }

  async fn address(&self, controller: &str, window: &str) -> Option<String> {
    self.state(controller, window).await.ok().and_then(|(_, state)| address_bar(&state))
  }

  async fn shows(&self, controller: &str, window: &str, wanted: &Url) -> bool {
    self
      .address(controller, window)
      .await
      .is_some_and(|shown| open::on_site(&shown, wanted))
  }
}

// What a read of the window tells an input's judgement.
fn judged(hwnd: u64, state: &Value) -> Option<Reading> {
  let [left, top, ..] = windows::bounds(hwnd);
  let check = check::find(state, [left, top]);
  let bare = bare(state, windows::inside(hwnd));
  // A read that tells of neither is none: it says nothing about a check held before.
  (bare.is_some() || check.is_some()).then(|| Reading {
    bare: bare.unwrap_or(false),
    web: web(hwnd, state),
    check,
  })
}

// A browser's window behind another, which may stop drawing and drops a posted wheel.
fn hidden_browser(hwnd: u64, covered: bool) -> bool {
  let program = windows::program_path(hwnd);
  let program = program.rsplit('\\').next().unwrap_or_default();
  covered && (open::is_browser(program) || windows::holds_browser(hwnd))
}

// Whether the window shows a web page or may: what it reads of one, its program, or a browser's window within it.
fn web(hwnd: u64, state: &Value) -> bool {
  let program = windows::program_path(hwnd);
  let program = program.rsplit('\\').next().unwrap_or_default();
  web_document(state) || open::is_browser(program) || windows::holds_browser(hwnd)
}

struct Launcher<'a> {
  platform: &'a Windows,
  controller: &'a str,
  /// What the person had in front ahead of the launch.
  had: borrow::Had,
}

impl Launcher<'_> {
  async fn launch(&self, args: Value) -> Result<Value, Refusal> {
    let (_, answer) = self.platform.engines.call(self.controller, "launch_app", args, None).await?;
    Ok(answer)
  }
}

impl Launch for Launcher<'_> {
  async fn start(&self, target: &Target) -> Result<Opened, Refusal> {
    let before: Vec<String> = windows::list()?.into_iter().map(|open| open.window.id).collect();
    let (args, url) = match target {
      Target::Program(name) => (json!({ "name": name }), None),
      Target::Address(address) => {
        let url = open::web_address(address)?;
        (json!({ "urls": [url.as_str()] }), Some(url))
      }
    };
    let answer = self.launch(args).await?;
    let pid = answer["pid"].as_u64();
    let named: Vec<u64> = answer["windows"]
      .as_array()
      .into_iter()
      .flatten()
      .filter_map(|window| window["window_id"].as_u64())
      .collect();
    // Owed from the launch's answer on: a slow start shows its window after the wait for it is given up.
    let window = named.first().copied().unwrap_or(0);
    let program = pid.and_then(|pid| u32::try_from(pid).ok()).map(windows::path_of).unwrap_or_default();
    self.platform.fronts.owe(self.controller, self.had, window, program, None);
    let deadline = Instant::now() + WINDOW_MOST;
    while Instant::now() < deadline {
      let open = windows::list()?;
      // The window the system names or one of the process started, else a new one that answers the target: the
      // person may open windows of their own meanwhile.
      let own = |one: &&windows::Open| {
        named.contains(&one.hwnd) || (!before.contains(&one.window.id) && pid == Some(u64::from(one.pid)))
      };
      let mut found = open.iter().find(own).map(|one| one.window.id.clone());
      if found.is_none() {
        for one in open.into_iter().filter(|one| !before.contains(&one.window.id)) {
          let id = one.window.id.clone();
          let fits = match &url {
            Some(url) => {
              open::is_browser(&one.window.program) && self.platform.shows(self.controller, &id, url).await
            }
            None => {
              let candidate = self.platform.candidate(self.controller, one, false).await;
              open::find(target, None, &[candidate])?.is_some()
            }
          };
          if fits {
            found = Some(id);
            break;
          }
        }
      }
      if let Some(window) = found {
        return Ok(Opened {
          window,
          tab: url.map(String::from),
        });
      }
      sleep(POLL).await;
    }
    Err(Refusal::plain("It was started and no window of it was seen. Look at the window list."))
  }

  async fn show(&self, window: &str, address: &Url) -> Result<String, Refusal> {
    let open = windows::list()?;
    let Some(browser) = open.iter().find(|one| one.window.id == window) else {
      return Err(Refusal::plain("The browser window closed."));
    };
    if let Some(tab) = self.platform.tab(self.controller, browser).await? {
      let params = json!({ "url": address.as_str() });
      self
        .platform
        .browsers
        .send(&self.platform.engines, &tab, "Page.navigate", params)
        .await?;
      return Ok(window.to_owned());
    }
    let before = self.platform.own_shown(self.controller, window).await;
    let titles: HashMap<&str, &str> =
      open.iter().map(|one| (one.window.id.as_str(), one.window.title.as_str())).collect();
    if browser.through_shell {
      let handed = shell::hand(browser.path.clone(), open::argument(address)).await;
      handed.map_err(|why| {
        Refusal::plain(format!("The desktop shell (Explorer) did not hand the address over: {why}."))
      })?;
    } else {
      let args = json!({ "path": browser.path, "additional_arguments": [address.as_str()] });
      self.launch(args).await?;
    }
    // The browser chooses which of its windows takes the address: one that is new or whose title changes, and
    // whose address bar then reads the site.
    let deadline = Instant::now() + TAB_MOST;
    while Instant::now() < deadline {
      sleep(POLL).await;
      let changed = windows::list()?.into_iter().filter(|one| {
        one.path == browser.path
          && titles.get(one.window.id.as_str()).is_none_or(|title| *title != one.window.title)
      });
      for one in changed {
        if self.platform.shows(self.controller, &one.window.id, address).await {
          // Only a tab of the window the address landed in is closed.
          let before = before.filter(|_| one.window.id == window);
          self.platform.retire(self.controller, &one.window.id, before, address).await;
          return Ok(one.window.id);
        }
      }
    }
    let message =
      "The address was handed to the browser and no window was seen showing it. Look at its windows.";
    Err(Refusal::plain(message))
  }

  async fn restore(&self, window: &str) -> Result<(), Refusal> {
    restore(window).await
  }
}

// Bring a minimized window back and give it its moment to come.
async fn restore(window: &str) -> Result<(), Refusal> {
  let (hwnd, _) = windows::parse(window)?;
  if !windows::minimized(hwnd) {
    return Ok(());
  }
  windows::restore(hwnd);
  let deadline = Instant::now() + RESTORE_MOST;
  while windows::minimized(hwnd) && Instant::now() < deadline {
    sleep(POLL).await;
  }
  Ok(())
}

impl Desktop for Windows {
  fn fills(&self, window: &str) -> bool {
    windows::parse(window).is_ok_and(|(hwnd, _)| windows::fills(hwnd))
  }

  async fn reading(&self, window: &str) -> Option<Reading> {
    let (hwnd, _) = windows::parse(window).ok()?;
    let feed = self.streams.standing(window);
    let held = feed.as_deref().and_then(|feed| self.held(None, window, hwnd, feed));
    let (_, state) = match held {
      Some(read) => read,
      None => self.read_beside(JUDGE, window, hwnd, feed.as_deref()).await.ok()?,
    };
    judged(hwnd, &state)
  }

  async fn windows(&self) -> Result<Vec<Window>, Refusal> {
    // Every call ends by listing the windows, so the first one has an engine started ahead of its first use.
    self.engines.prepare();
    Ok(windows::list()?.into_iter().map(|open| open.window).collect())
  }

  async fn find(
    &self,
    controller: &str,
    target: &Target,
    last: Option<&Opened>,
  ) -> Result<Option<Opened>, Refusal> {
    let addressed = matches!(target, Target::Address(_));
    let mut candidates = Vec::new();
    for open in windows::list()? {
      candidates.push(self.candidate(controller, open, addressed).await);
    }
    open::find(target, last, &candidates)
  }

  async fn open(
    &self,
    controller: &str,
    target: &Target,
    found: Option<&Opened>,
  ) -> Result<Opened, Refusal> {
    let launcher = Launcher {
      platform: self,
      controller,
      had: self.fronts.had(),
    };
    // The window may come forward after it is found, or while it is still waited for.
    let owe = |opened: Option<&Opened>| {
      if let Some(Ok((hwnd, _))) = opened.map(|opened| windows::parse(&opened.window)) {
        let program = windows::program_path(hwnd);
        self.fronts.owe(controller, launcher.had, hwnd, program, None);
      }
    };
    owe(found);
    let opened = open::bring_up(&launcher, target, found).await;
    owe(opened.as_ref().ok());
    locked(&self.kept).clear();
    opened
  }

  async fn contents(&self, controller: &str, window: &str, fresh: bool) -> Result<Contents, Refusal> {
    let (hwnd, _) = windows::parse(window)?;
    let feed = match windows::minimized(hwnd) {
      true => None,
      false => self.feed(window, hwnd).await.ok(),
    };
    if let Some(feed) = &feed {
      feed.first().await;
    }
    let kept = feed.as_deref().filter(|_| !fresh);
    let held = kept.and_then(|feed| self.held(Some(controller), window, hwnd, feed));
    // A window that will not be read, an elevated or a hung one, still has its picture.
    let read = match held {
      Some(read) => Ok(read),
      None => self.read_beside(controller, window, hwnd, feed.as_deref()).await,
    };
    let [left, top, ..] = windows::bounds(hwnd);
    let (controls, reading) = read.map_or_else(
      |_| (Vec::new(), None),
      |(generation, state)| (elements(&state, [left, top], generation), judged(hwnd, &state)),
    );
    locked(&self.read).insert(controller.to_owned(), (window.to_owned(), controls.clone()));
    Ok(Contents { controls, reading })
  }

  fn notes(&self, controller: &str) -> Vec<String> {
    locked(&self.notes).remove(controller).unwrap_or_default()
  }
}

/// A window watched ahead of an input.
pub struct Watched {
  hwnd: u64,
  feed: Arc<Feed>,
  picture: Watch,
  /// None where one place of the picture is watched, which alone then answers.
  desk: Option<Desk>,
  /// A browser's window behind another, which may stop drawing.
  hidden: bool,
}

impl Screen for Windows {
  type Watch = Watched;

  async fn watch(&self, _: &str, window: &str, over: Option<Rect>) -> Option<Watched> {
    let (hwnd, _) = windows::parse(window).ok()?;
    let feed = self.feed(window, hwnd).await.ok()?;
    let picture = feed.watch(over).await?;
    let (desk, covered) = windows::desk(hwnd);
    let desk = over.is_none().then_some(desk);
    Some(Watched {
      hwnd,
      feed,
      picture,
      desk,
      hidden: hidden_browser(hwnd, covered),
    })
  }

  async fn answered(&self, watched: Watched) -> Effect {
    let Watched {
      hwnd,
      feed,
      picture,
      desk,
      hidden,
    } = watched;
    let pictured = feed.answered(&picture);
    tokio::pin!(pictured);
    let Some(desk) = desk else {
      return effect(pictured.await, &Desk::default(), &Desk::default(), hidden);
    };
    loop {
      tokio::select! {
        pictured = &mut pictured => return effect(pictured, &desk, &windows::desk(hwnd).0, hidden),
        () = sleep(DESK_POLL) => {
          if windows::desk(hwnd).0 != desk {
            return Effect::Shown;
          }
        }
      }
    }
  }

  async fn still(&self, window: &str, since: Option<Instant>) -> Result<(), Refusal> {
    windows::refuse_on_secure_desktop()?;
    let (hwnd, _) = windows::parse(window)?;
    if windows::minimized(hwnd) {
      return Ok(());
    }
    self.feed(window, hwnd).await?.still(since).await
  }

  async fn desk(&self, controller: &str, window: &str, beside: bool) -> Result<Monitor, Refusal> {
    self.watched(controller, window, beside).await
  }

  async fn pictures(&self, controller: &str, window: &str, whole: bool) -> Result<Pictures, Refusal> {
    windows::refuse_on_secure_desktop()?;
    let (hwnd, _) = windows::parse(window)?;
    // A minimized window draws nothing; the window list says so.
    if windows::minimized(hwnd) {
      return Ok(Pictures::default());
    }
    self.feed(window, hwnd).await?.pictures(controller, whole).await
  }
}

impl Hands for Windows {
  async fn perform(&self, controller: &str, window: &str, input: &Input) -> Result<Sent, Unperformed> {
    let open = input::target(window).map_err(Unperformed::Refused)?;
    self.drop_kept(window);
    let act = async {
      match input {
        Input::Type { text } => self.enter(controller, &open, text).await.map(|()| Sent::Posted),
        Input::Keys { keys } => {
          locked(&self.focus).remove(controller);
          locked(&self.pointed).remove(controller);
          self.press(controller, &open, keys).await.map(|()| Sent::Posted)
        }
        Input::Stroke { .. } | Input::Release => Err(Unperformed::NeedsRealInput),
        Input::Wheel { .. } => self.turn(controller, &open, input).await,
        _ => self.point(controller, &open, input, "background").await,
      }
    };
    self.keeping(controller, &open, act).await
  }

  async fn scroll(&self, controller: &str, window: &str, input: &Input) -> Result<bool, Refusal> {
    let open = input::target(window)?;
    self.drop_kept(window);
    let at = self.aim(controller, &open, input).await?;
    let Input::Wheel { dx, dy, .. } = input else {
      return Ok(false);
    };
    let rolled = self.engines.roll(controller, open.hwnd, at, [*dx, *dy]);
    Ok(self.keeping(controller, &open, rolled).await?)
  }

  async fn front(&self, controller: &str, window: &str) -> Result<(), Refusal> {
    let open = input::target(window)?;
    self.fronts.bring(controller, open.hwnd, false).await
  }

  async fn lend_front(&self, controller: &str, window: &str) -> Result<(), Refusal> {
    let open = input::target(window)?;
    self.fronts.bring(controller, open.hwnd, true).await
  }

  async fn release_front(&self, controller: &str) {
    self.fronts.release(controller).await;
  }

  async fn settle(&self, controller: &str, again: bool) {
    self.fronts.settle(controller, again).await;
  }

  async fn unminimize(&self, window: &str) -> Result<(), Refusal> {
    // Every other bar is told first, so a window that takes no input is not restored.
    match input::target(window) {
      Err(refusal) if refusal.code == Some(Code::Minimized) => restore(window).await,
      target => target.map(drop),
    }
  }

  async fn back(&self, controller: &str, window: &str) -> Result<(), Refusal> {
    let open = match input::target(window) {
      // A minimized window is behind everything already.
      Err(refusal) if refusal.code == Some(Code::Minimized) => return Ok(()),
      target => target?,
    };
    self.fronts.give_back_from(controller, open.hwnd);
    windows::lower(open.hwnd);
    Ok(())
  }

  async fn borrow(
    &self,
    controller: &str,
    window: &str,
    input: &Input,
    direct: bool,
  ) -> Result<(), Refusal> {
    let open = input::target(window)?;
    self.drop_kept(window);
    // A program can set a hook of its own as it comes to the front.
    borrow::rehook().await?;
    // Dropped last, after the engine that types for it.
    let _lent = borrow::Lent::new(input).returning();
    let done = match input {
      Input::Type { text } => self.type_real(controller, &open, text, direct).await,
      Input::Keys { keys } => self.press_real(controller, &open, keys, direct).await,
      Input::Stroke { .. } => self.stroke(controller, &open, input).await,
      Input::Wheel { .. } => self.roll_real(controller, &open, input).await,
      _ => self.point(controller, &open, input, "foreground").await.map(drop),
    };
    if done.is_ok() {
      input::taken(open.hwnd).await;
    }
    done.map_err(|not| match not {
      Unperformed::Refused(refusal) => refusal,
      Unperformed::NeedsRealInput => {
        Refusal::plain("The real mouse and keyboard did not reach the window.")
      }
    })
  }

  async fn steer(&self, controller: &str, input: &Input) -> Result<(), Refusal> {
    self.hand(controller, input).await
  }

  async fn under(&self, at: [i32; 2]) -> Result<String, Refusal> {
    self.pressed_at(at).await
  }

  async fn halt(&self, controller: &str) {
    self.forget(controller);
  }
}

// The refusal where no monitor can show the person the notice.
fn unnoticed(notice: &str, undone: &str) -> Refusal {
  let message = format!(
    "A program holds the screen to itself or covers the notice {notice}, so it cannot be shown and {undone}. Ask \
     the PC's owner to set that program to a borderless window or window mode, then send this again."
  );
  Refusal::coded(Code::NoticeNotShown, message)
}

impl Cursors for Windows {
  fn join(&self, controller: &Controller, window: &str) {
    let Ok((hwnd, _)) = windows::parse(window) else {
      return;
    };
    self.screen.send(screen::Command::Join {
      key: controller.key.clone(),
      label: controller.label.clone(),
      window: windows::bounds(hwnd),
    });
  }

  async fn present(&self, controller: &Controller, window: &str, at: [i32; 2], stays: bool) {
    let Ok((hwnd, _)) = windows::parse(window) else {
      return;
    };
    if windows::minimized(hwnd) {
      windows::restore(hwnd);
    }
    windows::raise(hwnd);
    self.fronts.excuse(&controller.key);
    self.join(controller, window);
    let [left, top, ..] = windows::bounds(hwnd);
    self.glide(&controller.key, [left + at[0], top + at[1]], false).await;
    if stays {
      let key = controller.key.clone();
      self.screen.send(screen::Command::Stay { key });
    }
  }

  fn leave(&self, controller: &str) {
    self.fronts.give_back(controller);
    let (fronts, by) = (self.fronts.clone(), controller.to_owned());
    tokio::spawn(async move { fronts.settle(&by, false).await });
    self.forget(controller);
    // A watching that ended while its capture started left that one standing.
    self.streams.forget(&live::beside(controller));
    // Kept through a halt, which the controller comes back from.
    locked(&self.strayed).retain(|(by, _)| by != controller);
    if self.screen.started() {
      let key = controller.to_owned();
      self.screen.send(screen::Command::Leave { key });
    }
  }

  // Nothing is borrowed before the person can see that it is.
  async fn borrowing(&self, controller: &Controller, watching: bool) -> Result<(), Refusal> {
    let (shown, on_screen) = oneshot::channel();
    let label = controller.label.clone();
    self.screen.send(screen::Command::Borrowing {
      label,
      watching,
      shown,
    });
    if matches!(timeout(DRAWN_MOST, on_screen).await, Ok(Ok(true))) {
      return Ok(());
    }
    // One that comes up late is taken down again.
    self.screen.send(screen::Command::Returned);
    Err(unnoticed("that the mouse and keyboard are borrowed", "nothing was pressed"))
  }

  async fn hidden(&self) {
    loop {
      sleep(NOTICE_POLL).await;
      let (seen, answered) = oneshot::channel();
      self.screen.send(screen::Command::Noticed { seen });
      // A drawing thread that does not answer can show nothing either.
      if !matches!(timeout(DRAWN_MOST, answered).await, Ok(Ok(true))) {
        return;
      }
    }
  }

  fn returned(&self) {
    self.screen.send(screen::Command::Returned);
  }

  async fn watching(&self, controller: &Controller) -> Result<(), Refusal> {
    let (shown, on_screen) = oneshot::channel();
    let (key, label) = (controller.key.clone(), controller.label.clone());
    self.screen.send(screen::Command::Seeing { key, label, shown });
    if matches!(timeout(DRAWN_MOST, on_screen).await, Ok(Ok(true))) {
      return Ok(());
    }
    Err(unnoticed("that the screen is seen", "nothing of it was sent"))
  }

  fn unwatched(&self, controller: &str) {
    self.streams.forget(&live::beside(controller));
    if self.screen.started() {
      let key = controller.to_owned();
      self.screen.send(screen::Command::Unseeing { key });
    }
  }

  fn panel(&self, standing: &Standing) {
    if standing.visible || self.screen.started() {
      self.screen.send(screen::Command::Panel(standing.clone()));
    }
  }

  fn orders(&self) -> Option<mpsc::UnboundedReceiver<Order>> {
    self.screen.orders()
  }
}

impl Person for Windows {
  type Held = borrow::Held;

  fn chose(&self, window: &str) -> bool {
    windows::parse(window).is_ok_and(|(hwnd, _)| borrow::chose_last(hwnd))
  }

  async fn hold(&self) -> Result<borrow::Held, Refusal> {
    borrow::hold().await
  }

  fn taken_back(&self) -> impl Future<Output = ()> + Send {
    borrow::taken_back()
  }
}
