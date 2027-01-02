// The rules of the PC's controls over a stand-in platform, spoken to over the wire.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use image::{Rgb, RgbImage};
use jake_control::Control;
use jake_control::check::{Found, Kind};
use jake_control::cuts::Cuts;
use jake_control::panel::{Order, Standing};
use jake_control::platform::{
  Contents, Cursors, Desktop, Effect, Hands, Monitor, Opened, Person, Pictures, Reading, Refusal, Screen,
  Sent, Unperformed,
};
use jake_control::wire::{Code, Controller, Element, Input, Spot, Target, Window, YIELD};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Window `game` reports no controls and `dead` does not read; no window shows typed `unseen` until the real
/// keyboard types it.
/// Typed text `hang` never ends, `held` ends once released, `real` asks for the real keyboard and `real-hang` never gives it back.
#[derive(Clone, Default)]
struct Pc {
  /// The window the person chose last.
  chosen: Arc<Mutex<Option<String>>>,
  /// What was brought to the front or sent behind, apart from what was done in a window.
  moved_windows: Arc<Mutex<Vec<String>>>,
  /// The fronts lent, kept and settled, in order.
  fronts: Arc<Mutex<Vec<String>>>,
  did: Arc<Mutex<Vec<String>>>,
  person: Arc<Notify>,
  happened: Arc<Notify>,
  started: Arc<AtomicBool>,
  unseen: Arc<AtomicBool>,
  /// The page of the check window `two` shows.
  check: Arc<Mutex<Option<String>>>,
  /// Whether a read of a window never ends.
  hung: Arc<AtomicBool>,
  /// Whether a click or a drag from behind shows nothing, as one a browser dropped.
  dropped: Arc<AtomicBool>,
  /// Whether the real mouse and keyboard show nothing either, and whether no window can tell.
  deaf: Arc<AtomicBool>,
  hidden: Arc<AtomicBool>,
  /// The places of the watched screen painted over.
  painted: Arc<Mutex<Vec<[u32; 2]>>>,
  /// Whether the pen is down, and whether each segment of a stroke takes a second.
  down: Arc<AtomicBool>,
  paced: Arc<AtomicBool>,
  /// Whether the borrowing notice cannot be shown.
  blind: Arc<AtomicBool>,
  /// Whether every window fills its monitor.
  full: Arc<AtomicBool>,
  /// The texts borrowed for, each with how it was typed, and the borrowing of them the person takes back.
  typed: Arc<Mutex<Vec<(&'static str, String)>>>,
  takes_back_at: Arc<AtomicUsize>,
  /// Told as the borrowing notice goes out of sight.
  notice_gone: Arc<Notify>,
  /// Whether the notice cannot be shown once a window came to the front.
  blinds_at_front: Arc<AtomicBool>,
  /// Whether no window comes to the front.
  stuck: Arc<AtomicBool>,
  /// Whether an input from behind works a control itself.
  acts: Arc<AtomicBool>,
  /// Whether nothing at a wheel's place scrolls.
  unmoved: Arc<AtomicBool>,
  /// Lets typed `held` end.
  release: Arc<Notify>,
  /// Whether the person holds a key down past every wait for them to let go.
  pressing: Arc<AtomicBool>,
  /// Whether their mouse and keyboard are held now.
  held: Arc<AtomicBool>,
  orders: Arc<Mutex<Option<mpsc::UnboundedReceiver<Order>>>>,
  /// How often a window was read.
  reads: Arc<AtomicUsize>,
  /// Whether each screen asked for was the chosen window's, whatever is in front.
  desks: Arc<Mutex<Vec<bool>>>,
  /// Since when each wait on the picture was asked to watch for what was done.
  waits: Arc<Mutex<Vec<Option<Instant>>>>,
  /// Whether a read of a window takes a second.
  slow: Arc<AtomicBool>,
  clicked: Arc<Mutex<Option<Instant>>>,
  /// The controls every window reports.
  controls: Arc<Mutex<Vec<Element>>>,
  /// Those only a fresh read reports.
  late: Arc<Mutex<Vec<Element>>>,
  /// Where each click went.
  places: Arc<Mutex<Vec<String>>>,
  /// Whether window `cover` lies over the screen, and whether it goes as its picture is waited for.
  covered: Arc<AtomicBool>,
  closing: Arc<AtomicBool>,
}

impl Pc {
  fn note(&self, what: String) {
    self.did.lock().unwrap().push(what);
    self.happened.notify_waiters();
  }

  fn did(&self) -> Vec<String> {
    self.did.lock().unwrap().clone()
  }

  async fn until(&self, what: &str) {
    loop {
      let happened = self.happened.notified();
      tokio::pin!(happened);
      happened.as_mut().enable();
      if self.did().iter().any(|done| done == what) {
        return;
      }
      happened.await;
    }
  }
}

impl Desktop for Pc {
  fn fills(&self, _: &str) -> bool {
    self.full.load(Ordering::Relaxed)
  }

  async fn reading(&self, window: &str) -> Option<Reading> {
    self.reads.fetch_add(1, Ordering::Relaxed);
    if self.slow.load(Ordering::Relaxed) {
      tokio::time::sleep(Duration::from_secs(1)).await;
    }
    if self.hung.load(Ordering::Relaxed) {
      std::future::pending::<()>().await;
    }
    let page = self.check.lock().unwrap().clone().filter(|_| matches!(window, "two" | "web"));
    let check = page.map(|page| Found {
      page,
      rect: [10, 20, 30, 40],
      kind: Kind::Box,
    });
    (window != "dead").then(|| Reading {
      bare: window == "game",
      web: window == "web",
      check,
    })
  }

  async fn windows(&self) -> Result<Vec<Window>, Refusal> {
    let started = self.started.load(Ordering::Relaxed).then_some("three");
    let cover = self.covered.load(Ordering::Relaxed).then_some("cover");
    Ok(
      ["one", "two", "game", "dead", "web"]
        .into_iter()
        .chain(started)
        .chain(cover)
        .map(|id| Window {
          id: id.into(),
          program: "editor".into(),
          title: id.into(),
          monitor: 0,
          minimized: false,
          covered: false,
          elevated: false,
          overlay: id == "cover",
          blocked_by: None,
        })
        .collect(),
    )
  }

  async fn find(&self, _: &str, _: &Target, last: Option<&Opened>) -> Result<Option<Opened>, Refusal> {
    Ok(last.cloned())
  }

  async fn open(&self, _: &str, _: &Target, found: Option<&Opened>) -> Result<Opened, Refusal> {
    Ok(found.cloned().unwrap_or_else(|| {
      self.started.store(true, Ordering::Relaxed);
      Opened {
        window: "three".into(),
        tab: None,
      }
    }))
  }

  async fn contents(&self, _: &str, window: &str, fresh: bool) -> Result<Contents, Refusal> {
    let reading = self.reading(window).await;
    let mut controls = self.controls.lock().unwrap().clone();
    if fresh {
      controls.extend(self.late.lock().unwrap().clone());
    }
    Ok(Contents { controls, reading })
  }

  fn notes(&self, _: &str) -> Vec<String> {
    Vec::new()
  }
}

impl Screen for Pc {
  type Watch = ();

  async fn watch(&self, _: &str, _: &str, _: Option<[i32; 4]>) -> Option<()> {
    Some(())
  }

  async fn answered(&self, (): ()) -> Effect {
    match self.unseen.load(Ordering::Relaxed) {
      _ if self.hidden.load(Ordering::Relaxed) => Effect::Unknown,
      true => Effect::Nothing,
      false => Effect::Shown,
    }
  }

  async fn still(&self, window: &str, since: Option<Instant>) -> Result<(), Refusal> {
    self.waits.lock().unwrap().push(since);
    if window == "cover" && self.closing.load(Ordering::Relaxed) {
      self.covered.store(false, Ordering::Relaxed);
      return Err(Refusal::plain("The window closed."));
    }
    Ok(())
  }

  // A monitor 100 pixels in from the desktop's left edge.
  async fn desk(&self, _: &str, _: &str, beside: bool) -> Result<Monitor, Refusal> {
    self.desks.lock().unwrap().push(beside);
    let mut picture = RgbImage::new(640, 480);
    for &[x, y] in self.painted.lock().unwrap().iter() {
      picture.put_pixel(x, y, Rgb([255, 0, 0]));
    }
    Ok(Monitor {
      number: 0,
      picture: Arc::new(picture),
      origin: [100, 0],
      pointer: [100, 0],
      front: self.windows().await?.into_iter().next(),
    })
  }

  async fn pictures(&self, _: &str, _: &str, whole: bool) -> Result<Pictures, Refusal> {
    Ok(Pictures {
      whole: whole.then(|| "picture".into()),
      changes: Vec::new(),
    })
  }
}

impl Hands for Pc {
  async fn perform(&self, key: &str, window: &str, input: &Input) -> Result<Sent, Unperformed> {
    let by = match self.acts.load(Ordering::Relaxed) {
      true => Sent::Acted,
      false => Sent::Posted,
    };
    if let Input::Drag { .. } = input {
      self.unseen.store(self.dropped.load(Ordering::Relaxed), Ordering::Relaxed);
      self.note(format!("{key} drags"));
    }
    if let Input::Click { at, .. } = input {
      self.places.lock().unwrap().push(format!("{at:?}"));
      self.unseen.store(self.dropped.load(Ordering::Relaxed), Ordering::Relaxed);
      self.note(format!("{key} clicks"));
      *self.clicked.lock().unwrap() = Some(Instant::now());
    }
    if let Input::Stroke { .. } = input {
      return Err(Unperformed::NeedsRealInput);
    }
    if let Input::Wheel { .. } = input {
      if window == "game" {
        return Err(Unperformed::NeedsRealInput);
      }
      self.unseen.store(self.dropped.load(Ordering::Relaxed), Ordering::Relaxed);
      self.note(format!("{key} turns"));
    }
    let Input::Type { text } = input else {
      return Ok(by);
    };
    if text.starts_with("real") {
      return Err(Unperformed::NeedsRealInput);
    }
    self.unseen.store(text == "unseen", Ordering::Relaxed);
    self.note(format!("{key} types {text}"));
    if text == "raise" {
      // The page asks for a person as this text goes in, and takes a moment over it.
      *self.check.lock().unwrap() = Some("page".into());
      tokio::time::sleep(Duration::from_millis(10)).await;
    }
    if text == "held" {
      self.release.notified().await;
    }
    if text == "hang" {
      std::future::pending::<()>().await;
    }
    Ok(by)
  }

  async fn scroll(&self, key: &str, _: &str, _: &Input) -> Result<bool, Refusal> {
    self.note(format!("{key} scrolls"));
    Ok(!self.unmoved.load(Ordering::Relaxed))
  }

  async fn lend_front(&self, key: &str, window: &str) -> Result<(), Refusal> {
    self.fronts.lock().unwrap().push(format!("{key} lent {window}"));
    self.front(key, window).await
  }

  async fn settle(&self, key: &str, again: bool) {
    let held = if self.held.load(Ordering::Relaxed) { " held" } else { "" };
    let last = if again { "" } else { " last" };
    self.fronts.lock().unwrap().push(format!("{key} settles{held}{last}"));
  }

  async fn release_front(&self, key: &str) {
    let down = if self.down.load(Ordering::Relaxed) { " down" } else { "" };
    self.fronts.lock().unwrap().push(format!("{key} releases{down}"));
  }

  async fn front(&self, key: &str, window: &str) -> Result<(), Refusal> {
    self.moved_windows.lock().unwrap().push(format!("{key} fronts {window}"));
    if self.blinds_at_front.load(Ordering::Relaxed) {
      self.blind.store(true, Ordering::Relaxed);
    }
    match self.stuck.load(Ordering::Relaxed) {
      true => Err(Refusal::coded(Code::Covered, "stuck")),
      false => Ok(()),
    }
  }

  async fn unminimize(&self, _: &str) -> Result<(), Refusal> {
    Ok(())
  }

  async fn back(&self, key: &str, window: &str) -> Result<(), Refusal> {
    self.moved_windows.lock().unwrap().push(format!("{key} lowers {window}"));
    Ok(())
  }

  async fn borrow(&self, key: &str, _: &str, input: &Input, direct: bool) -> Result<(), Refusal> {
    assert!(self.held.load(Ordering::Relaxed), "borrowed without a hold");
    if let Input::Type { text } = input {
      let how = if direct { "keys" } else { "engine" };
      self.typed.lock().unwrap().push((how, text.clone()));
      if self.takes_back_at.load(Ordering::Relaxed) == self.typed.lock().unwrap().len() {
        self.person.notify_one();
        std::future::pending::<()>().await;
      }
    }
    self.note(format!("{key} borrows"));
    let held = matches!(input, Input::Stroke { .. });
    if held || matches!(input, Input::Type { text } if text == "real-hang") {
      std::future::pending::<()>().await;
    }
    self.unseen.store(self.deaf.load(Ordering::Relaxed), Ordering::Relaxed);
    Ok(())
  }

  async fn steer(&self, key: &str, input: &Input) -> Result<(), Refusal> {
    let held = self.held.load(Ordering::Relaxed);
    if matches!(input, Input::Wheel { .. }) {
      assert_eq!(held, self.full.load(Ordering::Relaxed), "a wheel is held for where it is the real one");
    } else {
      assert!(held || *input == Input::Release, "steered without a hold");
    }
    let at = |spot: &Spot| match spot {
      Spot::Point { x, y } => format!("{x},{y}"),
      other => format!("{other:?}"),
    };
    match input {
      Input::Stroke { points, hold } => {
        self.down.store(true, Ordering::Relaxed);
        let along: Vec<String> = points.iter().map(at).collect();
        self.note(format!("{key} draws {}", along.join("-")));
        if self.paced.load(Ordering::Relaxed) {
          tokio::time::sleep(Duration::from_secs(1)).await;
        }
        self.down.store(*hold, Ordering::Relaxed);
      }
      Input::Release => {
        self.down.store(false, Ordering::Relaxed);
        self.note(format!("{key} lifts"));
      }
      Input::Click { at: place, .. } => self.note(format!("{key} presses {}", at(place))),
      other => self.note(format!("{key} steers {other:?}")),
    }
    Ok(())
  }

  // Window `two` lies right of 600 and `game` below 400; `one` is everywhere else.
  async fn under(&self, [x, y]: [i32; 2]) -> Result<String, Refusal> {
    let window = match () {
      () if y >= 400 => "game",
      () if x >= 600 => "two",
      () => "one",
    };
    Ok(window.into())
  }

  async fn halt(&self, key: &str) {
    self.down.store(false, Ordering::Relaxed);
    self.note(format!("{key} halted"));
  }
}

impl Cursors for Pc {
  fn join(&self, _: &Controller, _: &str) {}

  async fn present(&self, controller: &Controller, window: &str, _: [i32; 2], _: bool) {
    self.note(format!("{} shows {window}", controller.key));
  }

  fn leave(&self, _: &str) {}

  async fn borrowing(&self, _: &Controller, _: bool) -> Result<(), Refusal> {
    match self.blind.load(Ordering::Relaxed) {
      true => Err(Refusal::coded(Code::NoticeNotShown, "no notice")),
      false => Ok(()),
    }
  }

  fn returned(&self) {
    self.note("returned".into());
  }

  fn hidden(&self) -> impl Future<Output = ()> + Send {
    self.notice_gone.notified()
  }

  async fn watching(&self, controller: &Controller) -> Result<(), Refusal> {
    if self.blind.load(Ordering::Relaxed) {
      return Err(Refusal::coded(Code::NoticeNotShown, "no notice"));
    }
    self.note(format!("{} watched", controller.key));
    Ok(())
  }

  fn unwatched(&self, controller: &str) {
    self.note(format!("{controller} unwatched"));
  }

  fn panel(&self, _: &Standing) {}

  fn orders(&self) -> Option<mpsc::UnboundedReceiver<Order>> {
    self.orders.lock().unwrap().take()
  }
}

struct Held(Arc<AtomicBool>);

impl Drop for Held {
  fn drop(&mut self) {
    self.0.store(false, Ordering::Relaxed);
  }
}

impl Person for Pc {
  type Held = Held;

  fn chose(&self, window: &str) -> bool {
    self.chosen.lock().unwrap().as_deref() == Some(window)
  }

  async fn hold(&self) -> Result<Held, Refusal> {
    if self.pressing.load(Ordering::Relaxed) {
      return Err(Refusal::coded(Code::PersonActive, "held down"));
    }
    self.held.store(true, Ordering::Relaxed);
    Ok(Held(Arc::clone(&self.held)))
  }

  // `notify_waiters` reaches a `Notified` from its making on, polled or not.
  fn taken_back(&self) -> impl Future<Output = ()> + Send {
    self.person.notified()
  }
}

struct App {
  pc: Pc,
  control: Arc<Control<Pc>>,
  streams: mpsc::UnboundedSender<DuplexStream>,
  lock: watch::Sender<bool>,
  kept: PathBuf,
}

fn kept(test: &str) -> PathBuf {
  let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("control-cuts-{test}.json"));
  let _ = std::fs::remove_file(&path);
  path
}

fn app_on(kept: PathBuf) -> App {
  app_of(Pc::default(), kept)
}

fn app_of(pc: Pc, kept: PathBuf) -> App {
  let (lock, locked) = watch::channel(false);
  let control = Control::new(pc.clone(), Cuts::load(kept.clone()).0, locked);
  let (streams, handed) = mpsc::unbounded_channel();
  tokio::spawn(Arc::clone(&control).serve(handed));
  App {
    pc,
    control,
    streams,
    lock,
    kept,
  }
}

impl App {
  async fn send(&self, request: Value) -> BufReader<DuplexStream> {
    let (mut near, far) = tokio::io::duplex(64 * 1024);
    self.streams.send(far).unwrap();
    near.write_all(format!("{request}\n").as_bytes()).await.unwrap();
    BufReader::new(near)
  }

  async fn ask(&self, key: &str, actions: Value) -> Value {
    answer(self.send(request(key, actions)).await).await
  }
}

fn request(key: &str, actions: Value) -> Value {
  json!({
    "version": 1,
    "controller": { "key": key, "label": key.to_uppercase(), "role": "supervisor" },
    "actions": actions,
    "waitMs": 1000,
  })
}

async fn answer(mut stream: BufReader<DuplexStream>) -> Value {
  let mut line = String::new();
  stream.read_line(&mut line).await.unwrap();
  serde_json::from_str(&line).unwrap()
}

fn typing(window: &str, texts: &[&str]) -> Value {
  let mut actions = vec![json!({ "kind": "window", "id": window })];
  actions.extend(texts.iter().map(|text| json!({ "kind": "type", "text": text })));
  Value::Array(actions)
}

#[tokio::test(start_paused = true)]
async fn a_covering_window_that_goes_gives_way_to_the_one_worked_before_it() {
  let app = app_on(kept("cover"));
  app.ask("a", typing("one", &["first"])).await;
  app.pc.covered.store(true, Ordering::Relaxed);
  let over = app.ask("a", typing("cover", &["over"])).await;
  assert_eq!(over["window"]["id"], "cover", "{over}");

  app.pc.covered.store(false, Ordering::Relaxed);
  let back = app.ask("a", json!([{ "kind": "type", "text": "under" }])).await;
  assert_eq!((&back["ok"], &back["window"]["id"]), (&json!(true), &json!("one")), "{back}");
  assert_eq!(back["holders"][0]["window"], "one");
  assert_eq!(back["notes"].as_array().map(Vec::len), Some(1), "{back}");

  app.pc.covered.store(true, Ordering::Relaxed);
  app.pc.closing.store(true, Ordering::Relaxed);
  let gone = app.ask("a", typing("cover", &["last"])).await;
  assert_eq!((&gone["ok"], &gone["window"]["id"]), (&json!(true), &json!("one")), "{gone}");
}

#[tokio::test(start_paused = true)]
async fn a_window_takes_one_controller_and_tells_the_other_who_has_it() {
  let app = app_on(kept("busy"));
  assert_eq!(app.ask("a", typing("one", &["first"])).await["ok"], true);
  let refused = app.ask("b", typing("one", &["second"])).await;
  assert_eq!(refused["code"], "window-busy", "{refused}");
  assert_eq!(refused["holders"][0]["label"], "A");
  assert_eq!(app.pc.did(), ["a types first"]);

  assert_eq!(app.ask("a", json!([{ "kind": "done" }])).await["ok"], true);
  assert_eq!(app.ask("b", typing("one", &["second"])).await["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn a_cut_stops_the_action_under_way_and_stays_until_the_person_lifts_it() {
  let app = app_on(kept("cut"));
  let stream = app.send(request("a", typing("one", &["hang", "after"]))).await;
  app.pc.until("a types hang").await;
  app.control.cut("a", "A").await.unwrap();

  let stopped = answer(stream).await;
  assert_eq!((stopped["code"].clone(), stopped["did"].clone()), (json!("cut"), json!(1)), "{stopped}");
  assert_eq!(app.pc.did(), ["a types hang", "a halted"]);
  assert!(!app.control.attached());

  // No action of the wire lifts a cut, and the app started again keeps it.
  let again = app_on(app.kept.clone());
  for actions in [json!([{ "kind": "done" }]), typing("one", &["again"])] {
    assert_eq!(again.ask("a", actions).await["code"], "cut");
  }
  assert_eq!(again.ask("b", typing("one", &["other"])).await["ok"], true);
  assert!(!again.ask("b", json!([{ "kind": "allow" }])).await["ok"].as_bool().unwrap());
  assert_eq!(again.ask("a", typing("two", &["again"])).await["code"], "cut");

  again.control.cuts().allow("a").unwrap();
  assert_eq!(again.ask("a", typing("two", &["back"])).await["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn the_panel_lists_who_is_attached_and_keeps_a_cut_one_to_let_back() {
  let app = app_on(kept("panel"));
  app.ask("a", json!([{ "kind": "windows" }])).await;
  let standing = app.control.standing();
  assert_eq!(standing.attached.iter().map(|(key, _)| key.as_str()).collect::<Vec<_>>(), ["a"]);
  let (key, label) = standing.attached[0].clone();
  app.control.obey(Order::Cut { key, label }).await.unwrap();
  let standing = app.control.standing();
  assert!(
    standing.visible && standing.attached.is_empty() && standing.cut.len() == 1,
    "{standing:?}"
  );
  app.control.obey(Order::CutAll).await.unwrap();
  app.control.obey(Order::AllowAll).await.unwrap();
  assert_eq!(app.control.standing().cut, []);
  assert_eq!(app.ask("a", json!([{ "kind": "windows" }])).await["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn everybody_is_cut_by_cut_all_and_by_a_cuts_file_that_does_not_read() {
  let app = app_on(kept("all"));
  app.control.cut_all().await.unwrap();
  assert_eq!(app.ask("a", typing("one", &["x"])).await["code"], "cut");
  assert_eq!(app_on(app.kept.clone()).ask("b", json!([{ "kind": "windows" }])).await["code"], "cut");

  let broken = kept("broken");
  std::fs::write(&broken, "{").unwrap();
  assert_eq!(app_on(broken).ask("a", json!([{ "kind": "windows" }])).await["code"], "cut");
}

#[tokio::test(start_paused = true)]
async fn nothing_is_seen_or_worked_while_the_pc_is_locked() {
  let app = app_on(kept("locked"));
  let stream = app.send(request("a", typing("one", &["hang", "after"]))).await;
  app.pc.until("a types hang").await;
  app.lock.send_replace(true);
  assert_eq!(answer(stream).await["code"], "locked");

  for actions in [json!([{ "kind": "windows" }]), typing("two", &["x"])] {
    let refused = app.ask("b", actions).await;
    assert_eq!(refused["code"], "locked");
    assert_eq!(refused["windows"], json!([]));
  }
  assert_eq!(app.pc.did(), ["a types hang", "a halted"]);
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_leaves_has_its_action_stopped() {
  let app = app_on(kept("gone"));
  let stream = app.send(request("a", typing("one", &["hang", "after"]))).await;
  app.pc.until("a types hang").await;
  drop(stream);
  app.pc.until("a halted").await;
  assert_eq!(app.pc.did(), ["a types hang", "a halted"]);
}

#[tokio::test(start_paused = true)]
async fn the_persons_window_goes_back_while_their_input_is_held_and_after_whatever_else_brought_another() {
  let app = app_on(kept("settle"));
  let fronts = || std::mem::take(&mut *app.pc.fronts.lock().unwrap());

  assert_eq!(app.ask("a", typing("one", &["real"])).await["ok"], true);
  // The last look at the call's start, the loan, the return under the hold and one after the input.
  assert_eq!(fronts(), ["a settles last", "a lent one", "a settles held", "a settles"]);

  app.ask("a", json!([{ "kind": "open", "program": "editor" }])).await;
  assert_eq!(fronts(), ["a settles last", "a settles"]);

  // A front asked for stays.
  app.ask("a", json!([{ "kind": "front", "id": "one" }])).await;
  assert_eq!(fronts(), ["a settles last"]);

  // What Esc ended gives it back too.
  let stream = app.send(request("a", typing("one", &["real-hang"]))).await;
  app.pc.until("a borrows").await;
  app.pc.person.notify_waiters();
  assert_eq!(answer(stream).await["code"], "person-active");
  assert_eq!(fronts(), ["a settles last", "a lent one", "a settles held", "a settles"]);
}

#[tokio::test(start_paused = true)]
async fn the_real_keyboard_goes_to_one_controller_and_back_at_the_persons_esc() {
  let app = app_on(kept("borrow"));
  let hangs = typing("one", &["real-hang", "real"]);
  let first = app.send(request("a", hangs.clone())).await;
  app.pc.until("a borrows").await;
  assert_eq!(app.ask("b", typing("two", &["real"])).await["code"], "borrow-busy");

  app.pc.person.notify_waiters();
  assert_eq!(answer(first).await["code"], "person-active");
  assert_eq!(app.pc.did(), ["a borrows", "a halted", "returned"]);
  assert!(!app.pc.held.load(Ordering::Relaxed));
  assert_eq!(app.ask("b", typing("two", &["real"])).await["ok"], true);

  // Ten seconds give it back too, and so do a caller that leaves, a lock and a cut.
  let held = || app.pc.held.load(Ordering::Relaxed);
  app.ask("b", json!([{ "kind": "done" }])).await;
  assert_eq!(app.ask("a", hangs.clone()).await["code"], "person-active");
  assert!(!held());

  let second = Duration::from_secs(1);
  let caller = app.send(request("a", hangs.clone())).await;
  tokio::time::sleep(second).await;
  assert!(held());
  drop(caller);
  tokio::time::sleep(second).await;
  assert!(!held());

  let locked = app.send(request("a", hangs.clone())).await;
  tokio::time::sleep(second).await;
  assert!(held());
  app.lock.send_replace(true);
  assert_eq!(answer(locked).await["code"], "locked");
  assert!(!held());
  app.lock.send_replace(false);

  let cut = app.send(request("a", hangs)).await;
  tokio::time::sleep(second).await;
  assert!(held());
  app.control.cut_all().await.unwrap();
  assert_eq!(answer(cut).await["code"], "cut");
  assert!(!held());
}

// What window `window` answers to `action`, and what was done for it.
async fn tried(app: &App, window: &str, action: Value) -> (Value, Vec<String>) {
  let before = app.pc.did().len();
  let answer = app.ask("a", json!([{ "kind": "window", "id": window }, action])).await;
  (answer, app.pc.did().split_off(before))
}

#[tokio::test(start_paused = true)]
async fn an_input_that_shows_nothing_is_borrowed_for_where_sending_it_twice_does_no_harm() {
  let app = app_on(kept("unseen"));
  app.pc.dropped.store(true, Ordering::Relaxed);
  app.pc.controls.lock().unwrap().push(button("1.ok", "OK"));
  let drag = json!({ "kind": "drag", "from": { "x": 1, "y": 1 }, "to": { "x": 9, "y": 9 } });
  let click = json!({ "kind": "click", "x": 1, "y": 1 });
  let named = json!({ "kind": "click", "name": "OK" });
  let unseen = json!({ "kind": "type", "text": "unseen" });

  for (window, action, acts) in [("one", &drag, false), ("one", &click, true), ("game", &unseen, false)] {
    app.pc.acts.store(acts, Ordering::Relaxed);
    let (answer, did) = tried(&app, window, action.clone()).await;
    assert_eq!((&answer["ok"], &answer["took"]["actions"][1]["effect"]), (&json!(true), &json!(true)));
    assert_eq!(did[1..], ["a borrows", "returned"], "{window} {action}");
    app.ask("a", json!([{ "kind": "done" }])).await;
  }

  for (window, action, acts) in [
    ("one", &unseen, false),
    ("dead", &click, false),
    ("web", &click, false),
    ("one", &named, true),
  ] {
    app.pc.acts.store(acts, Ordering::Relaxed);
    let (answer, did) = tried(&app, window, action.clone()).await;
    assert_eq!(
      (&answer["ok"], &answer["code"]),
      (&json!(false), &json!("no-effect")),
      "{window} {action}"
    );
    assert_eq!(did.len(), 1, "{window} {action} {did:?}");
  }

  // The real mouse may show nothing either, and what follows is still done.
  app.pc.acts.store(false, Ordering::Relaxed);
  app.pc.deaf.store(true, Ordering::Relaxed);
  let both = json!([{ "kind": "window", "id": "one" }, drag, { "kind": "type", "text": "after" }]);
  let answer = app.ask("a", both).await;
  assert_eq!((&answer["code"], &answer["did"]), (&json!("no-effect"), &json!(3)), "{answer}");
  assert_eq!(app.pc.did().last().unwrap(), "a types after");

  // What cannot be told is noted and never sent twice.
  app.ask("a", json!([{ "kind": "done" }])).await;
  app.pc.hidden.store(true, Ordering::Relaxed);
  let (answer, did) = tried(&app, "one", click.clone()).await;
  assert_eq!(
    (&answer["ok"], answer["notes"].as_array().map(Vec::len)),
    (&json!(true), Some(1)),
    "{answer}"
  );
  assert_eq!(did, ["a clicks"]);

  // A place in a covering window is pressed with the real mouse from the first.
  app.pc.hidden.store(false, Ordering::Relaxed);
  app.pc.covered.store(true, Ordering::Relaxed);
  let (_, did) = tried(&app, "cover", click).await;
  assert_eq!(did, ["a borrows", "returned"]);
}

#[tokio::test(start_paused = true)]
async fn a_full_screen_program_without_controls_takes_the_real_mouse_and_keyboard_from_the_first() {
  let app = app_on(kept("full"));
  app.pc.full.store(true, Ordering::Relaxed);
  // A picture that moves all over tells nothing of what was dropped.
  app.pc.hidden.store(true, Ordering::Relaxed);
  let inputs = [
    json!({ "kind": "type", "text": "x" }),
    json!({ "kind": "keys", "keys": ["end"] }),
    json!({ "kind": "click", "x": 1, "y": 1 }),
    json!({ "kind": "drag", "from": { "x": 1, "y": 1 }, "to": { "x": 9, "y": 9 } }),
    json!({ "kind": "wheel", "x": 1, "y": 1, "dy": 3 }),
  ];
  for window in ["game", "dead"] {
    for input in &inputs {
      let (answer, did) = tried(&app, window, input.clone()).await;
      assert_eq!(answer["ok"], true, "{window} {answer}");
      assert_eq!(did, ["a borrows", "returned"], "{window} {input}");
    }
    app.ask("a", json!([{ "kind": "done" }])).await;
  }
  // A window with controls, or a web page, is still reached from behind.
  for window in ["one", "web"] {
    assert_eq!(tried(&app, window, inputs[2].clone()).await.1, ["a clicks"], "{window}");
    assert_eq!(tried(&app, window, inputs[4].clone()).await.1, ["a turns"], "{window}");
    app.ask("a", json!([{ "kind": "done" }])).await;
  }
}

#[tokio::test(start_paused = true)]
async fn only_a_window_that_may_read_the_keyboard_itself_is_typed_to_key_by_key() {
  let app = app_on(kept("keyed"));
  app.pc.deaf.store(true, Ordering::Relaxed);
  app.ask("a", typing("game", &["unseen"])).await;
  app.ask("a", json!([{ "kind": "done" }])).await;
  app.ask("a", typing("one", &["real"])).await;
  let how: Vec<_> = app.pc.typed.lock().unwrap().iter().map(|(how, _)| *how).collect();
  assert_eq!(how, ["keys", "engine"]);
}

#[tokio::test(start_paused = true)]
async fn a_long_text_typed_key_by_key_goes_in_parts_each_given_back() {
  let app = app_on(kept("parts"));
  app.pc.full.store(true, Ordering::Relaxed);
  let long: String = ('a'..='z').cycle().take(140).collect();
  let typed = || app.pc.typed.lock().unwrap().iter().map(|(_, text)| text.clone()).collect::<Vec<_>>();
  let (answer, did) = tried(&app, "game", json!({ "kind": "type", "text": long })).await;
  assert_eq!(answer["ok"], true, "{answer}");
  assert_eq!(typed().iter().map(String::len).collect::<Vec<_>>(), [60, 60, 20]);
  assert_eq!(typed().concat(), long);
  assert_eq!(did, ["a borrows", "returned"].repeat(3));

  // Esc in the second part stops the rest, and the answer says how much is in.
  app.pc.typed.lock().unwrap().clear();
  app.pc.takes_back_at.store(2, Ordering::Relaxed);
  let (answer, _) = tried(&app, "game", json!({ "kind": "type", "text": long })).await;
  assert_eq!(answer["code"], "person-active", "{answer}");
  assert!(answer.to_string().contains("first 60 characters"), "{answer}");
  assert_eq!(typed().len(), 2);

  // What is refused before any typing claims nothing went in.
  app.pc.stuck.store(true, Ordering::Relaxed);
  let (answer, _) = tried(&app, "game", json!({ "kind": "type", "text": long })).await;
  assert_eq!(answer["code"], "covered", "{answer}");
  assert!(!answer.to_string().contains("gone in"), "{answer}");
}

#[tokio::test(start_paused = true)]
async fn a_window_the_real_mouse_was_needed_for_takes_it_from_the_first_until_the_controller_leaves() {
  let app = app_on(kept("real"));
  app.pc.dropped.store(true, Ordering::Relaxed);
  app.pc.started.store(true, Ordering::Relaxed);
  let drag = json!({ "kind": "drag", "from": { "x": 1, "y": 1 }, "to": { "x": 9, "y": 9 } });
  let from_behind = ["a drags", "a borrows", "returned"];
  let at_once = ["a borrows", "returned"];
  assert_eq!(tried(&app, "three", drag.clone()).await.1, from_behind);
  assert_eq!(tried(&app, "three", drag.clone()).await.1, at_once);

  // A key the person holds down keeps it theirs, as it does from any borrowing.
  app.pc.pressing.store(true, Ordering::Relaxed);
  let (answer, did) = tried(&app, "three", drag.clone()).await;
  assert_eq!(
    (&answer["code"], did),
    (&json!("person-active"), vec!["returned".to_owned()]),
    "{answer}"
  );
  app.pc.pressing.store(false, Ordering::Relaxed);

  app.ask("a", json!([{ "kind": "done" }])).await;
  assert_eq!(tried(&app, "three", drag.clone()).await.1, from_behind);
  app.pc.started.store(false, Ordering::Relaxed);
  app.ask("a", json!([{ "kind": "windows" }])).await;
  app.pc.started.store(true, Ordering::Relaxed);
  assert_eq!(tried(&app, "three", drag.clone()).await.1, from_behind);

  // A window that will not come to the front is not borrowed for.
  app.pc.stuck.store(true, Ordering::Relaxed);
  let (answer, did) = tried(&app, "three", drag).await;
  assert_eq!((&answer["code"], did), (&json!("covered"), vec!["returned".to_owned()]), "{answer}");
}

#[tokio::test(start_paused = true)]
async fn a_window_moves_neither_way_when_another_has_it_nor_goes_back_once_the_person_chose_it() {
  let app = app_on(kept("front"));
  app.ask("b", typing("two", &["theirs"])).await;
  for kind in ["front", "back"] {
    let refused = app.ask("a", json!([{ "kind": kind, "id": "two" }])).await;
    assert_eq!(refused["code"], "window-busy", "{kind} {refused}");
  }

  app.pc.pressing.store(true, Ordering::Relaxed);
  let refused = app.ask("a", json!([{ "kind": "front", "id": "one" }])).await;
  assert_eq!(refused["code"], "person-active", "{refused}");
  assert!(app.pc.moved_windows.lock().unwrap().is_empty());
  app.pc.pressing.store(false, Ordering::Relaxed);

  *app.pc.chosen.lock().unwrap() = Some("one".into());
  let kept = app.ask("a", json!([{ "kind": "back", "id": "one" }])).await;
  assert_eq!(kept["code"], "person-active", "{kept}");
  // A window the person did not choose goes back.
  assert_eq!(app.ask("a", json!([{ "kind": "back", "id": "game" }])).await["ok"], true);
  // The one they chose is still brought forward: their input is held for it.
  let fronted = app.ask("a", json!([{ "kind": "front", "id": "one" }])).await;
  assert_eq!((&fronted["ok"], &fronted["window"]["id"]), (&json!(true), &json!("one")), "{fronted}");
  assert_eq!(*app.pc.moved_windows.lock().unwrap(), ["a lowers game", "a fronts one"]);
}

#[tokio::test(start_paused = true)]
async fn nothing_is_pressed_where_the_notice_cannot_show_over_the_window_brought_forward() {
  let app = app_on(kept("notice-front"));
  app.pc.blinds_at_front.store(true, Ordering::Relaxed);
  for (action, back) in [
    (json!({ "kind": "type", "text": "real" }), "a settles held"),
    (json!({ "kind": "front", "id": "one" }), "a releases"),
  ] {
    app.pc.blind.store(false, Ordering::Relaxed);
    app.pc.fronts.lock().unwrap().clear();
    let (answer, did) = tried(&app, "one", action.clone()).await;
    assert_eq!(
      (&answer["code"], did),
      (&json!("notice-not-shown"), vec!["returned".to_owned()]),
      "{action}"
    );
    assert!(app.pc.fronts.lock().unwrap().iter().any(|front| front == back), "{action}");
    assert!(!app.pc.held.load(Ordering::Relaxed), "{action}");
  }

  // One brought forward earlier stays where a later `front` is refused before it moved anything.
  app.pc.blinds_at_front.store(false, Ordering::Relaxed);
  app.pc.blind.store(false, Ordering::Relaxed);
  assert_eq!(app.ask("a", json!([{ "kind": "front", "id": "one" }])).await["ok"], true);
  app.pc.fronts.lock().unwrap().clear();
  app.pc.blind.store(true, Ordering::Relaxed);
  let refused = app.ask("a", json!([{ "kind": "front", "id": "two" }])).await;
  assert_eq!(refused["code"], "notice-not-shown", "{refused}");
  assert!(!app.pc.fronts.lock().unwrap().contains(&"a releases".to_owned()));

  app.pc.blind.store(false, Ordering::Relaxed);
  app.pc.blinds_at_front.store(true, Ordering::Relaxed);
  let mut stream = watch(&app, "a").await;
  let ended = heard(&mut stream).await;
  assert_eq!(ended["code"], "notice-not-shown", "{ended}");
  assert!(!app.pc.held.load(Ordering::Relaxed));
}

#[tokio::test(start_paused = true)]
async fn a_borrowing_goes_on_while_its_notice_can_be_put_back_in_sight_and_ends_where_it_cannot() {
  let app = app_on(kept("notice-lost"));
  let second = Duration::from_secs(1);
  let borrowing = app.send(request("a", typing("one", &["real-hang"]))).await;
  app.pc.until("a borrows").await;
  app.pc.notice_gone.notify_waiters();
  tokio::time::sleep(second).await;
  assert_eq!(app.pc.did(), ["a borrows"]);
  assert!(app.pc.held.load(Ordering::Relaxed));
  app.pc.blind.store(true, Ordering::Relaxed);
  app.pc.notice_gone.notify_waiters();
  assert_eq!(answer(borrowing).await["code"], "notice-not-shown");
  assert_eq!(app.pc.did(), ["a borrows", "a halted", "returned"]);
  assert!(!app.pc.held.load(Ordering::Relaxed));

  app.pc.blind.store(false, Ordering::Relaxed);
  app.ask("a", json!([{ "kind": "done" }])).await;
  let mut stream = watch(&app, "b").await;
  heard(&mut stream).await;
  app.pc.notice_gone.notify_waiters();
  act(&mut stream, 1, stroke(&[[10, 10], [20, 10]], true)).await;
  assert!(did(&mut stream).await["code"].is_null());
  app.pc.blind.store(true, Ordering::Relaxed);
  app.pc.notice_gone.notify_waiters();
  assert_eq!(last(&mut stream).await["code"], "notice-not-shown");
  assert!(!app.pc.down.load(Ordering::Relaxed) && !app.pc.held.load(Ordering::Relaxed));
  assert!(app.pc.fronts.lock().unwrap().contains(&"b releases".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn a_stroke_stops_at_the_persons_esc() {
  let app = app_on(kept("stroke"));
  let points = json!([{ "x": 1, "y": 1 }, { "x": 9, "y": 9 }]);
  let actions = json!([{ "kind": "window", "id": "one" }, { "kind": "stroke", "points": points }]);
  let stream = app.send(request("a", actions)).await;
  app.pc.until("a borrows").await;
  app.pc.person.notify_waiters();
  assert_eq!(answer(stream).await["code"], "person-active");
  assert_eq!(app.pc.did(), ["a borrows", "a halted", "returned"]);
}

#[tokio::test(start_paused = true)]
async fn a_right_click_a_web_page_showed_nothing_of_borrows_and_leaves_its_left_clicks_behind() {
  let app = app_on(kept("web-right"));
  app.pc.dropped.store(true, Ordering::Relaxed);
  let right = json!({ "kind": "click", "x": 1, "y": 1, "button": "right" });
  assert_eq!(tried(&app, "web", right).await.1, ["a clicks", "a borrows", "returned"]);
  assert_eq!(tried(&app, "web", json!({ "kind": "click", "x": 1, "y": 1 })).await.1, ["a clicks"]);
}

#[tokio::test(start_paused = true)]
async fn a_wheel_from_behind_that_shows_nothing_is_scrolled_and_takes_no_real_mouse() {
  let app = app_on(kept("wheel"));
  let wheel = json!({ "kind": "wheel", "x": 1, "y": 1, "dy": 10 });
  assert_eq!(tried(&app, "one", wheel.clone()).await.1, ["a turns"]);

  app.pc.dropped.store(true, Ordering::Relaxed);
  let (answer, did) = tried(&app, "one", wheel.clone()).await;
  assert_eq!((&answer["ok"], &answer["took"]["actions"][1]["effect"]), (&json!(true), &json!(true)));
  assert_eq!(did, ["a turns", "a scrolls"]);
  // A window that takes no posted wheel is scrolled at once.
  assert_eq!(tried(&app, "game", wheel.clone()).await.1, ["a scrolls"]);

  // Nor where a press took the real mouse, or in a covering window.
  app.pc.unmoved.store(true, Ordering::Relaxed);
  app.pc.covered.store(true, Ordering::Relaxed);
  let click = json!({ "kind": "click", "x": 1, "y": 1 });
  app.pc.dropped.store(false, Ordering::Relaxed);
  assert_eq!(tried(&app, "cover", click).await.1, ["a borrows", "returned"]);
  app.pc.dropped.store(true, Ordering::Relaxed);
  for window in ["cover", "one"] {
    let (answer, did) = tried(&app, window, wheel.clone()).await;
    assert_eq!(answer["code"], "no-effect", "{window} {answer}");
    assert_eq!(did, ["a turns", "a scrolls"], "{window}");
  }
}

fn clicks(app: &App) -> usize {
  app.pc.did().iter().filter(|done| done.ends_with(" clicks")).count()
}

#[tokio::test(start_paused = true)]
async fn a_window_with_a_check_is_touched_only_by_the_one_press_the_persons_yes_gives() {
  let app = app_on(kept("check"));
  *app.pc.check.lock().unwrap() = Some("page".into());
  let click = json!([{ "kind": "window", "id": "two" }, { "kind": "click", "x": 1, "y": 1 }]);
  let refused = app.ask("a", click.clone()).await;
  assert_eq!(
    (refused["code"].clone(), refused["whole"].clone()),
    (json!("human-check"), json!("picture"))
  );
  let id = refused["check"]["id"].as_str().unwrap().to_owned();
  app.ask("a", json!([{ "kind": "done" }])).await;
  for actions in [
    typing("two", &["x"]),
    json!([{ "kind": "window", "id": "two" }, { "kind": "open", "program": "e" }]),
  ] {
    assert_eq!(app.ask("b", actions).await["code"], "human-check");
    app.ask("b", json!([{ "kind": "done" }])).await;
  }
  assert_eq!(app.pc.did(), ["a shows two"]);

  tokio::time::sleep(Duration::from_secs(5)).await;
  let yes = json!([{ "kind": "approve", "check": id, "message": "7", "agoMs": 1000 }]);
  let mut worker = request("w", yes.clone());
  worker["controller"]["role"] = json!("worker");
  assert_eq!(answer(app.send(worker).await).await["code"], "human-check");
  assert_eq!(clicks(&app), 0);

  assert_eq!(app.ask("a", yes.clone()).await["check"]["state"], "pressed");
  assert_eq!(clicks(&app), 1);
  assert_eq!(app.ask("a", yes).await["ok"], false);
  // The box still standing after the page had its time is the person's to do.
  tokio::time::sleep(Duration::from_secs(20)).await;
  let back = app.ask("a", click.clone()).await;
  assert_eq!(back["check"]["state"], "person", "{back}");
  assert_eq!(clicks(&app), 1);
}

#[tokio::test(start_paused = true)]
async fn a_yes_on_the_panel_presses_once_and_none_where_the_page_changed() {
  let app = app_on(kept("panel-check"));
  *app.pc.check.lock().unwrap() = Some("page".into());
  let view = json!([{ "kind": "window", "id": "two" }]);
  app.ask("a", view.clone()).await;
  let (stale, _) = app.control.standing().checks[0].clone();
  *app.pc.check.lock().unwrap() = Some("other".into());
  app.control.obey(Order::Approve { id: stale }).await.unwrap();
  assert_eq!(clicks(&app), 0);

  let (id, _) = app.control.standing().checks[0].clone();
  app.control.obey(Order::Approve { id: id.clone() }).await.unwrap();
  app.control.obey(Order::Approve { id }).await.unwrap();
  assert_eq!(clicks(&app), 1);
}

#[tokio::test(start_paused = true)]
async fn a_panel_yes_borrows_at_once_where_the_click_was_dropped() {
  let app = app_on(kept("panel-borrow"));
  *app.pc.check.lock().unwrap() = Some("page".into());
  app.ask("a", json!([{ "kind": "window", "id": "two" }])).await;
  let (id, _) = app.control.standing().checks[0].clone();
  app.pc.dropped.store(true, Ordering::Relaxed);
  app.control.obey(Order::Approve { id }).await.unwrap();
  assert_eq!(app.pc.did()[1..], ["a clicks", "a borrows", "returned"]);
}

#[tokio::test(start_paused = true)]
async fn a_yes_is_kept_while_nothing_was_pressed_and_spent_once_a_click_may_have_landed() {
  let app = app_on(kept("spent"));
  *app.pc.check.lock().unwrap() = Some("page".into());
  let view = json!([{ "kind": "window", "id": "two" }]);
  let id = app.ask("a", view).await["check"]["id"].as_str().unwrap().to_owned();
  tokio::time::sleep(Duration::from_secs(5)).await;
  let yes = json!([{ "kind": "approve", "check": id, "message": "7", "agoMs": 1000 }]);
  // Another controller holds no yes of its own while the window is held.
  assert_eq!(app.ask("b", yes.clone()).await["code"], "window-busy");
  app.ask("a", json!([{ "kind": "done" }])).await;

  app.pc.dropped.store(true, Ordering::Relaxed);
  app.pc.pressing.store(true, Ordering::Relaxed);
  assert_eq!(app.ask("b", yes.clone()).await["code"], "person-active");
  tokio::time::sleep(Duration::from_secs(5)).await;
  assert_eq!(app.ask("b", yes).await["ok"], false);
  assert_eq!(clicks(&app), 1);
}

#[tokio::test(start_paused = true)]
async fn a_cut_takes_hold_while_a_checks_window_hangs() {
  let (orders, handed) = mpsc::unbounded_channel();
  let pc = Pc::default();
  *pc.orders.lock().unwrap() = Some(handed);
  *pc.check.lock().unwrap() = Some("page".into());
  let app = app_of(pc, kept("hung"));
  app.ask("a", json!([{ "kind": "window", "id": "two" }])).await;
  app.pc.hung.store(true, Ordering::Relaxed);
  tokio::time::sleep(Duration::from_secs(10)).await;
  orders.send(Order::CutAll).unwrap();
  tokio::time::sleep(Duration::from_secs(1)).await;
  assert!(app.control.standing().all);
}

#[tokio::test(start_paused = true)]
async fn a_request_with_one_action_that_does_not_read_does_nothing() {
  let app = app_on(kept("unread"));
  let actions = json!([
    { "kind": "window", "id": "one" },
    { "kind": "type", "text": "x" },
    { "kind": "click", "x": 1 },
  ]);
  let refused = app.ask("a", actions).await;
  assert_eq!((refused["ok"].clone(), refused["did"].clone()), (json!(false), json!(0)), "{refused}");
  assert!(app.pc.did().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_says_whether_open_started_a_window_or_went_on_in_one() {
  let app = app_on(kept("opened"));
  let open = json!([{ "kind": "open", "program": "editor" }]);
  assert_eq!(app.ask("a", open.clone()).await["opened"], "new");
  assert_eq!(app.ask("a", open).await["opened"], "reused");
}

fn engine(test: &str) -> (Pc, Arc<Control<Pc>>, mpsc::UnboundedSender<DuplexStream>, JoinHandle<()>) {
  let pc = Pc::default();
  let (_lock, locked) = watch::channel(false);
  let control = Control::resident(pc.clone(), Cuts::load(kept(test)).0, locked, "new");
  let (streams, handed) = mpsc::unbounded_channel();
  let serving = tokio::spawn(Arc::clone(&control).serve(handed));
  (pc, control, streams, serving)
}

async fn line(streams: &mpsc::UnboundedSender<DuplexStream>, line: &str) -> BufReader<DuplexStream> {
  let (mut near, far) = tokio::io::duplex(64 * 1024);
  streams.send(far).unwrap();
  near.write_all(line.as_bytes()).await.unwrap();
  BufReader::new(near)
}

fn wanting(version: &str, key: &str, actions: Value) -> String {
  let mut request = request(key, actions);
  request["engine"] = json!(version);
  format!("{request}\n")
}

#[tokio::test(start_paused = true)]
async fn a_still_engine_of_another_version_does_nothing_and_leaves() {
  let (pc, _control, streams, serving) = engine("outdated");
  let refused = answer(line(&streams, &wanting("newer", "a", typing("one", &["x"]))).await).await;
  assert_eq!((refused["code"].clone(), refused["did"].clone()), (json!("engine-outdated"), json!(0)));
  serving.await.unwrap();
  assert!(pc.did().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_engine_somebody_is_attached_to_stays_and_works_for_another_version() {
  let (pc, _control, streams, serving) = engine("attached");
  let own = wanting("new", "a", typing("one", &["first"]));
  assert_eq!(answer(line(&streams, &own).await).await["ok"], true);
  let other = wanting("newer", "b", typing("two", &["second"]));
  assert_eq!(answer(line(&streams, &other).await).await["ok"], true);
  assert!(!serving.is_finished());
  assert_eq!(pc.did(), ["a types first", "b types second"]);
}

#[tokio::test(start_paused = true)]
async fn a_yielding_engine_ends_the_call_under_way_first_and_takes_no_other() {
  let (pc, _control, streams, serving) = engine("yield");
  let held = line(&streams, &wanting("new", "a", typing("one", &["held"]))).await;
  pc.until("a types held").await;
  assert_eq!(answer(line(&streams, YIELD).await).await["ok"], true);
  let late = line(&streams, &wanting("new", "b", typing("two", &["late"]))).await;
  assert_eq!(answer(late).await["code"], "engine-outdated");
  assert!(!serving.is_finished());

  pc.release.notify_one();
  assert_eq!(answer(held).await["ok"], true);
  serving.await.unwrap();
  assert_eq!(pc.did(), ["a types held"]);
}

#[tokio::test(start_paused = true)]
async fn the_app_refuses_to_yield_and_looks_at_no_version() {
  let app = app_on(kept("no-yield"));
  assert_eq!(answer(line(&app.streams, YIELD).await).await["ok"], false);
  let other = wanting("newer", "a", typing("one", &["x"]));
  assert_eq!(answer(line(&app.streams, &other).await).await["ok"], true);
}

#[tokio::test(start_paused = true)]
async fn a_cut_kept_at_the_old_place_holds_once_moved() {
  let old = kept("moved-from");
  let new = kept("moved-to");
  Cuts::load(old.clone()).0.cut("a", "A").unwrap();

  let (cuts, unread) = Cuts::load_moved(new.clone(), &old);
  assert!(unread.is_none() && cuts.is_cut("a") && !cuts.is_cut("b"), "{unread:?}");
  assert!(!old.exists());
  assert!(Cuts::load(new).0.is_cut("a"));
}

#[tokio::test(start_paused = true)]
async fn the_app_answers_by_a_cut_written_after_it_loaded_its_cuts() {
  let path = kept("reload");
  let (_lock, locked) = watch::channel(false);
  let control = Control::new(Pc::default(), Cuts::load(path.clone()).0, locked);
  Cuts::load(path).0.cut("a", "A").unwrap();
  let (streams, handed) = mpsc::unbounded_channel();
  tokio::spawn(control.serve_app(handed, |_, _| {}));
  let asked = line(&streams, &format!("{}\n", request("a", json!([{ "kind": "windows" }])))).await;
  assert_eq!(answer(asked).await["code"], "cut");
}

#[tokio::test(start_paused = true)]
async fn an_engine_leaves_only_once_it_has_been_still_long_enough() {
  let (pc, control, streams, serving) = engine("idle");
  let most = Duration::from_secs(60);
  let idle = Arc::clone(&control);
  tokio::spawn(async move { idle.leave_when_idle(most).await });
  let held = line(&streams, &wanting("new", "a", typing("one", &["held"]))).await;
  pc.until("a types held").await;
  tokio::time::sleep(most * 10).await;
  assert!(!serving.is_finished());

  pc.release.notify_one();
  assert_eq!(answer(held).await["ok"], true);
  // Still attached for its presence, and then still for less than asked.
  tokio::time::sleep(Duration::from_secs(150)).await;
  assert!(!serving.is_finished());
  tokio::time::sleep(most).await;
  serving.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_look_reads_the_window_once_not_at_all_for_the_list_and_waits_only_after_something_done() {
  let app = app_on(kept("look"));
  let reads = || app.pc.reads.load(Ordering::Relaxed);
  let waits = || std::mem::take(&mut *app.pc.waits.lock().unwrap());
  let view = json!([{ "kind": "window", "id": "two" }, { "kind": "view" }]);
  app.ask("a", view.clone()).await;
  assert_eq!((reads(), waits()), (1, vec![None]));

  let listed = app.ask("a", json!([{ "kind": "windows" }])).await;
  assert_eq!((reads(), waits()), (1, Vec::new()));
  assert_eq!(
    (listed["holders"][0]["label"].clone(), listed["window"].clone()),
    (json!("A"), Value::Null)
  );

  app.pc.slow.store(true, Ordering::Relaxed);
  app.ask("a", json!([{ "kind": "click", "x": 1, "y": 1 }])).await;
  // The one read ahead of the click and the one of the look, and what moved while the first ran is no answer.
  let clicked = *app.pc.clicked.lock().unwrap();
  assert_eq!((reads(), waits()), (3, vec![clicked]));

  *app.pc.check.lock().unwrap() = Some("page".into());
  let checked = app.ask("a", view).await;
  assert_eq!(
    (checked["check"]["state"].clone(), checked["whole"].clone()),
    (json!("waiting"), json!("picture"))
  );
  assert_eq!(reads(), 4);
}

#[tokio::test(start_paused = true)]
async fn inputs_follow_each_other_without_a_read_between_them_only_where_no_web_page_shows() {
  for (window, reads, seconds) in [("one", 3, 2), ("web", 6, 6)] {
    let app = app_on(kept(&format!("follow-{window}")));
    app.pc.slow.store(true, Ordering::Relaxed);
    let asked = Instant::now();
    let done = app.ask("a", typing(window, &["a", "b", "c", "d", "e"])).await;
    assert_eq!((done["ok"].clone(), done["did"].clone()), (json!(true), json!(6)), "{done}");
    // One read ahead of the first, one beside the rest or one ahead of each, and the one of the look.
    assert_eq!(app.pc.reads.load(Ordering::Relaxed), reads, "{window}");
    assert_eq!(asked.elapsed(), Duration::from_secs(seconds), "{window}");
  }
}

#[tokio::test(start_paused = true)]
async fn a_check_that_appears_between_two_inputs_stops_those_left() {
  for window in ["two", "web"] {
    let app = app_on(kept(&format!("appears-{window}")));
    let stopped = app.ask("a", typing(window, &["a", "raise", "c", "d"])).await;
    assert_eq!(
      (stopped["code"].clone(), stopped["did"].clone()),
      (json!("human-check"), json!(3)),
      "{stopped}"
    );
    assert_eq!(app.pc.did(), ["a types a".into(), "a types raise".into(), format!("a shows {window}")]);
  }
}

fn button(id: &str, name: &str) -> Element {
  Element {
    id: id.into(),
    role: "Button".into(),
    name: name.into(),
    rect: [0, 0, 9, 9],
    label: name.into(),
    text: false,
    acts: true,
  }
}

#[tokio::test(start_paused = true)]
async fn a_control_is_pressed_by_its_name_once_it_appears_and_only_where_one_bears_it() {
  let app = app_on(kept("named"));
  let press = |window: &str| json!([{ "kind": "window", "id": window }, { "kind": "click", "name": "OK" }]);
  let pc = app.pc.clone();
  tokio::spawn(async move {
    tokio::time::sleep(Duration::from_millis(500)).await;
    pc.controls.lock().unwrap().push(button("1.ok", "OK"));
  });
  let done = app.ask("a", press("one")).await;
  assert_eq!((done["ok"].clone(), done["did"].clone()), (json!(true), json!(2)), "{done}");
  assert_eq!(*app.pc.places.lock().unwrap(), [r#"Control("1.ok")"#]);

  *app.pc.check.lock().unwrap() = Some("page".into());
  let checked = app.ask("b", press("two")).await;
  assert_eq!(checked["code"], "human-check", "{checked}");

  app.pc.controls.lock().unwrap().push(button("1.other", "OK"));
  let twice = app.ask("a", press("one")).await;
  assert_eq!((twice["ok"].clone(), twice["did"].clone()), (json!(false), json!(1)), "{twice}");

  app.pc.controls.lock().unwrap().clear();
  let asked = Instant::now();
  let absent = app.ask("a", press("one")).await;
  assert_eq!(absent["code"], "stale", "{absent}");
  assert_eq!(asked.elapsed(), Duration::from_secs(1));
  assert_eq!(clicks(&app), 1);

  app.pc.late.lock().unwrap().push(button("2.ok", "OK"));
  assert_eq!(app.ask("a", press("one")).await["ok"], true);
  assert_eq!(clicks(&app), 2);
}

#[tokio::test(start_paused = true)]
async fn an_answer_tells_how_long_each_action_took_and_which_borrowed_the_real_hand() {
  let app = app_on(kept("took"));
  app.pc.slow.store(true, Ordering::Relaxed);
  let done = app.ask("a", typing("web", &["a", "real"])).await;
  let actions = &done["took"]["actions"];
  assert_eq!(
    *actions,
    json!([
      { "ms": 0 },
      { "ms": 1000, "input": "virtual", "effect": true },
      { "ms": 1000, "input": "real", "effect": true },
    ]),
    "{done}"
  );
  assert_eq!(done["took"]["controls"], 1000, "{done}");
}

// A live call of `key` on window `one`, its first picture not read yet.
async fn watch(app: &App, key: &str) -> BufReader<DuplexStream> {
  app.ask(key, json!([{ "kind": "window", "id": "one" }])).await;
  let mut live = request(key, json!([]));
  live["live"] = json!({ "width": 1280 });
  app.send(live).await
}

fn pictures_alone(key: &str) -> Value {
  let mut live = request(key, json!([]));
  live["live"] = json!({ "width": 1280, "picturesOnly": true });
  live
}

// A watching of pictures alone of window `one`, past its first picture.
async fn sight(app: &App, key: &str) -> BufReader<DuplexStream> {
  app.ask(key, json!([{ "kind": "window", "id": "one" }])).await;
  let mut stream = app.send(pictures_alone(key)).await;
  let first = heard(&mut stream).await;
  assert_eq!((&first["live"], &first["n"]), (&json!("frame"), &json!(1)), "{first}");
  stream
}

async fn heard(stream: &mut BufReader<DuplexStream>) -> Value {
  let mut line = String::new();
  stream.read_line(&mut line).await.unwrap();
  serde_json::from_str(&line).unwrap()
}

async fn say(stream: &mut BufReader<DuplexStream>, line: Value) {
  stream.get_mut().write_all(format!("{line}\n").as_bytes()).await.unwrap();
}

async fn act(stream: &mut BufReader<DuplexStream>, id: u64, action: Value) {
  say(stream, json!({ "live": "act", "id": id, "frame": 1, "action": action })).await;
}

// The next `did`, pictures aside.
async fn did(stream: &mut BufReader<DuplexStream>) -> Value {
  loop {
    let line = heard(stream).await;
    if line["live"] == "did" {
      return line;
    }
  }
}

// The answer that ends the call.
async fn last(stream: &mut BufReader<DuplexStream>) -> Value {
  loop {
    let line = heard(stream).await;
    if line["live"].is_null() {
      return line;
    }
  }
}

fn stroke(points: &[[i32; 2]], hold: bool) -> Value {
  let points: Vec<Value> = points.iter().map(|[x, y]| json!({ "x": x, "y": y })).collect();
  json!({ "kind": "stroke", "points": points, "hold": hold })
}

#[tokio::test(start_paused = true)]
async fn nothing_of_the_screen_is_sent_where_the_notice_cannot_show() {
  let app = app_on(kept("blind"));
  app.pc.blind.store(true, Ordering::Relaxed);
  let mut stream = watch(&app, "a").await;
  let first = heard(&mut stream).await;
  assert!(first["live"].is_null(), "{first}");
  assert_eq!(
    (&first["code"], &first["took"]["live"]["frames"]),
    (&json!("notice-not-shown"), &json!(0))
  );
  assert!(app.pc.moved_windows.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_watching_that_ends_at_a_check_leaves_the_window_of_it_in_front() {
  let app = app_on(kept("live-check"));
  let mut stream = watch(&app, "a").await;
  heard(&mut stream).await;
  *app.pc.check.lock().unwrap() = Some("page".into());
  // The point lies over the window the check stands in.
  act(&mut stream, 1, json!({ "kind": "click", "x": 600, "y": 20 })).await;
  assert_eq!(last(&mut stream).await["code"], "human-check");
  assert!(!app.pc.fronts.lock().unwrap().contains(&"a releases".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn however_a_watching_ends_the_button_comes_up_and_the_real_hand_goes_back() {
  for way in ["esc", "gone", "silence", "end"] {
    let app = app_on(kept(&format!("live-{way}")));
    let mut stream = watch(&app, "a").await;
    let first = heard(&mut stream).await;
    assert_eq!((&first["live"], &first["n"]), (&json!("frame"), &json!(1)), "{first}");
    act(&mut stream, 1, stroke(&[[10, 10], [20, 10]], true)).await;
    assert!(did(&mut stream).await["code"].is_null());
    assert!(app.pc.down.load(Ordering::Relaxed));
    assert!(app.pc.held.load(Ordering::Relaxed), "{way}");

    let began = Instant::now();
    match way {
      "esc" => {
        app.pc.person.notify_waiters();
        assert_eq!(last(&mut stream).await["code"], "person-active");
      }
      "gone" => {
        drop(stream);
        app.pc.until("returned").await;
      }
      "silence" => {
        assert_eq!(last(&mut stream).await["ok"], true);
        assert_eq!(began.elapsed(), Duration::from_secs(10), "{way}");
      }
      _ => {
        say(&mut stream, json!({ "live": "end" })).await;
        let ended = last(&mut stream).await;
        assert_eq!((&ended["ok"], &ended["took"]["live"]["actions"]), (&json!(true), &json!(1)), "{ended}");
      }
    }
    assert!(!app.pc.down.load(Ordering::Relaxed), "{way}");
    assert!(!app.pc.held.load(Ordering::Relaxed), "{way}");
    assert!(app.pc.did().contains(&"returned".to_owned()), "{way}");
    // The window watched goes back, the button up already.
    assert!(app.pc.fronts.lock().unwrap().contains(&"a releases".to_owned()), "{way}");
    app.pc.person.notify_waiters();
    let other = app.ask("b", typing("game", &["real next"])).await;
    assert_eq!(other["ok"], true, "{way}: {other}");
  }
}

#[tokio::test(start_paused = true)]
async fn a_hold_of_a_watching_lasts_an_act_or_a_held_button_and_ten_seconds_at_most() {
  let app = app_on(kept("live-hold"));
  let mut stream = watch(&app, "a").await;
  heard(&mut stream).await;
  let held = || app.pc.held.load(Ordering::Relaxed);
  act(&mut stream, 1, json!({ "kind": "click", "x": 10, "y": 20 })).await;
  assert!(did(&mut stream).await["code"].is_null());
  assert!(!held());

  act(&mut stream, 2, stroke(&[[10, 10], [20, 10]], true)).await;
  assert!(did(&mut stream).await["code"].is_null());
  for _ in 0..3 {
    assert!(held() && app.pc.down.load(Ordering::Relaxed));
    tokio::time::sleep(Duration::from_secs(3)).await;
    say(&mut stream, json!({ "live": "seen", "frame": 1 })).await;
  }
  tokio::time::sleep(Duration::from_secs(2)).await;
  assert!(!held() && !app.pc.down.load(Ordering::Relaxed));
  act(&mut stream, 3, json!({ "kind": "click", "x": 10, "y": 20 })).await;
  assert!(did(&mut stream).await["code"].is_null());
  // A wheel goes from behind.
  let wheel = json!({ "kind": "wheel", "x": 10, "y": 20, "dy": 3 });
  app.pc.pressing.store(true, Ordering::Relaxed);
  act(&mut stream, 4, wheel.clone()).await;
  assert!(did(&mut stream).await["code"].is_null());
  // Over a window that fills its monitor it is the real one, under a hold.
  app.pc.full.store(true, Ordering::Relaxed);
  act(&mut stream, 5, wheel.clone()).await;
  assert_eq!(did(&mut stream).await["code"], "person-active");
  app.pc.pressing.store(false, Ordering::Relaxed);
  act(&mut stream, 6, wheel).await;
  assert!(did(&mut stream).await["code"].is_null());
  assert!(!held());
}

#[tokio::test(start_paused = true)]
async fn a_stop_leaves_the_watching_on_and_a_newer_stroke_takes_the_points_left() {
  let app = app_on(kept("live-stop"));
  app.pc.paced.store(true, Ordering::Relaxed);
  let mut stream = watch(&app, "a").await;
  heard(&mut stream).await;
  let long = stroke(&[[10, 10], [20, 10], [30, 10], [40, 10]], false);

  act(&mut stream, 1, long.clone()).await;
  app.pc.until("a draws 110,10-120,10").await;
  say(&mut stream, json!({ "live": "stop" })).await;
  let stopped = did(&mut stream).await;
  assert_eq!((&stopped["id"], stopped["message"].is_string()), (&json!(1), true), "{stopped}");
  assert!(!app.pc.down.load(Ordering::Relaxed));
  act(&mut stream, 2, json!({ "kind": "click", "x": 10, "y": 20 })).await;
  let clicked = did(&mut stream).await;
  assert_eq!((&clicked["id"], clicked["message"].is_null()), (&json!(2), true), "{clicked}");

  let before = app.pc.did().len();
  act(&mut stream, 3, long).await;
  app.pc.until("a draws 110,10-120,10").await;
  while app.pc.did().len() == before {
    tokio::task::yield_now().await;
  }
  act(&mut stream, 4, stroke(&[[50, 50], [60, 50]], false)).await;
  assert_eq!(did(&mut stream).await["id"], 3);
  let newer = did(&mut stream).await;
  assert_eq!((&newer["id"], newer["message"].is_null()), (&json!(4), true), "{newer}");
  assert_eq!(
    app.pc.did()[before..],
    ["a draws 110,10-120,10", "a draws 120,10-150,50", "a draws 150,50-160,50", "a lifts",]
  );
}

#[tokio::test(start_paused = true)]
async fn a_live_press_reaches_no_window_of_anothers_none_that_changed_and_none_with_a_check() {
  let app = app_on(kept("live-gates"));
  assert_eq!(app.ask("b", typing("game", &["theirs"])).await["ok"], true);
  let mut stream = watch(&app, "a").await;
  heard(&mut stream).await;

  act(&mut stream, 1, json!({ "kind": "click", "x": 10, "y": 450 })).await;
  assert_eq!(did(&mut stream).await["code"], "window-busy");

  act(&mut stream, 2, stroke(&[[10, 10], [200, 10]], true)).await;
  assert!(did(&mut stream).await["code"].is_null());
  app.pc.painted.lock().unwrap().push([200, 10]);
  // The stroke that goes on presses nothing, and draws over what changed.
  act(&mut stream, 3, stroke(&[[200, 10], [220, 10]], false)).await;
  assert!(did(&mut stream).await["code"].is_null());
  act(&mut stream, 4, json!({ "kind": "click", "x": 200, "y": 10 })).await;
  assert_eq!(did(&mut stream).await["code"], "stale");

  *app.pc.check.lock().unwrap() = Some("page".into());
  act(&mut stream, 5, json!({ "kind": "click", "x": 550, "y": 100 })).await;
  assert_eq!(did(&mut stream).await["code"], "human-check");
  let ended = last(&mut stream).await;
  assert_eq!(
    (&ended["code"], &ended["window"]["id"]),
    (&json!("human-check"), &json!("two")),
    "{ended}"
  );
  assert!(ended["check"].is_object(), "{ended}");
  assert!(!app.pc.did().iter().any(|done| done.contains("presses")), "{:?}", app.pc.did());
}

#[tokio::test(start_paused = true)]
async fn pictures_alone_go_on_beside_the_calls_that_act_and_hold_nothing_they_need() {
  let app = app_on(kept("beside"));
  let mut stream = sight(&app, "a").await;
  app.pc.waits.lock().unwrap().clear();

  // The same controller acts at once, and nothing waits for the screen to settle.
  assert_eq!(app.ask("a", typing("one", &["x"])).await["ok"], true);
  assert_eq!(app.pc.waits.lock().unwrap().as_slice(), [None]);
  app.pc.painted.lock().unwrap().push([5, 5]);
  say(&mut stream, json!({ "live": "seen", "frame": 1 })).await;
  assert_eq!(heard(&mut stream).await["n"], 2);
  assert!(app.pc.desks.lock().unwrap().iter().all(|&beside| beside));
  assert!(app.pc.fronts.lock().unwrap().iter().all(|front| !front.contains("lent")));
  assert!(app.pc.moved_windows.lock().unwrap().is_empty());

  // The watching leaves while a borrowed action of the same controller goes on: nothing of it is let go.
  let borrowing = app.send(request("a", typing("one", &["real-hang"]))).await;
  app.pc.until("a borrows").await;
  app.pc.painted.lock().unwrap().push([9, 9]);
  say(&mut stream, json!({ "live": "seen", "frame": 2 })).await;
  assert_eq!(heard(&mut stream).await["n"], 3);
  drop(stream);
  app.pc.until("a unwatched").await;
  assert!(!app.pc.did().iter().any(|done| done == "a halted" || done == "returned"));
  assert_eq!(app.ask("b", typing("two", &["real"])).await["code"], "borrow-busy");
  drop(borrowing);
  app.pc.until("a halted").await;

  app.pc.waits.lock().unwrap().clear();
  app.ask("a", typing("one", &["x"])).await;
  assert!(matches!(app.pc.waits.lock().unwrap().as_slice(), [Some(_)]));
}

#[tokio::test(start_paused = true)]
async fn a_watching_of_pictures_alone_ends_with_its_caller_the_person_or_silence_and_never_by_time() {
  for way in ["end", "silence", "cut", "lock", "act"] {
    let app = app_on(kept(&format!("sight-{way}")));
    let mut stream = sight(&app, "a").await;

    // Esc takes back what is borrowed, and nothing is.
    app.pc.person.notify_waiters();
    // Past ten minutes of a caller that is heard from, in one way: nothing but its words keeps the watching on.
    say(&mut stream, json!({ "live": "seen", "frame": 1 })).await;
    for _ in 0..if way == "end" { 70 } else { 0 } {
      tokio::time::sleep(Duration::from_secs(9)).await;
      say(&mut stream, json!({ "live": "seen", "frame": 1 })).await;
    }
    assert!(app.control.attached(), "{way}");

    match way {
      "end" => say(&mut stream, json!({ "live": "end" })).await,
      "cut" => app.control.cut("a", "A").await.unwrap(),
      "lock" => drop(app.lock.send_replace(true)),
      "act" => act(&mut stream, 1, json!({ "kind": "click", "x": 1, "y": 2 })).await,
      _ => {}
    }
    let began = Instant::now();
    let ended = last(&mut stream).await;
    let code = match way {
      "cut" => json!("cut"),
      "lock" => json!("locked"),
      _ => Value::Null,
    };
    assert_eq!(
      (&ended["ok"], &ended["code"]),
      (&json!(way == "end" || way == "silence"), &code),
      "{ended}"
    );
    assert!(way != "silence" || began.elapsed() <= Duration::from_secs(10), "{:?}", began.elapsed());
    app.pc.until("a unwatched").await;
    assert!(
      !app.pc.did().iter().any(|done| done.contains("clicks") || done.contains("presses")),
      "{way}"
    );
  }
}

#[tokio::test(start_paused = true)]
async fn pictures_alone_are_refused_with_no_window_chosen_or_no_notice_shown() {
  let app = app_on(kept("sight-refused"));
  let unchosen = answer(app.send(pictures_alone("a")).await).await;
  assert_eq!(unchosen["ok"], false, "{unchosen}");

  app.ask("a", json!([{ "kind": "window", "id": "one" }])).await;
  app.pc.blind.store(true, Ordering::Relaxed);
  let refused = answer(app.send(pictures_alone("a")).await).await;
  assert_eq!(
    (&refused["code"], &refused["took"]["live"]["frames"]),
    (&json!("notice-not-shown"), &json!(0)),
    "{refused}"
  );
  assert!(app.pc.desks.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_yielding_engine_ends_a_watching_that_would_keep_it_for_good() {
  let (_, _control, streams, serving) = engine("yield-watched");
  answer(line(&streams, &wanting("new", "a", json!([{ "kind": "window", "id": "one" }]))).await).await;
  let mut stream = line(&streams, &format!("{}\n", pictures_alone("a"))).await;
  assert_eq!(heard(&mut stream).await["live"], "frame");
  assert_eq!(answer(line(&streams, YIELD).await).await["ok"], true);
  assert_eq!(last(&mut stream).await["code"], "engine-outdated");
  serving.await.unwrap();
}
