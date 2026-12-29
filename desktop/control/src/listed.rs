// Which of the desktop's top-level windows a controller is shown, and which of them a press reaches, decided from
// what Windows says of each.

use std::time::{Duration, Instant};

use crate::hold::Event;
use crate::level::Bar;

/// The extended styles the rule reads, as Windows numbers them.
const TOOL_WINDOW: u32 = 0x80;
const CLICK_THROUGH: u32 = 0x20;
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
  let [left, top, right, bottom] = seen.bounds;
  let covers = left <= monitor[0] && top <= monitor[1] && right >= monitor[2] && bottom >= monitor[3];
  let taken = seen.style & CLICK_THROUGH == 0 && !DESKTOP.contains(&seen.class);
  (covers && taken).then_some(Listed::Overlay)
}

/// How long after the person's press, Alt or Win key a window coming forward is their choice.
const CHOICE_WITHIN: Duration = Duration::from_secs(1);
/// How long a window stays in front for a menu or popup that came up.
const POPUP_MOST: Duration = Duration::from_secs(30);
// The mouse buttons, Alt and the Windows keys by virtual key.
const POINTING: [u16; 10] = [0x01, 0x02, 0x04, 0x05, 0x06, 0x12, 0xA4, 0xA5, 0x5B, 0x5C];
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

  /// The person's own input; `front` is the choosable window in front at that moment, or 0.
  pub fn heard(&mut self, event: Event, front: u64, now: Instant) {
    let key = match event {
      Event::Press(key) => {
        self.pressed = Some(now);
        key
      }
      Event::Release(key) => key,
      Event::Move | Event::Wheel => return,
    };
    if !POINTING.contains(&key) {
      return;
    }
    self.pointed = Some(now);
    // By the release what they clicked or switched to stands in front, a window already there too.
    if matches!(event, Event::Release(_)) && front != 0 {
      self.window = Some((front, now));
    }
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

    // A click inside the window already in front, and Alt held long while tabbing.
    choice.heard(Event::Release(BUTTON), 4, after(5));
    assert_eq!(choice.since(after(4)), Some(4));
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
  fn a_menu_keeps_the_front_until_the_person_presses_or_half_a_minute_passes() {
    let soon = Duration::from_secs(5);
    assert!(stays(true, soon, false));
    assert!(!stays(false, soon, false));
    assert!(!stays(true, soon, true));
    assert!(!stays(true, POPUP_MOST, false));
  }
}
