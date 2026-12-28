// One window's picture as its stream delivers it, shared by every controller: what each has not seen of it, and
// whether a read of the window still holds beside it.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use image::codecs::jpeg::JpegEncoder;
use image::{RgbImage, imageops};
use tokio::sync::watch;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use crate::platform::{Effect, Pictures, Refusal};
use crate::wire::{Change, Code, Patch, Rect, Shot};

/// How long a picture stays the same before a wait for it counts it as settled.
const QUIET: Duration = Duration::from_millis(400);
/// The longest a look waits for what was just done to show in the stream, a couple of its frames.
const GRACE: Duration = Duration::from_millis(200);
/// How long a picture stays the same before a look after something done takes it.
const ACTED_QUIET: Duration = Duration::from_millis(200);
/// The longest such a look waits on a picture that keeps changing.
const ACTED_MOST: Duration = Duration::from_secs(1);
/// How long a read of a window with a web document holds, whose picture may stand still behind other windows.
const WEB_MOST: Duration = Duration::from_secs(5);
/// How long an input is given to show.
const MOVE_MOST: Duration = Duration::from_secs(1);
/// How long a picture is watched ahead of an input, to learn what moves in it by itself.
const AMBIENT: Duration = Duration::from_millis(500);
/// The share of the picture's squares, in percent, past which what moves by itself hides an input's effect.
const AMBIENT_PERCENT: usize = 50;
/// The widest a text caret blinks, in pixels.
const CARET: usize = 6;
/// The longest a picture that keeps changing, a video's, is waited for.
const SETTLE_MOST: Duration = Duration::from_secs(2);
/// How long a new stream is given to deliver its first picture.
const FIRST_MOST: Duration = Duration::from_secs(5);
/// The side of the squares two pictures are compared in.
const TILE: u32 = 32;
/// Room kept around a changed place, so what changed is read with its surroundings.
const PAD: u32 = 8;
/// The most places one answer cuts out; more are joined into one.
const PLACES_MOST: usize = 6;
/// The share of the picture, in percent, past which the whole is sent in place of its places.
const WHOLE_PERCENT: u64 = 60;
/// The largest picture as base64 that `bmo/pc` hands on.
const PICTURE_MOST: usize = 5 * 1024 * 1024;
/// The most pictures of a watched screen on their way at once.
const UNSEEN_MOST: u64 = 2;
/// How far around a place to be pressed a change makes what was seen of it old.
const NEAR: i32 = 48;
/// How many of the last pictures tell what moves by itself.
const RECENT: usize = 10;
/// The most of them a square changes in without moving by itself.
const RECENT_MOST: usize = RECENT / 2;

#[derive(Default)]
struct Latest {
  picture: Option<Arc<RgbImage>>,
  changed: Option<Instant>,
  closed: bool,
}

#[derive(Default)]
pub struct Feed {
  latest: watch::Sender<Latest>,
  // What each controller was last handed.
  seen: Mutex<HashMap<String, Arc<RgbImage>>>,
}

impl Feed {
  /// A picture from the window's stream; one that is the same as the last is no change.
  pub fn push(&self, picture: RgbImage) {
    self.latest.send_if_modified(|latest| {
      if latest.picture.as_deref() == Some(&picture) {
        return false;
      }
      latest.picture = Some(Arc::new(picture));
      latest.changed = Some(Instant::now());
      true
    });
  }

  /// The stream ended: the window is gone.
  pub fn close(&self) {
    self.latest.send_modify(|latest| latest.closed = true);
  }

  pub fn closed(&self) -> bool {
    self.latest.borrow().closed
  }

  fn seen(&self) -> MutexGuard<'_, HashMap<String, Arc<RgbImage>>> {
    self.seen.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// Drop what the controller last saw, so its next look takes the whole window; whether it was the last one
  /// looking.
  pub fn forget(&self, controller: &str) -> bool {
    let mut seen = self.seen();
    seen.remove(controller).is_some() && seen.is_empty()
  }

  /// The picture as it stands.
  pub fn current(&self) -> Option<Arc<RgbImage>> {
    self.latest.borrow().picture.clone()
  }

  /// The picture, a new stream's first one waited for; none where none comes.
  pub async fn first(&self) -> Option<Arc<RgbImage>> {
    let mut latest = self.latest.subscribe();
    let first = latest.wait_for(|latest| latest.closed || latest.picture.is_some());
    timeout(FIRST_MOST, first).await.ok()?.ok()?;
    self.current()
  }

  /// Resolves once the picture can be taken: at once where nothing was done, else once a change made from
  /// `since` on has been waited for a moment and the picture has settled.
  pub async fn still(&self, since: Option<Instant>) -> Result<(), Refusal> {
    if self.first().await.is_none() {
      return Err(if self.closed() { gone() } else { no_picture() });
    }
    if let Some(since) = since {
      let mut latest = self.latest.subscribe();
      let came = latest.wait_for(|latest| latest.closed || latest.changed.is_some_and(|at| at >= since));
      // What was done need not show at all.
      let _ = timeout(GRACE, came).await;
      self.quiet(ACTED_QUIET, ACTED_MOST).await;
    }
    if self.closed() { Err(gone()) } else { Ok(()) }
  }

  /// Whether, within a moment, `rect` shows more change from `before` than a caret's blinking: how a field
  /// set from behind is checked.
  pub async fn filled(&self, before: &RgbImage, rect: Rect) -> bool {
    let [x, y, width, height] = rect.map(|length| length.max(0) as u32);
    let was = imageops::crop_imm(before, x, y, width, height).to_image();
    let mut latest = self.latest.subscribe();
    let filled = latest.wait_for(|latest| {
      latest.picture.as_ref().is_some_and(|now| {
        let now = imageops::crop_imm(now.as_ref(), x, y, width, height).to_image();
        let changed = (0..now.width().min(was.width())).filter(|&column| {
          (0..now.height().min(was.height())).any(|row| now[(column, row)] != was[(column, row)])
        });
        changed.take(CARET + 1).count() > CARET
      })
    });
    matches!(timeout(MOVE_MOST, filled).await, Ok(Ok(_)))
  }

  /// The picture watched ahead of an input, all of it or what lies `over` one place; none where it has no
  /// picture, or so much of what is watched moves by itself that no change could be laid to the input. A picture
  /// that stands still, or comes to stand, moves nowhere by itself.
  pub async fn watch(&self, over: Option<Rect>) -> Option<Watch> {
    let first = self.first().await?;
    let mut latest = self.latest.subscribe();
    let mut ambient = HashSet::new();
    let until = Instant::now() + AMBIENT;
    latest.mark_unchanged();
    loop {
      let changed = latest.borrow().changed?;
      let still = changed + ACTED_QUIET;
      if Instant::now() >= still {
        ambient.clear();
        break;
      }
      if Instant::now() >= until {
        break;
      }
      match timeout_at(still.min(until), latest.changed()).await {
        Ok(Ok(())) => {
          let now = latest.borrow_and_update().picture.clone()?;
          ambient.extend(changed_tiles(&first, &now)?.filter(|&at| lies(at, over)));
        }
        Ok(Err(_)) => break,
        Err(_) => {}
      }
    }
    let (width, height) = first.dimensions();
    let watched = squares(width, height).filter(|&at| lies(at, over)).count();
    if self.closed() || ambient.len() * 100 > watched * AMBIENT_PERCENT {
      return None;
    }
    Some(Watch {
      before: self.current()?,
      ambient,
      over,
    })
  }

  /// Whether, within a moment, the picture changes where it did not move by itself. A window that closed or was
  /// resized answered too.
  pub async fn answered(&self, watch: &Watch) -> bool {
    let mut latest = self.latest.subscribe();
    let answered = latest.wait_for(|latest| {
      latest.closed
        || latest.picture.as_ref().is_some_and(|now| {
          changed_tiles(&watch.before, now)
            .is_none_or(|mut tiles| tiles.any(|at| lies(at, watch.over) && !watch.ambient.contains(&at)))
        })
    });
    matches!(timeout(MOVE_MOST, answered).await, Ok(Ok(_)))
  }

  /// Resolves once the picture has settled. A picture that differs from what the controller last saw only has to
  /// stand still; one that does not is taken as it stands, unless something was done at `since`, whose change is
  /// waited for a moment from then.
  pub async fn settled(&self, controller: &str, since: Option<Instant>) -> Result<(), Refusal> {
    let seen = self.seen().get(controller).cloned();
    let before = seen.or_else(|| self.latest.borrow().picture.clone());
    // A new stream's first picture has stood no while yet; a window that delivers none is not waited on for it.
    self.first().await;
    let mut latest = self.latest.subscribe();
    let differs = |latest: &Latest| latest.closed || latest.picture != before;
    let until = since.map_or_else(Instant::now, |since| since + ACTED_MOST);
    let came = timeout_at(until, latest.wait_for(differs)).await.is_ok();
    if came || since.is_none() {
      self.quiet(QUIET, SETTLE_MOST).await;
    }
    if self.closed() { Err(gone()) } else { Ok(()) }
  }

  // Waits out the changes under way, no longer than a picture that never settles is given.
  async fn quiet(&self, stillness: Duration, most: Duration) {
    let cap = Instant::now() + most;
    loop {
      let Some(changed) = self.latest.borrow().changed else {
        return;
      };
      let until = (changed + stillness).min(cap);
      if Instant::now() >= until {
        return;
      }
      sleep_until(until).await;
    }
  }

  /// What the controller has not seen of the window, the whole of it too where `whole` asks.
  pub async fn pictures(&self, controller: &str, whole: bool) -> Result<Pictures, Refusal> {
    if self.first().await.is_none() {
      return Err(if self.closed() { gone() } else { no_picture() });
    }
    let (after, closed) = {
      let latest = self.latest.borrow();
      (latest.picture.clone(), latest.closed)
    };
    let Some(after) = after.filter(|_| !closed) else {
      return Err(gone());
    };
    let before = self.seen().insert(controller.to_owned(), Arc::clone(&after));
    tokio::task::spawn_blocking(move || compare(before.as_deref(), &after, whole))
      .await
      .map_err(|error| Refusal::plain(format!("The pictures could not be made: {error}.")))?
  }
}

/// A watched screen as it is sent: each picture the whole or what changed since the last one sent, and when each
/// square last changed.
pub struct Sending {
  width: u32,
  sent: Option<RgbImage>,
  frames: u64,
  seen: u64,
  /// The number of the last picture each square changed in.
  stamps: HashMap<(u32, u32), u64>,
  recent: VecDeque<HashSet<(u32, u32)>>,
}

impl Sending {
  /// Pictures wider than `width` are made that wide.
  pub fn new(width: u32) -> Self {
    Self {
      width,
      sent: None,
      frames: 0,
      seen: 0,
      stamps: HashMap::new(),
      recent: VecDeque::new(),
    }
  }

  /// The picture numbered `frame` arrived, and every one before it.
  pub fn seen(&mut self, frame: u64) {
    self.seen = self.seen.max(frame.min(self.frames));
  }

  /// Send the whole next, as of another monitor than the one seen so far.
  pub fn restart(&mut self) {
    self.sent = None;
  }

  /// The next picture to send of the screen as it stands; none where nothing changed, or as many are on their
  /// way as may be.
  pub fn next(&mut self, screen: &RgbImage) -> Result<Option<Shot>, Refusal> {
    if self.frames - self.seen >= UNSEEN_MOST {
      return Ok(None);
    }
    let picture = self.shrunk(screen);
    let before = self.sent.as_ref().filter(|sent| sent.dimensions() == picture.dimensions());
    let changed: Option<HashSet<_>> =
      before.and_then(|before| changed_tiles(before, &picture)).map(Iterator::collect);
    if changed.as_ref().is_some_and(HashSet::is_empty) {
      return Ok(None);
    }
    let (mut whole, mut changes) = (None, Vec::new());
    match before.and_then(|before| places(before, &picture)) {
      Some(places) => {
        for rect in places {
          let after = jpeg(&cut(&picture, rect))?;
          changes.push(Patch { rect, after });
        }
      }
      None => whole = Some(jpeg(&picture)?),
    }
    let n = self.frames + 1;
    let (width, height) = picture.dimensions();
    match changed {
      Some(changed) => {
        self.stamps.extend(changed.iter().map(|&at| (at, n)));
        self.recent.push_back(changed);
        if self.recent.len() > RECENT {
          self.recent.pop_front();
        }
      }
      // What was seen of another size says nothing of this one.
      None => {
        self.stamps = squares(width, height).map(|at| (at, n)).collect();
        self.recent.clear();
      }
    }
    self.frames = n;
    self.sent = Some(picture);
    Ok(Some(Shot {
      n,
      size: [width, height],
      whole,
      changes,
    }))
  }

  /// Whether the screen around the place, in the sent pictures' pixels, changed after the picture numbered
  /// `judged`, sent since or not. What moves by itself does not count.
  pub fn stale(&self, screen: &RgbImage, [x, y]: [i32; 2], judged: u64) -> bool {
    let Some(sent) = self.sent.as_ref().filter(|_| judged <= self.frames) else {
      return true;
    };
    let now = self.shrunk(screen);
    let Some(unsent) = changed_tiles(sent, &now) else {
      return true;
    };
    let unsent: HashSet<_> = unsent.collect();
    let near = Some([x.saturating_sub(NEAR), y.saturating_sub(NEAR), 2 * NEAR + 1, 2 * NEAR + 1]);
    let moving =
      |at: (u32, u32)| self.recent.iter().filter(|changed| changed.contains(&at)).count() > RECENT_MOST;
    squares(now.width(), now.height())
      .filter(|&at| lies(at, near) && !moving(at))
      .any(|at| unsent.contains(&at) || self.stamps.get(&at).is_some_and(|&stamp| stamp > judged))
  }

  fn shrunk(&self, screen: &RgbImage) -> RgbImage {
    let (width, height) = screen.dimensions();
    if width <= self.width {
      return screen.clone();
    }
    let tall = (u64::from(height) * u64::from(self.width) / u64::from(width)).max(1) as u32;
    imageops::thumbnail(screen, self.width, tall)
  }
}

/// What an input may change beside a window's picture.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Desk {
  /// The visible windows of the window's program, its untitled menus too, each with its title.
  pub own: BTreeSet<(u64, String)>,
  /// The ids the list of windows names.
  pub listed: BTreeSet<String>,
}

/// What came of an input: `pictured` is whether the picture changed, and `hidden` whether the window is one whose
/// picture may stand still though the input was taken, as a browser's behind other windows.
pub fn effect(pictured: bool, before: &Desk, now: &Desk, hidden: bool) -> Effect {
  match pictured || before != now {
    true => Effect::Shown,
    false if hidden => Effect::Unknown,
    false => Effect::Nothing,
  }
}

/// A read of a window, kept with the picture as it stood just before it.
pub struct Kept<T> {
  pub read: T,
  picture: Arc<RgbImage>,
  bounds: Rect,
  /// Whether the window holds a web document.
  web: bool,
  at: Instant,
}

impl<T> Kept<T> {
  /// `bounds` is where the window stood, and `at` when the read began.
  pub fn new(read: T, picture: Arc<RgbImage>, bounds: Rect, web: bool, at: Instant) -> Self {
    Self {
      read,
      picture,
      bounds,
      web,
      at,
    }
  }

  /// Whether the read still stands for the window: it is where it was and looks as it did. A web document's read
  /// stands only a while, and not behind another window.
  pub fn holds(&self, picture: &RgbImage, bounds: Rect, covered: bool) -> bool {
    self.bounds == bounds
      && (!self.web || !covered && self.at.elapsed() < WEB_MOST)
      && alike(&self.picture, picture)
  }
}

// Whether two pictures are the same but for a text caret's blinking.
fn alike(before: &RgbImage, after: &RgbImage) -> bool {
  if before.dimensions() != after.dimensions() {
    return false;
  }
  let row = after.width() as usize * 3;
  if row == 0 {
    return true;
  }
  let (mut left, mut right) = (usize::MAX, 0);
  for (was, now) in before.as_raw().chunks(row).zip(after.as_raw().chunks(row)) {
    if was == now {
      continue;
    }
    let differs = |(one, other): (&u8, &u8)| one != other;
    let pairs = was.iter().zip(now);
    let (Some(first), Some(last)) = (pairs.clone().position(differs), pairs.rev().position(differs)) else {
      continue;
    };
    left = left.min(first / 3);
    right = right.max((row - 1 - last) / 3);
    if right - left >= CARET {
      return false;
    }
  }
  true
}

/// A picture as it stood ahead of an input, and the squares that were moving in it by themselves.
pub struct Watch {
  before: Arc<RgbImage>,
  ambient: HashSet<(u32, u32)>,
  over: Option<Rect>,
}

// Whether the square at this column and row holds any of the place; every square where no place is named.
fn lies((column, line): (u32, u32), over: Option<Rect>) -> bool {
  let Some([x, y, width, height]) = over else {
    return true;
  };
  let meets = |square: u32, from: i32, long: i32| {
    let (start, side) = (i64::from(square * TILE), i64::from(TILE));
    start < i64::from(from) + i64::from(long) && i64::from(from) < start + side
  };
  meets(column, x, width) && meets(line, y, height)
}

fn no_picture() -> Refusal {
  Refusal::plain("The window delivered no picture.")
}

fn gone() -> Refusal {
  Refusal::coded(Code::Stale, "The window closed.")
}

fn compare(before: Option<&RgbImage>, after: &RgbImage, whole: bool) -> Result<Pictures, Refusal> {
  let places = before
    .filter(|before| before.dimensions() == after.dimensions())
    .and_then(|before| Some((before, places(before, after)?)));
  let Some((before, places)) = places else {
    return Ok(Pictures {
      whole: Some(jpeg(after)?),
      changes: Vec::new(),
    });
  };
  let changes = places
    .into_iter()
    .map(|rect| {
      Ok(Change {
        rect,
        before: jpeg(&cut(before, rect))?,
        after: jpeg(&cut(after, rect))?,
      })
    })
    .collect::<Result<_, Refusal>>()?;
  Ok(Pictures {
    whole: whole.then(|| jpeg(after)).transpose()?,
    changes,
  })
}

// The places two pictures of one size differ in; none where the whole is worth more than they are.
fn places(before: &RgbImage, after: &RgbImage) -> Option<Vec<Rect>> {
  let places = changed_places(before, after);
  let area: u64 = places.iter().map(|[_, _, width, height]| *width as u64 * *height as u64).sum();
  (area * 100 <= u64::from(after.width()) * u64::from(after.height()) * WHOLE_PERCENT).then_some(places)
}

fn cut(picture: &RgbImage, [x, y, width, height]: Rect) -> RgbImage {
  imageops::crop_imm(picture, x as u32, y as u32, width as u32, height as u32).to_image()
}

// Never made smaller, since places are named in the picture's pixels: the quality gives way instead.
fn jpeg(picture: &RgbImage) -> Result<String, Refusal> {
  for quality in [85, 65, 45, 25] {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, quality)
      .encode_image(picture)
      .map_err(|error| Refusal::plain(format!("A picture could not be encoded: {error}.")))?;
    let encoded = STANDARD.encode(bytes);
    if encoded.len() <= PICTURE_MOST {
      return Ok(encoded);
    }
  }
  Err(Refusal::plain("The window's picture is too large to send."))
}

// The squares two pictures differ in, by column and row, read as they are asked for; none where the two are
// not of one size.
fn changed_tiles<'a>(
  before: &'a RgbImage,
  after: &'a RgbImage,
) -> Option<impl Iterator<Item = (u32, u32)> + 'a> {
  if before.dimensions() != after.dimensions() {
    return None;
  }
  let (width, height) = after.dimensions();
  let row = width as usize * 3;
  let differs = move |&(column, line): &(u32, u32)| {
    let (from, to) = (column * TILE, ((column + 1) * TILE).min(width));
    (line * TILE..((line + 1) * TILE).min(height)).any(|y| {
      let start = y as usize * row;
      let span = start + from as usize * 3..start + to as usize * 3;
      before.as_raw()[span.clone()] != after.as_raw()[span]
    })
  };
  Some(squares(width, height).filter(differs))
}

// Every square of a picture of this size, by column and row.
fn squares(width: u32, height: u32) -> impl Iterator<Item = (u32, u32)> {
  (0..height.div_ceil(TILE))
    .flat_map(move |line| (0..width.div_ceil(TILE)).map(move |column| (column, line)))
}

// The rectangles around the squares that differ, neighbouring squares joined.
fn changed_places(before: &RgbImage, after: &RgbImage) -> Vec<Rect> {
  let (width, height) = after.dimensions();
  let mut places: Vec<[u32; 4]> = Vec::new();
  for (column, line) in changed_tiles(before, after).into_iter().flatten() {
    join(&mut places, [column, line, column + 1, line + 1]);
  }
  if places.len() > PLACES_MOST {
    places = places.into_iter().reduce(union).into_iter().collect();
  }
  places
    .into_iter()
    .map(|[left, top, right, bottom]| {
      let (x, y) = ((left * TILE).saturating_sub(PAD), (top * TILE).saturating_sub(PAD));
      let (end_x, end_y) = ((right * TILE + PAD).min(width), (bottom * TILE + PAD).min(height));
      [x as i32, y as i32, (end_x - x) as i32, (end_y - y) as i32]
    })
    .collect()
}

// Places are spans of squares, left, top, right and bottom; those that touch become one.
fn join(places: &mut Vec<[u32; 4]>, mut place: [u32; 4]) {
  let touches = |a: &[u32; 4], b: &[u32; 4]| a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3];
  while let Some(at) = places.iter().position(|other| touches(other, &place)) {
    place = union(place, places.swap_remove(at));
  }
  places.push(place);
}

fn union(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
  [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

#[cfg(test)]
mod tests {
  use super::*;
  use image::Rgb;

  fn blank() -> RgbImage {
    RgbImage::new(640, 480)
  }

  fn painted(x: u32, y: u32, width: u32, height: u32) -> RgbImage {
    let mut picture = blank();
    for (at_x, at_y) in (x..x + width).flat_map(|x| (y..y + height).map(move |y| (x, y))) {
      picture.put_pixel(at_x, at_y, Rgb([255, 0, 0]));
    }
    picture
  }

  fn size_of(encoded: &str) -> (u32, u32) {
    let picture = image::load_from_memory(&STANDARD.decode(encoded).unwrap()).unwrap();
    (picture.width(), picture.height())
  }

  #[tokio::test(start_paused = true)]
  async fn a_look_takes_the_whole_first_then_only_what_changed_and_the_whole_on_a_full_change() {
    let feed = Feed::default();
    feed.push(blank());
    let first = feed.pictures("a", false).await.unwrap();
    assert_eq!(first.whole.as_deref().map(size_of), Some((640, 480)));

    feed.push(painted(100, 100, 10, 10));
    let second = feed.pictures("a", false).await.unwrap();
    assert!(second.whole.is_none());
    let [change] = second.changes.as_slice() else {
      panic!("{}", second.changes.len());
    };
    assert_eq!(change.rect, [88, 88, 48, 48]);
    assert_eq!(size_of(&change.before), (48, 48));
    // Each controller has its own baseline.
    assert!(feed.pictures("b", false).await.unwrap().whole.is_some());

    feed.push(painted(0, 0, 640, 400));
    let third = feed.pictures("a", false).await.unwrap();
    assert!(third.whole.is_some() && third.changes.is_empty());

    assert!(!feed.forget("a"));
    assert!(feed.pictures("a", false).await.unwrap().whole.is_some());
  }

  #[tokio::test(start_paused = true)]
  async fn a_look_waits_for_the_picture_to_settle_and_a_video_only_so_long() {
    let feed = Arc::new(Feed::default());
    feed.push(blank());
    feed.pictures("a", false).await.unwrap();

    // A change that came before the wait counts, once the picture has been still.
    let pushed = Instant::now();
    feed.push(painted(0, 0, 10, 10));
    feed.settled("a", None).await.unwrap();
    assert_eq!(Instant::now() - pushed, QUIET);

    // A picture that stands as it was last seen is waited for no longer, unless something was just done.
    feed.pictures("a", false).await.unwrap();
    let asked = Instant::now();
    feed.settled("a", None).await.unwrap();
    assert_eq!(Instant::now(), asked);
    feed.settled("a", Some(asked)).await.unwrap();
    assert_eq!(Instant::now() - asked, ACTED_MOST);

    // A look where nothing was done waits for nothing.
    let asked = Instant::now();
    feed.still(None).await.unwrap();
    assert_eq!(Instant::now(), asked);

    // What was done shows late: the wait ends with it and its short stillness.
    let late = Arc::clone(&feed);
    let done = Instant::now();
    tokio::spawn(async move {
      tokio::time::sleep(GRACE / 2).await;
      late.push(painted(300, 300, 10, 10));
    });
    feed.still(Some(done)).await.unwrap();
    assert_eq!(Instant::now() - done, GRACE / 2 + ACTED_QUIET);
    assert!(!feed.pictures("a", false).await.unwrap().changes.is_empty());

    // What shows nothing is waited for no longer than its moment.
    tokio::time::sleep(QUIET).await;
    let done = Instant::now();
    feed.still(Some(done)).await.unwrap();
    assert_eq!(Instant::now() - done, GRACE);

    let video = Arc::clone(&feed);
    let playing = tokio::spawn(async move {
      for frame in (1..600).cycle() {
        video.push(painted(frame, 0, 10, 10));
        tokio::time::sleep(QUIET / 4).await;
      }
    });
    tokio::task::yield_now().await;
    let asked = Instant::now();
    feed.still(None).await.unwrap();
    assert_eq!(Instant::now(), asked);
    feed.still(Some(asked)).await.unwrap();
    let waited = Instant::now() - asked;
    assert!((ACTED_MOST..=GRACE + ACTED_MOST).contains(&waited), "{waited:?}");
    let asked = Instant::now();
    feed.settled("a", None).await.unwrap();
    assert_eq!(Instant::now() - asked, SETTLE_MOST);
    playing.abort();

    // A field counts as filled by more than a caret's width of change inside it.
    let feed = Feed::default();
    feed.push(blank());
    feed.push(painted(100, 100, 2, 20));
    assert!(!feed.filled(&blank(), [90, 90, 100, 40]).await);
    feed.push(painted(100, 100, 40, 20));
    assert!(feed.filled(&blank(), [90, 90, 100, 40]).await);
    assert!(!feed.filled(&blank(), [300, 300, 100, 40]).await);

    // A new stream's first picture is waited for, and then has to stand.
    let feed = Arc::new(Feed::default());
    let late = Arc::clone(&feed);
    let asked = Instant::now();
    tokio::spawn(async move {
      tokio::time::sleep(GRACE).await;
      late.push(blank());
    });
    feed.settled("a", None).await.unwrap();
    assert_eq!(Instant::now() - asked, GRACE + QUIET);

    // A still picture is watched without a wait, and what an earlier input left moving hides no later effect.
    let feed = Arc::new(Feed::default());
    feed.push(blank());
    tokio::time::sleep(ACTED_QUIET).await;
    let asked = Instant::now();
    feed.watch(None).await.unwrap();
    assert_eq!(Instant::now(), asked);
    feed.push(painted(0, 0, 10, 10));
    let trailing = Arc::clone(&feed);
    tokio::spawn(async move {
      tokio::time::sleep(ACTED_QUIET / 2).await;
      trailing.push(painted(2, 2, 10, 10));
    });
    let watch = feed.watch(None).await.unwrap();
    assert_eq!(Instant::now() - asked, ACTED_QUIET / 2 + ACTED_QUIET);
    feed.push(painted(4, 4, 10, 10));
    assert!(feed.answered(&watch).await);

    // What moves by itself is no answer to an input; a change elsewhere is.
    let feed = Arc::new(Feed::default());
    feed.push(blank());
    let blinking = Arc::clone(&feed);
    let blink = tokio::spawn(async move {
      for lit in [true, false].into_iter().cycle() {
        tokio::time::sleep(AMBIENT / 5).await;
        blinking.push(if lit { painted(0, 0, 10, 10) } else { blank() });
      }
    });
    let watch = feed.watch(None).await.unwrap();
    assert!(!feed.answered(&watch).await);
    blink.abort();
    feed.push(painted(400, 400, 10, 10));
    assert!(feed.answered(&watch).await);

    // A box is answered by its own place alone, whatever else changes.
    blink.abort();
    feed.push(blank());
    let boxed = feed.watch(Some([200, 200, 24, 24])).await.unwrap();
    feed.push(painted(400, 400, 10, 10));
    assert!(!feed.answered(&boxed).await);
    feed.push(painted(205, 205, 10, 10));
    assert!(feed.answered(&boxed).await);

    // A picture that moves all over tells nothing.
    let playing = Arc::clone(&feed);
    let video = tokio::spawn(async move {
      for height in [480, 400].into_iter().cycle() {
        tokio::time::sleep(AMBIENT / 5).await;
        playing.push(painted(0, 0, 640, height));
        tokio::time::sleep(AMBIENT / 5).await;
        playing.push(blank());
      }
    });
    assert!(feed.watch(None).await.is_none());
    video.abort();

    feed.close();
    assert_eq!(feed.pictures("a", false).await.unwrap_err().code, Some(Code::Stale));
  }

  #[test]
  fn a_watched_screen_goes_whole_then_by_what_changed_and_past_two_unseen_only_the_newest() {
    let wide = |x| {
      let mut screen = RgbImage::new(2560, 1440);
      for (at_x, at_y) in (x..x + 40).flat_map(|x| (0..40).map(move |y| (x, y))) {
        screen.put_pixel(at_x, at_y, Rgb([255, 0, 0]));
      }
      screen
    };
    let mut sending = Sending::new(1280);
    let first = sending.next(&wide(0)).unwrap().unwrap();
    assert_eq!((first.n, first.size), (1, [1280, 720]));
    assert_eq!(first.whole.as_deref().map(size_of), Some((1280, 720)));
    assert_eq!(sending.next(&wide(0)).unwrap(), None);

    let second = sending.next(&wide(400)).unwrap().unwrap();
    assert!(second.whole.is_none() && !second.changes.is_empty());
    for change in &second.changes {
      let [_, _, width, height] = change.rect;
      assert_eq!(size_of(&change.after), (width as u32, height as u32));
    }

    // Two are on their way: what comes meanwhile is passed over, and the newest goes once one has arrived.
    assert_eq!(sending.next(&wide(800)).unwrap(), None);
    assert_eq!(sending.next(&wide(1200)).unwrap(), None);
    sending.seen(1);
    let third = sending.next(&wide(1600)).unwrap().unwrap();
    assert_eq!(third.n, 3);
    assert!(third.changes.iter().any(|change| change.rect[0] > 700), "{:?}", third.changes);

    // Nothing was seen of another size, so it goes whole.
    sending.seen(3);
    assert!(sending.next(&blank()).unwrap().unwrap().whole.is_some());
  }

  #[test]
  fn only_a_place_that_changed_after_it_was_judged_is_stale() {
    let mut sending = Sending::new(1280);
    assert!(sending.stale(&blank(), [100, 100], 0));
    sending.next(&blank()).unwrap();
    assert!(!sending.stale(&blank(), [100, 100], 1));
    // A picture never sent was judged by nobody.
    assert!(sending.stale(&blank(), [100, 100], 2));

    // A change not sent yet counts, near the place alone.
    let changed = painted(100, 100, 10, 10);
    assert!(sending.stale(&changed, [140, 140], 1));
    assert!(!sending.stale(&changed, [300, 300], 1));

    sending.next(&changed).unwrap();
    assert!(sending.stale(&changed, [140, 140], 1));
    assert!(!sending.stale(&changed, [300, 300], 1));
    assert!(!sending.stale(&changed, [140, 140], 2));

    // What changes in more than half of the last pictures moves by itself and makes nothing stale.
    for round in 0..RECENT {
      sending.seen(u64::MAX);
      let screen = if round % 2 == 0 { blank() } else { changed.clone() };
      sending.next(&screen).unwrap().unwrap();
    }
    assert!(!sending.stale(&painted(100, 100, 20, 20), [100, 100], 1));
  }

  #[test]
  fn a_menu_that_opens_is_an_effect_though_the_picture_stands() {
    let desk = |own: &[(u64, &str)]| Desk {
      own: own.iter().map(|&(window, title)| (window, title.to_owned())).collect(),
      listed: BTreeSet::new(),
    };
    let before = desk(&[(1, "Untitled")]);
    let menu = desk(&[(1, "Untitled"), (2, "")]);
    assert_eq!(effect(false, &before, &menu, false), Effect::Shown);
    assert_eq!(effect(false, &before, &before, false), Effect::Nothing);
    assert_eq!(effect(false, &before, &before, true), Effect::Unknown);
  }

  #[tokio::test(start_paused = true)]
  async fn a_read_holds_while_the_window_looks_as_it_did_and_a_web_one_only_uncovered_and_for_a_while() {
    let at = [0, 0, 640, 480];
    let kept = |web| Kept::new((), Arc::new(blank()), at, web, Instant::now());
    let native = kept(false);
    assert!(native.holds(&blank(), at, false));
    assert!(native.holds(&painted(100, 100, 2, 20), at, true));
    assert!(!native.holds(&painted(100, 100, 40, 20), at, false));
    assert!(!native.holds(&blank(), [10, 0, 650, 480], false));
    // Two carets' worth of change far apart is no caret.
    let mut apart = painted(100, 100, 2, 20);
    apart.put_pixel(300, 100, Rgb([255, 0, 0]));
    assert!(!native.holds(&apart, at, false));

    let web = kept(true);
    assert!(web.holds(&blank(), at, false));
    assert!(!web.holds(&blank(), at, true));
    tokio::time::sleep(WEB_MOST).await;
    assert!(!web.holds(&blank(), at, false));
    assert!(native.holds(&blank(), at, false));
  }
}
