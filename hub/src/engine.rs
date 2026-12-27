// The control engine this release carries for PCs without the desktop app, as the control API hands it out
// (docs/deploy.md, step 8).

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use sha2::{Digest as _, Sha256};

/// The file of the build that names its version; it is not one of the files handed out.
const VERSION_FILE: &str = "version.txt";

#[derive(Serialize)]
pub struct File {
  pub name: String,
  size: u64,
  sha256: String,
}

#[derive(Serialize)]
pub struct Listed {
  version: String,
  pub files: Vec<File>,
}

pub struct Engine {
  dir: PathBuf,
  // The list of the version last read, so the files are hashed once for it.
  listed: Mutex<Option<Arc<Listed>>>,
}

impl Engine {
  pub fn at(dir: PathBuf) -> Self {
    Self {
      dir,
      listed: Mutex::default(),
    }
  }

  /// What the build holds; none where there is no build.
  pub fn listed(&self) -> io::Result<Option<Arc<Listed>>> {
    let version = match std::fs::read_to_string(self.dir.join(VERSION_FILE)) {
      Ok(version) => version.trim().to_owned(),
      Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
      Err(error) => return Err(error),
    };
    let mut held = self.listed.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(listed) = held.as_ref().filter(|listed| listed.version == version) {
      return Ok(Some(Arc::clone(listed)));
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&self.dir)? {
      let entry = entry?;
      let Ok(name) = entry.file_name().into_string() else {
        continue;
      };
      if name == VERSION_FILE || !entry.file_type()?.is_file() {
        continue;
      }
      let bytes = std::fs::read(entry.path())?;
      let sha256 = Sha256::digest(&bytes).iter().map(|byte| format!("{byte:02x}")).collect();
      files.push(File {
        name,
        size: bytes.len() as u64,
        sha256,
      });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name));
    let listed = Arc::new(Listed { version, files });
    *held = Some(Arc::clone(&listed));
    Ok(Some(listed))
  }

  /// The bytes of a file the list names; none for any other name.
  pub fn file(&self, name: &str) -> io::Result<Option<Vec<u8>>> {
    let named = self.listed()?.is_some_and(|listed| listed.files.iter().any(|file| file.name == name));
    named.then(|| std::fs::read(self.dir.join(name))).transpose()
  }
}
