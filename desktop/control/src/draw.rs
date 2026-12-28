// The pictures laid over the screen with an alpha for each pixel: a cursor with its name tag, and the borrowing
// notice.

use tiny_skia::{
  Color, ColorU8, FillRule, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform,
};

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
