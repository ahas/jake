// Which of the desktop's top-level windows a controller is shown, and which of them a press reaches, decided from
// what Windows says of each.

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
}
