// The rules of the PC's controls over a stand-in platform, spoken to over the wire.

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jake_control::Control;
use jake_control::check::{Found, Kind};
use jake_control::cuts::Cuts;
use jake_control::panel::{Order, Standing};
use jake_control::platform::{
  Contents, Cursors, Desktop, Effect, Hands, Opened, Person, Pictures, Reading, Refusal, Screen, Sent,
  Unperformed,
};
use jake_control::wire::{Code, Controller, Element, Input, Target, Window, YIELD};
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
  /// The window the person has in front.
  fronted: Arc<Mutex<Option<String>>>,
  /// What was brought to the front or sent behind, apart from what was done in a window.
  moved_windows: Arc<Mutex<Vec<String>>>,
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
  /// Whether no window comes to the front.
  stuck: Arc<AtomicBool>,
  /// Whether an input from behind works a control itself.
  acts: Arc<AtomicBool>,
  /// Lets typed `held` end.
  release: Arc<Notify>,
  /// When the person's hand last moved; long ago where it never did.
  moved: Arc<Mutex<Option<Instant>>>,
  orders: Arc<Mutex<Option<mpsc::UnboundedReceiver<Order>>>>,
  /// How often a window was read.
  reads: Arc<AtomicUsize>,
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

  fn in_front(&self, window: &str) -> bool {
    self.fronted.lock().unwrap().as_deref() == Some(window)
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

  async fn settled(&self, _: &str, _: &str, _: Option<Instant>) -> Result<(), Refusal> {
    Ok(())
  }

  async fn still(&self, window: &str, since: Option<Instant>) -> Result<(), Refusal> {
    self.waits.lock().unwrap().push(since);
    if window == "cover" && self.closing.load(Ordering::Relaxed) {
      self.covered.store(false, Ordering::Relaxed);
      return Err(Refusal::plain("The window closed."));
    }
    Ok(())
  }

  async fn pictures(&self, _: &str, _: &str, whole: bool) -> Result<Pictures, Refusal> {
    Ok(Pictures {
      whole: whole.then(|| "picture".into()),
      changes: Vec::new(),
    })
  }
}

impl Hands for Pc {
  async fn perform(&self, key: &str, _: &str, input: &Input) -> Result<Sent, Unperformed> {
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

  async fn front(&self, key: &str, window: &str) -> Result<(), Refusal> {
    self.moved_windows.lock().unwrap().push(format!("{key} fronts {window}"));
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

  async fn borrow(&self, key: &str, _: &str, input: &Input) -> Result<(), Refusal> {
    self.note(format!("{key} borrows"));
    let held = matches!(input, Input::Stroke { .. });
    if held || matches!(input, Input::Type { text } if text == "real-hang") {
      std::future::pending::<()>().await;
    }
    self.unseen.store(self.deaf.load(Ordering::Relaxed), Ordering::Relaxed);
    Ok(())
  }

  async fn halt(&self, key: &str) {
    self.note(format!("{key} halted"));
  }
}

impl Cursors for Pc {
  fn appear(&self, _: &Controller, _: &str) {}

  async fn present(&self, controller: &Controller, window: &str, _: [i32; 2]) {
    self.note(format!("{} shows {window}", controller.key));
  }

  fn leave(&self, _: &str) {}

  async fn borrowing(&self, _: &Controller) -> Result<(), Refusal> {
    Ok(())
  }

  fn returned(&self) {
    self.note("returned".into());
  }

  fn panel(&self, _: &Standing) {}

  fn orders(&self) -> Option<mpsc::UnboundedReceiver<Order>> {
    self.orders.lock().unwrap().take()
  }
}

impl Person for Pc {
  fn still_for(&self) -> Duration {
    self.moved.lock().unwrap().map_or(Duration::from_secs(60), |at| at.elapsed())
  }

  // `notify_waiters` reaches a `Notified` from its making on, polled or not.
  fn touched(&self) -> impl Future<Output = ()> + Send {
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
async fn the_real_keyboard_goes_to_one_controller_and_back_at_the_persons_touch() {
  let app = app_on(kept("borrow"));
  let first = app.send(request("a", typing("one", &["real-hang", "real"]))).await;
  app.pc.until("a borrows").await;
  assert_eq!(app.ask("b", typing("two", &["real"])).await["code"], "borrow-busy");

  app.pc.person.notify_waiters();
  assert_eq!(answer(first).await["code"], "person-active");
  assert_eq!(app.pc.did(), ["a borrows", "a halted", "returned"]);
  assert_eq!(app.ask("b", typing("two", &["real"])).await["ok"], true);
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
async fn a_window_the_real_mouse_was_needed_for_takes_it_from_the_first_until_the_controller_leaves() {
  let app = app_on(kept("real"));
  app.pc.dropped.store(true, Ordering::Relaxed);
  app.pc.started.store(true, Ordering::Relaxed);
  let drag = json!({ "kind": "drag", "from": { "x": 1, "y": 1 }, "to": { "x": 9, "y": 9 } });
  let from_behind = ["a drags", "a borrows", "returned"];
  let at_once = ["a borrows", "returned"];
  assert_eq!(tried(&app, "three", drag.clone()).await.1, from_behind);
  assert_eq!(tried(&app, "three", drag.clone()).await.1, at_once);

  // The person's hand stops it as it stops any borrowing.
  *app.pc.moved.lock().unwrap() = Some(Instant::now());
  let (answer, did) = tried(&app, "three", drag.clone()).await;
  assert_eq!((&answer["code"], did.len()), (&json!("person-active"), 0), "{answer}");
  *app.pc.moved.lock().unwrap() = None;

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
async fn a_window_moves_front_or_back_neither_when_another_has_it_nor_under_the_persons_hand() {
  let app = app_on(kept("front"));
  app.ask("b", typing("two", &["theirs"])).await;
  for kind in ["front", "back"] {
    let refused = app.ask("a", json!([{ "kind": kind, "id": "two" }])).await;
    assert_eq!(refused["code"], "window-busy", "{kind} {refused}");
  }

  *app.pc.moved.lock().unwrap() = Some(Instant::now());
  *app.pc.fronted.lock().unwrap() = Some("one".into());
  for kind in ["front", "back"] {
    let refused = app.ask("a", json!([{ "kind": kind, "id": "one" }])).await;
    assert_eq!(refused["code"], "person-active", "{kind} {refused}");
  }
  assert!(app.pc.moved_windows.lock().unwrap().is_empty());

  // A window the person does not have in front goes back while they work.
  assert_eq!(app.ask("a", json!([{ "kind": "back", "id": "game" }])).await["ok"], true);
  *app.pc.moved.lock().unwrap() = None;
  let fronted = app.ask("a", json!([{ "kind": "front", "id": "one" }])).await;
  assert_eq!((&fronted["ok"], &fronted["window"]["id"]), (&json!(true), &json!("one")), "{fronted}");
  assert_eq!(*app.pc.moved_windows.lock().unwrap(), ["a lowers game", "a fronts one"]);
}

#[tokio::test(start_paused = true)]
async fn a_stroke_stops_at_the_persons_touch() {
  let app = app_on(kept("stroke"));
  let points = json!([{ "x": 1, "y": 1 }, { "x": 9, "y": 9 }]);
  let actions = json!([{ "kind": "window", "id": "one" }, { "kind": "stroke", "points": points }]);
  let stream = app.send(request("a", actions)).await;
  app.pc.until("a borrows").await;
  app.pc.person.notify_waiters();
  assert_eq!(answer(stream).await["code"], "person-active");
  assert_eq!(app.pc.did(), ["a borrows", "a halted", "returned"]);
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
async fn a_panel_yes_waits_for_the_hand_to_rest_and_borrows_where_the_click_was_dropped() {
  let app = app_on(kept("panel-borrow"));
  *app.pc.check.lock().unwrap() = Some("page".into());
  app.ask("a", json!([{ "kind": "window", "id": "two" }])).await;
  let (id, _) = app.control.standing().checks[0].clone();
  app.pc.dropped.store(true, Ordering::Relaxed);
  // The hand has just pressed the panel's button.
  *app.pc.moved.lock().unwrap() = Some(Instant::now());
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
  *app.pc.moved.lock().unwrap() = Some(Instant::now());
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
