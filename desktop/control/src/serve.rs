// Each stream's one request carried out under the rules every platform shares: one controller to a window, the
// person's cuts and lock, and one borrower of the real mouse and keyboard.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{
  AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep, timeout};

use crate::cuts::Cuts;
use crate::panel::{Order, Standing};
use crate::platform::{Opened, Platform, Refusal, Unperformed};
use crate::registry::{PRESENCE, Registry};
use crate::wire::{Action, Answer, Code, Controller, Input, Opening, Request};

/// The port the app serves through its agent.
pub const PORT: u16 = 7575;

const REQUEST_MOST: u64 = 1024 * 1024;
const REQUEST_WAIT: Duration = Duration::from_secs(30);
/// How long the person's mouse and keyboard are still before they are borrowed.
const STILL: Duration = Duration::from_secs(3);
/// How often the panel is brought up to what stands.
const REFRESH: Duration = Duration::from_millis(300);

/// The PC's controls as every caller reaches them.
pub struct Control<P> {
  platform: P,
  registry: Registry,
  cuts: Cuts,
  locked: watch::Receiver<bool>,
  // When the person last cut, or a cut controller last asked: the panel stays up for them to take it back.
  cut_at: Mutex<Option<Instant>>,
  unsaved: AtomicBool,
}

impl<P: Platform> Control<P> {
  pub fn new(platform: P, cuts: Cuts, locked: watch::Receiver<bool>) -> Arc<Self> {
    Arc::new(Self {
      platform,
      registry: Registry::default(),
      cuts,
      locked,
      cut_at: Mutex::default(),
      unsaved: AtomicBool::new(false),
    })
  }

  /// Answer every stream handed over, each on a task of its own.
  pub async fn serve<S>(self: Arc<Self>, mut streams: mpsc::UnboundedReceiver<S>)
  where
    S: AsyncRead + AsyncWrite + Send + 'static,
  {
    if let Some(orders) = self.platform.orders() {
      tokio::spawn(Arc::clone(&self).show(orders));
    }
    while let Some(stream) = streams.recv().await {
      tokio::spawn(Arc::clone(&self).answer(stream));
    }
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
    Standing {
      visible: !attached.is_empty() || recent,
      attached,
      cut: self.cuts.named().into_iter().collect(),
      all: self.cuts.all(),
      unsaved: self.unsaved.load(Ordering::Relaxed),
    }
  }

  /// Do what the person ordered on their own screen.
  pub async fn obey(&self, order: Order) -> std::io::Result<()> {
    let done = match order {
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

  async fn show(self: Arc<Self>, mut orders: mpsc::UnboundedReceiver<Order>) {
    let mut shown = Standing::default();
    loop {
      tokio::select! {
        order = orders.recv() => {
          let Some(order) = order else {
            return;
          };
          // The panel says so where it could not be written.
          let _ = self.obey(order).await;
        }
        () = sleep(REFRESH) => {}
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
    let (reader, writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut bounded = (&mut reader).take(REQUEST_MOST);
    let read = timeout(REQUEST_WAIT, bounded.read_until(b'\n', &mut line)).await;
    if !matches!(read, Ok(Ok(_))) || line.is_empty() {
      return;
    }
    let answer = match Request::read(&line) {
      Ok(request) => {
        let answer = self.carry_out(&request, gone(reader)).await;
        self.tidy(&request.controller.key);
        answer
      }
      Err(why) => Some(refused(Refusal::plain(why), 0)),
    };
    if let Some(answer) = answer {
      send(writer, &answer).await;
    }
  }

  // The cursor goes with the controller: now where it detached, else once its presence runs out.
  fn tidy(self: &Arc<Self>, key: &str) {
    if self.cuts.is_cut(key) {
      *self.cut_at() = Some(Instant::now());
      self.registry.release(key);
    }
    if !self.registry.present(key) {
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
    if self.registry.borrows(key) {
      self.platform.returned();
    }
    stopped.map(|refusal| refused(refusal, did.load(Ordering::Relaxed)))
  }

  // Resolves once the controller may do nothing on the PC.
  async fn barred(&self, key: &str) -> Refusal {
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

  fn check(&self, key: &str) -> Result<(), Refusal> {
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
    let done = self.act_all(request, did, &mut opened).await;
    let mut answer = Answer {
      ok: true,
      did: did.load(Ordering::Relaxed),
      opened,
      ..Answer::default()
    };
    // What refused an action is told before what refused the look after it.
    let seen = self.look(request, &mut answer).await;
    if let Err(refusal) = done.and(seen) {
      answer.ok = false;
      answer.code = refusal.code;
      answer.message = Some(refusal.message);
    }
    answer
  }

  async fn act_all(
    &self,
    request: &Request,
    did: &AtomicUsize,
    opened: &mut Option<Opening>,
  ) -> Result<(), Refusal> {
    for action in &request.actions {
      self.check(&request.controller.key)?;
      *opened = self.act(request, action).await?.or(*opened);
      did.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
  }

  async fn act(&self, request: &Request, action: &Action) -> Result<Option<Opening>, Refusal> {
    let controller = &request.controller;
    let key = controller.key.as_str();
    let wait = Duration::from_millis(request.wait_ms);
    match action {
      Action::Windows => {}
      Action::View => {
        self.chosen(key)?;
      }
      Action::Done => self.registry.done(key),
      Action::Wait => {
        let window = self.chosen(key)?.window;
        // A screen that stays as it was is waited for no longer than asked, and is no failure.
        if let Ok(settled) = timeout(wait, self.platform.settled(key, &window)).await {
          settled?;
        }
      }
      Action::Window { id } => {
        if !self.platform.windows().await?.iter().any(|window| window.id == *id) {
          return Err(Refusal::coded(Code::Stale, format!("No window {id} is open now.")));
        }
        self.take(controller, id, wait).await?;
        // The window chosen again keeps the tab it was left on.
        if self.registry.remembered(key).is_none_or(|last| last.window != *id) {
          let opened = Opened {
            window: id.clone(),
            tab: None,
          };
          self.registry.remember(key, opened);
        }
      }
      Action::Open(target) => {
        let last = self.registry.remembered(key);
        let found = self.platform.find(key, target, last.as_ref()).await?;
        if let Some(found) = &found {
          self.take(controller, &found.window, wait).await?;
        }
        let before = self.platform.windows().await?;
        let opened = self.platform.open(key, target, found.as_ref()).await?;
        self.take(controller, &opened.window, wait).await?;
        // A window found may hand over to a new one, and one started may be one that was already open.
        let stood = before.iter().any(|window| window.id == opened.window);
        let how = if stood { Opening::Reused } else { Opening::New };
        self.registry.remember(key, opened);
        return Ok(Some(how));
      }
      Action::Input(input) => {
        let window = self.chosen(key)?.window;
        self.take(controller, &window, wait).await?;
        self.input(controller, &window, input).await?;
      }
    }
    Ok(None)
  }

  fn chosen(&self, key: &str) -> Result<Opened, Refusal> {
    self
      .registry
      .remembered(key)
      .ok_or_else(|| Refusal::plain("No window is chosen: choose one with window or open."))
  }

  async fn take(&self, controller: &Controller, window: &str, wait: Duration) -> Result<(), Refusal> {
    self.registry.turn(controller, window, wait).await.map_err(|holder| {
      let holder = holder.map_or_else(|| "another controller".to_owned(), |holder| holder.label);
      let message = format!("The window {window} is worked by {holder}. Wait for it, or ask again.");
      Refusal::coded(Code::WindowBusy, message)
    })?;
    self.platform.appear(controller, window);
    Ok(())
  }

  async fn input(&self, controller: &Controller, window: &str, input: &Input) -> Result<(), Refusal> {
    let key = controller.key.as_str();
    let watch = self.watched(key, window, input).await;
    match self.platform.perform(key, window, input).await {
      Ok(()) => {
        // A game answers a background input as sent and takes nothing of it, which only its picture tells.
        let Some(watch) = watch else {
          return Ok(());
        };
        if self.platform.answered(watch).await {
          return Ok(());
        }
      }
      Err(Unperformed::Refused(refusal)) => return Err(refusal),
      Err(Unperformed::NeedsRealInput) => {}
    }
    if !self.registry.borrow(key) {
      let message = "The real mouse and keyboard are lent to another controller.";
      return Err(Refusal::coded(Code::BorrowBusy, message));
    }
    let done = self.borrowed(controller, window, input).await;
    self.registry.give_back(key);
    done
  }

  // Only a window with no controls is judged by its picture: one with controls is borrowed for on the engine's
  // word alone. A move is the cursor's own and reaches no window.
  async fn watched(&self, key: &str, window: &str, input: &Input) -> Option<P::Watch> {
    if matches!(input, Input::Move { .. }) || !self.platform.reading(window).await?.bare {
      return None;
    }
    self.platform.watch(key, window).await
  }

  async fn borrowed(&self, controller: &Controller, window: &str, input: &Input) -> Result<(), Refusal> {
    let key = controller.key.as_str();
    let active = || Refusal::coded(Code::PersonActive, "The person is using the mouse or keyboard.");
    let touched = self.platform.touched();
    tokio::pin!(touched);
    if self.platform.still_for() < STILL {
      return Err(active());
    }
    self.platform.borrowing(controller).await?;
    let done = tokio::select! {
      biased;
      () = &mut touched => {
        self.platform.halt(key).await;
        Err(active())
      }
      done = self.platform.borrow(key, window, input) => done,
    };
    self.platform.returned();
    done
  }

  // The screen as it stands after the actions.
  async fn look(&self, request: &Request, answer: &mut Answer) -> Result<(), Refusal> {
    let key = request.controller.key.as_str();
    self.check(key)?;
    answer.windows = self.platform.windows().await?;
    answer.holders = self.registry.holders();
    answer.notes = self.platform.notes(key);
    let Some(chosen) = self.registry.remembered(key) else {
      return Ok(());
    };
    answer.window = answer.windows.iter().find(|window| window.id == chosen.window).cloned();
    if answer.window.is_none() {
      return Ok(());
    }
    answer.controls = self.platform.controls(key, &chosen.window).await?;
    let whole = request.whole_if_no_controls && answer.controls.is_empty();
    let pictures = self.platform.pictures(key, &chosen.window, whole).await?;
    answer.whole = pictures.whole;
    answer.changes = pictures.changes;
    Ok(())
  }
}

fn cut() -> Refusal {
  Refusal::coded(Code::Cut, "The person at the PC cut this controller off. Only they can let it back.")
}

fn locked_out() -> Refusal {
  Refusal::coded(Code::Locked, "The PC is locked.")
}

fn refused(refusal: Refusal, did: usize) -> Answer {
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
