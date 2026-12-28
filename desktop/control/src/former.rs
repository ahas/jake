// What the program left on a PC under its former names, and how it is taken away.

use std::path::{Path, PathBuf};

const FORMER_ENGINES: [&str; 2] = ["BMO-PC-Control.exe", "bmo-control.exe"];
const FORMER_LINKS: [&str; 2] = ["BMO-PC-Control-Link.exe", "bmo-control-relay.exe"];

/// The folders directly under `root` that hold the former program alone. None where the version in use cannot
/// be read, so that it is never taken for an old one.
pub fn folders(root: &Path) -> Vec<PathBuf> {
  let current = match std::fs::read_to_string(root.join("current.txt")) {
    Ok(version) => version.trim().to_owned(),
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
    Err(_) => return Vec::new(),
  };
  let Ok(entries) = std::fs::read_dir(root) else {
    return Vec::new();
  };
  entries
    .flatten()
    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
    .filter(|entry| {
      let name = entry.file_name();
      let name = name.to_string_lossy();
      !name.eq_ignore_ascii_case(&current) && !name.ends_with(".laying")
    })
    .map(|entry| entry.path())
    .filter(|folder| !folder.join("BMO-Specter.exe").exists())
    .filter(|folder| FORMER_ENGINES.iter().chain(&FORMER_LINKS).any(|name| folder.join(name).exists()))
    .collect()
}

/// Removes each folder, and answers those still there: a running program holds its own file.
pub fn clear(folders: Vec<PathBuf>) -> Vec<PathBuf> {
  folders
    .into_iter()
    .filter(|folder| std::fs::remove_dir_all(folder).is_err() && folder.exists())
    .collect()
}

/// Removes the copies under the link's former names from `folder`.
pub fn beside(folder: &Path) {
  for name in FORMER_LINKS {
    // One that is running stays, and a later start tries again.
    let _ = std::fs::remove_file(folder.join(name));
  }
}
