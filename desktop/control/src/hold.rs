// The person's mouse and keyboard held for one action: which of their events pass and which are eaten.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

/// How long a hold lasts at most.
pub const HOLD_MOST: Duration = Duration::from_secs(10);
// A press this soon after the same key's last one is the key repeating; a later one is a new press, whose
// release before it was lost.
const REPEATS_WITHIN: Duration = Duration::from_millis(1100);
const ESC: u16 = 0x1b;

/// What the person did; a key or a mouse button is named by its virtual key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
  Move,
  Wheel,
  Press(u16),
  Release(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
  Pass,
  Swallow,
  /// Eaten too, and the person has taken their mouse and keyboard back.
  TakeBack,
}

/// What is down of the person's and whether it is held, told every event of theirs, held or not.
pub struct Hold {
  until: Option<Instant>,
  // The presses let through and those eaten, each with when the key was last heard.
  passed: BTreeMap<u16, Instant>,
  swallowed: BTreeMap<u16, Instant>,
}

impl Default for Hold {
  fn default() -> Self {
    Self::new()
  }
}

impl Hold {
  pub const fn new() -> Self {
    Self {
      until: None,
      passed: BTreeMap::new(),
      swallowed: BTreeMap::new(),
    }
  }

  pub fn begin(&mut self, now: Instant) {
    self.until = Some(now + HOLD_MOST);
  }

  pub fn end(&mut self) {
    self.until = None;
  }

  /// Whether an event passes. `made` marks one a program made, which always does.
  pub fn judge(&mut self, event: Event, made: bool, now: Instant) -> Verdict {
    if made {
      return Verdict::Pass;
    }
    let held = self.until.is_some_and(|until| now < until);
    let eaten_if_held = if held { Verdict::Swallow } else { Verdict::Pass };
    match event {
      Event::Move | Event::Wheel => eaten_if_held,
      Event::Release(key) => {
        self.passed.remove(&key);
        match self.swallowed.remove(&key) {
          Some(_) => Verdict::Swallow,
          None => Verdict::Pass,
        }
      }
      Event::Press(key) => self.press(key, held, now),
    }
  }

  fn press(&mut self, key: u16, held: bool, now: Instant) -> Verdict {
    let repeats = |last: &Instant| now.duration_since(*last) < REPEATS_WITHIN;
    if let Some(last) = self.swallowed.get_mut(&key).filter(|last| repeats(last)) {
      *last = now;
      return Verdict::Swallow;
    }
    if !held {
      self.swallowed.remove(&key);
      self.passed.insert(key, now);
      return Verdict::Pass;
    }
    // One already down stays let through for its release to pass.
    if let Some(last) = self.passed.get_mut(&key).filter(|last| repeats(last)) {
      *last = now;
      return Verdict::Swallow;
    }
    self.passed.remove(&key);
    self.swallowed.insert(key, now);
    if key == ESC {
      self.until = None;
      return Verdict::TakeBack;
    }
    Verdict::Swallow
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const A: u16 = 0x41;
  const BUTTON: u16 = 1;

  fn held() -> (Hold, Instant) {
    let mut hold = Hold::new();
    let now = Instant::now();
    hold.begin(now);
    (hold, now)
  }

  #[test]
  fn a_hold_eats_the_persons_moves_wheel_and_presses_with_their_releases() {
    let (mut hold, now) = held();
    for event in [Event::Move, Event::Wheel, Event::Press(A), Event::Release(A), Event::Press(BUTTON)] {
      assert_eq!(hold.judge(event, false, now), Verdict::Swallow, "{event:?}");
    }
    // The release of an eaten press is eaten after the hold too, and the next press is theirs again.
    hold.end();
    assert_eq!(hold.judge(Event::Release(BUTTON), false, now), Verdict::Swallow);
    for event in [Event::Move, Event::Press(BUTTON), Event::Release(BUTTON)] {
      assert_eq!(hold.judge(event, false, now), Verdict::Pass, "{event:?}");
    }
  }

  #[test]
  fn what_was_down_before_the_hold_is_released() {
    let mut hold = Hold::new();
    let now = Instant::now();
    assert_eq!(hold.judge(Event::Press(A), false, now), Verdict::Pass);
    hold.begin(now);
    assert_eq!(hold.judge(Event::Press(A), false, now), Verdict::Swallow);
    assert_eq!(hold.judge(Event::Release(A), false, now), Verdict::Pass);
  }

  #[test]
  fn what_a_program_made_passes() {
    let (mut hold, now) = held();
    for event in [Event::Move, Event::Press(ESC), Event::Release(ESC)] {
      assert_eq!(hold.judge(event, true, now), Verdict::Pass, "{event:?}");
    }
  }

  #[test]
  fn esc_takes_it_all_back_and_reaches_no_window_while_it_stays_down() {
    let (mut hold, now) = held();
    assert_eq!(hold.judge(Event::Press(ESC), false, now), Verdict::TakeBack);
    assert_eq!(hold.judge(Event::Move, false, now), Verdict::Pass);
    let later = now + Duration::from_millis(500);
    assert_eq!(hold.judge(Event::Press(ESC), false, later), Verdict::Swallow);
    assert_eq!(hold.judge(Event::Release(ESC), false, later), Verdict::Swallow);
    assert_eq!(hold.judge(Event::Press(ESC), false, later), Verdict::Pass);
  }

  #[test]
  fn a_hold_ends_by_itself_after_ten_seconds() {
    let (mut hold, now) = held();
    assert_eq!(
      hold.judge(Event::Move, false, now + HOLD_MOST - Duration::from_millis(1)),
      Verdict::Swallow
    );
    for event in [Event::Move, Event::Press(ESC)] {
      assert_eq!(hold.judge(event, false, now + HOLD_MOST), Verdict::Pass, "{event:?}");
    }
  }

  #[test]
  fn a_key_whose_release_was_lost_is_not_eaten_for_ever() {
    let (mut hold, now) = held();
    assert_eq!(hold.judge(Event::Press(A), false, now), Verdict::Swallow);
    hold.end();
    let later = now + REPEATS_WITHIN;
    assert_eq!(hold.judge(Event::Press(A), false, later), Verdict::Pass);
    assert_eq!(hold.judge(Event::Release(A), false, later), Verdict::Pass);
  }
}
