// The app's windows: their labels, and what closing one or bringing one forward means while more than one
// stands.

/// The first window's label, which the app never destroys: the controller's pages run in it.
pub const FIRST: &str = "main";
/// The start of an additional window's label.
const EXTRA: &str = "window-";
/// The pattern additional labels match, so the bridge can name every window as the app starts.
pub const EXTRA_PATTERN: &str = "window-*";

/// The label of the additional window number `number`.
pub fn extra(number: u32) -> String {
  format!("{EXTRA}{number}")
}

/// Whether `label` names an additional window.
pub fn is_extra(label: &str) -> bool {
  number(label).is_some()
}

/// The number an additional window's label carries, none for the first window's. The numbers rise with the
/// opening, so the largest is the most recently opened.
fn number(label: &str) -> Option<u32> {
  label.strip_prefix(EXTRA)?.parse().ok()
}

/// How one of the app's windows stands.
pub struct Standing {
  pub label: String,
  /// Whether the window is seen or only minimised: the states a window comes back from without being
  /// opened again.
  pub shown: bool,
  /// Whether the window holds the keyboard.
  pub focused: bool,
}

/// What closing a window means for the app.
#[derive(Debug, PartialEq, Eq)]
pub enum Closing {
  /// The window is hidden and the app carries on: the first window's own close.
  Hide,
  /// The window goes and the app carries on: an additional window's own close.
  Destroy,
  /// The app quits as the tray's quit does: the last shown window's close with closing set to quit.
  Quit,
}

/// What closing a window means: the first hides and an additional one goes, unless it is the last shown
/// window and the settings say closing quits.
pub fn closing(first: bool, other_shown: bool, to_tray: bool) -> Closing {
  if !other_shown && !to_tray {
    return Closing::Quit;
  }
  if first { Closing::Hide } else { Closing::Destroy }
}

/// The window to bring forward: the focused one, else the shown first window, else the most recently
/// opened shown additional window, else the first window; none while the app holds no window at all.
pub fn to_front(windows: &[Standing]) -> Option<String> {
  if let Some(focused) = windows.iter().find(|window| window.focused) {
    return Some(focused.label.clone());
  }
  if windows.iter().any(|window| window.label == FIRST && window.shown) {
    return Some(FIRST.to_owned());
  }
  let latest = windows
    .iter()
    .filter(|window| window.shown)
    .filter_map(|window| number(&window.label).map(|number| (number, window.label.clone())))
    .max();
  if let Some((_, label)) = latest {
    return Some(label);
  }
  windows.iter().any(|window| window.label == FIRST).then(|| FIRST.to_owned())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn standing(label: &str, shown: bool, focused: bool) -> Standing {
    Standing {
      label: label.to_owned(),
      shown,
      focused,
    }
  }

  #[test]
  fn an_additional_label_carries_its_number_and_nothing_else_does() {
    assert_eq!(extra(1), "window-1");
    assert_eq!(extra(12), "window-12");
    assert!(is_extra("window-1"));
    assert!(is_extra("window-12"));
    for not in [FIRST, "window", "window-", "window-a", "window-1x", "other-1"] {
      assert!(!is_extra(not), "{not}");
    }
  }

  #[test]
  fn the_first_window_hides_and_an_additional_one_goes_while_another_stands_or_the_tray_keeps_the_app() {
    // The first window: hidden while another window stands, and on the last one as closeToTray says.
    assert_eq!(closing(true, true, true), Closing::Hide);
    assert_eq!(closing(true, true, false), Closing::Hide);
    assert_eq!(closing(true, false, true), Closing::Hide);
    assert_eq!(closing(true, false, false), Closing::Quit);
    // An additional window: gone while another stands, and on the last one as closeToTray says.
    assert_eq!(closing(false, true, true), Closing::Destroy);
    assert_eq!(closing(false, true, false), Closing::Destroy);
    assert_eq!(closing(false, false, true), Closing::Destroy);
    assert_eq!(closing(false, false, false), Closing::Quit);
  }

  #[test]
  fn the_window_brought_forward_is_the_focused_one_first_of_all() {
    let windows = [standing(FIRST, true, false), standing("window-2", true, true)];
    assert_eq!(to_front(&windows).as_deref(), Some("window-2"));
  }

  #[test]
  fn a_shown_first_window_is_brought_forward_over_the_additional_ones() {
    let windows = [standing("window-3", true, false), standing(FIRST, true, false)];
    assert_eq!(to_front(&windows).as_deref(), Some(FIRST));
  }

  #[test]
  fn the_latest_shown_additional_window_is_brought_forward_while_the_first_is_hidden() {
    let windows = [
      standing(FIRST, false, false),
      standing("window-2", true, false),
      standing("window-11", true, false),
      standing("window-3", false, false),
    ];
    assert_eq!(to_front(&windows).as_deref(), Some("window-11"));
  }

  #[test]
  fn the_hidden_first_window_is_brought_forward_when_nothing_is_shown() {
    let windows = [standing("window-2", false, false), standing(FIRST, false, false)];
    assert_eq!(to_front(&windows).as_deref(), Some(FIRST));
    assert_eq!(to_front(&[]), None);
  }
}
