// Each stream's one request carried out under the rules every platform shares: one controller to a window, the
// person's cuts and lock, and one borrower of the real mouse and keyboard.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{
  AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep, timeout};

use crate::check::{Checks, Shown, Stage, refusal};
use crate::cuts::Cuts;
use crate::hold::HOLD_MOST;
use crate::input;
use crate::panel::{Order, Standing};
use crate::platform::{Effect, Opened, Platform, Reading, Refusal, Sent, Unperformed};
use crate::registry::{PRESENCE, Registry};
use crate::text::pieces_of;
use crate::wire::{
  Acted, Action, Answer, Button, Code, Controller, Input, Opening, Rect, Request, Road, Role, Spot, Took,
  yields,
};

/// The port the app serves through its agent.
pub const PORT: u16 = 7575;

pub(crate) const REQUEST_MOST: u64 = 1024 * 1024;
const REQUEST_WAIT: Duration = Duration::from_secs(30);
/// How long a yes given on the panel waits for the window's turn.
const TURN_WAIT: Duration = Duration::from_secs(3);
/// How often the panel is brought up to what stands.
const REFRESH: Duration = Duration::from_millis(300);
/// How often a check nobody is reading is read again, so one the person answered leaves the panel.
const RECHECK: Duration = Duration::from_secs(3);
/// How long a caller is given to close once its answer is written.
pub(crate) const CLOSE_MOST: Duration = Duration::from_secs(10);
/// How often an engine looks whether it is still.
const IDLE_POLL: Duration = Duration::from_secs(10);

/// Whether a resident engine is leaving, and the requests and presses still under way.
#[derive(Default)]
struct Duty {
  leaving: bool,
  under_way: usize,
}

// One request or press under way, until dropped.
struct Busy(watch::Sender<Duty>);

impl Drop for Busy {
  fn drop(&mut self) {
    self.0.send_modify(|duty| duty.under_way -= 1);
  }
}

/// What a read window is, as far as an input's effect is judged by it.
#[derive(Clone, Copy)]
pub(crate) struct Sees {
  bare: bool,
  web: bool,
}

impl From<&Reading> for Sees {
  fn from(reading: &Reading) -> Self {
    Self {
      bare: reading.bare,
      web: reading.web,
    }
  }
}

/// How an input borrowed for is judged, and whether it is typed key by key.
#[derive(Clone, Copy)]
struct Aim {
  judged: Judged,
  direct: bool,
}

/// How an input the engine reports as sent is judged.
#[derive(Clone, Copy)]
enum Judged {
  /// By the whole window; none where it does not read.
  Whole(Option<Sees>),
  /// By one place of it, whatever else moves.
  At(Rect),
}

impl Judged {
  /// Whether the window reports no control and shows no web page, or does not read at all.
  fn blind(self) -> bool {
    matches!(self, Self::Whole(sees) if sees.is_none_or(|sees| sees.bare && !sees.web))
  }

  /// Whether a window that dropped `input` takes its later pointer inputs from the real mouse. A web page's
  /// dropped right click says nothing of its left clicks.
  fn marks(self, input: &Input) -> bool {
    let right = matches!(
      input,
      Input::Click {
        button: Button::Right,
        ..
      }
    );
    match self {
      Self::Whole(sees) => !(right && sees.is_some_and(|sees| sees.web)),
      Self::At(_) => false,
    }
  }

  /// Whether an input that went as `by` and showed `effect` is sent again with the real mouse and keyboard. What
  /// may have been taken unseen is not, since a payment or a message would go twice.
  fn again(self, input: &Input, by: Sent, effect: Effect) -> bool {
    let right = matches!(
      input,
      Input::Click {
        button: Button::Right,
        ..
      }
    );
    let sees = match self {
      // A browser may drop a click from behind, behind other windows too.
      Self::At(_) => return effect != Effect::Shown,
      Self::Whole(sees) => sees,
    };
    let Some(sees) = sees.filter(|_| effect == Effect::Nothing) else {
      return false;
    };
    match input {
      Input::Type { .. } | Input::Keys { .. } => sees.bare,
      Input::Move { .. } => false,
      _ => {
        let worked = by == Sent::Acted && !at_a_point(input);
        // A browser may drop a posted right click, which opens a menu and sends nothing.
        (!sees.web || right) && !worked
      }
    }
  }
}

fn at_a_point(input: &Input) -> bool {
  input.spots().iter().any(|spot| matches!(spot, Spot::Point { .. }))
}

// Whether the input presses or drags at a place of the picture: a click at a point, or any drag or stroke.
fn placed(input: &Input) -> bool {
  match input {
    Input::Drag { .. } | Input::Stroke { .. } => true,
    Input::Click { .. } => at_a_point(input),
    _ => false,
  }
}

/// What one action's input came to.
#[derive(Default)]
struct Told {
  road: Option<Road>,
  effect: Option<Effect>,
}

/// The longest an input waits for a control it names to appear.
const NAMED_MOST: Duration = Duration::from_secs(5);
/// How often the window is read again while it waits.
const NAMED_POLL: Duration = Duration::from_millis(200);

/// A window that shows no web page, judged for an input, where the next input need not wait for a read of it:
/// no check for a person can stand there but one a read running beside the inputs will tell of.
pub(crate) struct Ahead {
  window: String,
  bare: bool,
  read: Option<JoinHandle<Option<Reading>>>,
}

impl Ahead {
  /// What a read just waited for lets the next input do.
  fn after(window: &str, reading: Option<&Reading>) -> Option<Self> {
    reading.filter(|reading| !reading.web).map(|reading| Self {
      window: window.to_owned(),
      bare: reading.bare,
      read: None,
    })
  }
}

/// The PC's controls as every caller reaches them.
pub struct Control<P> {
  pub(crate) platform: Arc<P>,
  pub(crate) registry: Registry,
  cuts: Cuts,
  checks: Checks,
  locked: watch::Receiver<bool>,
  // When the person last cut, or a cut controller last asked: the panel stays up for them to take it back.
  cut_at: Mutex<Option<Instant>>,
  unsaved: AtomicBool,
  /// A resident engine's own version; the app has none and never leaves.
  version: Option<String>,
  duty: watch::Sender<Duty>,
}

impl<P: Platform> Control<P> {
  pub fn new(platform: P, cuts: Cuts, locked: watch::Receiver<bool>) -> Arc<Self> {
    Self::of(platform, cuts, locked, None)
  }

  /// The controls a resident engine of `version` holds: it leaves for another version while nobody is
  /// attached, and where it is asked to yield.
  pub fn resident(
    platform: P,
    cuts: Cuts,
    locked: watch::Receiver<bool>,
    version: impl Into<String>,
  ) -> Arc<Self> {
    Self::of(platform, cuts, locked, Some(version.into()))
  }

  fn of(platform: P, cuts: Cuts, locked: watch::Receiver<bool>, version: Option<String>) -> Arc<Self> {
    Arc::new(Self {
      platform: Arc::new(platform),
      registry: Registry::default(),
      cuts,
      checks: Checks::default(),
      locked,
      cut_at: Mutex::default(),
      unsaved: AtomicBool::new(false),
      version,
      duty: watch::Sender::default(),
    })
  }

  /// Answer every stream handed over, each on a task of its own, until the streams end or a resident engine
  /// has left with everything under way done.
  pub async fn serve<S>(self: Arc<Self>, mut streams: mpsc::UnboundedReceiver<S>)
  where
    S: AsyncRead + AsyncWrite + Send + 'static,
  {
    if let Some(orders) = self.platform.orders() {
      tokio::spawn(Arc::clone(&self).show(orders));
    }
    loop {
      tokio::select! {
        biased;
        () = self.left() => return,
        stream = streams.recv() => match stream {
          Some(stream) => self.receive(stream),
          None => return,
        },
      }
    }
  }

  /// The app's serving: on Windows it first takes the PC's pipe, from a resident engine too, and answers what
  /// comes through it; the streams handed over wait meanwhile. `tell` is handed what goes to the log.
  pub async fn serve_app<S>(
    self: Arc<Self>,
    streams: mpsc::UnboundedReceiver<S>,
    tell: impl Fn(&'static str, String) + Clone + Send + 'static,
  ) where
    S: AsyncRead + AsyncWrite + Send + 'static,
  {
    #[cfg(windows)]
    let pipe = crate::windows::pipe::take().await;
    // What the engine wrote while it left stands, before any caller is answered.
    if let Some(reason) = self.cuts.reload() {
      tell("control-cuts-unread", reason);
    }
    #[cfg(windows)]
    match pipe {
      Ok(pipe) => {
        let (control, tell) = (Arc::clone(&self), tell.clone());
        tokio::spawn(async move {
          if let Err(error) = pipe.serve(control).await {
            tell("control-pipe-lost", error.to_string());
          }
        });
      }
      Err(reason) => tell("control-pipe-unheld", reason),
    }
    self.serve(streams).await;
  }

  /// Answer one stream on a task of its own, under way from this call on.
  pub(crate) fn receive<S>(self: &Arc<Self>, stream: S)
  where
    S: AsyncRead + AsyncWrite + Send + 'static,
  {
    let busy = self.busy();
    let control = Arc::clone(self);
    tokio::spawn(async move {
      control.answer(stream).await;
      drop(busy);
    });
  }

  fn busy(&self) -> Busy {
    self.duty.send_modify(|duty| duty.under_way += 1);
    Busy(self.duty.clone())
  }

  /// Resolves once a resident engine takes nothing more to do.
  pub async fn leaving(&self) {
    // The sender is this control's own, so the wait never fails.
    let _ = self.duty.subscribe().wait_for(|duty| duty.leaving).await;
  }

  /// Resolves once a resident engine is leaving and everything under way is done.
  pub async fn left(&self) {
    let _ = self.duty.subscribe().wait_for(|duty| duty.leaving && duty.under_way == 0).await;
  }

  /// Leave once nobody has been attached and no panel has stood for `most`, with nothing under way.
  pub async fn leave_when_idle(&self, most: Duration) {
    let mut still_since = Instant::now();
    loop {
      sleep(IDLE_POLL).await;
      if self.standing().visible {
        still_since = Instant::now();
      } else if still_since.elapsed() >= most {
        let leaves = self.duty.send_if_modified(|duty| {
          let still = duty.under_way == 0 && !self.attached();
          duty.leaving |= still;
          still
        });
        if leaves {
          return;
        }
      }
    }
  }

  fn yield_asked(&self) -> Answer {
    if self.version.is_none() {
      return refused(Refusal::plain("This app does not yield."), 0);
    }
    self.duty.send_modify(|duty| duty.leaving = true);
    Answer {
      ok: true,
      ..Answer::default()
    }
  }

  // Whether this engine leaves the request to another: it is leaving, or starts to for a caller that wants
  // another version while nobody is attached.
  fn outdated(&self, wanted: Option<&str>) -> bool {
    let Some(version) = &self.version else {
      return false;
    };
    let mut leaving = false;
    self.duty.send_if_modified(|duty| {
      let starts = !duty.leaving && wanted.is_some_and(|wanted| wanted != version) && !self.attached();
      duty.leaving |= starts;
      leaving = duty.leaving;
      starts
    });
    leaving
  }

  /// Whether any controller is attached.
  pub fn attached(&self) -> bool {
    !self.registry.attached().is_empty()
  }

  /// The person's cuts, which the app's screen code lifts.
  pub fn cuts(&self) -> &Cuts {
    &self.cuts
  }

  /// Who is at work and who is cut off, as the person's screen shows it.
  pub fn standing(&self) -> Standing {
    let mut attached: Vec<(String, String)> = self
      .registry
      .attached()
      .into_iter()
      .filter(|key| !self.cuts.is_cut(key))
      .map(|key| {
        let label = self.registry.label(&key);
        (key, label)
      })
      .collect();
    attached.sort();
    let recent = self.cut_at().is_some_and(|at| at.elapsed() < PRESENCE);
    let held = self.checks.all();
    let asked = |stage| {
      held
        .iter()
        .filter(move |held| held.shown.state == stage)
        .map(|held| (held.shown.id.clone(), held.finder.label.clone()))
        .collect::<Vec<_>>()
    };
    let (waiting, handed) = (asked(Stage::Waiting), asked(Stage::Person));
    Standing {
      visible: !attached.is_empty() || recent || !waiting.is_empty() || !handed.is_empty(),
      checks: waiting,
      handed,
      attached,
      cut: self.cuts.named().into_iter().collect(),
      all: self.cuts.all(),
      unsaved: self.unsaved.load(Ordering::Relaxed),
    }
  }

  /// Do what the person ordered on their own screen.
  pub async fn obey(self: &Arc<Self>, order: Order) -> std::io::Result<()> {
    let done = match order {
      Order::Approve { id } => {
        self.press_for_person(&id).await;
        return Ok(());
      }
      Order::Cut { key, label } => self.cut(&key, &label).await,
      Order::CutAll => self.cut_all().await,
      Order::Allow { key } => self.cuts.allow(&key),
      Order::AllowAll => self
        .cuts
        .named()
        .keys()
        .try_for_each(|key| self.cuts.allow(key))
        .and_then(|()| self.cuts.allow_all()),
    };
    self.unsaved.store(done.is_err(), Ordering::Relaxed);
    done
  }

  // The yes given on the panel: the press is made as the controller that came upon the check, under every bar a
  // call of its stands under. What refuses it leaves the check waiting on the panel.
  async fn press_for_person(self: &Arc<Self>, id: &str) {
    let Some(held) = self.checks.get(id) else {
      return;
    };
    let _busy = self.busy();
    let key = held.finder.key.clone();
    let lane = self.registry.lane(&key);
    let pressed = async {
      let _lane = lane.lock().await;
      let _call = self.registry.enter(&key);
      self.registry.name(&key, &held.finder.label);
      self.take(&held.finder, &held.window, TURN_WAIT).await?;
      self.press_check(&held.finder, &held.window, id, &mut Told::default()).await
    };
    let stopped = tokio::select! {
      biased;
      _ = self.barred(&key) => true,
      _ = pressed => false,
    };
    if stopped {
      self.platform.halt(&key).await;
      self.platform.settle(&key, true).await;
      if self.registry.borrows(&key) {
        self.platform.returned();
      }
    }
    self.tidy(&key);
  }

  // Read the window for a check and bring a new one before the person. A window that does not read keeps the
  // check it held.
  async fn checked(
    &self,
    controller: &Controller,
    window: &str,
    reading: Option<&Reading>,
  ) -> Option<Shown> {
    let Some(reading) = reading else {
      return self.checks.on(window);
    };
    let (shown, fresh) = self.checks.see(window, reading.check.clone(), controller)?;
    if fresh {
      let [x, y, width, height] = shown.rect;
      let at = [x + width / 2, y + height / 2];
      self.platform.present(controller, window, at, shown.state == Stage::Waiting).await;
    }
    Some(shown)
  }

  // The one press a yes gives, on the check and page it was given for.
  async fn press_check(
    &self,
    controller: &Controller,
    window: &str,
    id: &str,
    told: &mut Told,
  ) -> Result<(), Refusal> {
    let reading = self.platform.reading(window).await;
    let Some(reading) = reading else {
      return Err(Refusal::plain("The window could not be read again, so nothing was pressed."));
    };
    self.checked(controller, window, Some(&reading)).await;
    if self.checks.get(id).is_none_or(|held| held.window != window) {
      return Err(Refusal::coded(
        Code::Stale,
        "The page or its check changed, so the yes no longer holds.",
      ));
    }
    let ([x, y, width, height], pressing) = self.checks.press(id)?;
    let click = Input::Click {
      at: Spot::Point {
        x: x + width / 2,
        y: y + height / 2,
      },
      button: Button::Left,
      count: 1,
    };
    // A browser may drop a click from behind and say it was sent, which only the picture tells.
    let sent = AtomicBool::new(false);
    let judged = Judged::At([x, y, width, height]);
    let pressed = self.input(controller, window, &click, judged, &sent, told).await;
    // A click that may have reached the box spends the yes, whatever failed after it.
    if pressed.is_err() && !sent.load(Ordering::Relaxed) {
      pressing.refused();
    }
    pressed
  }

  // Bring the checks held up to their windows, showing nothing and moving no cursor: whoever was cut off or left
  // is not worked for.
  async fn recheck(self: Arc<Self>) {
    let Ok(windows) = self.platform.windows().await else {
      return;
    };
    for held in self.checks.all() {
      if !windows.iter().any(|window| window.id == held.window) {
        self.checks.close(&held.window);
      } else if let Some(reading) = self.platform.reading(&held.window).await {
        self.checks.refresh(&held.window, reading.check);
      }
    }
  }

  async fn show(self: Arc<Self>, mut orders: mpsc::UnboundedReceiver<Order>) {
    let mut shown = Standing::default();
    let mut rechecked = Instant::now();
    let mut rechecking: Option<JoinHandle<()>> = None;
    loop {
      tokio::select! {
        order = orders.recv() => {
          let Some(order) = order else {
            return;
          };
          // A press takes seconds, and a cut must not wait behind it.
          if matches!(order, Order::Approve { .. }) {
            let control = Arc::clone(&self);
            tokio::spawn(async move { control.obey(order).await });
          } else {
            // The panel says so where it could not be written.
            let _ = self.obey(order).await;
          }
        }
        () = sleep(REFRESH) => {}
      }
      // A window that hangs while it is read must hold up no order of the person's.
      if rechecked.elapsed() >= RECHECK && rechecking.as_ref().is_none_or(JoinHandle::is_finished) {
        rechecked = Instant::now();
        rechecking = Some(tokio::spawn(Arc::clone(&self).recheck()));
      }
      let standing = self.standing();
      if standing != shown {
        self.platform.panel(&standing);
        shown = standing;
      }
    }
  }

  fn cut_at(&self) -> MutexGuard<'_, Option<Instant>> {
    self.cut_at.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// Cut one controller off, in the middle of an action too.
  pub async fn cut(&self, key: &str, label: &str) -> std::io::Result<()> {
    let written = self.cuts.cut(key, label);
    *self.cut_at() = Some(Instant::now());
    self.drop_still(key).await;
    written
  }

  /// Cut every controller off.
  pub async fn cut_all(&self) -> std::io::Result<()> {
    let written = self.cuts.cut_all();
    *self.cut_at() = Some(Instant::now());
    for key in self.registry.attached() {
      self.drop_still(&key).await;
    }
    written
  }

  // A controller with a call under way is stopped by that call; a still one is detached here.
  async fn drop_still(&self, key: &str) {
    if !self.registry.in_call(key) {
      self.platform.halt(key).await;
      self.registry.release(key);
      self.platform.leave(key);
    }
  }

  async fn answer<S: AsyncRead + AsyncWrite + Send>(self: Arc<Self>, stream: S) {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut bounded = (&mut reader).take(REQUEST_MOST);
    let read = timeout(REQUEST_WAIT, bounded.read_until(b'\n', &mut line)).await;
    if !matches!(read, Ok(Ok(_))) || line.is_empty() {
      return;
    }
    let answer = match Request::read(&line) {
      _ if yields(&line) => Some(self.yield_asked()),
      Ok(request) if self.outdated(request.engine.as_deref()) => Some(refused(outdated(), 0)),
      Ok(request) => {
        let answer = match request.live {
          Some(live) if live.pictures_only => {
            self.show_screen(&request, live, &mut reader, &mut writer).await
          }
          Some(live) => self.watch(&request, live, &mut reader, &mut writer).await,
          None => self.carry_out(&request, gone(&mut reader)).await,
        };
        self.tidy(&request.controller.key);
        answer
      }
      Err(why) => Some(refused(Refusal::plain(why), 0)),
    };
    if let Some(answer) = answer {
      send(&mut writer, &answer).await;
      // A pipe's write is not flushed: the program must not end before the caller has read it.
      let _ = timeout(CLOSE_MOST, gone(&mut reader)).await;
    }
  }

  // The cursor goes with the controller: now where it detached, else once its presence runs out.
  fn tidy(self: &Arc<Self>, key: &str) {
    if self.cuts.is_cut(key) {
      *self.cut_at() = Some(Instant::now());
      self.registry.release(key);
    }
    if !self.registry.present(key) && !self.registry.watched(key) {
      self.platform.leave(key);
      return;
    }
    let control = Arc::clone(self);
    tokio::spawn(async move {
      sleep(PRESENCE).await;
      for gone in control.registry.expire() {
        control.platform.leave(&gone);
      }
    });
  }

  /// The request carried out, or none where its caller left. A cut, a lock or the caller leaving stops it where
  /// it stands, and the window passes on only after the platform has let go.
  async fn carry_out(&self, request: &Request, gone: impl Future<Output = ()>) -> Option<Answer> {
    let key = request.controller.key.as_str();
    let did = AtomicUsize::new(0);
    tokio::pin!(gone);
    let lane = self.registry.lane(key);
    let _lane = tokio::select! {
      biased;
      () = &mut gone => return None,
      refusal = self.barred(key) => return Some(refused(refusal, 0)),
      held = lane.lock() => held,
    };
    let _call = self.registry.enter(key);
    self.registry.name(key, &request.controller.label);
    let stopped = tokio::select! {
      biased;
      () = &mut gone => None,
      refusal = self.barred(key) => Some(refusal),
      answer = self.run(request, &did) => return Some(answer),
    };
    self.platform.halt(key).await;
    self.platform.settle(key, true).await;
    if self.registry.borrows(key) {
      self.platform.returned();
    }
    stopped.map(|refusal| refused(refusal, did.load(Ordering::Relaxed)))
  }

  // Resolves once the controller may do nothing on the PC.
  pub(crate) async fn barred(&self, key: &str) -> Refusal {
    let mut locked = self.locked.clone();
    let lock = async {
      if locked.wait_for(|locked| *locked).await.is_err() {
        std::future::pending::<()>().await;
      }
    };
    tokio::select! {
      () = self.cuts.until_cut(key) => cut(),
      () = lock => locked_out(),
    }
  }

  pub(crate) fn check(&self, key: &str) -> Result<(), Refusal> {
    if self.cuts.is_cut(key) {
      return Err(cut());
    }
    if *self.locked.borrow() {
      return Err(locked_out());
    }
    Ok(())
  }

  async fn run(&self, request: &Request, did: &AtomicUsize) -> Answer {
    let mut opened = None;
    let mut acted = None;
    let mut took = Took::default();
    let mut unclear = Vec::new();
    self.platform.settle(&request.controller.key, false).await;
    let done = self
      .act_all(request, did, &mut opened, &mut acted, &mut took.actions, &mut unclear)
      .await;
    let mut answer = Answer {
      ok: true,
      did: did.load(Ordering::Relaxed),
      opened,
      ..Answer::default()
    };
    if !unclear.is_empty() {
      let note = format!(
        "Whether the window took {} cannot be told from what it shows: look before going on.",
        numbered(&unclear)
      );
      answer.notes.push(note);
    }
    let missed: Vec<usize> = (1..)
      .zip(&took.actions)
      .filter_map(|(number, action)| (action.effect == Some(false)).then_some(number))
      .collect();
    // What refused an action is told before what refused the look after it.
    let seen = self.look(request, acted, &mut answer, &mut took).await;
    answer.took = Some(took);
    if let Err(refusal) = done.and(seen) {
      answer.ok = false;
      answer.code = refusal.code;
      answer.message = Some(refusal.message);
    } else if !missed.is_empty() {
      answer.ok = false;
      answer.code = Some(Code::NoEffect);
      answer.message = Some(format!(
        "The window showed nothing of {}, which was sent: look before sending it again.",
        numbered(&missed)
      ));
    }
    answer
  }

  async fn act_all(
    &self,
    request: &Request,
    did: &AtomicUsize,
    opened: &mut Option<Opening>,
    acted: &mut Option<Instant>,
    took: &mut Vec<Acted>,
    unclear: &mut Vec<usize>,
  ) -> Result<(), Refusal> {
    let mut ahead = None;
    for (number, action) in (1..).zip(&request.actions) {
      self.check(&request.controller.key)?;
      let mut told = Told::default();
      let began = Instant::now();
      let done = self.act(request, action, &mut ahead, &mut told).await;
      if told.effect == Some(Effect::Unknown) {
        unclear.push(number);
      }
      took.push(Acted {
        ms: millis(began.elapsed()),
        input: told.road,
        effect: match told.effect {
          Some(Effect::Shown) => Some(true),
          Some(Effect::Nothing) => Some(false),
          Some(Effect::Unknown) | None => None,
        },
      });
      // Timed as it ends, so nothing that moved while it was readied counts as its effect.
      let reaches = matches!(
        action,
        Action::Input(_)
          | Action::Open(_)
          | Action::Approve { .. }
          | Action::Front { .. }
          | Action::Back { .. }
      );
      if reaches {
        *acted = Some(Instant::now());
      }
      *opened = done?.or(*opened);
      did.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
  }

  async fn act(
    &self,
    request: &Request,
    action: &Action,
    ahead: &mut Option<Ahead>,
    told: &mut Told,
  ) -> Result<Option<Opening>, Refusal> {
    let controller = &request.controller;
    let key = controller.key.as_str();
    let wait = Duration::from_millis(request.wait_ms);
    // Anything but the next input may change what the window shows, which the input after it waits to read.
    if !matches!(action, Action::Input(_)) {
      *ahead = None;
    }
    match action {
      Action::Windows => {}
      Action::View => {
        self.chosen(key).await?;
      }
      Action::Done => self.registry.done(key),
      Action::Approve {
        check,
        message,
        ago_ms,
      } => {
        if controller.role != Role::Supervisor {
          let message = "Only a supervisor carries the person's yes from the room.";
          return Err(Refusal::coded(Code::HumanCheck, message));
        }
        let window = self.checks.said(check, message, Duration::from_millis(*ago_ms))?;
        let pressed = async {
          self.take(controller, &window, wait).await?;
          if self.registry.remembered(key).is_none_or(|last| last.window != window) {
            let opened = Opened {
              window: window.clone(),
              tab: None,
            };
            self.registry.remember(key, opened, false);
          }
          self.press_check(controller, &window, check, told).await
        }
        .await;
        // Where nothing was pressed, the yes still stands.
        if pressed.is_err() && self.checks.on(&window).is_some_and(|held| held.state == Stage::Waiting) {
          self.checks.unsaid(message);
        }
        pressed?;
      }
      Action::Window { id } => {
        let covers = self.take_open(controller, id, wait).await?;
        self.choose(key, id, covers);
      }
      Action::Front { id } => {
        let covers = self.take_open(controller, id, wait).await?;
        self.bring_forward(controller, id).await?;
        self.choose(key, id, covers);
      }
      Action::Back { id } => {
        self.take_open(controller, id, wait).await?;
        if self.platform.chose(id) {
          return Err(persons_window());
        }
        self.platform.back(key, id).await?;
      }
      Action::Open(target) => {
        let last = self.registry.remembered(key);
        let found = self.platform.find(key, target, last.as_ref()).await?;
        if let Some(found) = &found {
          self.take(controller, &found.window, wait).await?;
          let reading = self.platform.reading(&found.window).await;
          // Going elsewhere in the window would leave the check unanswered.
          if let Some(check) = self.checked(controller, &found.window, reading.as_ref()).await {
            return Err(refusal(check.state));
          }
        }
        let before = self.platform.windows().await?;
        let opened = self.platform.open(key, target, found.as_ref()).await?;
        self.platform.settle(key, true).await;
        self.take(controller, &opened.window, wait).await?;
        // A window found may hand over to a new one, and one started may be one that was already open.
        let stood = before.iter().any(|window| window.id == opened.window);
        let how = if stood { Opening::Reused } else { Opening::New };
        let open = self.platform.windows().await?;
        let covers = open.iter().any(|window| window.id == opened.window && window.overlay);
        self.registry.remember(key, opened, covers);
        return Ok(Some(how));
      }
      Action::Input(input) => {
        let window = self.chosen(key).await?.window;
        self.take(controller, &window, wait).await?;
        let named = input.spots().iter().any(|spot| matches!(spot, Spot::Named { .. }));
        let (input, sees) = match named {
          true => {
            let (found, sees) = self.locate(controller, &window, input, wait, ahead).await?;
            (Cow::Owned(found), sees)
          }
          false => (Cow::Borrowed(input), self.judge(controller, &window, ahead).await?),
        };
        let judged = Judged::Whole(sees);
        self.input(controller, &window, &input, judged, &AtomicBool::new(false), told).await?;
      }
    }
    Ok(None)
  }

  // The turn on a window that is open now; whether it lies over a monitor.
  async fn take_open(&self, controller: &Controller, id: &str, wait: Duration) -> Result<bool, Refusal> {
    let open = self.platform.windows().await?;
    let Some(covers) = open.iter().find(|window| window.id == id).map(|window| window.overlay) else {
      return Err(Refusal::coded(Code::Stale, format!("No window {id} is open now.")));
    };
    self.take(controller, id, wait).await?;
    Ok(covers)
  }

  // The window chosen again keeps the tab it was left on.
  pub(crate) fn choose(&self, key: &str, id: &str, covers: bool) {
    if self.registry.remembered(key).is_none_or(|last| last.window != id) {
      let opened = Opened {
        window: id.to_owned(),
        tab: None,
      };
      self.registry.remember(key, opened, covers);
    }
  }

  // The front is moved under the person's eyes, so it is taken as the real mouse and keyboard are.
  async fn bring_forward(&self, controller: &Controller, window: &str) -> Result<(), Refusal> {
    let key = controller.key.as_str();
    if !self.registry.borrow(key) {
      return Err(lent_elsewhere());
    }
    let done = self.brought_forward(controller, window).await;
    self.registry.give_back(key);
    done
  }

  async fn brought_forward(&self, controller: &Controller, window: &str) -> Result<(), Refusal> {
    let key = controller.key.as_str();
    let moved = AtomicBool::new(false);
    let brought = async {
      self.platform.unminimize(window).await?;
      moved.store(true, Ordering::Relaxed);
      self.platform.front(key, window).await?;
      // The window may have come up over the notice.
      self.platform.borrowing(controller, false).await
    };
    let done = self.with_hand(controller, brought).await;
    // Without the notice, what this brought forward does not stay there.
    let unshown = done.as_ref().is_err_and(|refusal| refusal.code == Some(Code::NoticeNotShown));
    if unshown && moved.load(Ordering::Relaxed) {
      self.platform.release_front(key).await;
    }
    done
  }

  // Resolves only where the borrowing notice went out of sight and cannot be put where it is seen again.
  pub(crate) async fn notice_lost(&self, controller: &Controller, watching: bool) -> Refusal {
    loop {
      self.platform.hidden().await;
      if self.platform.borrowing(controller, watching).await.is_err() {
        return Refusal::coded(Code::NoticeNotShown, NOTICE_LOST);
      }
    }
  }

  // One action under the notice with the person's mouse and keyboard held, until Esc or the hold's time ends it.
  async fn with_hand<T>(
    &self,
    controller: &Controller,
    action: impl Future<Output = Result<T, Refusal>>,
  ) -> Result<T, Refusal> {
    self.platform.borrowing(controller, false).await?;
    // Heard from before the hold, so no Esc falls between the two.
    let taken_back = self.platform.taken_back();
    tokio::pin!(taken_back);
    let held = match self.platform.hold().await {
      Ok(held) => held,
      Err(refusal) => {
        self.platform.returned();
        return Err(refusal);
      }
    };
    let done = {
      tokio::pin!(action);
      let done = tokio::select! {
        biased;
        () = &mut taken_back => Err(interrupted(TAKEN_BACK)),
        refusal = self.notice_lost(controller, false) => Err(refusal),
        () = sleep(HOLD_MOST) => Err(interrupted(HELD_OUT)),
        done = &mut action => Ok(done),
      };
      // Halted while what was lent still stands: it lets go of the keys only once its engine has ended.
      match done {
        Ok(done) => done,
        Err(refusal) => {
          self.platform.halt(controller.key.as_str()).await;
          Err(refusal)
        }
      }
    };
    // What did not end by itself has not given the front back.
    if done.is_err() {
      self.platform.settle(controller.key.as_str(), true).await;
    }
    drop(held);
    self.platform.returned();
    done
  }

  // A name is looked for in a read of the controller's own, which is the check for a person too: the input with
  // the controls it names, and what the window is.
  async fn locate(
    &self,
    controller: &Controller,
    window: &str,
    input: &Input,
    wait: Duration,
    ahead: &mut Option<Ahead>,
  ) -> Result<(Input, Option<Sees>), Refusal> {
    let deadline = Instant::now() + wait.min(NAMED_MOST);
    // A read kept of a picture that stands still would miss a control the window reports only later.
    let mut fresh = false;
    loop {
      let contents = self.platform.contents(&controller.key, window, fresh).await?;
      fresh = true;
      let reading = contents.reading.as_ref();
      self.unchecked(controller, window, reading).await?;
      if let Some(found) = input::resolved(input, &contents.controls)? {
        *ahead = Ahead::after(window, reading);
        return Ok((found, reading.map(Sees::from)));
      }
      if Instant::now() >= deadline {
        let message = "No control of that name and role appeared in the window; look at it.";
        return Err(Refusal::coded(Code::Stale, message));
      }
      sleep(NAMED_POLL).await;
    }
  }

  // Refuses an input into a window that shows a check; what the window is, none where it does not read.
  pub(crate) async fn judge(
    &self,
    controller: &Controller,
    window: &str,
    ahead: &mut Option<Ahead>,
  ) -> Result<Option<Sees>, Refusal> {
    let mut known = ahead.take().filter(|known| known.window == window);
    if let Some(mut standing) = known.take() {
      known = match standing.read.take() {
        Some(read) if read.is_finished() => {
          let reading = read.await.ok().flatten();
          self.unchecked(controller, window, reading.as_ref()).await?;
          // A window that stopped reading or shows a web page now is waited for again.
          reading.filter(|reading| !reading.web).map(|reading| Ahead {
            bare: reading.bare,
            ..standing
          })
        }
        read => Some(Ahead { read, ..standing }),
      };
    }
    if let Some(mut standing) = known {
      // Run on a task of its own: a read dropped part way would take its engine with it.
      standing.read.get_or_insert_with(|| {
        let (platform, window) = (Arc::clone(&self.platform), window.to_owned());
        tokio::spawn(async move { platform.reading(&window).await })
      });
      let bare = standing.bare;
      *ahead = Some(standing);
      return Ok(Some(Sees { bare, web: false }));
    }
    let reading = self.platform.reading(window).await;
    self.unchecked(controller, window, reading.as_ref()).await?;
    *ahead = Ahead::after(window, reading.as_ref());
    Ok(reading.as_ref().map(Sees::from))
  }

  async fn unchecked(
    &self,
    controller: &Controller,
    window: &str,
    reading: Option<&Reading>,
  ) -> Result<(), Refusal> {
    match self.checked(controller, window, reading).await {
      Some(check) => Err(refusal(check.state)),
      None => Ok(()),
    }
  }

  // The window the controller works: a covering one that has gone gives way to the one worked before it.
  pub(crate) async fn chosen(&self, key: &str) -> Result<Opened, Refusal> {
    self.uncovered(key).await?;
    self
      .registry
      .remembered(key)
      .ok_or_else(|| Refusal::plain("No window is chosen: choose one with window or open."))
  }

  // Whether the controller's covering window was found gone just now. The windows are listed only for one.
  async fn uncovered(&self, key: &str) -> Result<bool, Refusal> {
    if !self.registry.has_before(key) {
      return Ok(false);
    }
    let open = self.platform.windows().await?;
    Ok(self.registry.go_back(key, &open))
  }

  pub(crate) async fn take(
    &self,
    controller: &Controller,
    window: &str,
    wait: Duration,
  ) -> Result<(), Refusal> {
    self.registry.turn(controller, window, wait).await.map_err(|holder| {
      let holder = holder.map_or_else(|| "another controller".to_owned(), |holder| holder.label);
      let message = format!("The window {window} is worked by {holder}. Wait for it, or ask again.");
      Refusal::coded(Code::WindowBusy, message)
    })?;
    self.platform.join(controller, window);
    Ok(())
  }

  // `sent` is set once the input may have reached the window.
  async fn input(
    &self,
    controller: &Controller,
    window: &str,
    input: &Input,
    judged: Judged,
    sent: &AtomicBool,
    told: &mut Told,
  ) -> Result<(), Refusal> {
    let done = self.sent_in(controller, window, input, judged, sent, told).await;
    // A window may bring itself forward at an input from behind, as a dialog it opens does.
    self.platform.settle(controller.key.as_str(), true).await;
    done
  }

  async fn sent_in(
    &self,
    controller: &Controller,
    window: &str,
    input: &Input,
    judged: Judged,
    sent: &AtomicBool,
    told: &mut Told,
  ) -> Result<(), Refusal> {
    let key = controller.key.as_str();
    told.road = Some(Road::Virtual);
    // A full-screen program that draws itself moves all over, so what it dropped from behind cannot be told and
    // sending again might send twice: it takes the real mouse and keyboard from the first.
    let wheeled = matches!(input, Input::Wheel { .. });
    let keyed = matches!(input, Input::Type { .. } | Input::Keys { .. });
    // A program that may read the keyboard itself is typed to key by key.
    let direct = keyed && (judged.blind() || self.platform.fills(window));
    let filling = (wheeled || keyed || placed(input)) && judged.blind() && self.platform.fills(window);
    if wheeled && !filling {
      return self.wheel(key, window, input, judged, sent, told).await;
    }
    // A covering window takes a place pressed or dragged to from the real mouse alone, and so does a window
    // whose pointer input once did.
    let pressed =
      placed(input) && (self.registry.lies_over(key, window) || self.registry.takes_real(key, window));
    let real = pressed || filling;
    // Whether it went in from behind and showed nothing, which the window then does again.
    let mut dropped = false;
    if !real {
      let watch = self.watched(key, window, input, judged).await;
      match self.platform.perform(key, window, input).await {
        Ok(by) => {
          sent.store(true, Ordering::Relaxed);
          // A move is the cursor's own and reaches no window.
          if matches!(input, Input::Move { .. }) {
            return Ok(());
          }
          let Some(watch) = watch else {
            told.effect = Some(Effect::Unknown);
            return Ok(());
          };
          // A window answers a background input as sent and takes nothing of it, which only what it shows tells.
          let effect = self.platform.answered(watch).await;
          told.effect = Some(effect);
          if !judged.again(input, by, effect) {
            return Ok(());
          }
          dropped = true;
        }
        Err(Unperformed::Refused(refusal)) => return Err(refusal),
        Err(Unperformed::NeedsRealInput) => {}
      }
    }
    told.effect = None;
    if !self.registry.borrow(key) {
      return Err(lent_elsewhere());
    }
    let done = match input {
      Input::Type { text } if direct => self.typed(controller, window, text, judged, sent, told).await,
      _ => self.borrowed(controller, window, input, Aim { judged, direct }, sent, told).await,
    };
    let worked = done.is_ok() && told.effect != Some(Effect::Nothing);
    if worked && dropped && placed(input) && judged.marks(input) {
      self.registry.needs_real(key, window);
    }
    self.registry.give_back(key);
    done
  }

  // A wheel from behind, which never goes on to the real mouse: posted to the window, and where that shows nothing, or the window
  // takes no posted wheel, through the system's interface for programs.
  async fn wheel(
    &self,
    key: &str,
    window: &str,
    input: &Input,
    judged: Judged,
    sent: &AtomicBool,
    told: &mut Told,
  ) -> Result<(), Refusal> {
    let watch = self.watched(key, window, input, judged).await;
    match self.platform.perform(key, window, input).await {
      Ok(_) => {
        sent.store(true, Ordering::Relaxed);
        let effect = match watch {
          Some(watch) => self.platform.answered(watch).await,
          None => Effect::Unknown,
        };
        told.effect = Some(effect);
        // What may have turned unseen is not turned twice.
        if effect != Effect::Nothing {
          return Ok(());
        }
      }
      Err(Unperformed::Refused(refusal)) => return Err(refusal),
      Err(Unperformed::NeedsRealInput) => {}
    }
    // The position tells what the picture of a browser behind other windows would not.
    let moved = self.platform.scroll(key, window, input).await?;
    sent.store(true, Ordering::Relaxed);
    told.effect = Some(if moved { Effect::Shown } else { Effect::Nothing });
    Ok(())
  }

  // The window watched ahead of an input, where the input reaches it.
  async fn watched(&self, key: &str, window: &str, input: &Input, judged: Judged) -> Option<P::Watch> {
    let over = match judged {
      _ if matches!(input, Input::Move { .. }) => return None,
      Judged::Whole(_) => None,
      Judged::At(place) => Some(place),
    };
    self.platform.watch(key, window, over).await
  }

  // Text typed key by key, in parts that each end within one hold of the person's mouse and keyboard.
  async fn typed(
    &self,
    controller: &Controller,
    window: &str,
    text: &str,
    judged: Judged,
    sent: &AtomicBool,
    told: &mut Told,
  ) -> Result<(), Refusal> {
    let mut parts = pieces_of(text, PART);
    // Nothing to type is still one borrowing.
    if parts.is_empty() {
      parts.push(String::new());
    }
    let several = parts.len() > 1;
    let (mut typed, mut shown, mut unknown) = (0, false, false);
    for text in parts {
      let count = text.chars().count();
      told.effect = None;
      let part = Input::Type { text };
      // Each part's own, so a refusal ahead of its typing claims nothing of it.
      let reached = AtomicBool::new(false);
      let aim = Aim {
        judged,
        direct: true,
      };
      let done = self.borrowed(controller, window, &part, aim, &reached, told).await;
      let reached = reached.load(Ordering::Relaxed);
      sent.fetch_or(reached, Ordering::Relaxed);
      done.map_err(|refusal| if several { cut_short(refusal, typed, reached) } else { refusal })?;
      typed += count;
      shown |= told.effect == Some(Effect::Shown);
      unknown |= !matches!(told.effect, Some(Effect::Shown | Effect::Nothing));
    }
    told.effect = Some(match (shown, unknown) {
      (true, _) => Effect::Shown,
      (false, true) => Effect::Unknown,
      (false, false) => Effect::Nothing,
    });
    Ok(())
  }

  async fn borrowed(
    &self,
    controller: &Controller,
    window: &str,
    input: &Input,
    aim: Aim,
    sent: &AtomicBool,
    told: &mut Told,
  ) -> Result<(), Refusal> {
    let Aim { judged, direct } = aim;
    let key = controller.key.as_str();
    let lent = async {
      self.platform.lend_front(key, window).await?;
      // The window may have come up over the notice.
      self.platform.borrowing(controller, false).await?;
      let watch = self.watched(key, window, input, judged).await;
      sent.store(true, Ordering::Relaxed);
      told.road = Some(Road::Real);
      self.platform.borrow(key, window, input, direct).await?;
      // Judged while the window still stands where the input reached it.
      if !matches!(input, Input::Move { .. }) {
        told.effect = Some(match watch {
          Some(watch) => self.platform.answered(watch).await,
          None => Effect::Unknown,
        });
      }
      self.platform.settle(key, true).await;
      Ok(())
    };
    self.with_hand(controller, lent).await
  }

  // The screen as it stands after the actions; `acted` is when the last one that reaches a window ended.
  pub(crate) async fn look(
    &self,
    request: &Request,
    acted: Option<Instant>,
    answer: &mut Answer,
    took: &mut Took,
  ) -> Result<(), Refusal> {
    let key = request.controller.key.as_str();
    self.check(key)?;
    loop {
      let (windows, ms) = timed(self.platform.windows()).await;
      took.windows = ms;
      answer.windows = windows?;
      self.registry.keep_open(&answer.windows);
      self.registry.go_back(key, &answer.windows);
      answer.holders = self.registry.holders();
      answer.notes.extend(self.platform.notes(key));
      if self.registry.returned(key) {
        let note =
          "The window that covered the screen is gone, so the one worked before it is chosen again.";
        answer.notes.push(note.to_owned());
      }
      let seen = self.see(request, acted, answer, took).await;
      // A covering window may go while it is being looked at, and the one before it is looked at instead.
      if seen.is_err() && self.uncovered(key).await? {
        continue;
      }
      return seen;
    }
  }

  // The chosen window as it stands, told with the list already in `answer`.
  async fn see(
    &self,
    request: &Request,
    acted: Option<Instant>,
    answer: &mut Answer,
    took: &mut Took,
  ) -> Result<(), Refusal> {
    let key = request.controller.key.as_str();
    // A caller that only lists the windows is shown none of them.
    let lists = |action: &Action| matches!(action, Action::Windows);
    if !request.actions.is_empty() && request.actions.iter().all(lists) {
      return Ok(());
    }
    let Some(chosen) = self.registry.remembered(key) else {
      return Ok(());
    };
    answer.window = answer.windows.iter().find(|window| window.id == chosen.window).cloned();
    if answer.window.is_none() {
      return Ok(());
    }
    let window = chosen.window.as_str();
    // A watching tells what an input brings about as it shows, so nothing waits for it here.
    let acted = acted.filter(|_| !self.registry.watched(key));
    let ((contents, read), (still, settled)) = tokio::join!(
      timed(self.platform.contents(key, window, false)),
      timed(self.platform.still(window, acted))
    );
    (took.controls, took.settle) = (Some(read), Some(settled));
    let contents = contents?;
    answer.controls = contents.controls;
    let shown = Instant::now();
    answer.check = self.checked(&request.controller, window, contents.reading.as_ref()).await;
    still?;
    // A check is told with its picture, taken anew since bringing it before the person may change it.
    if answer.check.is_some() {
      self.platform.still(window, Some(shown)).await?;
    }
    let whole = answer.check.is_some() || request.whole_if_no_controls && answer.controls.is_empty();
    let (pictures, ms) = timed(self.platform.pictures(key, window, whole)).await;
    took.pictures = Some(ms);
    let pictures = pictures?;
    answer.whole = pictures.whole;
    answer.changes = pictures.changes;
    Ok(())
  }
}

// A refusal part way through a long text, which says how much of it is in.
fn cut_short(refusal: Refusal, typed: usize, reached: bool) -> Refusal {
  let went = match (typed, reached) {
    (0, false) => return refusal,
    (0, true) => "Part of the text may have gone in.".to_owned(),
    (_, false) => format!("The first {typed} characters went in and nothing after them."),
    (_, true) => {
      format!("The first {typed} characters went in, and some of what follows them may have too.")
    }
  };
  Refusal {
    message: format!("{went} {}", refusal.message),
    ..refusal
  }
}

// The actions of these numbers, as a message names them.
fn numbered(actions: &[usize]) -> String {
  let numbers: Vec<String> = actions.iter().map(ToString::to_string).collect();
  let word = if numbers.len() == 1 { "action" } else { "actions" };
  format!("{word} {}", numbers.join(", "))
}

pub(crate) fn millis(time: Duration) -> u64 {
  u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

async fn timed<T>(segment: impl Future<Output = T>) -> (T, u64) {
  let began = Instant::now();
  let done = segment.await;
  (done, millis(began.elapsed()))
}

pub(crate) const TAKEN_BACK: &str = "The person took the mouse and keyboard back with Esc";
pub(crate) const HELD_OUT: &str = "The mouse and keyboard went back to the person after ten seconds";

/// The characters typed key by key under one hold: at eight a second where timers run late, they and what
/// surrounds the typing end within `HOLD_MOST`.
const PART: usize = 60;

const NOTICE_LOST: &str = "The notice that the mouse and keyboard are borrowed went out of sight and cannot be \
                           shown again, so the borrowing ended; part of the action may have been done. Ask the \
                           PC's owner to set the program that holds the screen to a borderless window or window \
                           mode, then send this again.";

// An action their taking back cut short.
pub(crate) fn interrupted(why: &str) -> Refusal {
  let message = format!("{why}; part of the action may have been done.");
  Refusal::coded(Code::PersonActive, message)
}

pub(crate) fn persons_window() -> Refusal {
  Refusal::coded(Code::PersonActive, "The person chose this window to work in.")
}

pub(crate) fn lent_elsewhere() -> Refusal {
  Refusal::coded(Code::BorrowBusy, "The real mouse and keyboard are lent to another controller.")
}

fn cut() -> Refusal {
  Refusal::coded(Code::Cut, "The person at the PC cut this controller off. Only they can let it back.")
}

fn locked_out() -> Refusal {
  Refusal::coded(Code::Locked, "The PC is locked.")
}

fn outdated() -> Refusal {
  Refusal::coded(
    Code::EngineOutdated,
    "The engine here is another version and is leaving; nothing was done.",
  )
}

pub(crate) fn refused(refusal: Refusal, did: usize) -> Answer {
  Answer {
    code: refusal.code,
    message: Some(refusal.message),
    did,
    ..Answer::default()
  }
}

// Resolves once the caller has closed its side of the stream.
async fn gone(mut reader: impl AsyncRead + Unpin) {
  let mut rest = [0; 256];
  while !matches!(reader.read(&mut rest).await, Ok(0) | Err(_)) {}
}

// A caller that has left takes no answer.
async fn send(mut writer: impl AsyncWrite + Unpin, answer: &Answer) {
  let Ok(mut line) = serde_json::to_vec(answer) else {
    return;
  };
  line.push(b'\n');
  if writer.write_all(&line).await.is_ok() {
    let _ = writer.shutdown().await;
  }
}
