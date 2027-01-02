// What an operating system gives: windows and their controls, the screen, input, the cursors shown and the
// person's own input. Everything only one system has stands behind these.

use std::future::Future;
use std::sync::Arc;

use image::RgbImage;

use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::check::Found;
use crate::panel::{Order, Standing};
use crate::wire::{Change, Code, Controller, Element, Input, Rect, Target, Window};

/// Why something was not done; `code` where a program is to tell it apart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
  pub code: Option<Code>,
  pub message: String,
}

impl Refusal {
  pub fn coded(code: Code, message: impl Into<String>) -> Self {
    Self {
      code: Some(code),
      message: message.into(),
    }
  }

  pub fn plain(message: impl Into<String>) -> Self {
    Self {
      code: None,
      message: message.into(),
    }
  }
}

/// Why the virtual mouse and keyboard did not carry an input out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unperformed {
  Refused(Refusal),
  /// The window takes no virtual input, only the real mouse and keyboard; of a wheel, it takes no posted one.
  NeedsRealInput,
}

/// How an input sent from behind reached its window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sent {
  /// The system's interface for programs worked the control itself.
  Acted,
  /// Posted as the window's own input is, which it may drop.
  Posted,
}

/// What came of an input, as far as the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
  Shown,
  Nothing,
  /// The window cannot tell.
  Unknown,
}

/// A window, and the tab in it where it holds tabs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Opened {
  pub window: String,
  pub tab: Option<String>,
}

/// What a controller has not seen of a window yet.
#[derive(Debug, Default)]
pub struct Pictures {
  /// The whole window, on a first look, on a full change and where it is asked for.
  pub whole: Option<String>,
  pub changes: Vec<Change>,
}

/// What a window reports of itself, as far as an input is judged by it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reading {
  /// It reports no control of its own, as a game's window does.
  pub bare: bool,
  /// It shows a web page or may: a browser's window, or one that holds a browser's.
  pub web: bool,
  /// The check for a person it shows.
  pub check: Option<Found>,
}

/// One read of a window: its controls and what an input is judged by.
#[derive(Debug, Default)]
pub struct Contents {
  pub controls: Vec<Element>,
  /// None where the window does not read.
  pub reading: Option<Reading>,
}

/// The monitor a watched screen shows, as it stands.
#[derive(Clone, Debug)]
pub struct Monitor {
  pub number: u32,
  /// The monitor's every pixel.
  pub picture: Arc<RgbImage>,
  /// Where its top left corner lies on the desktop.
  pub origin: [i32; 2],
  /// The mouse, on the desktop.
  pub pointer: [i32; 2],
  /// The window in front.
  pub front: Option<Window>,
}

pub trait Desktop {
  /// The window read anew, leaving what controllers were answered as it was; none where it does not read, and
  /// then nothing is concluded about it.
  fn reading(&self, window: &str) -> impl Future<Output = Option<Reading>> + Send;

  fn windows(&self) -> impl Future<Output = Result<Vec<Window>, Refusal>> + Send;

  /// Whether the window fills its monitor, as a program does full screen.
  fn fills(&self, window: &str) -> bool;

  /// The open window or tab that already serves `target`, the one `last` used first; nothing is changed.
  fn find(
    &self,
    controller: &str,
    target: &Target,
    last: Option<&Opened>,
  ) -> impl Future<Output = Result<Option<Opened>, Refusal>> + Send;

  /// Bring `target` up in `found`, or in a new window where nothing was found.
  fn open(
    &self,
    controller: &str,
    target: &Target,
    found: Option<&Opened>,
  ) -> impl Future<Output = Result<Opened, Refusal>> + Send;

  /// The window read for `controller`: a control's id names it to that controller alone. A read kept of an
  /// unchanged picture serves unless `fresh` asks for a new one.
  fn contents(
    &self,
    controller: &str,
    window: &str,
    fresh: bool,
  ) -> impl Future<Output = Result<Contents, Refusal>> + Send;

  /// What did not go as asked for `controller` since its last answer, though nothing was refused.
  fn notes(&self, controller: &str) -> Vec<String>;
}

pub trait Screen {
  /// The window's picture watched from before an input.
  type Watch: Send;

  /// Watch the window ahead of an input, its picture as a whole or what lies `over` one place; none where a later
  /// change could not be laid to the input.
  fn watch(
    &self,
    controller: &str,
    window: &str,
    over: Option<Rect>,
  ) -> impl Future<Output = Option<Self::Watch>> + Send;

  /// What the window showed of the input within a moment.
  fn answered(&self, watch: Self::Watch) -> impl Future<Output = Effect> + Send;

  /// Resolves once the window's picture can be taken: at once where nothing was done, else once what was done
  /// from `since` on has had its moment to show.
  fn still(&self, window: &str, since: Option<Instant>)
  -> impl Future<Output = Result<(), Refusal>> + Send;

  /// The monitor the window in front is on, or `window`'s where none is in front; with `beside`, `window`'s
  /// whatever is in front. It is captured from the first call until the controller leaves, and with `beside`
  /// until `unwatched`, apart from what the controller's calls halt.
  fn desk(
    &self,
    controller: &str,
    window: &str,
    beside: bool,
  ) -> impl Future<Output = Result<Monitor, Refusal>> + Send;

  /// What `controller` has not seen of the window as it stands, the whole of it too where `whole` asks.
  fn pictures(
    &self,
    controller: &str,
    window: &str,
    whole: bool,
  ) -> impl Future<Output = Result<Pictures, Refusal>> + Send;
}

pub trait Hands {
  /// Carry `input` out with the controller's virtual mouse and keyboard.
  fn perform(
    &self,
    controller: &str,
    window: &str,
    input: &Input,
  ) -> impl Future<Output = Result<Sent, Unperformed>> + Send;

  /// Turn a wheel through the system's interface for programs: whether the place's scroll position moved.
  fn scroll(
    &self,
    controller: &str,
    window: &str,
    input: &Input,
  ) -> impl Future<Output = Result<bool, Refusal>> + Send;

  /// Bring the window to the front, where the real mouse and keyboard reach it. It stays there until the
  /// controller leaves or its live call ends, and a halt leaves the front as it is.
  fn front(&self, controller: &str, window: &str) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Give the person their window back from the one `front` brought, as a live call that ends does.
  fn release_front(&self, controller: &str) -> impl Future<Output = ()> + Send;

  /// Bring the window to the front for one borrowed input, after which `settle` gives the person theirs back.
  fn lend_front(&self, controller: &str, window: &str) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Give the person back the window in front where a borrowed input, a background one or `open` put another
  /// there. A menu or popup that came up keeps it for a while. With `again` unset this is the last look for
  /// what has not come forward yet.
  fn settle(&self, controller: &str, again: bool) -> impl Future<Output = ()> + Send;

  /// Bring a minimized window back; any other is left as it is.
  fn unminimize(&self, window: &str) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Send the window behind the others, without giving it the keyboard.
  fn back(&self, controller: &str, window: &str) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Carry `input` out with the real mouse and keyboard. With `direct`, text and shortcuts go in as keys nothing
  /// waits for the window to read, for a program that reads the keyboard itself.
  fn borrow(
    &self,
    controller: &str,
    window: &str,
    input: &Input,
    direct: bool,
  ) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Carry `input` out with the real mouse and keyboard at its points of the desktop, whatever window is there,
  /// leaving the mouse where it ends. A held stroke leaves the button down for the next one to go on from, and
  /// `release` with nothing held does nothing. Dropped or failed part way,
  /// it moves and types no further and lets go of every key and button it pressed, but the button a stroke holds,
  /// which `release` or `halt` lets go of.
  fn steer(&self, controller: &str, input: &Input) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// The window a press at this point of the desktop reaches; refused where nobody may press there.
  fn under(&self, at: [i32; 2]) -> impl Future<Output = Result<String, Refusal>> + Send;

  /// Stop whatever is under way for the controller and let go of every button and key it holds down.
  fn halt(&self, controller: &str) -> impl Future<Output = ()> + Send;
}

pub trait Cursors {
  /// Register the controller and the window it takes; its cursor comes up only once its mouse is used.
  fn join(&self, controller: &Controller, window: &str);

  /// Bring the window forward, without the keyboard, and take the controller's cursor to `at` of its picture,
  /// pressing nothing: what the person is asked about stands before them. Where `stays`, the cursor is kept up
  /// while the person's yes is waited for.
  fn present(
    &self,
    controller: &Controller,
    window: &str,
    at: [i32; 2],
    stays: bool,
  ) -> impl Future<Output = ()> + Send;

  /// The controller detached: its cursor goes, and whatever the platform keeps for it.
  fn leave(&self, controller: &str);

  /// Show that the real mouse and keyboard are borrowed, and where `watching` that the screen is seen too;
  /// answers once the notice is where the person sees it. Asked again, it is put there anew.
  fn borrowing(
    &self,
    controller: &Controller,
    watching: bool,
  ) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Take the borrowing notice down.
  fn returned(&self);

  /// Resolves once the borrowing notice that is up is out of the person's sight; never while none is up.
  fn hidden(&self) -> impl Future<Output = ()> + Send;

  /// Show that the controller sees the screen while nothing is borrowed; answers once the notice is on the
  /// screen, where it stands beside any other until `unwatched`.
  fn watching(&self, controller: &Controller) -> impl Future<Output = Result<(), Refusal>> + Send;

  /// Take down the controller's notice that it sees the screen, and end what was captured for it.
  fn unwatched(&self, controller: &str);

  /// Show the panel as it stands, or take it down.
  fn panel(&self, standing: &Standing);

  /// What the person orders on the panel, handed out once; none where the system shows no panel.
  fn orders(&self) -> Option<mpsc::UnboundedReceiver<Order>>;
}

pub trait Person {
  /// The person's mouse and keyboard held; dropped, they are theirs again.
  type Held: Send;

  /// Whether the window is the one the person chose last to work in.
  fn chose(&self, window: &str) -> bool;

  /// Hold the person's own mouse and keyboard for one action, once they hold no key or button down. Input this
  /// program makes passes, and after ten seconds theirs does too.
  fn hold(&self) -> impl Future<Output = Result<Self::Held, Refusal>> + Send;

  /// Resolves where the person takes a hold back with Esc; it listens from the call on, before it is first
  /// polled.
  fn taken_back(&self) -> impl Future<Output = ()> + Send;
}

pub trait Platform: Desktop + Screen + Hands + Cursors + Person + Send + Sync + 'static {}

impl<P: Desktop + Screen + Hands + Cursors + Person + Send + Sync + 'static> Platform for P {}

/// What is heard of the person's session lock, for the program's log.
#[derive(Debug)]
pub enum LockNews {
  Locked,
  Unlocked,
  /// The lock cannot be read, and why.
  Unread(String),
}

/// Report the session's lock into `locked` for as long as the program runs; where the system tells it
/// nothing, the session never reads as locked.
pub fn report_lock(locked: watch::Sender<bool>, tell: impl Fn(LockNews) + Send + Sync + 'static) {
  #[cfg(windows)]
  crate::windows::session::report(locked, tell);
  #[cfg(not(windows))]
  let _ = (locked, tell);
}

/// The platform of the system this build runs on.
#[cfg(windows)]
pub type Native = crate::windows::Windows;
#[cfg(not(windows))]
pub type Native = Unsupported;

pub fn native() -> Native {
  #[cfg(windows)]
  return crate::windows::Windows::default();
  #[cfg(not(windows))]
  Unsupported
}

/// A system nothing of the PC can be seen or worked on.
pub struct Unsupported;

pub(crate) fn unsupported() -> Refusal {
  Refusal::coded(Code::UnsupportedPlatform, "This app cannot see or work the PC on this system.")
}

impl Desktop for Unsupported {
  async fn reading(&self, _: &str) -> Option<Reading> {
    None
  }

  async fn windows(&self) -> Result<Vec<Window>, Refusal> {
    Err(unsupported())
  }

  fn fills(&self, _: &str) -> bool {
    false
  }

  async fn find(&self, _: &str, _: &Target, _: Option<&Opened>) -> Result<Option<Opened>, Refusal> {
    Err(unsupported())
  }

  async fn open(&self, _: &str, _: &Target, _: Option<&Opened>) -> Result<Opened, Refusal> {
    Err(unsupported())
  }

  async fn contents(&self, _: &str, _: &str, _: bool) -> Result<Contents, Refusal> {
    Err(unsupported())
  }

  fn notes(&self, _: &str) -> Vec<String> {
    Vec::new()
  }
}

impl Screen for Unsupported {
  type Watch = ();

  async fn watch(&self, _: &str, _: &str, _: Option<Rect>) -> Option<()> {
    None
  }

  async fn answered(&self, (): ()) -> Effect {
    Effect::Unknown
  }

  async fn still(&self, _: &str, _: Option<Instant>) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn desk(&self, _: &str, _: &str, _: bool) -> Result<Monitor, Refusal> {
    Err(unsupported())
  }

  async fn pictures(&self, _: &str, _: &str, _: bool) -> Result<Pictures, Refusal> {
    Err(unsupported())
  }
}

impl Hands for Unsupported {
  async fn perform(&self, _: &str, _: &str, _: &Input) -> Result<Sent, Unperformed> {
    Err(Unperformed::Refused(unsupported()))
  }

  async fn scroll(&self, _: &str, _: &str, _: &Input) -> Result<bool, Refusal> {
    Err(unsupported())
  }

  async fn front(&self, _: &str, _: &str) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn lend_front(&self, _: &str, _: &str) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn settle(&self, _: &str, _: bool) {}

  async fn release_front(&self, _: &str) {}

  async fn unminimize(&self, _: &str) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn back(&self, _: &str, _: &str) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn borrow(&self, _: &str, _: &str, _: &Input, _: bool) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn steer(&self, _: &str, _: &Input) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn under(&self, _: [i32; 2]) -> Result<String, Refusal> {
    Err(unsupported())
  }

  async fn halt(&self, _: &str) {}
}

impl Cursors for Unsupported {
  fn join(&self, _: &Controller, _: &str) {}

  async fn present(&self, _: &Controller, _: &str, _: [i32; 2], _: bool) {}

  fn leave(&self, _: &str) {}

  async fn borrowing(&self, _: &Controller, _: bool) -> Result<(), Refusal> {
    Err(unsupported())
  }

  fn returned(&self) {}

  async fn hidden(&self) {
    std::future::pending().await
  }

  async fn watching(&self, _: &Controller) -> Result<(), Refusal> {
    Err(unsupported())
  }

  fn unwatched(&self, _: &str) {}

  fn panel(&self, _: &Standing) {}

  fn orders(&self) -> Option<mpsc::UnboundedReceiver<Order>> {
    None
  }
}

impl Person for Unsupported {
  type Held = ();

  fn chose(&self, _: &str) -> bool {
    false
  }

  async fn hold(&self) -> Result<(), Refusal> {
    Err(unsupported())
  }

  async fn taken_back(&self) {
    std::future::pending().await
  }
}
