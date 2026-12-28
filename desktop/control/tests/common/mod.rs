use jake_control::draw::{Face, Ink, Letters};

// Every letter a solid block, so the ink's own edges are where the letters begin and end.
pub struct Blocks;

impl Letters for Blocks {
  fn line(&self, words: &str, face: Face, most: i32) -> Option<Ink> {
    let width = (words.chars().count() as i32 * face.size / 2).min(most) as u32;
    let height = face.size as u32;
    Some(Ink {
      width,
      height,
      cover: vec![255; (width * height) as usize],
    })
  }
}
