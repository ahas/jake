// Which windows only the person works: judged by the rights of the window's program against the desktop's.

/// The integrity levels Windows names, by the number a token carries.
const LOW: u32 = 0x1000;
const MEDIUM: u32 = 0x2000;
const MEDIUM_PLUS: u32 = 0x2100;
const HIGH: u32 = 0x3000;
const SYSTEM: u32 = 0x4000;

/// Said where Windows itself holds an input off a window that was judged open.
pub const BLOCKED: &str = "Windows blocks this tool's input into that window; only the person can work it.";

/// What a program's token says of its rights.
#[derive(Clone, Copy, Debug)]
pub struct Token {
  /// The integrity level.
  pub level: u32,
  /// Whether it is the whole token of an administrator who elevated, which Windows marks only where UAC is on.
  pub full: bool,
}

/// Why a window is the person's alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
  Unread,
  Administrator,
  /// The level its program runs at.
  Above(u32),
}

impl Bar {
  pub fn message(self) -> String {
    match self {
      Self::Unread => "Windows does not let this program's rights be read, as happens with one run as \
                       administrator; only the person can work it."
        .to_owned(),
      Self::Administrator => "The window was started as administrator, apart from the person's other \
                              programs; only the person can work it."
        .to_owned(),
      Self::Above(level) => format!(
        "The window runs at the {} integrity level, above the person's desktop; only the person can work it.",
        named(level)
      ),
    }
  }
}

fn named(level: u32) -> &'static str {
  match level {
    SYSTEM.. => "System",
    HIGH.. => "High",
    MEDIUM_PLUS.. => "Medium Plus",
    MEDIUM.. => "Medium",
    LOW.. => "Low",
    _ => "Untrusted",
  }
}

/// Why the window of a program with this token is the person's alone, where it is: `engine` is the level the
/// engine runs at and `shell` that of the person's desktop, each none where it could not be read.
pub fn bar(token: Option<Token>, engine: Option<u32>, shell: Option<u32>) -> Option<Bar> {
  let (Some(token), Some(engine)) = (token, engine) else {
    return Some(Bar::Unread);
  };
  if token.full {
    return Some(Bar::Administrator);
  }
  let reach = engine.min(shell.unwrap_or(MEDIUM));
  (token.level > reach).then_some(Bar::Above(token.level))
}

/// Whether an address for this window's program is handed to it by the desktop shell: the engine starts programs
/// below the level of one that runs high, and Windows drops what such a start hands on to it.
pub fn through_shell(bar: Option<Bar>, token: Option<Token>) -> bool {
  bar.is_none() && token.is_some_and(|token| token.level > MEDIUM)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn token(level: u32) -> Option<Token> {
    Some(Token { level, full: false })
  }

  fn full() -> Option<Token> {
    Some(Token {
      level: HIGH,
      full: true,
    })
  }

  #[test]
  fn with_uac_off_the_persons_high_windows_are_worked_and_the_systems_are_not() {
    let desk = Some(HIGH);
    assert_eq!(bar(token(HIGH), desk, desk), None);
    assert_eq!(bar(token(SYSTEM), desk, desk), Some(Bar::Above(SYSTEM)));
  }

  #[test]
  fn with_uac_on_an_elevated_window_is_the_persons_alone_whatever_the_engine_runs_as() {
    let shell = Some(MEDIUM);
    for engine in [MEDIUM, HIGH] {
      assert_eq!(bar(token(MEDIUM), Some(engine), shell), None);
      assert_eq!(bar(full(), Some(engine), shell), Some(Bar::Administrator));
      // A standard user's program run as another account carries no mark of elevation.
      assert_eq!(bar(token(HIGH), Some(engine), shell), Some(Bar::Above(HIGH)));
    }
  }

  #[test]
  fn what_cannot_be_read_is_refused_or_taken_at_the_ordinary_level() {
    assert_eq!(bar(None, Some(HIGH), Some(HIGH)), Some(Bar::Unread));
    assert_eq!(bar(token(LOW), None, Some(HIGH)), Some(Bar::Unread));
    assert_eq!(bar(token(HIGH), Some(HIGH), None), Some(Bar::Above(HIGH)));
  }

  #[test]
  fn only_a_high_program_that_is_worked_is_handed_an_address_by_the_shell() {
    assert!(through_shell(None, token(HIGH)));
    assert!(!through_shell(None, token(MEDIUM)));
    assert!(!through_shell(Some(Bar::Administrator), full()));
  }
}
