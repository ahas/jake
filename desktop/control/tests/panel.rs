mod common;

use common::Blocks;
use jake_control::panel::{Layout, Order, Press, Standing, layout};

fn laid(standing: &Standing, scale: f64) -> Layout {
  layout(standing, |_| Some(0x1967d2), scale, &Blocks).expect("the panel is laid out")
}

fn attached(names: &[&str]) -> Standing {
  Standing {
    visible: true,
    attached: names.iter().map(|name| (name.to_string(), name.to_string())).collect(),
    ..Standing::default()
  }
}

#[test]
fn everybody_is_cut_from_the_panel_only_where_two_or_more_are_attached() {
  let cuts_all = |standing| laid(&standing, 1.0).buttons.iter().any(|button| button.order == Order::CutAll);
  assert!(!cuts_all(attached(&["Alpha"])));
  assert!(cuts_all(attached(&["Alpha", "Bravo"])));
}

#[test]
fn input_a_program_made_neither_cuts_nor_lets_back() {
  let standing = Standing {
    cut: vec![("b".into(), "Bravo".into())],
    checks: vec![("check-1".into(), "Alpha".into())],
    ..attached(&["Alpha"])
  };
  for scale in [1.0, 1.25] {
    let layout = laid(&standing, scale);
    assert_eq!(layout.buttons.len(), 3);
    for button in &layout.buttons {
      let at = [button.rect[0] + 1, button.rect[1] + 1];
      let own = Press {
        flags: 0,
        made: 0x01,
        at,
      };
      let made = Press { flags: 0x01, ..own };
      assert_eq!(layout.pressed(own, own).as_ref(), Some(&button.order));
      assert_eq!(layout.pressed(made, made), None);
      assert_eq!(layout.pressed(own, made), None);
      assert_eq!(layout.pressed(made, own), None);
      assert_eq!(layout.pressed(own, Press { at: [0, 0], ..own }), None);
    }
  }
}

#[test]
fn the_panel_is_taken_hold_of_by_the_persons_own_press_off_its_buttons_alone() {
  let layout = laid(&attached(&["Alpha"]), 1.0);
  let [left, top, ..] = layout.buttons[0].rect;
  let own = Press {
    flags: 0,
    made: 0x01,
    at: [1, 1],
  };
  assert!(layout.grabbed(own));
  assert!(!layout.grabbed(Press { flags: 0x01, ..own }));
  assert!(!layout.grabbed(Press {
    at: [left + 1, top + 1],
    ..own
  }));
  assert!(!layout.grabbed(Press { at: [-1, 1], ..own }));
}
