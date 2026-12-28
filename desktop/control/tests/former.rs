// What is taken away of the program's former names, and what is never touched.

use std::fs;
use std::path::PathBuf;

use jake_control::former::{beside, clear, folders};

#[test]
fn only_what_the_former_program_alone_holds_is_taken_away() {
  let root = std::env::temp_dir().join(format!("jake-former-{}", std::process::id()));
  let lay = |path: &str| {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("a folder")).expect("the folder is made");
    fs::write(path, "x").expect("the file is written");
  };
  lay("old/BMO-PC-Control.exe");
  lay("older/bmo-control-relay.exe");
  lay("new/BMO-Specter.exe");
  lay("new/BMO-Specter-Link.exe");
  lay("new/BMO-PC-Control-Link.exe");
  lay("new/bmo-control-relay.exe");
  lay("next.laying/BMO-PC-Control.exe");
  lay("used/BMO-PC-Control.exe");
  lay("cuts.json");
  fs::write(root.join("current.txt"), "used\n").expect("the version is named");

  assert_eq!(clear(folders(&root)), Vec::<PathBuf>::new());
  assert!(!root.join("old").exists() && !root.join("older").exists());
  for kept in ["new/BMO-PC-Control-Link.exe", "next.laying", "used/BMO-PC-Control.exe", "cuts.json"] {
    assert!(root.join(kept).exists(), "{kept}");
  }

  beside(&root.join("new"));
  assert!(!root.join("new/BMO-PC-Control-Link.exe").exists());
  assert!(!root.join("new/bmo-control-relay.exe").exists());
  assert!(root.join("new/BMO-Specter.exe").exists() && root.join("new/BMO-Specter-Link.exe").exists());

  fs::remove_dir_all(&root).expect("the folder goes");
}
