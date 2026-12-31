// Which of the desktop's top-level windows a controller is shown, and which of them a press reaches, decided from
// what Windows says of each.

use std::time::{Duration, Instant};

use crate::hold::Event;
use crate::level::Bar;

/// The extended styles the rule reads, as Windows numbers them.
const TOOL_WINDOW: u32 = 0x80;
const CLICK_THROUGH: u32 = 0x20;
/// What asking who holds a monitor's picture answers besides success where no program holds it.
const PRESENT_UNOCCLUDED: i32 = 0xc01e_000c_u32 as i32;
/// The window styles of a maximized window and of one with a title bar.
const MAXIMIZED: u32 = 0x0100_0000;
const CAPTION: u32 = 0x00c0_0000;
/// The classes of the desktop itself, which covers every screen and is nobody's window.
const DESKTOP: [&str; 2] = ["Progman", "WorkerW"];
const TASKBARS: [&str; 2] = ["Shell_TrayWnd", "Shell_SecondaryTrayWnd"];

/// What is known of a window.
#[derive(Clone, Copy, Debug)]
pub struct Seen<'a> {
  pub visible: bool,
  pub titled: bool,
  /// Whether it is of this program.
  pub ours: bool,
  pub style: u32,
  pub cloaked: bool,
  pub class: &'a str,
  /// Left, top, right and bottom on the screen.
  pub bounds: [i32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Listed {
  /// A program's ordinary window.
  Window,
  /// One no ordinary list names that lies over a whole monitor, as a capture tool's choice of region does.
  Overlay,
}

/// Whether the class is the desktop's own.
pub fn desktop(class: &str) -> bool {
  DESKTOP.contains(&class)
}

/// The top-level window found under a point of the desktop.
#[derive(Clone, Copy, Debug)]
pub struct Hit<'a> {
  /// The window and those that own it, the window first.
  pub chain: &'a [u64],
  pub class: &'a str,
  pub pid: u32,
  pub bar: Option<Bar>,
}

/// A listed window, as far as a press asks of it.
#[derive(Clone, Copy, Debug)]
pub struct Named {
  pub hwnd: u64,
  pub pid: u32,
  pub bar: Option<Bar>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reached {
  /// The desktop or a taskbar.
  Desktop,
  Window(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unreached {
  Ours,
  Barred(Bar),
  Nobody,
}

/// What a press on `hit` reaches, among the `listed` windows with `front` the one in front. `own` is this
/// program's process and `shell` that of the desktop.
pub fn reached(
  hit: Hit<'_>,
  listed: &[Named],
  front: u64,
  own: u32,
  shell: u32,
) -> Result<Reached, Unreached> {
  if hit.pid == own {
    return Err(Unreached::Ours);
  }
  if let Some(bar) = hit.bar {
    return Err(Unreached::Barred(bar));
  }
  // Before the program's other windows: the shell's folder windows are of the taskbar's process.
  if desktop(hit.class) || TASKBARS.contains(&hit.class) {
    return Ok(Reached::Desktop);
  }
  let named = |hwnd: u64| listed.iter().find(|one| one.hwnd == hwnd);
  // The outermost listed one: a program may own its windows by a hidden one, and a menu has no owner.
  let same = || listed.iter().filter(|one| one.pid == hit.pid);
  let window = hit
    .chain
    .iter()
    .rev()
    .find_map(|&hwnd| named(hwnd))
    .or_else(|| same().find(|one| one.hwnd == front).or_else(|| same().next()));
  match window {
    Some(Named { bar: Some(bar), .. }) => Err(Unreached::Barred(*bar)),
    Some(window) => Ok(Reached::Window(window.hwnd)),
    None if hit.pid == shell => Ok(Reached::Desktop),
    None => Err(Unreached::Nobody),
  }
}

/// How the window standing on `monitor` is listed, if at all.
pub fn listed(seen: Seen<'_>, monitor: [i32; 4]) -> Option<Listed> {
  if !seen.visible || seen.ours || seen.cloaked {
    return None;
  }
  let tool = seen.style & TOOL_WINDOW != 0;
  if seen.titled && !tool {
    return Some(Listed::Window);
  }
  let covers = covers(seen.bounds, monitor);
  let taken = seen.style & CLICK_THROUGH == 0 && !DESKTOP.contains(&seen.class);
  (covers && taken).then_some(Listed::Overlay)
}

fn covers([left, top, right, bottom]: [i32; 4], monitor: [i32; 4]) -> bool {
  left <= monitor[0] && top <= monitor[1] && right >= monitor[2] && bottom >= monitor[3]
}

/// Whether the answer to asking who holds a monitor's picture says a program holds it to itself; any answer but
/// the two that say it is free counts as held.
pub fn exclusive(status: i32) -> bool {
  status != 0 && status != PRESENT_UNOCCLUDED
}

/// Whether any of the windows standing `above` a notice hides some of its `place`. This program's own, one not
/// shown and one the mouse goes through hide nothing.
pub fn hidden<'a>(place: [i32; 4], above: impl IntoIterator<Item = Seen<'a>>) -> bool {
  let [left, top, right, bottom] = place;
  above.into_iter().any(|window| {
    let [from, high, to, low] = window.bounds;
    let shown = window.visible && !window.cloaked && !window.ours;
    let solid = window.style & CLICK_THROUGH == 0;
    shown && solid && from < right && left < to && high < bottom && top < low
  })
}

/// Whether a window of this class, style and bounds fills `monitor`, as a program does full screen. A maximized
/// window with a title bar is an ordinary one, though it covers a monitor that shows no taskbar.
pub fn fills(class: &str, style: u32, bounds: [i32; 4], monitor: [i32; 4]) -> bool {
  let ordinary = style & MAXIMIZED != 0 && style & CAPTION == CAPTION;
  !ordinary && !desktop(class) && covers(bounds, monitor)
}

/// How long after the person's press, Alt or Win key a window coming forward is their choice.
const CHOICE_WITHIN: Duration = Duration::from_secs(1);
/// How long a window stays in front for a menu or popup that came up.
const POPUP_MOST: Duration = Duration::from_secs(30);
// The mouse buttons, and Alt and the Windows keys, by virtual key.
const BUTTONS: [u16; 5] = [0x01, 0x02, 0x04, 0x05, 0x06];
const SWITCHING: [u16; 5] = [0x12, 0xA4, 0xA5, 0x5B, 0x5C];
// The Start menu and the switchers of windows, which stand in front only on the way to another.
const PASSING: [&str; 3] =
  ["Windows.UI.Core.CoreWindow", "MultitaskingViewFrame", "XamlExplorerHostIslandWindow"];

/// Whether a window of this class can be the one the person chose to work in.
pub fn choosable(class: &str) -> bool {
  !TASKBARS.contains(&class) && !PASSING.contains(&class)
}

/// The window the person chose last, told from their own input and from the windows coming forward.
#[derive(Default)]
pub struct Choice {
  pointed: Option<Instant>,
  pressed: Option<Instant>,
  window: Option<(u64, Instant)>,
}

impl Choice {
  pub const fn new() -> Self {
    Self {
      pointed: None,
      pressed: None,
      window: None,
    }
  }

  /// The person's own input. `at` is the choosable window a button was pressed on, or the one in front as Alt
  /// or a Windows key was let go; 0 where there is none.
  pub fn heard(&mut self, event: Event, at: u64, now: Instant) {
    let key = match event {
      Event::Press(key) => {
        self.pressed = Some(now);
        key
      }
      Event::Release(key) => key,
      Event::Move | Event::Wheel => return,
    };
    let button = BUTTONS.contains(&key);
    if !button && !SWITCHING.contains(&key) {
      return;
    }
    self.pointed = Some(now);
    // A press chooses what it lands on, a window already in front too; by the release of Alt or the Windows key
    // what they switched to stands there.
    let chooses = match event {
      Event::Press(_) => button,
      _ => !button,
    };
    if chooses && at != 0 {
      self.window = Some((at, now));
    }
  }

  /// The window in front as the hearing starts, which they are taken to have chosen.
  pub fn seed(&mut self, window: u64, now: Instant) {
    self.window = Some((window, now));
  }

  /// The window they chose last.
  pub fn last(&self) -> Option<u64> {
    self.window.map(|(window, _)| window)
  }

  /// A choosable window came to the front by another's asking than this program's.
  pub fn fronted(&mut self, window: u64, now: Instant) {
    if self.pointed.is_some_and(|at| now.duration_since(at) <= CHOICE_WITHIN) {
      self.window = Some((window, now));
    }
  }

  /// The window they chose after `at`.
  pub fn since(&self, at: Instant) -> Option<u64> {
    self.window.filter(|(_, chosen)| *chosen > at).map(|(window, _)| window)
  }

  /// Whether they pressed a key or a button after `at`.
  pub fn pressed_since(&self, at: Instant) -> bool {
    self.pressed.is_some_and(|pressed| pressed > at)
  }
}

/// What a controller owes the person of their front, as of its latest input.
#[derive(Clone, Debug)]
pub struct Debt<M> {
  /// The window brought or worked in.
  pub window: u64,
  /// The window the person had, and since when.
  pub had: u64,
  pub since: Instant,
  pub latest: Instant,
  /// The menus and popups that stood ahead of the inputs, where one that comes up is waited on.
  pub before: Option<M>,
}

impl<M> Debt<M> {
  /// This input's debt on top of what an earlier one still owes: what the person had then stands, and so does
  /// what stood ahead of the first input into the window, so a menu it opened stays one that came up.
  pub fn after(mut self, earlier: Option<Self>) -> Self {
    let Some(earlier) = earlier else {
      return self;
    };
    (self.had, self.since) = (earlier.had, earlier.since);
    if earlier.window == self.window && earlier.before.is_some() {
      self.before = earlier.before;
    }
    self
  }
}

/// Whether a window brought to stay is no longer held there: the person has chosen another since.
pub fn lapsed(window: u64, chosen: Option<u64>) -> bool {
  chosen.is_some_and(|chosen| chosen != window)
}

/// The window the person is given back where what stands in front is the controller's doing: the one they chose
/// meanwhile, else the one they had. None leaves the front as it is.
pub fn returns(front: u64, ours: bool, had: u64, chosen: Option<u64>) -> Option<u64> {
  let theirs = chosen.unwrap_or(had);
  (ours && theirs != 0 && theirs != front).then_some(theirs)
}

/// Whether the front waits on a menu or popup that came up, `stood` after the window was brought.
pub fn stays(popup: bool, stood: Duration, pressed: bool) -> bool {
  popup && !pressed && stood < POPUP_MOST
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_monitor_is_held_unless_the_system_answers_that_it_is_free() {
    for (status, held) in [
      (0, false),
      (PRESENT_UNOCCLUDED, false),
      // Occluded, and an error of any other kind.
      (0xc01e_0006_u32 as i32, true),
      (0xc000_000d_u32 as i32, true),
    ] {
      assert_eq!(exclusive(status), held, "{status:#x}");
    }
  }

  #[test]
  fn a_notice_is_hidden_by_a_window_over_it_and_not_by_one_beside_it_or_that_the_mouse_goes_through() {
    let notice = [800, 8, 1120, 68];
    let over = Seen {
      visible: true,
      titled: false,
      ours: false,
      style: 0,
      cloaked: false,
      class: "Game",
      bounds: [0, 0, 1920, 1080],
    };
    let hides = |window| hidden(notice, [window]);
    assert!(hides(over));
    for window in [
      Seen {
        bounds: [0, 68, 1920, 1080],
        ..over
      },
      Seen {
        style: CLICK_THROUGH,
        ..over
      },
      Seen {
        visible: false,
        ..over
      },
      Seen {
        cloaked: true,
        ..over
      },
      Seen { ours: true, ..over },
    ] {
      assert!(!hides(window), "{window:?}");
    }
  }

  #[test]
  fn a_press_reaches_the_owning_window_and_never_ours_or_an_elevated_one() {
    let listed = [(1, 10, None), (2, 20, None), (3, 30, Some(Bar::Administrator))]
      .map(|(hwnd, pid, bar)| Named { hwnd, pid, bar });
    let press = |chain: &[u64], class, pid, bar| {
      reached(
        Hit {
          chain,
          class,
          pid,
          bar,
        },
        &listed,
        1,
        99,
        20,
      )
    };
    // A dialog, a hidden owner above the listed window, and a menu nobody owns.
    assert_eq!(press(&[5, 1], "#32770", 10, None), Ok(Reached::Window(1)));
    assert_eq!(press(&[1, 6], "Notepad", 10, None), Ok(Reached::Window(1)));
    assert_eq!(press(&[7], "#32768", 10, None), Ok(Reached::Window(1)));
    // The taskbar is of the folder window's process.
    assert_eq!(press(&[8], "Shell_TrayWnd", 20, None), Ok(Reached::Desktop));
    assert_eq!(press(&[9], "Progman", 20, None), Ok(Reached::Desktop));
    assert_eq!(press(&[1], "Panel", 99, None), Err(Unreached::Ours));
    let barred = Err(Unreached::Barred(Bar::Administrator));
    assert_eq!(press(&[3], "Regedit", 30, None), barred);
    assert_eq!(press(&[7], "#32768", 30, None), barred);
    assert_eq!(press(&[4], "Popup", 40, Some(Bar::Administrator)), barred);
    assert_eq!(press(&[4], "Popup", 40, None), Err(Unreached::Nobody));
  }

  #[test]
  fn an_unnamed_or_tool_window_is_listed_only_where_it_takes_the_mouse_over_a_whole_monitor() {
    let monitor = [0, 0, 2560, 1440];
    // The Snipping Tool's choice of region.
    let overlay = Seen {
      visible: true,
      titled: true,
      ours: false,
      style: 0x0020_0188,
      cloaked: false,
      class: "Microsoft.UI.Content.DesktopChildSiteBridge",
      bounds: monitor,
    };
    let of = |seen| listed(seen, monitor);
    assert_eq!(of(overlay), Some(Listed::Overlay));
    assert_eq!(
      of(Seen {
        titled: false,
        style: 0,
        ..overlay
      }),
      Some(Listed::Overlay)
    );
    assert_eq!(
      of(Seen {
        style: 0,
        bounds: [0, 0, 800, 600],
        ..overlay
      }),
      Some(Listed::Window)
    );
    for unlisted in [
      Seen {
        bounds: [0, 0, 300, 80],
        ..overlay
      },
      Seen {
        style: overlay.style | CLICK_THROUGH,
        ..overlay
      },
      Seen {
        class: "WorkerW",
        titled: false,
        ..overlay
      },
      Seen {
        ours: true,
        ..overlay
      },
      Seen {
        cloaked: true,
        ..overlay
      },
      Seen {
        visible: false,
        ..overlay
      },
    ] {
      assert_eq!(of(unlisted), None, "{unlisted:?}");
    }
  }

  #[test]
  fn a_window_fills_its_monitor_unless_it_is_an_ordinary_maximized_one_or_smaller() {
    let monitor = [0, 0, 2560, 1440];
    let popup = 0x9000_0000;
    let of = |style, bounds| fills("Program", style, bounds, monitor);
    assert!(of(popup, monitor));
    // A borderless window maximized is full screen too.
    assert!(of(popup | MAXIMIZED, monitor));
    assert!(!of(popup | MAXIMIZED | CAPTION, [-8, -8, 2568, 1448]));
    assert!(!of(popup, [0, 0, 2560, 1400]));
    assert!(!fills("Progman", popup, monitor, monitor));
  }

  const BUTTON: u16 = 0x01;
  const ALT: u16 = 0xA4;
  const LETTER: u16 = 0x41;

  #[test]
  fn a_window_coming_up_while_the_person_writes_is_not_their_choice() {
    let (mut choice, start) = (Choice::new(), Instant::now());
    choice.heard(Event::Press(LETTER), 1, start);
    choice.heard(Event::Move, 1, start);
    choice.heard(Event::Release(LETTER), 1, start);
    choice.fronted(2, start + Duration::from_millis(100));
    assert_eq!(choice.since(start), None);
    assert!(!choice.pressed_since(start));
  }

  #[test]
  fn what_the_person_clicks_or_switches_to_is_their_choice() {
    let start = Instant::now();
    let after = |seconds| start + Duration::from_secs(seconds);
    let mut choice = Choice::new();

    choice.heard(Event::Press(BUTTON), 1, after(1));
    choice.fronted(2, after(1));
    assert_eq!(choice.since(start), Some(2));
    assert!(choice.pressed_since(start));
    choice.fronted(3, after(3));
    assert_eq!(choice.since(start), Some(2));

    // A press inside the window already in front counts at once; one on nothing choosable does not.
    choice.heard(Event::Press(BUTTON), 4, after(5));
    assert_eq!(choice.since(after(4)), Some(4));
    choice.heard(Event::Press(BUTTON), 0, after(6));
    choice.heard(Event::Release(BUTTON), 9, after(6));
    assert_eq!(choice.last(), Some(4));
    // Alt held long while tabbing.
    choice.heard(Event::Press(ALT), 4, after(6));
    choice.heard(Event::Release(ALT), 0, after(20));
    choice.fronted(5, after(20));
    assert_eq!(choice.since(after(10)), Some(5));
  }

  #[test]
  fn the_front_goes_back_only_from_what_the_controller_brought() {
    assert_eq!(returns(2, true, 1, None), Some(1));
    assert_eq!(returns(2, true, 1, Some(3)), Some(3));
    assert_eq!(returns(2, true, 1, Some(2)), None);
    assert_eq!(returns(2, false, 1, None), None);
    assert_eq!(returns(2, true, 0, None), None);
    assert!(!choosable("Shell_TrayWnd"));
    assert!(choosable("Notepad"));
  }

  #[test]
  fn a_later_input_keeps_what_the_person_had_and_what_stood_before_the_first() {
    let (start, later) = (Instant::now(), Instant::now() + Duration::from_secs(60));
    let owed = |window, had, at, before| Debt {
      window,
      had,
      since: at,
      latest: at,
      before: Some(before),
    };

    let second = owed(2, 7, later, "with the menu").after(Some(owed(2, 1, start, "bare")));
    assert_eq!(
      (second.had, second.since, second.latest, second.before),
      (1, start, later, Some("bare"))
    );
    // Another window's popups are its own.
    let other = owed(3, 7, later, "its own").after(Some(owed(2, 1, start, "bare")));
    assert_eq!((other.had, other.before), (1, Some("its own")));

    assert!(lapsed(2, Some(3)));
    assert!(!lapsed(2, Some(2)));
    assert!(!lapsed(2, None));
  }

  #[test]
  fn a_menu_keeps_the_front_until_the_person_presses_or_half_a_minute_passes() {
    let soon = Duration::from_secs(5);
    assert!(stays(true, soon, false));
    assert!(!stays(false, soon, false));
    assert!(!stays(true, soon, true));
    assert!(!stays(true, POPUP_MOST, false));
  }
}
