// The pictures laid over the screen with an alpha for each pixel: a cursor with its name tag, the panel and the
// borrowing notice.

use tiny_skia::{
  Color, ColorU8, FillRule, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform,
};

use crate::panel::{self, Layout, Shows};

/// How a line of words is set: its height in pixels and weight.
#[derive(Clone, Copy)]
pub struct Face {
  pub size: i32,
  pub bold: bool,
}

/// One line of words as its coverage, a byte a pixel: as tall as the line, and only as wide as what is inked.
pub struct Ink {
  pub width: u32,
  pub height: u32,
  pub cover: Vec<u8>,
}

/// The system's lettering.
pub trait Letters {
  /// `words` on one line, cut with an ellipsis where wider than `most`; none where the system cannot set them.
  fn line(&self, words: &str, face: Face, most: i32) -> Option<Ink>;
}

/// A cursor's picture, its alpha multiplied into its colours.
pub struct Cursor {
  pub pixels: Pixmap,
  /// The pixel that stands on the place pointed at.
  pub spot: [i32; 2],
}

// Lengths at 100% scale.
const SPOT: i32 = 16;
const RING: f32 = 12.0;
const RING_THICK: f32 = 3.0;
const OUTLINE: f32 = 3.0;
const TAG_FROM_SPOT: [i32; 2] = [12, 24];
const TAG: i32 = 24;
const TAG_PAD: i32 = 8;
const TAG_RADIUS: i32 = 6;
const NAME_MOST: i32 = 240;
const NOTICE: [i32; 2] = [440, 72];
const NOTICE_PAD: i32 = 12;
const NOTICE_LINE: i32 = 24;
const NOTICE_RADIUS: i32 = 8;

/// How large the arrow is drawn against its icon's own units.
const ARROW: f32 = 1.2;
/// The arrow's point in its icon's units, the corner being rounded.
const ARROW_POINT: [f32; 2] = [5.57, 2.15];

const PANEL_RADIUS: i32 = 8;
const CONTROL_RADIUS: i32 = 4;
const DOT: i32 = 8;
const DOT_FROM_WORDS: i32 = 16;
const ICON: i32 = 20;
const TIP_PAD: [i32; 2] = [8, 6];
const TIP_MOST: i32 = 320;

const WHITE: u32 = 0xffffff;
const NOTICE_GROUND: u32 = 0xb3261e;
const NOTICE_HINT: u32 = 0xf2f2f2;

/// A length of a 100% screen in the pixels of one at `scale`.
pub fn scaled(length: i32, scale: f64) -> i32 {
  (f64::from(length) * scale).round() as i32
}

/// The arrow of the controller named `label` in its colour `rgb`, with the ring of a press where `pressed`.
pub fn cursor(label: &str, rgb: u32, scale: f64, pressed: bool, letters: &impl Letters) -> Option<Cursor> {
  let face = Face {
    size: scaled(14, scale),
    bold: true,
  };
  let name = letters.line(label, face, scaled(NAME_MOST, scale))?;
  let spot = [scaled(SPOT, scale); 2];
  let [left, top] = [0, 1].map(|side| spot[side] + scaled(TAG_FROM_SPOT[side], scale));
  let pad = scaled(TAG_PAD, scale);
  let tag = [left, top, name.width as i32 + 2 * pad, scaled(TAG, scale)];
  let mut pixels = Pixmap::new((left + tag[2]) as u32, (top + tag[3]) as u32)?;
  let point = spot.map(|length| length as f32);
  if pressed {
    let ring = PathBuilder::from_circle(point[0], point[1], RING * scale as f32)?;
    stroke(&mut pixels, &ring, paint(rgb, 255), RING_THICK * scale as f32, Transform::identity());
  }
  draw_arrow(&mut pixels, point, rgb, scale as f32);
  fill_box(&mut pixels, tag, scaled(TAG_RADIUS, scale), paint(rgb, 255))?;
  let middle = top + (tag[3] - name.height as i32) / 2;
  write(&mut pixels, &name, WHITE, [left + pad, middle]);
  Some(Cursor { pixels, spot })
}

/// The tip that names what the pointer rests on, a line to each of `lines`.
pub fn tip(lines: &[&str], theme: Theme, scale: f64, letters: &impl Letters) -> Option<Pixmap> {
  let shades = theme.shades();
  let at = |length| scaled(length, scale);
  let face = Face {
    size: at(12),
    bold: false,
  };
  let inks: Vec<Ink> =
    lines.iter().map(|line| letters.line(line, face, at(TIP_MOST))).collect::<Option<_>>()?;
  let [across, down] = TIP_PAD.map(at);
  let width = inks.iter().map(|ink| ink.width as i32).max()? + 2 * across;
  let height = inks.iter().map(|ink| ink.height as i32).sum::<i32>() + 2 * down;
  let mut pixels = Pixmap::new(width as u32, height as u32)?;
  let edge = at(1).max(1);
  let radius = at(CONTROL_RADIUS);
  fill_box(&mut pixels, [0, 0, width, height], radius, paint(shades.border, 255))?;
  let inside = [edge, edge, width - 2 * edge, height - 2 * edge];
  fill_box(&mut pixels, inside, radius - edge, paint(shades.ground, 255))?;
  let mut top = down;
  for ink in &inks {
    write(&mut pixels, ink, shades.words, [across, top]);
    top += ink.height as i32;
  }
  Some(pixels)
}

/// The notice that the real mouse and keyboard are borrowed: what says so, and what stops it.
pub fn notice(title: &str, hint: &str, scale: f64, letters: &impl Letters) -> Option<Pixmap> {
  let [width, height] = NOTICE.map(|length| scaled(length, scale));
  let (pad, line) = (scaled(NOTICE_PAD, scale), scaled(NOTICE_LINE, scale));
  let mut pixels = Pixmap::new(width as u32, height as u32)?;
  let whole = [0, 0, width, height];
  fill_box(&mut pixels, whole, scaled(NOTICE_RADIUS, scale), paint(NOTICE_GROUND, 242))?;
  let lines = [(title, 18, true, WHITE), (hint, 14, false, NOTICE_HINT)];
  for (at, (words, size, bold, rgb)) in lines.into_iter().enumerate() {
    let face = Face {
      size: scaled(size, scale),
      bold,
    };
    let ink = letters.line(words, face, width - 2 * pad)?;
    let left = (width - ink.width as i32) / 2;
    let top = pad + at as i32 * line + (line - ink.height as i32) / 2;
    write(&mut pixels, &ink, rgb, [left, top]);
  }
  Some(pixels)
}

/// Windows' own light and dark, which the panel follows.
#[derive(Clone, Copy)]
pub enum Theme {
  Light,
  Dark,
}

struct Shades {
  ground: u32,
  border: u32,
  words: u32,
  control: u32,
  hover: u32,
  press: u32,
  stop: u32,
}

impl Theme {
  fn shades(self) -> Shades {
    match self {
      Theme::Light => Shades {
        ground: 0xf9f9f9,
        border: 0xd1d1d1,
        words: 0x1a1a1a,
        control: 0xffffff,
        hover: 0xededed,
        press: 0xe0e0e0,
        stop: 0xc42b1c,
      },
      Theme::Dark => Shades {
        ground: 0x2c2c2c,
        border: 0x484848,
        words: 0xffffff,
        control: 0x383838,
        hover: 0x434343,
        press: 0x333333,
        stop: 0xff99a4,
      },
    }
  }
}

/// The panel as `layout` places it, the buttons under the pointer and held down told by their place in it. Every
/// pixel within its rounded edge is opaque, so that the system finds the panel under the pointer.
pub fn panel(
  layout: &Layout,
  theme: Theme,
  scale: f64,
  hover: Option<usize>,
  pressed: Option<usize>,
  letters: &impl Letters,
) -> Option<Pixmap> {
  let shades = theme.shades();
  let at = |length| scaled(length, scale);
  let [width, height] = layout.size;
  let mut pixels = Pixmap::new(width as u32, height as u32)?;
  let edge = at(1).max(1);
  let inside =
    |[left, top, width, height]: [i32; 4]| [left + edge, top + edge, width - 2 * edge, height - 2 * edge];
  let whole = [0, 0, width, height];
  fill_box(&mut pixels, whole, at(PANEL_RADIUS), paint(shades.border, 255))?;
  fill_box(&mut pixels, inside(whole), at(PANEL_RADIUS) - edge, paint(shades.ground, 255))?;
  let face = panel::face(scale);
  for text in &layout.texts {
    let [left, top, room, tall] = text.rect;
    if let Some(mark) = text.mark {
      let radius = at(DOT) as f32 / 2.0;
      let [x, y] =
        [left - at(DOT_FROM_WORDS), top + (tall - at(DOT)) / 2].map(|length| length as f32 + radius);
      let dot = PathBuilder::from_circle(x, y, radius)?;
      // A controller's colour is dark, and needs an edge against the dark ground.
      stroke(&mut pixels, &dot, paint(shades.words, 96), 2.0 * edge as f32, Transform::identity());
      pixels.fill_path(&dot, &paint(mark, 255), FillRule::Winding, Transform::identity(), None);
    }
    let words = letters.line(&text.words, face, room)?;
    write(&mut pixels, &words, shades.words, [left, top + (tall - words.height as i32) / 2]);
  }
  for (place, button) in layout.buttons.iter().enumerate() {
    let [left, top, wide, tall] = button.rect;
    let under = if pressed == Some(place) {
      Some(shades.press)
    } else {
      (hover == Some(place)).then_some(shades.hover)
    };
    let radius = at(CONTROL_RADIUS);
    let ink = if button.stops { shades.stop } else { shades.words };
    match button.shows {
      Shows::Name => {
        fill_box(&mut pixels, button.rect, radius, paint(shades.border, 255))?;
        fill_box(
          &mut pixels,
          inside(button.rect),
          radius - edge,
          paint(under.unwrap_or(shades.control), 255),
        )?;
        let name = letters.line(button.name, face, wide)?;
        let corner = [left + (wide - name.width as i32) / 2, top + (tall - name.height as i32) / 2];
        write(&mut pixels, &name, ink, corner);
      }
      Shows::Unplug => {
        if let Some(under) = under {
          fill_box(&mut pixels, button.rect, radius, paint(under, 255))?;
        }
        let size = scale as f32;
        let icon = at(ICON);
        let placed = Transform::from_scale(size, size)
          .post_translate((left + (wide - icon) / 2) as f32, (top + (tall - icon) / 2) as f32);
        pixels.fill_path(&unplug()?, &paint(ink, 255), FillRule::Winding, placed, None);
      }
    }
  }
  Some(pixels)
}

// Fluent System Icons' `plug_disconnected_20_regular` (MIT).
fn unplug() -> Option<Path> {
  let mut path = PathBuilder::new();
  path.move_to(17.8536, 2.14645);
  path.cubic_to(18.0488, 2.34171, 18.0488, 2.65829, 17.8536, 2.85355);
  path.line_to(16.1855, 4.52163);
  path.cubic_to(17.2661, 5.907, 17.3164, 7.83521, 16.3366, 9.27118);
  path.cubic_to(16.1966, 9.47632, 16.0356, 9.67141, 15.8536, 9.85344);
  path.line_to(15.5536, 10.1534);
  path.line_to(15.5512, 10.1558);
  path.line_to(15.2425, 10.4646);
  path.cubic_to(14.8324, 10.8746, 14.1676, 10.8746, 13.7576, 10.4646);
  path.line_to(9.53534, 6.24233);
  path.cubic_to(9.1253, 5.83229, 9.1253, 5.16749, 9.53534, 4.75745);
  path.line_to(10.1465, 4.14634);
  path.cubic_to(11.6027, 2.69006, 13.8951, 2.57945, 15.4784, 3.81451);
  path.line_to(17.1464, 2.14645);
  path.cubic_to(17.3417, 1.95118, 17.6583, 1.95118, 17.8536, 2.14645);
  path.close();
  path.move_to(15.1404, 4.8474);
  path.cubic_to(14.1027, 3.81542, 12.5049, 3.68797, 11.3289, 4.46503);
  path.cubic_to(11.1609, 4.57604, 11.0015, 4.70551, 10.8536, 4.85344);
  path.line_to(10.5536, 5.15344);
  path.cubic_to(10.3622, 5.34478, 10.3622, 5.655, 10.5536, 5.84634);
  path.line_to(14.1536, 9.44634);
  path.cubic_to(14.3444, 9.6372, 14.6536, 9.63767, 14.845, 9.44776);
  path.line_to(14.8465, 9.44634);
  path.line_to(15.1465, 9.14634);
  path.cubic_to(16.3299, 7.96293, 16.3319, 6.04552, 15.1526, 4.85958);
  path.line_to(15.1464, 4.85355);
  path.line_to(15.1404, 4.8474);
  path.close();
  path.move_to(9.35355, 8.64645);
  path.cubic_to(9.54882, 8.84171, 9.54882, 9.15829, 9.35355, 9.35355);
  path.line_to(7.70706, 11.0);
  path.line_to(8.99995, 12.2929);
  path.line_to(10.6464, 10.6464);
  path.cubic_to(10.8417, 10.4512, 11.1583, 10.4512, 11.3536, 10.6464);
  path.cubic_to(11.5488, 10.8417, 11.5488, 11.1583, 11.3536, 11.3536);
  path.line_to(9.70706, 13.0);
  path.line_to(10.1536, 13.4466);
  path.cubic_to(10.7354, 14.0284, 10.7354, 14.9718, 10.1536, 15.5537);
  path.line_to(9.85357, 15.8537);
  path.cubic_to(8.39729, 17.3099, 6.10492, 17.4205, 4.52163, 16.1855);
  path.line_to(2.85355, 17.8536);
  path.cubic_to(2.65829, 18.0488, 2.34171, 18.0488, 2.14645, 17.8536);
  path.cubic_to(1.95118, 17.6583, 1.95118, 17.3417, 2.14645, 17.1464);
  path.line_to(3.81454, 15.4784);
  path.cubic_to(2.57958, 13.8951, 2.69022, 11.6028, 4.14646, 10.1466);
  path.line_to(4.44646, 9.84655);
  path.cubic_to(5.02832, 9.26469, 5.9717, 9.26469, 6.55356, 9.84655);
  path.line_to(6.99995, 10.2929);
  path.line_to(8.64645, 8.64645);
  path.cubic_to(8.84171, 8.45118, 9.15829, 8.45118, 9.35355, 8.64645);
  path.close();
  path.move_to(4.85896, 15.1519);
  path.cubic_to(6.04484, 16.332, 7.9628, 16.3302, 9.14646, 15.1466);
  path.line_to(9.44646, 14.8466);
  path.cubic_to(9.6378, 14.6552, 9.6378, 14.345, 9.44646, 14.1537);
  path.line_to(5.84646, 10.5537);
  path.cubic_to(5.65512, 10.3623, 5.3449, 10.3623, 5.15356, 10.5537);
  path.line_to(4.85357, 10.8537);
  path.cubic_to(3.66995, 12.0373, 3.66812, 13.9552, 4.84808, 15.1411);
  path.cubic_to(4.84992, 15.1428, 4.85174, 15.1446, 4.85355, 15.1464);
  path.cubic_to(4.85537, 15.1483, 4.85717, 15.1501, 4.85896, 15.1519);
  path.close();
  path.finish()
}

// Fluent System Icons' `cursor_20_filled` (MIT).
fn arrow() -> Option<Path> {
  let mut path = PathBuilder::new();
  path.move_to(6.63564, 2.28655);
  path.cubic_to(5.98325, 1.74939, 5.0, 2.21347, 5.0, 3.05854);
  path.line_to(5.0, 17.0574);
  path.cubic_to(5.0, 17.9835, 6.15025, 18.412, 6.75622, 17.7117);
  path.line_to(10.2799, 13.6392);
  path.cubic_to(10.5648, 13.3099, 10.9788, 13.1207, 11.4142, 13.1207);
  path.line_to(17.0061, 13.1207);
  path.cubic_to(17.9444, 13.1207, 18.3661, 11.9451, 17.6418, 11.3487);
  path.close();
  path.finish()
}

// The arrow with its point on `point`: a soft shadow, a round white edge, then its colour.
fn draw_arrow(pixels: &mut Pixmap, point: [f32; 2], rgb: u32, scale: f32) {
  let Some(arrow) = arrow() else {
    return;
  };
  let size = ARROW * scale;
  let placed = Transform::from_scale(size, size)
    .post_translate(point[0] - ARROW_POINT[0] * size, point[1] - ARROW_POINT[1] * size);
  // A stroke's width is in the icon's units, which the transform enlarges with the path.
  let width = |pixels: f32| pixels / ARROW;
  for spread in [3.0, 2.0, 1.0] {
    let shadow = paint(0x000000, 14);
    let below = placed.post_translate(0.0, scale);
    stroke(pixels, &arrow, shadow, width(OUTLINE + 2.0 * spread), below);
  }
  stroke(pixels, &arrow, paint(WHITE, 255), width(OUTLINE), placed);
  pixels.fill_path(&arrow, &paint(rgb, 255), FillRule::Winding, placed, None);
}

fn paint(rgb: u32, alpha: u8) -> Paint<'static> {
  let [_, red, green, blue] = rgb.to_be_bytes();
  let mut paint = Paint::default();
  paint.set_color(Color::from_rgba8(red, green, blue, alpha));
  paint.anti_alias = true;
  paint
}

fn stroke(pixels: &mut Pixmap, path: &Path, paint: Paint, width: f32, placed: Transform) {
  let stroke = Stroke {
    width,
    line_join: LineJoin::Round,
    ..Stroke::default()
  };
  pixels.stroke_path(path, &paint, &stroke, placed, None);
}

// A box with its corners rounded by `radius`.
fn fill_box(pixels: &mut Pixmap, rect: [i32; 4], radius: i32, paint: Paint) -> Option<()> {
  let [left, top, width, height] = rect.map(|length| length as f32);
  let (right, bottom, radius) = (left + width, top + height, radius as f32);
  // How far a cubic's handles reach to follow a quarter of a circle.
  let reach = radius * 0.552_284_8;
  let mut path = PathBuilder::new();
  path.move_to(left + radius, top);
  path.line_to(right - radius, top);
  path.cubic_to(right - radius + reach, top, right, top + radius - reach, right, top + radius);
  path.line_to(right, bottom - radius);
  path.cubic_to(right, bottom - radius + reach, right - radius + reach, bottom, right - radius, bottom);
  path.line_to(left + radius, bottom);
  path.cubic_to(left + radius - reach, bottom, left, bottom - radius + reach, left, bottom - radius);
  path.line_to(left, top + radius);
  path.cubic_to(left, top + radius - reach, left + radius - reach, top, left + radius, top);
  path.close();
  pixels.fill_path(&path.finish()?, &paint, FillRule::Winding, Transform::identity(), None);
  Some(())
}

fn write(pixels: &mut Pixmap, ink: &Ink, rgb: u32, [left, top]: [i32; 2]) {
  // Words with nothing inked have no width, and no picture.
  let Some(mut line) = Pixmap::new(ink.width, ink.height) else {
    return;
  };
  let [_, red, green, blue] = rgb.to_be_bytes();
  for (pixel, &cover) in line.pixels_mut().iter_mut().zip(&ink.cover) {
    *pixel = ColorU8::from_rgba(red, green, blue, cover).premultiply();
  }
  pixels.draw_pixmap(left, top, line.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}
