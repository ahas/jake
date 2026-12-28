use jake_control::draw::{Face, Ink, Letters, cursor, scaled};

// Every letter a solid block, so the ink's own edges are where the letters begin and end.
struct Blocks;

impl Letters for Blocks {
  fn line(&self, words: &str, face: Face, most: i32) -> Option<Ink> {
    let width = (words.len() as i32 * face.size / 2).min(most) as u32;
    let height = face.size as u32;
    Some(Ink {
      width,
      height,
      cover: vec![255; (width * height) as usize],
    })
  }
}

#[test]
fn the_name_tag_leaves_as_much_room_right_of_the_name_as_left_of_it() {
  for scale in [1.0, 1.25, 1.5] {
    let picture = cursor("Alpha", 0x1967d2, scale, false, &Blocks).expect("the cursor is drawn");
    // Through the middle of the tag, which hangs 24 below the point and is 24 tall.
    let row = (picture.spot[1] + scaled(24, scale) + scaled(12, scale)) as u32;
    let found = |rgb: [u8; 3]| {
      let across: Vec<i32> = (0..picture.pixels.width())
        .filter(|&x| {
          let pixel = picture.pixels.pixel(x, row).expect("a pixel of the picture").demultiply();
          [pixel.red(), pixel.green(), pixel.blue()] == rgb && pixel.alpha() == 255
        })
        .map(|x| x as i32)
        .collect();
      (across[0], across[across.len() - 1])
    };
    let tag = found([0x19, 0x67, 0xd2]);
    let name = found([0xff, 0xff, 0xff]);
    assert_eq!(name.0 - tag.0, scaled(8, scale), "left of the name at {scale}");
    assert_eq!(tag.1 - name.1, scaled(8, scale), "right of the name at {scale}");
  }
}
