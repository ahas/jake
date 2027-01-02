// What of the text and shortcuts a caller sends is typed, and in what shape.

use serde_json::{Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::platform::Refusal;

/// The characters typed in one go: a cut takes hold between two pieces.
const PIECE: usize = 100;

/// The text in composed characters, so Korean goes in as syllables, with one kind of line break.
pub fn composed(text: &str) -> String {
  text.replace("\r\n", "\n").nfc().collect()
}

/// The composed text cut into pieces of at most `most` characters.
pub fn pieces_of(text: &str, most: usize) -> Vec<String> {
  let composed: Vec<char> = composed(text).chars().collect();
  composed.chunks(most).map(|piece| piece.iter().collect()).collect()
}

/// The pieces a window takes whole.
pub fn pieces(text: &str) -> Vec<String> {
  pieces_of(text, PIECE)
}

const SHIFT: u8 = 1;
const CTRL: u8 = 2;
const ALT: u8 = 4;

/// One character as the real keyboard makes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stroke {
  /// A key pressed with the keys in `held` down.
  Key { held: Vec<Key>, key: Key },
  /// A character no key of the layout makes, as its UTF-16 units.
  Units(Vec<u16>),
}

/// The keys that type `one` on a layout: `scan` answers as `VkKeyScanExW` does, the virtual key in the low byte
/// and the held modifiers in the high one, -1 where no key makes the character; `dead` tells whether that key
/// so held only waits for the next one.
pub fn stroke_of(one: char, scan: impl Fn(u16) -> i16, dead: impl Fn(u16, u8) -> bool) -> Stroke {
  let pressed = |code| Stroke::Key {
    held: Vec::new(),
    key: main(code),
  };
  let mut units = [0; 2];
  let units = one.encode_utf16(&mut units);
  match one {
    // Asked of the layout, a line break is Ctrl+Enter and another control character a shortcut.
    '\n' | '\r' => return pressed(0x0d),
    '\t' => return pressed(0x09),
    _ if one.is_control() => return Stroke::Units(units.to_vec()),
    _ => {}
  }
  let found = match *units {
    [unit] => scan(unit),
    _ => -1,
  };
  let [code, state] = found.to_le_bytes();
  if found == -1 || state & !(SHIFT | CTRL | ALT) != 0 || dead(u16::from(code), state) {
    return Stroke::Units(units.to_vec());
  }
  let held = [(SHIFT, 0x10), (CTRL, 0x11), (ALT, 0x12)];
  Stroke::Key {
    held: held.iter().filter(|(bit, _)| state & bit != 0).map(|(_, code)| main(*code)).collect(),
    key: main(u16::from(code)),
  }
}

/// A key pressed with the modifiers held, under the names the engine reads.
#[derive(Debug, PartialEq, Eq)]
pub struct Chord {
  pub key: String,
  pub modifiers: Vec<&'static str>,
}

/// A key as Windows knows it: its virtual key, whether it is an extended one and whether it stands on the number
/// pad.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
  pub code: u16,
  pub extended: bool,
  pub numpad: bool,
}

const fn main(code: u16) -> Key {
  Key {
    code,
    extended: false,
    numpad: false,
  }
}

const fn extended(code: u16) -> Key {
  Key {
    extended: true,
    ..main(code)
  }
}

const fn pad(code: u16) -> Key {
  Key {
    numpad: true,
    ..main(code)
  }
}

/// The keys that go by a name.
const NAMED: [(&str, Key); 46] = [
  ("ctrl", main(0x11)),
  ("shift", main(0x10)),
  ("alt", main(0x12)),
  ("enter", main(0x0d)),
  ("tab", main(0x09)),
  ("escape", main(0x1b)),
  ("space", main(0x20)),
  ("backspace", main(0x08)),
  ("delete", extended(0x2e)),
  ("insert", extended(0x2d)),
  ("home", extended(0x24)),
  ("end", extended(0x23)),
  ("pageup", extended(0x21)),
  ("pagedown", extended(0x22)),
  ("up", extended(0x26)),
  ("down", extended(0x28)),
  ("left", extended(0x25)),
  ("right", extended(0x27)),
  ("f1", main(0x70)),
  ("f2", main(0x71)),
  ("f3", main(0x72)),
  ("f4", main(0x73)),
  ("f5", main(0x74)),
  ("f6", main(0x75)),
  ("f7", main(0x76)),
  ("f8", main(0x77)),
  ("f9", main(0x78)),
  ("f10", main(0x79)),
  ("f11", main(0x7a)),
  ("f12", main(0x7b)),
  ("numpad0", pad(0x60)),
  ("numpad1", pad(0x61)),
  ("numpad2", pad(0x62)),
  ("numpad3", pad(0x63)),
  ("numpad4", pad(0x64)),
  ("numpad5", pad(0x65)),
  ("numpad6", pad(0x66)),
  ("numpad7", pad(0x67)),
  ("numpad8", pad(0x68)),
  ("numpad9", pad(0x69)),
  ("multiply", pad(0x6a)),
  ("add", pad(0x6b)),
  ("subtract", pad(0x6d)),
  ("decimal", pad(0x6e)),
  (
    "divide",
    Key {
      extended: true,
      ..pad(0x6f)
    },
  ),
  (
    "numpadenter",
    Key {
      extended: true,
      ..pad(0x0d)
    },
  ),
];

fn key_name(key: &str) -> &str {
  match key {
    "control" => "ctrl",
    "return" => "enter",
    "esc" => "escape",
    "del" => "delete",
    "ins" => "insert",
    "pgup" => "pageup",
    "pgdn" => "pagedown",
    "numpadmultiply" => "multiply",
    "numpadadd" => "add",
    "numpadsubtract" => "subtract",
    "numpaddecimal" => "decimal",
    "numpaddivide" => "divide",
    other => other,
  }
}

/// The key a lower-case name stands for: a named one, or a letter or a digit. Any other character's key depends
/// on the keyboard's layout, and none is told.
pub fn key(name: &str) -> Option<Key> {
  let name = key_name(name);
  if let [one] = name.as_bytes()
    && one.is_ascii_alphanumeric()
  {
    return Some(main(u16::from(one.to_ascii_uppercase())));
  }
  NAMED.iter().find(|(named, _)| *named == name).map(|(_, key)| *key)
}

/// The shortcut `keys` names. Those that leave the window for the system's own, the start menu, the window
/// switcher and the lock, are refused.
pub fn chord(keys: &[String]) -> Result<Chord, Refusal> {
  let mut modifiers = Vec::new();
  let mut pressed = Vec::new();
  for key in keys {
    let key = key.trim().to_lowercase();
    match key_name(&key) {
      "ctrl" => modifiers.push("ctrl"),
      "shift" => modifiers.push("shift"),
      "alt" => modifiers.push("alt"),
      "win" | "windows" | "meta" | "super" | "cmd" | "command" => {
        return Err(Refusal::plain("The Windows key and its shortcuts are not pressed."));
      }
      name => pressed.push(name.to_owned()),
    }
  }
  let [key] = pressed.as_slice() else {
    return Err(Refusal::plain("keys names one key, with any of ctrl, shift and alt held."));
  };
  // The engine takes the first letter of a name it does not know, so only known names go to it.
  let named = NAMED.iter().any(|(name, _)| name == key);
  if key.chars().count() != 1 && !named {
    return Err(Refusal::plain(format!("{key} is no key this app presses.")));
  }
  let held = |name| modifiers.contains(&name);
  let system = (held("alt") && matches!(key.as_str(), "tab" | "escape"))
    || (held("ctrl") && key == "escape")
    || (held("ctrl") && held("alt") && key == "delete");
  if system {
    return Err(Refusal::plain("That shortcut belongs to Windows itself and is not pressed."));
  }
  Ok(Chord {
    key: key.clone(),
    modifiers,
  })
}

/// The two key events that press `chord` in a page over the browser's debugging protocol, or none where the
/// shortcut is the browser's own, which a page's events do not reach.
pub fn page_events(chord: &Chord) -> Option<[Value; 2]> {
  let held = |name| chord.modifiers.contains(&name);
  let key = chord.key.as_str();
  let command = match key {
    "a" => Some("selectAll"),
    "c" => Some("copy"),
    "v" => Some("paste"),
    "x" => Some("cut"),
    "z" => Some("undo"),
    _ => None,
  }
  .filter(|_| held("ctrl"));
  if held("alt") || (held("ctrl") && command.is_none() && key != "enter") {
    return None;
  }
  let (name, code) = match key {
    "enter" => ("Enter", 13),
    "tab" => ("Tab", 9),
    "escape" => ("Escape", 27),
    "space" => (" ", 32),
    "backspace" => ("Backspace", 8),
    "delete" => ("Delete", 46),
    "home" => ("Home", 36),
    "end" => ("End", 35),
    "pageup" => ("PageUp", 33),
    "pagedown" => ("PageDown", 34),
    "left" => ("ArrowLeft", 37),
    "up" => ("ArrowUp", 38),
    "right" => ("ArrowRight", 39),
    "down" => ("ArrowDown", 40),
    one if one.len() == 1 && one.as_bytes()[0].is_ascii_alphanumeric() => {
      (one, u32::from(one.as_bytes()[0].to_ascii_uppercase()))
    }
    _ => return None,
  };
  let modifiers = u8::from(held("ctrl")) * 2 + u8::from(held("shift")) * 8;
  let text = match key {
    _ if held("ctrl") => None,
    "enter" => Some("\r".to_owned()),
    "space" => Some(" ".to_owned()),
    one if one.len() == 1 && held("shift") => Some(one.to_uppercase()),
    one if one.len() == 1 => Some(one.to_owned()),
    _ => None,
  };
  let down = json!({
    "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
    "key": text.as_deref().filter(|_| key.len() == 1).unwrap_or(name),
    "windowsVirtualKeyCode": code,
    "modifiers": modifiers,
    "text": text.unwrap_or_default(),
    "commands": command.into_iter().collect::<Vec<_>>(),
  });
  let up = json!({ "type": "keyUp", "key": name, "windowsVirtualKeyCode": code, "modifiers": modifiers });
  Some([down, up])
}

#[cfg(test)]
mod tests {
  use super::*;

  fn keys(names: &[&str]) -> Result<Chord, Refusal> {
    chord(&names.iter().map(|name| (*name).to_owned()).collect::<Vec<_>>())
  }

  #[test]
  fn text_goes_in_as_composed_syllables_in_pieces() {
    // A Hangul syllable sent as its two letters, named by their code points.
    let of = |points: &[u32]| points.iter().filter_map(|point| char::from_u32(*point)).collect::<String>();
    assert_eq!(pieces(&of(&[0x1112, 0x1161])), [of(&[0xd558])]);
    let long = "a".repeat(PIECE + 1);
    assert_eq!(pieces(&long).iter().map(String::len).collect::<Vec<_>>(), [PIECE, 1]);
  }

  #[test]
  fn a_character_is_typed_by_the_keys_of_the_layout_or_as_itself() {
    // A layout with a shifted letter and sign, a sign behind AltGr, a dead key and a key behind a fourth state.
    let scan = |unit: u16| match u8::try_from(unit).map(char::from) {
      Ok('a') => 0x0041,
      Ok('A') => 0x0141,
      Ok('!') => 0x0131,
      Ok('@') => 0x0632,
      Ok('^') => 0x0136,
      Ok('~') => 0x0830,
      _ => -1,
    };
    let of = |one| stroke_of(one, scan, |code, state| code == 0x36 && state == SHIFT);
    let key = |held: &[u16], code| Stroke::Key {
      held: held.iter().map(|code| main(*code)).collect(),
      key: main(code),
    };
    assert_eq!(of('a'), key(&[], 0x41));
    assert_eq!(of('A'), key(&[0x10], 0x41));
    assert_eq!(of('!'), key(&[0x10], 0x31));
    assert_eq!(of('@'), key(&[0x11, 0x12], 0x32));
    assert_eq!(of('\n'), key(&[], 0x0d));
    assert_eq!(of('\t'), key(&[], 0x09));
    assert_eq!(of('^'), Stroke::Units(vec![0x5e]));
    assert_eq!(of('~'), Stroke::Units(vec![0x7e]));
    // A Hangul syllable and a character beyond the first plane, named by their code points.
    let point = |point| char::from_u32(point).unwrap();
    assert_eq!(of(point(0xd55c)), Stroke::Units(vec![0xd55c]));
    assert_eq!(of(point(0x1f600)), Stroke::Units(vec![0xd83d, 0xde00]));
  }

  #[test]
  fn the_number_pads_keys_are_their_own() {
    let pressed = |name| {
      let chord = keys(&[name]).unwrap();
      let key = key(&chord.key).unwrap();
      (key.code, key.numpad, key.extended)
    };
    assert_eq!(pressed("numpad0"), (0x60, true, false));
    assert_eq!(pressed("NumPad9"), (0x69, true, false));
    assert_eq!(pressed("multiply"), (0x6a, true, false));
    assert_eq!(pressed("numpadmultiply"), pressed("multiply"));
    assert_eq!(pressed("add"), (0x6b, true, false));
    assert_eq!(pressed("subtract"), (0x6d, true, false));
    assert_eq!(pressed("decimal"), (0x6e, true, false));
    assert_eq!(pressed("divide"), (0x6f, true, true));
    assert_eq!(pressed("numpadenter"), (0x0d, true, true));
    assert_eq!(pressed("enter"), (0x0d, false, false));
    assert_eq!(pressed("5"), (0x35, false, false));
    assert_eq!(key("*"), None);
  }

  #[test]
  fn the_systems_own_shortcuts_and_unknown_names_are_refused() {
    for refused in [
      &["win", "r"][..],
      &["meta"],
      &["alt", "tab"],
      &["ctrl", "escape"],
      &["ctrl", "alt", "del"],
      &["f13"],
      &["numpad10"],
      &["ctrl"],
      &["a", "b"],
    ] {
      assert!(keys(refused).is_err(), "{refused:?}");
    }
    assert_eq!(keys(&["Control", "Return"]).unwrap().key, "enter");
    assert!(page_events(&keys(&["ctrl", "a"]).unwrap()).is_some());
    assert!(page_events(&keys(&["ctrl", "l"]).unwrap()).is_none());
  }
}
