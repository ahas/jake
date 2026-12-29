// Who is attached, who works which window and in what order the others wait, and the one borrower.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Mutex as Lane, Notify};
use tokio::time::{Instant, sleep_until};

use crate::platform::Opened;
use crate::wire::{Controller, Holder, Window};

/// How long a window stays a controller's after its last call ends.
pub const TURN: Duration = Duration::from_secs(15);
/// How long a controller stays attached after its last call ends.
pub const PRESENCE: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct Registry {
  state: Mutex<State>,
  changed: Notify,
}

#[derive(Default)]
struct State {
  present: HashMap<String, Present>,
  // Kept past a controller's presence, so its next call goes on in the same window and tab.
  remembered: HashMap<String, Remembered>,
  turns: HashMap<String, Turn>,
  queues: HashMap<String, VecDeque<u64>>,
  lanes: HashMap<String, Arc<Lane<()>>>,
  tickets: u64,
  borrower: Option<String>,
  // The controller and window of each pointer input only the real mouse carried.
  real: HashSet<(String, String)>,
}

struct Remembered {
  opened: Opened,
  /// Whether the window lies over a monitor.
  covers: bool,
  /// Where the window covers a monitor, the one worked before it.
  before: Option<Opened>,
  /// Whether that one was gone back to and the controller not yet told.
  returned: bool,
}

#[derive(Default)]
struct Present {
  label: String,
  calls: usize,
  // Watchings standing, which keep the controller attached and nothing else.
  watches: usize,
  until: Option<Instant>,
  done: bool,
}

struct Turn {
  controller: Controller,
  // None while the holder's call runs.
  until: Option<Instant>,
}

impl State {
  fn expire_turns(&mut self, now: Instant) {
    self.turns.retain(|_, turn| turn.until.is_none_or(|until| until > now));
  }

  fn take(&mut self, controller: &Controller, window: &str) {
    let turn = Turn {
      controller: controller.clone(),
      until: None,
    };
    self.turns.insert(window.to_owned(), turn);
    if let Some(present) = self.present.get_mut(&controller.key) {
      present.done = false;
    }
  }

  fn release(&mut self, key: &str) {
    self.turns.retain(|_, turn| turn.controller.key != key);
  }

  fn detach(&mut self, key: &str) {
    self.present.remove(key);
    self.real.retain(|(controller, _)| controller != key);
  }
}

impl Registry {
  fn state(&self) -> MutexGuard<'_, State> {
    self.state.lock().unwrap_or_else(PoisonError::into_inner)
  }

  /// The lock that carries one controller's calls out one after another.
  pub fn lane(&self, key: &str) -> Arc<Lane<()>> {
    Arc::clone(self.state().lanes.entry(key.to_owned()).or_default())
  }

  /// A call of the controller under way; its turn and presence count down once the call is dropped.
  pub fn enter(&self, key: &str) -> Call<'_> {
    let mut state = self.state();
    // A turn that still stands holds for as long as this call runs, whether the call touches its window or not.
    state.expire_turns(Instant::now());
    for turn in state.turns.values_mut().filter(|turn| turn.controller.key == key) {
      turn.until = None;
    }
    let present = state.present.entry(key.to_owned()).or_default();
    present.calls += 1;
    present.done = false;
    Call {
      registry: self,
      key: key.to_owned(),
    }
  }

  /// A watching of the controller's screen: it stays attached while this stands, and holds no turn and nothing
  /// borrowed, whatever its calls do beside it.
  pub fn watch(&self, key: &str, label: &str) -> Watch<'_> {
    let mut state = self.state();
    let present = state.present.entry(key.to_owned()).or_default();
    present.watches += 1;
    present.done = false;
    label.clone_into(&mut present.label);
    Watch {
      registry: self,
      key: key.to_owned(),
    }
  }

  pub fn watched(&self, key: &str) -> bool {
    self.state().present.get(key).is_some_and(|present| present.watches > 0)
  }

  /// Take the window for the controller, waiting in the order of asking for up to `wait`; the holder where it
  /// stayed held. Every other window the controller holds, one taken by `also` too, is let go first.
  pub async fn turn(
    &self,
    controller: &Controller,
    window: &str,
    wait: Duration,
  ) -> Result<(), Option<Controller>> {
    let deadline = Instant::now() + wait;
    let ticket = self.queue(controller, window);
    loop {
      let changed = self.changed.notified();
      tokio::pin!(changed);
      changed.as_mut().enable();
      let again = {
        let mut state = self.state();
        state.expire_turns(Instant::now());
        let first = state.queues.get(window).and_then(VecDeque::front) == Some(&ticket.number);
        match state.turns.get_mut(window) {
          Some(turn) if turn.controller.key == controller.key => {
            turn.until = None;
            return Ok(());
          }
          None if first => {
            state.take(controller, window);
            return Ok(());
          }
          held => {
            if Instant::now() >= deadline {
              return Err(held.map(|turn| turn.controller.clone()));
            }
            held.and_then(|turn| turn.until).map_or(deadline, |until| until.min(deadline))
          }
        }
      };
      tokio::select! {
        () = changed => {}
        () = sleep_until(again) => {}
      }
    }
  }

  /// Take the window beside those the controller holds, never waiting: the holder where another has it, and
  /// none where others wait for it.
  pub fn also(&self, controller: &Controller, window: &str) -> Result<(), Option<Controller>> {
    let mut state = self.state();
    state.expire_turns(Instant::now());
    match state.turns.get_mut(window) {
      Some(turn) if turn.controller.key == controller.key => turn.until = None,
      Some(turn) => return Err(Some(turn.controller.clone())),
      None => {
        if state.queues.contains_key(window) {
          return Err(None);
        }
        state.take(controller, window);
      }
    }
    Ok(())
  }

  fn queue<'a>(&'a self, controller: &Controller, window: &'a str) -> Ticket<'a> {
    let mut state = self.state();
    state.turns.retain(|held, turn| held == window || turn.controller.key != controller.key);
    state.tickets += 1;
    let number = state.tickets;
    state.queues.entry(window.to_owned()).or_default().push_back(number);
    drop(state);
    self.changed.notify_waiters();
    Ticket {
      registry: self,
      window,
      number,
    }
  }

  /// The controller gives its window up, and detaches once its call ends.
  pub fn done(&self, key: &str) {
    let mut state = self.state();
    state.release(key);
    if let Some(present) = state.present.get_mut(key) {
      present.done = true;
    }
    drop(state);
    self.changed.notify_waiters();
  }

  /// Detach the controller at once.
  pub fn release(&self, key: &str) {
    let mut state = self.state();
    state.release(key);
    state.detach(key);
    drop(state);
    self.changed.notify_waiters();
  }

  /// Detach every controller that has been still past its presence, and name them.
  pub fn expire(&self) -> Vec<String> {
    let now = Instant::now();
    let mut state = self.state();
    state.expire_turns(now);
    let gone: Vec<String> = state
      .present
      .iter()
      .filter(|(_, present)| {
        present.calls == 0 && present.watches == 0 && present.until.is_none_or(|until| until <= now)
      })
      .map(|(key, _)| key.clone())
      .collect();
    for key in &gone {
      state.detach(key);
    }
    gone
  }

  pub fn present(&self, key: &str) -> bool {
    self.state().present.contains_key(key)
  }

  pub fn in_call(&self, key: &str) -> bool {
    self.state().present.get(key).is_some_and(|present| present.calls > 0)
  }

  /// Keep the name an attached controller is shown by.
  pub fn name(&self, key: &str, label: &str) {
    if let Some(present) = self.state().present.get_mut(key) {
      label.clone_into(&mut present.label);
    }
  }

  /// The name of an attached controller.
  pub fn label(&self, key: &str) -> String {
    self
      .state()
      .present
      .get(key)
      .map_or_else(|| key.to_owned(), |present| present.label.clone())
  }

  /// The controllers attached now.
  pub fn attached(&self) -> Vec<String> {
    let now = Instant::now();
    let state = self.state();
    state
      .present
      .iter()
      .filter(|(_, present)| {
        present.calls > 0 || present.watches > 0 || present.until.is_some_and(|until| until > now)
      })
      .map(|(key, _)| key.clone())
      .collect()
  }

  pub fn holders(&self) -> Vec<Holder> {
    let mut state = self.state();
    state.expire_turns(Instant::now());
    let mut holders: Vec<Holder> = state
      .turns
      .iter()
      .map(|(window, turn)| Holder {
        window: window.clone(),
        controller: turn.controller.clone(),
      })
      .collect();
    holders.sort_by(|a, b| a.window.cmp(&b.window));
    holders
  }

  /// Keep the window the controller works; one that `covers` a monitor keeps the one worked before it too.
  pub fn remember(&self, key: &str, opened: Opened, covers: bool) {
    let mut state = self.state();
    let last = state.remembered.remove(key);
    let before = last.filter(|_| covers).and_then(|last| match last.opened.window == opened.window {
      true => last.before,
      false => last.before.or(Some(last.opened)),
    });
    let remembered = Remembered {
      opened,
      covers,
      before,
      returned: false,
    };
    state.remembered.insert(key.to_owned(), remembered);
  }

  pub fn remembered(&self, key: &str) -> Option<Opened> {
    self.state().remembered.get(key).map(|remembered| remembered.opened.clone())
  }

  /// Whether the controller's window is `window` and lies over a monitor.
  pub fn lies_over(&self, key: &str, window: &str) -> bool {
    let state = self.state();
    state
      .remembered
      .get(key)
      .is_some_and(|remembered| remembered.covers && remembered.opened.window == window)
  }

  /// Whether the controller works a covering window with another to go back to.
  pub fn has_before(&self, key: &str) -> bool {
    self.state().remembered.get(key).is_some_and(|remembered| remembered.before.is_some())
  }

  /// Go back to the window worked before a covering one that is no longer among `open`; whether it did.
  pub fn go_back(&self, key: &str, open: &[Window]) -> bool {
    let mut state = self.state();
    let Some(remembered) = state.remembered.get_mut(key) else {
      return false;
    };
    let stands = open.iter().any(|window| window.id == remembered.opened.window);
    let Some(before) = remembered.before.take_if(|_| !stands) else {
      return false;
    };
    remembered.opened = before;
    remembered.covers = false;
    remembered.returned = true;
    true
  }

  /// Whether the controller was taken back to an earlier window since this was last asked.
  pub fn returned(&self, key: &str) -> bool {
    self
      .state()
      .remembered
      .get_mut(key)
      .is_some_and(|remembered| std::mem::take(&mut remembered.returned))
  }

  /// Keep that the controller's pointer reaches the window with the real mouse alone, while it stays attached.
  pub fn needs_real(&self, key: &str, window: &str) {
    self.state().real.insert((key.to_owned(), window.to_owned()));
  }

  pub fn takes_real(&self, key: &str, window: &str) -> bool {
    self.state().real.contains(&(key.to_owned(), window.to_owned()))
  }

  /// Forget the windows no longer among `open`.
  pub fn keep_open(&self, open: &[Window]) {
    self.state().real.retain(|(_, window)| open.iter().any(|one| one.id == *window));
  }

  /// Take the real mouse and keyboard for the controller; never waited for.
  pub fn borrow(&self, key: &str) -> bool {
    let mut state = self.state();
    let free = state.borrower.is_none();
    if free {
      state.borrower = Some(key.to_owned());
    }
    free
  }

  pub fn borrows(&self, key: &str) -> bool {
    self.state().borrower.as_deref() == Some(key)
  }

  pub fn give_back(&self, key: &str) {
    self.state().borrower.take_if(|borrower| borrower == key);
  }
}

/// One call under way; dropped, whatever ended it, it lets the borrowing go and starts the clocks.
pub struct Call<'a> {
  registry: &'a Registry,
  key: String,
}

impl Drop for Call<'_> {
  fn drop(&mut self) {
    let now = Instant::now();
    let mut state = self.registry.state();
    state.borrower.take_if(|borrower| *borrower == self.key);
    for turn in state.turns.values_mut().filter(|turn| turn.controller.key == self.key) {
      turn.until = Some(now + TURN);
    }
    if let Some(present) = state.present.get_mut(&self.key) {
      present.calls = present.calls.saturating_sub(1);
      present.until = Some(now + PRESENCE);
      if present.calls == 0 && present.watches == 0 && present.done {
        state.detach(&self.key);
      }
    }
    drop(state);
    self.registry.changed.notify_waiters();
  }
}

/// One watching under way; dropped, the controller's presence counts down where nothing else keeps it.
pub struct Watch<'a> {
  registry: &'a Registry,
  key: String,
}

impl Drop for Watch<'_> {
  fn drop(&mut self) {
    let mut state = self.registry.state();
    // A cut may have detached it already.
    if let Some(present) = state.present.get_mut(&self.key) {
      present.watches = present.watches.saturating_sub(1);
      present.until = Some(Instant::now() + PRESENCE);
      if present.calls == 0 && present.watches == 0 && present.done {
        state.detach(&self.key);
      }
    }
    drop(state);
    self.registry.changed.notify_waiters();
  }
}

// A place in a window's line, left however the wait ends.
struct Ticket<'a> {
  registry: &'a Registry,
  window: &'a str,
  number: u64,
}

impl Drop for Ticket<'_> {
  fn drop(&mut self) {
    let mut state = self.registry.state();
    if let Some(queue) = state.queues.get_mut(self.window) {
      queue.retain(|number| *number != self.number);
      if queue.is_empty() {
        state.queues.remove(self.window);
      }
    }
    drop(state);
    self.registry.changed.notify_waiters();
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::wire::Role;

  fn controller(key: &str) -> Controller {
    Controller {
      key: key.into(),
      label: key.into(),
      role: Role::Supervisor,
    }
  }

  #[tokio::test(start_paused = true)]
  async fn a_held_window_passes_in_the_order_it_was_asked_for_and_by_itself_after_the_turn() {
    let registry = Arc::new(Registry::default());
    let long = TURN * 4;
    let first = registry.enter("a");
    registry.turn(&controller("a"), "w", long).await.unwrap();

    let (took, mut taken) = tokio::sync::mpsc::unbounded_channel();
    for key in ["b", "c"] {
      let (registry, took) = (Arc::clone(&registry), took.clone());
      tokio::spawn(async move {
        let _call = registry.enter(key);
        registry.turn(&controller(key), "w", long).await.unwrap();
        took.send((key, Instant::now())).unwrap();
      });
      tokio::task::yield_now().await;
    }

    // A call under way holds the window however long it runs.
    tokio::time::sleep(TURN * 2).await;
    assert!(taken.try_recv().is_err());

    let ended = Instant::now();
    drop(first);
    assert_eq!(taken.recv().await.unwrap(), ("b", ended + TURN));
    assert_eq!(taken.recv().await.unwrap(), ("c", ended + TURN * 2));
  }

  #[tokio::test(start_paused = true)]
  async fn a_controller_lets_its_window_go_for_the_next_it_asks_and_detaches_once_still() {
    let registry = Registry::default();
    let call = registry.enter("a");
    registry.turn(&controller("a"), "one", Duration::ZERO).await.unwrap();
    registry.turn(&controller("a"), "two", Duration::ZERO).await.unwrap();
    assert_eq!(registry.holders().into_iter().map(|holder| holder.window).collect::<Vec<_>>(), ["two"]);
    drop(call);

    tokio::time::sleep(PRESENCE - Duration::from_secs(1)).await;
    assert_eq!(registry.attached(), ["a"]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(registry.expire(), ["a"]);
    assert!(registry.attached().is_empty());
  }

  #[tokio::test(start_paused = true)]
  async fn a_window_stays_held_through_a_later_call_that_never_asks_for_it_again() {
    let registry = Registry::default();
    let call = registry.enter("a");
    registry.turn(&controller("a"), "w", Duration::ZERO).await.unwrap();
    drop(call);

    let _later = registry.enter("a");
    tokio::time::sleep(TURN * 2).await;
    let _other = registry.enter("b");
    assert_eq!(registry.turn(&controller("b"), "w", Duration::ZERO).await, Err(Some(controller("a"))));
  }

  #[tokio::test(start_paused = true)]
  async fn a_window_taken_beside_the_first_keeps_both_from_others_and_passes_no_waiter() {
    let registry = Registry::default();
    let _call = registry.enter("a");
    registry.turn(&controller("a"), "one", Duration::ZERO).await.unwrap();
    registry.also(&controller("a"), "two").unwrap();
    for window in ["one", "two"] {
      assert_eq!(registry.also(&controller("b"), window), Err(Some(controller("a"))));
      assert_eq!(
        registry.turn(&controller("b"), window, Duration::ZERO).await,
        Err(Some(controller("a")))
      );
    }

    // One who queued for a window that has just come free is ahead.
    let ticket = registry.queue(&controller("b"), "three");
    assert_eq!(registry.also(&controller("a"), "three"), Err(None));
    drop(ticket);
    assert_eq!(registry.also(&controller("a"), "three"), Ok(()));
    assert_eq!(registry.holders().len(), 3);
  }

  #[test]
  fn only_one_controller_borrows_until_its_call_ends() {
    let registry = Registry::default();
    let call = registry.enter("a");
    assert!(registry.borrow("a"));
    assert!(!registry.borrow("b"));
    drop(call);
    assert!(registry.borrow("b"));
  }
}
