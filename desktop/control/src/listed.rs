// Which of the desktop's top-level windows a controller is shown, decided from what Windows says of each.

/// The extended styles the rule reads, as Windows numbers them.
const TOOL_WINDOW: u32 = 0x80;
const CLICK_THROUGH: u32 = 0x20;
/// The classes of the desktop itself, which covers every screen and is nobody's window.
const DESKTOP: [&str; 2] = ["Progman", "WorkerW"];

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
