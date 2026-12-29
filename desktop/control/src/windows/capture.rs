// One Windows Graphics Capture stream per window, shared by every controller; its pictures never leave the PC.
// A window that covers a monitor is pictured as that monitor, which shows what lies under it too.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use image::RgbImage;
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
  ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, GraphicsCaptureItemType,
  MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use super::screen::Unseen;
use super::windows;
use crate::changes::Feed;
use crate::platform::Refusal;

/// No window is read more often than this.
const INTERVAL: Duration = Duration::from_millis(100);

type Failure = Box<dyn std::error::Error + Send + Sync>;

struct Reader {
  feed: Arc<Feed>,
  scratch: Vec<u8>,
}

impl GraphicsCaptureApiHandler for Reader {
  type Flags = Arc<Feed>;
  type Error = Failure;

  fn new(context: Context<Self::Flags>) -> Result<Self, Self::Error> {
    Ok(Self {
      feed: context.flags,
      scratch: Vec::new(),
    })
  }

  // Every frame is taken: a skipped one could be the last before the window goes still.
  fn on_frame_arrived(
    &mut self,
    frame: &mut Frame,
    capture: InternalCaptureControl,
  ) -> Result<(), Self::Error> {
    // A monitor's stream does not end with the window over it.
    if self.feed.closed() {
      capture.stop();
      return Ok(());
    }
    let buffer = frame.buffer()?;
    let (width, height) = (buffer.width(), buffer.height());
    let pixels = buffer.as_nopadding_buffer(&mut self.scratch);
    let rgb = pixels
      .as_chunks::<4>()
      .0
      .iter()
      .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
      .collect();
    if let Some(picture) = RgbImage::from_raw(width, height, rgb) {
      self.feed.push(picture);
    }
    Ok(())
  }

  fn on_closed(&mut self) -> Result<(), Self::Error> {
    self.feed.close();
    Ok(())
  }
}

struct Stream {
  feed: Arc<Feed>,
  control: CaptureControl<Reader, Failure>,
  /// The monitor pictured in the window's place.
  monitor: Option<usize>,
  /// Who watches, of a stream that is a monitor's own.
  watchers: HashSet<String>,
  /// Dropped with the stream, which ends the watch on a covering window.
  _watched: Option<mpsc::Sender<()>>,
  /// Keeps the program's drawings out of a monitor's own stream.
  _unseen: Option<Unseen>,
}

#[derive(Default)]
pub struct Streams {
  open: Arc<Mutex<HashMap<String, Stream>>>,
}

fn locked(open: &Mutex<HashMap<String, Stream>>) -> MutexGuard<'_, HashMap<String, Stream>> {
  open.lock().unwrap_or_else(PoisonError::into_inner)
}

// Ending a stream joins its thread, which no caller waits for.
fn stop(stream: Stream) {
  std::thread::spawn(move || drop(stream.control.stop()));
}

// A reader that failed ends its thread without closing the feed, whose picture would then stand forever.
fn ended(stream: &Stream) -> bool {
  stream.feed.closed() || stream.control.is_finished()
}

// A monitor's stream goes on after the window over it has gone, so the window is watched for that. The program's
// own drawings stay out of the picture until then, or each move of a cursor would read as a change.
fn watch(hwnd: u64, feed: Arc<Feed>, unseen: Option<Unseen>) -> mpsc::Sender<()> {
  let (watched, dropped) = mpsc::channel();
  std::thread::spawn(move || {
    let _unseen = unseen;
    while dropped.recv_timeout(INTERVAL) == Err(RecvTimeoutError::Timeout) {
      if windows::covering(hwnd).is_none() {
        feed.close();
        return;
      }
    }
  });
  watched
}

fn settings<T: TryInto<GraphicsCaptureItemType>>(
  item: T,
  feed: &Arc<Feed>,
) -> Result<Settings<Arc<Feed>, T>, Failure> {
  let cursor = if GraphicsCaptureApi::is_cursor_settings_supported()? {
    CursorCaptureSettings::WithoutCursor
  } else {
    CursorCaptureSettings::Default
  };
  let border = if GraphicsCaptureApi::is_border_settings_supported()? {
    DrawBorderSettings::WithoutBorder
  } else {
    DrawBorderSettings::Default
  };
  let interval = if GraphicsCaptureApi::is_minimum_update_interval_supported()? {
    MinimumUpdateIntervalSettings::Custom(INTERVAL)
  } else {
    MinimumUpdateIntervalSettings::Default
  };
  Ok(Settings::new(
    item,
    cursor,
    border,
    SecondaryWindowSettings::Default,
    interval,
    DirtyRegionSettings::Default,
    ColorFormat::Rgba8,
    Arc::clone(feed),
  ))
}

fn start(hwnd: u64, monitor: Option<usize>, unseen: Option<Unseen>) -> Result<Stream, Failure> {
  let feed = Arc::new(Feed::default());
  let control = match monitor {
    Some(monitor) => {
      let monitor = Monitor::from_raw_hmonitor(monitor as *mut std::ffi::c_void);
      Reader::start_free_threaded(settings(monitor, &feed)?)?
    }
    None => {
      let window = Window::from_raw_hwnd(hwnd as usize as *mut std::ffi::c_void);
      Reader::start_free_threaded(settings(window, &feed)?)?
    }
  };
  let _watched = monitor.map(|_| watch(hwnd, Arc::clone(&feed), unseen));
  Ok(Stream {
    feed,
    control,
    monitor,
    watchers: HashSet::new(),
    _watched,
    _unseen: None,
  })
}

fn start_desk(monitor: usize, unseen: Option<Unseen>) -> Result<Stream, Failure> {
  let feed = Arc::new(Feed::default());
  let item = Monitor::from_raw_hmonitor(monitor as *mut std::ffi::c_void);
  let control = Reader::start_free_threaded(settings(item, &feed)?)?;
  Ok(Stream {
    feed,
    control,
    monitor: Some(monitor),
    watchers: HashSet::new(),
    _watched: None,
    _unseen: unseen,
  })
}

impl Streams {
  /// The window's feed, its stream started where none runs. `unseen` keeps the program's drawings out of a
  /// monitor's picture, and is asked for where the window covers one.
  pub async fn feed(
    &self,
    window: &str,
    hwnd: u64,
    unseen: impl FnOnce() -> Option<Unseen>,
  ) -> Result<Arc<Feed>, Refusal> {
    let monitor = windows::covering(hwnd).map(|(monitor, _)| monitor as usize);
    let unseen = monitor.and_then(|_| unseen());
    let open = Arc::clone(&self.open);
    let window = window.to_owned();
    let started = tokio::task::spawn_blocking(move || {
      let mut streams = locked(&open);
      // A window that began or stopped covering its monitor is pictured anew.
      if streams.get(&window).is_some_and(|stream| ended(stream) || stream.monitor != monitor) {
        streams.remove(&window).into_iter().for_each(stop);
      }
      if let Some(stream) = streams.get(&window) {
        return Ok(Arc::clone(&stream.feed));
      }
      let stream = start(hwnd, monitor, unseen)?;
      let feed = Arc::clone(&stream.feed);
      streams.insert(window, stream);
      Ok::<_, Failure>(feed)
    })
    .await;
    match started {
      Ok(Ok(feed)) => Ok(feed),
      Ok(Err(error)) => Err(Refusal::plain(format!("The window's picture cannot be read: {error}."))),
      Err(error) => Err(Refusal::plain(format!("The window's picture cannot be read: {error}."))),
    }
  }

  /// The monitor's own feed for a watching controller, which watches no other from here on. `unseen` is asked
  /// for where a stream starts.
  pub async fn monitor(
    &self,
    controller: &str,
    monitor: usize,
    unseen: impl FnOnce() -> Option<Unseen>,
  ) -> Result<Arc<Feed>, Refusal> {
    // No window's id reads like this.
    let key = format!("monitor {monitor}");
    {
      let mut streams = locked(&self.open);
      leave(&mut streams, controller, Some(&key));
      if let Some(stream) = streams.get_mut(&key).filter(|stream| !ended(stream)) {
        stream.watchers.insert(controller.to_owned());
        return Ok(Arc::clone(&stream.feed));
      }
    }
    let unseen = unseen();
    let open = Arc::clone(&self.open);
    let controller = controller.to_owned();
    let started = tokio::task::spawn_blocking(move || {
      // Held over the start, so that callers asking together share one stream.
      let mut streams = locked(&open);
      if let Some(stream) = streams.get_mut(&key).filter(|stream| !ended(stream)) {
        stream.watchers.insert(controller);
        return Ok(Arc::clone(&stream.feed));
      }
      let mut stream = start_desk(monitor, unseen)?;
      if let Some(mut old) = streams.remove(&key) {
        stream.watchers.extend(old.watchers.drain());
        stop(old);
      }
      stream.watchers.insert(controller);
      let feed = Arc::clone(&stream.feed);
      streams.insert(key, stream);
      Ok::<_, Failure>(feed)
    })
    .await;
    match started {
      Ok(Ok(feed)) => Ok(feed),
      Ok(Err(error)) => Err(Refusal::plain(format!("The screen's picture cannot be read: {error}."))),
      Err(error) => Err(Refusal::plain(format!("The screen's picture cannot be read: {error}."))),
    }
  }

  /// The monitor whose own stream the controller watches.
  pub fn watched_by(&self, controller: &str) -> Option<usize> {
    let streams = locked(&self.open);
    streams
      .values()
      .find(|stream| stream.watchers.contains(controller))
      .and_then(|stream| stream.monitor)
  }

  /// The window's feed where its stream runs.
  pub fn standing(&self, window: &str) -> Option<Arc<Feed>> {
    let streams = locked(&self.open);
    streams
      .get(window)
      .filter(|stream| !ended(stream))
      .map(|stream| Arc::clone(&stream.feed))
  }

  /// Drop what the controller last saw, and every stream nobody is left looking at.
  pub fn forget(&self, controller: &str) {
    let mut streams = locked(&self.open);
    leave(&mut streams, controller, None);
    let unwatched: Vec<String> = streams
      .iter()
      .filter(|(_, stream)| stream.feed.forget(controller))
      .map(|(window, _)| window.clone())
      .collect();
    for window in unwatched {
      streams.remove(&window).into_iter().for_each(stop);
    }
  }
}

// Take the controller off every monitor's stream but `kept`, ending those nobody else watches.
fn leave(streams: &mut HashMap<String, Stream>, controller: &str, kept: Option<&str>) {
  let unwatched: Vec<String> = streams
    .iter_mut()
    .filter(|(key, _)| kept != Some(key.as_str()))
    .filter_map(|(key, stream)| {
      (stream.watchers.remove(controller) && stream.watchers.is_empty()).then(|| key.clone())
    })
    .collect();
  for key in unwatched {
    streams.remove(&key).into_iter().for_each(stop);
  }
}
