use jake_control::place::{Corner, Kept, Monitor, aside, keep, place, read, write};

fn monitor(name: &str, work: [i32; 4], primary: bool, scale: f64) -> Monitor {
  Monitor {
    name: name.into(),
    work,
    primary,
    scale,
  }
}

// The second stands left of the primary, at negative places and another scale.
fn two() -> Vec<Monitor> {
  vec![
    monitor("left", [-2560, 0, 0, 1392], false, 1.5),
    monitor("main", [0, 0, 1920, 1032], true, 1.0),
  ]
}

fn size(scale: f64) -> [i32; 2] {
  [(200.0 * scale) as i32, (36.0 * scale) as i32]
}

fn at(kept: Option<&Kept>, work: &[[i32; 4]]) -> [i32; 4] {
  place(&two(), size, kept, work).expect("a place").rect
}

const MAIN_RIGHT: [i32; 4] = [1708, 984, 200, 36];
const MAIN_LEFT: [i32; 4] = [12, 984, 200, 36];

#[test]
fn stands_at_the_first_corner_clear_of_the_windows_being_worked() {
  assert_eq!(at(None, &[]), MAIN_RIGHT);
  assert_eq!(at(None, &[[1000, 500, 1920, 1032]]), MAIN_LEFT);
  assert_eq!(at(None, &[[0, 0, 1920, 1032]]), [-318, 1320, 300, 54]);
  assert_eq!(at(None, &[[-2560, 0, 1920, 1392]]), MAIN_RIGHT);
}

#[test]
fn stands_where_the_person_put_it_while_that_monitor_is_there() {
  let mut kept = Kept {
    monitor: "left".into(),
    corner: Corner::TopRight,
    from: [20, 10],
  };
  assert_eq!(at(Some(&kept), &[[-2560, 0, 0, 1392]]), [-330, 15, 300, 54]);
  kept.from = [5000, 5000];
  assert_eq!(at(Some(&kept), &[]), [-2560, 1338, 300, 54]);
  kept.monitor = "gone".into();
  assert_eq!(at(Some(&kept), &[]), MAIN_RIGHT);
}

#[test]
fn moves_aside_from_a_place_about_to_be_pressed() {
  let moved = aside(&two(), size, [1800, 1000]).expect("another corner");
  assert_eq!(at(Some(&moved), &[]), MAIN_LEFT);
}

#[test]
fn a_moved_place_is_read_back_and_holds_its_corner_as_the_panel_grows() {
  let kept = keep(&two(), [1600, 900, 200, 36]).expect("a monitor");
  assert_eq!((kept.corner, kept.from), (Corner::BottomRight, [120, 96]));
  let folder = std::env::temp_dir().join(format!("jake-panel-{}", std::process::id()));
  let file = folder.join("panel.json");
  assert_eq!(read(&file).expect("no file is no place"), None);
  write(&file, &kept).expect("the place is written");
  assert_eq!(read(&file).expect("the place reads"), Some(kept.clone()));
  std::fs::remove_dir_all(folder).expect("the folder is removed");
  let grown = place(&two(), |_| [200, 108], Some(&kept), &[]).expect("a place").rect;
  assert_eq!(grown, [1600, 828, 200, 108]);
}
