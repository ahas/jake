// Where the panel stands: the place the person moved it to, else a corner clear of the windows being worked.

use std::io::ErrorKind;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::draw::scaled;

/// The file's name in the folder the app and the engine share.
pub const FILE: &str = "panel.json";

// From the work area's edges, at 100% scale.
const INSET: i32 = 12;

pub struct Monitor {
  /// The system's name of it, which a kept place is found again by.
  pub name: String,
  /// Left, top, right and bottom of what the taskbar leaves free.
  pub work: [i32; 4],
  pub primary: bool,
  pub scale: f64,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Corner {
  TopLeft,
  TopRight,
  BottomLeft,
  BottomRight,
}

/// A place as it is kept: a corner of a monitor and how far in from it, at 100% scale.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct Kept {
  pub monitor: String,
  pub corner: Corner,
  pub from: [i32; 2],
}

#[derive(Debug, PartialEq)]
pub struct Placed {
  /// Left, top, width and height on the screen.
  pub rect: [i32; 4],
  pub scale: f64,
}

// The default places, best first: the primary monitor's bottom corners, then the others'.
fn corners(monitors: &[Monitor]) -> impl Iterator<Item = Kept> {
  let mut ordered: Vec<&Monitor> = monitors.iter().collect();
  ordered.sort_by_key(|monitor| !monitor.primary);
  ordered.into_iter().flat_map(|monitor| {
    [Corner::BottomRight, Corner::BottomLeft].map(|corner| Kept {
      monitor: monitor.name.clone(),
      corner,
      from: [INSET; 2],
    })
  })
}

// The place `kept` names, within its monitor's work area; none where that monitor is not there.
fn stand(monitors: &[Monitor], size: &impl Fn(f64) -> [i32; 2], kept: &Kept) -> Option<Placed> {
  let monitor = monitors.iter().find(|monitor| monitor.name == kept.monitor)?;
  let [width, height] = size(monitor.scale);
  let [x, y] = kept.from.map(|length| scaled(length, monitor.scale));
  let [left, top, right, bottom] = monitor.work;
  let x = match kept.corner {
    Corner::TopLeft | Corner::BottomLeft => left + x,
    Corner::TopRight | Corner::BottomRight => right - x - width,
  };
  let y = match kept.corner {
    Corner::TopLeft | Corner::TopRight => top + y,
    Corner::BottomLeft | Corner::BottomRight => bottom - y - height,
  };
  let rect = [x.min(right - width).max(left), y.min(bottom - height).max(top), width, height];
  Some(Placed {
    rect,
    scale: monitor.scale,
  })
}

/// Where a panel of `size` at a monitor's scale stands: at the first of `kept` whose monitor is there, else at the
/// first corner that covers none of the windows `work`, each left, top, right and bottom.
pub fn place<'a>(
  monitors: &[Monitor],
  size: impl Fn(f64) -> [i32; 2],
  kept: impl IntoIterator<Item = &'a Kept>,
  work: &[[i32; 4]],
) -> Option<Placed> {
  if let Some(placed) = kept.into_iter().find_map(|kept| stand(monitors, &size, kept)) {
    return Some(placed);
  }
  let clear = |placed: &Placed| {
    let [left, top, width, height] = placed.rect;
    work.iter().all(|&[from, above, to, below]| {
      left >= to || left + width <= from || top >= below || top + height <= above
    })
  };
  let standing = || corners(monitors).filter_map(|corner| stand(monitors, &size, &corner));
  standing().find(clear).or_else(|| standing().next())
}

/// The first default place that leaves `target`, about to be pressed, uncovered.
pub fn aside(monitors: &[Monitor], size: impl Fn(f64) -> [i32; 2], target: [i32; 2]) -> Option<Kept> {
  corners(monitors)
    .find(|corner| stand(monitors, &size, corner).is_some_and(|placed| !holds(placed.rect, target)))
}

/// Where a box of `size` stands by `anchor`, its left, top, width and height: centred above it, else below, and
/// within `area`, its left, top, right and bottom.
pub fn beside(area: [i32; 4], anchor: [i32; 4], [width, height]: [i32; 2], gap: i32) -> [i32; 2] {
  let [left, top, right, _] = area;
  let [x, y, across, down] = anchor;
  let above = y - gap - height;
  [
    (x + across / 2 - width / 2).min(right - width).max(left),
    if above >= top { above } else { y + down + gap },
  ]
}

/// Whether the place lies within `rect`, its left, top, width and height.
pub fn holds([left, top, width, height]: [i32; 4], [x, y]: [i32; 2]) -> bool {
  (left..left + width).contains(&x) && (top..top + height).contains(&y)
}

/// The kept form of a panel moved to `rect`: from the nearest corner of the monitor nearest to it.
pub fn keep(monitors: &[Monitor], [x, y, width, height]: [i32; 4]) -> Option<Kept> {
  let (across, down) = (x + width / 2, y + height / 2);
  let monitor = monitors.iter().min_by_key(|monitor| {
    let [left, top, right, bottom] = monitor.work;
    let off = |at: i32, from: i32, to: i32| i64::from((from - at).max(at - to).max(0));
    off(across, left, right).pow(2) + off(down, top, bottom).pow(2)
  })?;
  let [left, top, right, bottom] = monitor.work;
  let (nearer_left, nearer_top) = (across < left.midpoint(right), down < top.midpoint(bottom));
  let corner = match (nearer_left, nearer_top) {
    (true, true) => Corner::TopLeft,
    (false, true) => Corner::TopRight,
    (true, false) => Corner::BottomLeft,
    (false, false) => Corner::BottomRight,
  };
  let from = [
    if nearer_left { x - left } else { right - x - width },
    if nearer_top { y - top } else { bottom - y - height },
  ]
  .map(|length| (f64::from(length) / monitor.scale).round() as i32);
  Some(Kept {
    monitor: monitor.name.clone(),
    corner,
    from,
  })
}

/// The place kept at `path`; none where the person has moved the panel nowhere.
pub fn read(path: &Path) -> std::io::Result<Option<Kept>> {
  match std::fs::read(path) {
    Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
    Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
    Err(error) => Err(error),
  }
}

/// Replaced whole by a rename, so a reader never sees half of it.
pub fn write(path: &Path, kept: &Kept) -> std::io::Result<()> {
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir)?;
  }
  let part = path.with_extension("json.part");
  std::fs::write(&part, serde_json::to_vec(kept)?)?;
  std::fs::rename(&part, path)
}
