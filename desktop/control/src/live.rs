// A watched screen: its pictures go out over the one connection, while the tool acts on what they show over it
// or beside other calls that act.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::io::{
  AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, BufReader,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio::time::{Instant, sleep, sleep_until, timeout};

use crate::changes::Sending;
use crate::hold::HOLD_MOST;
use crate::input::within;
use crate::level;
use crate::platform::{Monitor, Platform, Refusal};
use crate::serve::{
  Ahead, CLOSE_MOST, Control, HELD_OUT, REQUEST_MOST, TAKEN_BACK, interrupted, lent_elsewhere, millis,
  persons_window, refused,
};
use crate::wire::{
  Action, Answer, Code, Controller, Input, Live, Lived, PcLine, Request, Spot, Took, ToolLine,
};

/// How often the screen is looked at for a picture to send.
const TICK: Duration = Duration::from_millis(100);
/// How long the caller is given to be heard from after the first picture, and after each word of its own.
const FIRST_WORD_MOST: Duration = Duration::from_secs(5);
const SILENCE_MOST: Duration = Duration::from_secs(10);

/// An input, `front` or `back` to carry out, its places on the desktop.
struct Act {
  id: u64,
  action: Action,
  /// How many stops had come when it arrived.
  stops: u64,
}

/// The monitor the last picture sent was of.
#[derive(Clone, Copy)]
struct Shown {
  number: u32,
  origin: [i32; 2],
  size: [u32; 2],
  sent: [u32; 2],
  /// The first picture of it at this size.
  since: u64,
}

type Lines = mpsc::UnboundedReceiver<Option<PcLine>>;

struct View {
  sending: Sending,
  shown: Option<Shown>,
}

/// What the parts of one live call share.
struct Watched {
  /// Whether only pictures are sent, of the chosen window's monitor.
  beside: bool,
  out: mpsc::UnboundedSender<Option<PcLine>>,
  view: Arc<Mutex<View>>,
  /// Where the pen is while a stroke holds the button.
  down: Mutex<Option<[i32; 2]>>,
  /// The act being carried out, and since when.
  under: Mutex<Option<(u64, Instant)>>,
  stops: watch::Sender<u64>,
  started: Notify,
  news: Notify,
  /// Whether the borrowing notice was asked for.
  noticed: AtomicBool,
  frames: AtomicU64,
  acted: AtomicU64,
}

/// Why a live call ended.
enum End {
  /// The caller closed the connection.
  Gone,
  /// The person's Esc, a cut or the lock.
  Barred(Refusal),
  /// The caller said so, or what refused the watching.
  Done(Result<(), Refusal>),
  Silent,
  /// The engine here is leaving for another, which an unending watching would keep waiting.
  Leaving,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
  mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watched {
  fn new(live: Live) -> (Self, Lines) {
    let (out, lines) = mpsc::unbounded_channel();
    let watched = Self {
      beside: live.pictures_only,
      out,
      view: Arc::new(Mutex::new(View {
        sending: Sending::new(live.width),
        shown: None,
      })),
      down: Mutex::default(),
      under: Mutex::default(),
      stops: watch::Sender::default(),
      started: Notify::new(),
      news: Notify::new(),
      noticed: AtomicBool::new(false),
      frames: AtomicU64::new(0),
      acted: AtomicU64::new(0),
    };
    (watched, lines)
  }

  fn answer(&self, began: Instant) -> (Answer, Took) {
    let answer = Answer {
      ok: true,
      ..Answer::default()
    };
    let took = Took {
      live: Some(Lived {
        ms: millis(began.elapsed()),
        frames: self.frames.load(Ordering::Relaxed),
        actions: self.acted.load(Ordering::Relaxed),
      }),
      ..Took::default()
    };
    (answer, took)
  }

  fn did(&self, id: u64, began: Instant, refusal: Option<Refusal>) {
    let (code, message) = refusal.map_or((None, None), |refusal| (refusal.code, Some(refusal.message)));
    let line = PcLine::Did {
      id,
      ms: millis(began.elapsed()),
      code,
      message,
    };
    // The writer outlives every part that tells it something.
    let _ = self.out.send(Some(line));
  }
}

impl<P: Platform> Control<P> {
  /// Watch the screen for the caller until something ends it, and answer with the screen as it then stands;
  /// none where the caller left.
  pub(crate) async fn watch<R, W>(
    &self,
    request: &Request,
    live: Live,
    reader: &mut BufReader<R>,
    writer: &mut W,
  ) -> Option<Answer>
  where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
  {
    let began = Instant::now();
    let key = request.controller.key.as_str();
    let (watched, lines) = Watched::new(live);
    let (acts, taken) = mpsc::unbounded_channel();
    let listening = self.listen(request, &watched, reader, Some(acts));
    tokio::pin!(listening);
    let lane = self.registry.lane(key);
    let _lane = tokio::select! {
      biased;
      _ = &mut listening => return None,
      refusal = self.barred(key) => return Some(refused(refusal, 0)),
      held = lane.lock() => held,
    };
    let _call = self.registry.enter(key);
    self.registry.name(key, &request.controller.label);
    self.platform.settle(key, false).await;

    let writing = written(lines, writer);
    tokio::pin!(writing);
    let end = {
      let taken_back = self.platform.taken_back();
      tokio::select! {
        biased;
        () = taken_back => End::Barred(interrupted(TAKEN_BACK)),
        refusal = self.barred(key) => End::Barred(refusal),
        () = self.leaving() => End::Leaving,
        end = &mut listening => end,
        _ = &mut writing => End::Gone,
        end = quiet(&watched) => end,
        end = self.session(request, &watched, taken) => end,
      }
    };

    // The window watched goes back once no button of the watching is down, unless a check stands there for the
    // person.
    let checked = matches!(&end, End::Done(Err(refusal)) if refusal.code == Some(Code::HumanCheck));
    let lifted = if matches!(end, End::Gone | End::Barred(_)) {
      self.platform.halt(key).await;
      self.platform.release_front(key).await;
      Ok(())
    } else {
      let lifted = self.lift(key, &watched).await;
      if lifted.is_err() {
        self.platform.halt(key).await;
      }
      if !checked {
        self.platform.release_front(key).await;
      }
      lifted
    };
    if watched.noticed.load(Ordering::Relaxed) {
      self.platform.returned();
    }
    self.registry.give_back(key);
    if matches!(end, End::Gone) {
      return None;
    }
    let _ = watched.out.send(None);
    // A caller that takes no more lines would leave the last answer after half of one.
    if !matches!(timeout(CLOSE_MOST, &mut writing).await, Ok(true)) {
      return None;
    }

    let (mut answer, mut took) = watched.answer(began);
    let ended = ended(end, &mut answer);
    let seen = tokio::select! {
      biased;
      refusal = self.barred(key) => Err(refusal),
      seen = self.look(request, Some(Instant::now()), &mut answer, &mut took) => seen,
    };
    answer.took = Some(took);
    if let Err(refusal) = ended.and(lifted).and(seen) {
      fail(&mut answer, refusal);
    }
    Some(answer)
  }

  /// Send pictures of the chosen window's monitor until something ends it, beside whatever calls of the
  /// controller act meanwhile: no lane, turn, window order or borrowed hand is taken, and nothing of those calls
  /// is halted or read. The answer says how it ended; none where the caller left.
  pub(crate) async fn show_screen<R, W>(
    &self,
    request: &Request,
    live: Live,
    reader: &mut BufReader<R>,
    writer: &mut W,
  ) -> Option<Answer>
  where
    R: AsyncRead + Unpin + Send,
    W: AsyncWrite + Unpin + Send,
  {
    let began = Instant::now();
    let controller = &request.controller;
    let key = controller.key.as_str();
    if let Err(refusal) = self.check(key) {
      return Some(refused(refusal, 0));
    }
    if self.registry.remembered(key).is_none() {
      let message = "No window is chosen: choose one with window or open.";
      return Some(refused(Refusal::plain(message), 0));
    }
    let (watched, lines) = Watched::new(live);
    let presence = self.registry.watch(key, &controller.label);
    let writing = written(lines, writer);
    tokio::pin!(writing);
    let end = tokio::select! {
      biased;
      refusal = self.barred(key) => End::Barred(refusal),
      () = self.leaving() => End::Leaving,
      end = self.listen(request, &watched, reader, None) => end,
      _ = &mut writing => End::Gone,
      end = quiet(&watched) => end,
      refusal = self.pictures_alone(request, &watched) => End::Done(Err(refusal)),
    };
    drop(presence);
    // A newer watching of the controller keeps the notice.
    if !self.registry.watched(key) {
      self.platform.unwatched(key);
    }
    if matches!(end, End::Gone) {
      return None;
    }
    let _ = watched.out.send(None);
    if !matches!(timeout(CLOSE_MOST, &mut writing).await, Ok(true)) {
      return None;
    }
    let (mut answer, took) = watched.answer(began);
    answer.took = Some(took);
    if let Err(refusal) = ended(end, &mut answer) {
      fail(&mut answer, refusal);
    }
    Some(answer)
  }

  // The notice, then the pictures.
  async fn pictures_alone(&self, request: &Request, watched: &Watched) -> Refusal {
    if let Err(refusal) = self.platform.watching(&request.controller).await {
      return refusal;
    }
    loop {
      if let Err(refusal) = self.frame(request, watched).await {
        return refusal;
      }
      watched.started.notify_one();
      sleep(TICK).await;
    }
  }

  async fn session(&self, request: &Request, watched: &Watched, acts: mpsc::UnboundedReceiver<Act>) -> End {
    if let Err(refusal) = self.start(request, watched).await {
      return End::Done(Err(refusal));
    }
    let screen = async {
      loop {
        sleep(TICK).await;
        if let Err(refusal) = self.frame(request, watched).await {
          return refusal;
        }
      }
    };
    tokio::select! {
      biased;
      // Only from here on is the notice that is up this watching's own.
      refusal = self.notice_lost(&request.controller, true) => End::Barred(refusal),
      refusal = screen => End::Done(Err(refusal)),
      refusal = self.hands(request, watched, acts) => End::Done(Err(refusal)),
    }
  }

  // The turn, the borrowing under its notice, the window in front and the first picture, in that order.
  async fn start(&self, request: &Request, watched: &Watched) -> Result<(), Refusal> {
    let controller = &request.controller;
    let key = controller.key.as_str();
    let window = self.chosen(key).await?.window;
    self.take(controller, &window, Duration::from_millis(request.wait_ms)).await?;
    if !self.registry.borrow(key) {
      return Err(lent_elsewhere());
    }
    watched.noticed.store(true, Ordering::Relaxed);
    if let Err(refusal) = self.platform.borrowing(controller, true).await {
      watched.noticed.store(false, Ordering::Relaxed);
      return Err(refusal);
    }
    let held = self.platform.hold().await?;
    self.platform.unminimize(&window).await?;
    self.platform.front(key, &window).await?;
    // The window may have come up over the notice.
    self.platform.borrowing(controller, true).await?;
    drop(held);
    self.frame(request, watched).await?;
    watched.started.notify_one();
    Ok(())
  }

  // The window chosen is the one whose monitor is shown where none is in front, and always where `beside`.
  async fn monitor(&self, key: &str, beside: bool) -> Result<Monitor, Refusal> {
    let window = self.registry.remembered(key).map(|opened| opened.window).unwrap_or_default();
    self.platform.desk(key, &window, beside).await
  }

  async fn frame(&self, request: &Request, watched: &Watched) -> Result<(), Refusal> {
    let monitor = self.monitor(&request.controller.key, watched.beside).await?;
    let view = Arc::clone(&watched.view);
    let line = tokio::task::spawn_blocking(move || {
      let mut view = locked(&view);
      let (width, height) = monitor.picture.dimensions();
      let same = view
        .shown
        .filter(|shown| shown.number == monitor.number && shown.size == [width, height]);
      if same.is_none() {
        view.sending.restart();
      }
      let Some(shot) = view.sending.next(&monitor.picture)? else {
        return Ok::<_, Refusal>(None);
      };
      let shown = Shown {
        number: monitor.number,
        origin: monitor.origin,
        size: [width, height],
        sent: shot.size,
        since: same.map_or(shot.n, |shown| shown.since),
      };
      view.shown = Some(shown);
      let pointer = [0, 1].map(|axis| {
        let from = i64::from(monitor.pointer[axis] - monitor.origin[axis]);
        (from * i64::from(shown.sent[axis]) / i64::from(shown.size[axis].max(1))) as i32
      });
      Ok(Some(PcLine::Frame {
        shot,
        pointer,
        window: monitor.front,
      }))
    })
    .await
    .map_err(|error| Refusal::plain(format!("The picture could not be made: {error}.")))??;
    if let Some(line) = line {
      watched.frames.fetch_add(1, Ordering::Relaxed);
      let _ = watched.out.send(Some(line));
    }
    Ok(())
  }

  async fn listen<R: AsyncRead + Unpin>(
    &self,
    request: &Request,
    watched: &Watched,
    reader: &mut BufReader<R>,
    acts: Option<mpsc::UnboundedSender<Act>>,
  ) -> End {
    loop {
      let mut line = Vec::new();
      let read = (&mut *reader).take(REQUEST_MOST).read_until(b'\n', &mut line).await;
      if read.is_err() || !line.ends_with(b"\n") {
        return End::Gone;
      }
      match ToolLine::read(&line) {
        Err(why) => return End::Done(Err(Refusal::plain(why))),
        Ok(ToolLine::End) => return End::Done(Ok(())),
        Ok(ToolLine::Stop) => watched.stops.send_modify(|stops| *stops += 1),
        Ok(ToolLine::Seen { frame }) => {
          locked(&watched.view).sending.seen(frame);
          watched.news.notify_one();
        }
        Ok(ToolLine::Act { id, frame, action }) => {
          let Some(acts) = &acts else {
            return End::Done(Err(Refusal::plain("A watching of pictures alone takes no act.")));
          };
          watched.news.notify_one();
          let arrived = Instant::now();
          let stops = *watched.stops.borrow();
          match self.placed(&request.controller.key, watched, frame, action).await {
            // The hands stop taking acts only as the call ends.
            Ok(action) => drop(acts.send(Act { id, action, stops })),
            Err(refusal) => watched.did(id, arrived, Some(refusal)),
          }
        }
      }
    }
  }

  // The action with its places on the desktop. It is judged as it arrives, before the mouse moves for it: a
  // button that lights under the pointer would else count as changed.
  async fn placed(
    &self,
    key: &str,
    watched: &Watched,
    frame: u64,
    mut action: Action,
  ) -> Result<Action, Refusal> {
    let Action::Input(input) = &mut action else {
      return Ok(action);
    };
    let point = |spot: &Spot| match spot {
      Spot::Point { x, y } => Some([*x, *y]),
      Spot::Control(_) | Spot::Named { .. } => None,
    };
    let places: Vec<[i32; 2]> = input.spots().into_iter().filter_map(point).collect();
    if places.is_empty() {
      return Ok(action);
    }
    // A stroke that goes on from a held one presses nothing, and its own ink changes what lies there.
    let pressed = match input {
      Input::Click { .. } | Input::Wheel { .. } | Input::Drag { .. } => places.first(),
      Input::Stroke { .. } if locked(&watched.down).is_none() => places.first(),
      _ => None,
    };
    let stale = || Refusal::coded(Code::Stale, "The screen changed there since that picture.");
    let shown = locked(&watched.view).shown.filter(|shown| frame >= shown.since).ok_or_else(stale)?;
    let [width, height] = shown.sent.map(|length| length as i32);
    within(places.iter().copied(), [width, height])?;
    if let Some(&at) = pressed {
      let monitor = self.monitor(key, false).await?;
      if monitor.number != shown.number || locked(&watched.view).sending.stale(&monitor.picture, at, frame)
      {
        return Err(stale());
      }
    }
    for spot in input.spots_mut() {
      if let Spot::Point { x, y } = spot {
        // The middle of the sent pixel, among the monitor's.
        let desktop = |at: i32, axis: usize| {
          let (size, sent) = (i64::from(shown.size[axis]), i64::from(shown.sent[axis]));
          shown.origin[axis] + ((2 * i64::from(at) + 1) * size / (2 * sent)) as i32
        };
        (*x, *y) = (desktop(*x, 0), desktop(*y, 1));
      }
    }
    Ok(action)
  }

  // Carry the acts out one after another; what ends the watching is answered.
  async fn hands(
    &self,
    request: &Request,
    watched: &Watched,
    mut acts: mpsc::UnboundedReceiver<Act>,
  ) -> Refusal {
    let key = request.controller.key.as_str();
    let mut stops = watched.stops.subscribe();
    let mut waiting = VecDeque::new();
    let mut ahead = None;
    // The person's input, held while an act has the real hand or a stroke its button, and until when.
    let mut grip: Option<(P::Held, Instant)> = None;
    loop {
      let until = grip.as_ref().map(|(_, until)| *until);
      let act = match waiting.pop_front() {
        Some(act) => act,
        None => tokio::select! {
          biased;
          // A stop with nothing under way still lifts a held button.
          Ok(()) = stops.changed() => {
            if let Err(refusal) = self.lift(key, watched).await {
              return refusal;
            }
            grip = None;
            continue;
          }
          () = expired(until) => {
            if let Err(refusal) = self.lift(key, watched).await {
              return refusal;
            }
            grip = None;
            continue;
          }
          Some(act) = acts.recv() => act,
        },
      };
      if grip.is_none() && self.takes_hand(&act.action).await {
        let began = Instant::now();
        match self.platform.hold().await {
          Ok(held) => grip = Some((held, Instant::now() + HOLD_MOST)),
          Err(refusal) => {
            watched.did(act.id, began, Some(refusal));
            continue;
          }
        }
      }
      let until = grip.as_ref().map(|(_, until)| *until);
      *locked(&watched.under) = Some((act.id, Instant::now()));
      let came = act.stops;
      let stopped = async {
        let _ = stops.wait_for(|stops| *stops > came).await;
      };
      let done = tokio::select! {
        biased;
        () = stopped => None,
        () = expired(until) => Some(Err(interrupted(HELD_OUT))),
        done = self.work(request, watched, act, &mut acts, &mut waiting, &mut ahead) => Some(done),
      };
      let Some((id, began)) = locked(&watched.under).take() else {
        continue;
      };
      match done {
        None => {
          let lifted = self.lift(key, watched).await;
          watched.did(id, began, Some(Refusal::plain("Stopped before its end.")));
          if let Err(refusal) = lifted {
            return refusal;
          }
        }
        Some(Ok(())) => {
          watched.acted.fetch_add(1, Ordering::Relaxed);
          watched.did(id, began, None);
        }
        Some(Err(refusal)) => {
          let lifted = self.lift(key, watched).await;
          watched.did(id, began, Some(refusal.clone()));
          // A check is the person's to answer, and with no notice to show nothing is watched.
          if matches!(refusal.code, Some(Code::HumanCheck | Code::NoticeNotShown)) {
            return refusal;
          }
          if let Err(refusal) = lifted {
            return refusal;
          }
        }
      }
      if locked(&watched.down).is_none() {
        grip = None;
      }
    }
  }

  // Whether the act moves or presses the real mouse, the keyboard or the front; a wheel does so only over a
  // window that fills its monitor.
  async fn takes_hand(&self, action: &Action) -> bool {
    match action {
      Action::Input(input @ Input::Wheel { .. }) => match input.spots().first() {
        // A place nothing may press is refused as the act is admitted.
        Some(&&Spot::Point { x, y }) => {
          let under = self.platform.under([x, y]).await;
          under.is_ok_and(|window| self.platform.fills(&window))
        }
        _ => false,
      },
      Action::Input(input) => !matches!(input, Input::Release),
      Action::Front { .. } => true,
      _ => false,
    }
  }

  async fn work(
    &self,
    request: &Request,
    watched: &Watched,
    act: Act,
    acts: &mut mpsc::UnboundedReceiver<Act>,
    waiting: &mut VecDeque<Act>,
    ahead: &mut Option<Ahead>,
  ) -> Result<(), Refusal> {
    let controller = &request.controller;
    let key = controller.key.as_str();
    match act.action {
      Action::Input(Input::Stroke { .. }) => self.draw(request, watched, act, acts, waiting, ahead).await,
      Action::Input(Input::Release) => self.lift(key, watched).await,
      Action::Input(input) => {
        self.lift(key, watched).await?;
        self.admit(controller, &input, ahead).await?;
        self.platform.steer(key, &input).await
      }
      Action::Front { id } => {
        self.lift(key, watched).await?;
        *ahead = None;
        let covers = self.open_window(&id).await?;
        self.hold(controller, &id)?;
        self.platform.unminimize(&id).await?;
        self.platform.front(key, &id).await?;
        self.platform.borrowing(controller, true).await?;
        self.choose(key, &id, covers);
        Ok(())
      }
      Action::Back { id } => {
        self.lift(key, watched).await?;
        *ahead = None;
        self.open_window(&id).await?;
        self.hold(controller, &id)?;
        if self.platform.chose(&id) {
          return Err(persons_window());
        }
        self.platform.back(key, &id).await
      }
      _ => Err(Refusal::plain("A live call acts by an input, front or back.")),
    }
  }

  // Segment by segment, so that a newer stroke takes the place of the points left.
  async fn draw(
    &self,
    request: &Request,
    watched: &Watched,
    act: Act,
    acts: &mut mpsc::UnboundedReceiver<Act>,
    waiting: &mut VecDeque<Act>,
    ahead: &mut Option<Ahead>,
  ) -> Result<(), Refusal> {
    let controller = &request.controller;
    let key = controller.key.as_str();
    let came = act.stops;
    let Action::Input(stroke @ Input::Stroke { .. }) = act.action else {
      return Ok(());
    };
    self.admit(controller, &stroke, ahead).await?;
    let (mut points, mut hold) = course(stroke);
    let mut at = *locked(&watched.down);
    while let Some(next) = points.pop_front() {
      let from = at.replace(next);
      // The first point of a stroke that finds the button up is where it is pressed.
      let Some(from) = from else {
        continue;
      };
      *locked(&watched.down) = Some(next);
      let segment = Input::Stroke {
        points: [from, next].map(|[x, y]| Spot::Point { x, y }).to_vec(),
        hold: true,
      };
      self.platform.steer(key, &segment).await?;
      while let Ok(act) = acts.try_recv() {
        waiting.push_back(act);
      }
      while let Some(Act {
        action: Action::Input(Input::Stroke { .. }),
        stops,
        ..
      }) = waiting.front()
        && *stops == came
      {
        let Some(Act {
          id,
          action: Action::Input(newer),
          ..
        }) = waiting.pop_front()
        else {
          break;
        };
        let began = Instant::now();
        let admitted = self.admit(controller, &newer, ahead).await;
        match admitted {
          Err(refusal) if refusal.code != Some(Code::HumanCheck) => watched.did(id, began, Some(refusal)),
          admitted => {
            if let Some((replaced, since)) = locked(&watched.under).replace((id, began)) {
              watched.acted.fetch_add(1, Ordering::Relaxed);
              watched.did(replaced, since, Some(Refusal::plain("Another stroke took its place.")));
            }
            admitted?;
            (points, hold) = course(newer);
          }
        }
      }
    }
    if !hold {
      self.lift(key, watched).await?;
    }
    Ok(())
  }

  // Let go of the button a stroke holds.
  async fn lift(&self, key: &str, watched: &Watched) -> Result<(), Refusal> {
    if locked(&watched.down).is_none() {
      return Ok(());
    }
    self.platform.steer(key, &Input::Release).await?;
    *locked(&watched.down) = None;
    Ok(())
  }

  // Whether the window, open now, lies over a monitor.
  async fn open_window(&self, id: &str) -> Result<bool, Refusal> {
    let open = self.platform.windows().await?;
    let covers = open.iter().find(|window| window.id == id).map(|window| window.overlay);
    covers.ok_or_else(|| Refusal::coded(Code::Stale, format!("No window {id} is open now.")))
  }

  // The window taken beside those held: a turn would let the others go.
  fn hold(&self, controller: &Controller, window: &str) -> Result<(), Refusal> {
    self.registry.also(controller, window).map_err(|holder| {
      let holder = holder.map_or_else(|| "another controller".to_owned(), |holder| holder.label);
      let message = format!("The window {window} is worked by {holder}. Wait for it, or ask again.");
      Refusal::coded(Code::WindowBusy, message)
    })
  }

  // Whether the input may reach what it would: the windows under its places, or the one in front for keys, are
  // nobody else's and show no check for a person. A move presses nothing.
  async fn admit(
    &self,
    controller: &Controller,
    input: &Input,
    ahead: &mut Option<Ahead>,
  ) -> Result<(), Refusal> {
    let key = controller.key.as_str();
    let mut windows: Vec<String> = Vec::new();
    match input {
      Input::Move { .. } | Input::Release => {}
      Input::Type { .. } | Input::Keys { .. } => {
        let front = self.monitor(key, false).await?.front;
        let front = front.ok_or_else(|| Refusal::plain("No window is in front to type into."))?;
        if front.elevated {
          return Err(Refusal::coded(Code::Elevated, level::BLOCKED));
        }
        windows.push(front.id);
      }
      _ => {
        for spot in input.spots() {
          if let Spot::Point { x, y } = *spot {
            let window = self.platform.under([x, y]).await?;
            if !windows.contains(&window) {
              windows.push(window);
            }
          }
        }
      }
    }
    for window in windows {
      self.hold(controller, &window)?;
      if let Err(refusal) = self.judge(controller, &window, ahead).await {
        // The last answer tells the check of the chosen window.
        if refusal.code == Some(Code::HumanCheck) {
          self.choose(key, &window, false);
        }
        return Err(refusal);
      }
    }
    Ok(())
  }
}

// Resolves once a hold has run its time; never where nothing is held.
async fn expired(until: Option<Instant>) {
  match until {
    Some(until) => sleep_until(until).await,
    None => std::future::pending().await,
  }
}

// The points of a stroke on the desktop, and whether the button stays down after them.
fn course(stroke: Input) -> (VecDeque<[i32; 2]>, bool) {
  let Input::Stroke { points, hold } = stroke else {
    return (VecDeque::new(), false);
  };
  let points = points.into_iter().filter_map(|spot| match spot {
    Spot::Point { x, y } => Some([x, y]),
    Spot::Control(_) | Spot::Named { .. } => None,
  });
  (points.collect(), hold)
}

// Write the lines out until the last is told; false where the caller takes no more.
async fn written(mut lines: Lines, writer: &mut (impl AsyncWrite + Unpin)) -> bool {
  while let Some(Some(line)) = lines.recv().await {
    let Ok(mut bytes) = serde_json::to_vec(&line) else {
      return false;
    };
    bytes.push(b'\n');
    if writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err() {
      return false;
    }
  }
  true
}

// What the answer says of how the watching ended; a caller that left takes none.
fn ended(end: End, answer: &mut Answer) -> Result<(), Refusal> {
  match end {
    End::Barred(refusal) => Err(refusal),
    End::Done(done) => done,
    End::Silent => {
      let note = "Nothing was heard from the caller, so the watching ended.";
      answer.notes.push(note.to_owned());
      Ok(())
    }
    End::Leaving => Err(Refusal::coded(
      Code::EngineOutdated,
      "The engine here is another version and is leaving, so the watching ended.",
    )),
    End::Gone => Ok(()),
  }
}

fn fail(answer: &mut Answer, refusal: Refusal) {
  answer.ok = false;
  answer.code = refusal.code;
  answer.message = Some(refusal.message);
}

// Resolves once the caller has not been heard from, counted from the first picture on. A watching has no time
// limit, so this silence is what ends one whose caller hangs.
async fn quiet(watched: &Watched) -> End {
  watched.started.notified().await;
  let mut most = FIRST_WORD_MOST;
  while timeout(most, watched.news.notified()).await.is_ok() {
    most = SILENCE_MOST;
  }
  End::Silent
}
