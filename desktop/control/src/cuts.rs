// The controllers the person cut off, kept in a file so a cut outlives the app. Only the app's own screen code
// lifts one: no request reaches `allow` or `allow_all`.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use tokio::sync::watch;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct Kept {
  all: bool,
  // Each cut controller's key, with the name it is shown by.
  cut: BTreeMap<String, String>,
}

impl Kept {
  fn holds(&self, key: &str) -> bool {
    self.all || self.cut.contains_key(key)
  }
}

/// The file's name in the folder the app and the engine share.
pub const FILE: &str = "cuts.json";

fn everybody() -> Kept {
  Kept {
    all: true,
    ..Kept::default()
  }
}

// None where no file stands.
fn read(path: &Path) -> Result<Option<Kept>, String> {
  match std::fs::read(path) {
    Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|error| error.to_string()),
    Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
    Err(error) => Err(error.to_string()),
  }
}

// Copied and then removed: the two folders may stand on different volumes.
fn move_over(old: &Path, new: &Path) -> std::io::Result<()> {
  if new.try_exists()? || !old.try_exists()? {
    return Ok(());
  }
  if let Some(dir) = new.parent() {
    std::fs::create_dir_all(dir)?;
  }
  let part = new.with_extension("json.part");
  std::fs::copy(old, &part)?;
  std::fs::rename(&part, new)?;
  // One that stays is never read again while the new file stands.
  let _ = std::fs::remove_file(old);
  Ok(())
}

pub struct Cuts {
  path: PathBuf,
  kept: watch::Sender<Kept>,
  writing: Mutex<()>,
}

impl Cuts {
  /// The cuts kept at `path`. A file that is there and cannot be read cuts everybody, and the reason is
  /// answered beside.
  pub fn load(path: PathBuf) -> (Self, Option<String>) {
    match read(&path) {
      Ok(kept) => (Self::holding(path, kept.unwrap_or_default()), None),
      Err(reason) => (Self::holding(path, everybody()), Some(reason)),
    }
  }

  /// The cuts kept at `path`, a file an earlier build kept at `old` moved there first where none stands at
  /// `path`. One that cannot be moved cuts everybody.
  pub fn load_moved(path: PathBuf, old: &Path) -> (Self, Option<String>) {
    match move_over(old, &path) {
      Ok(()) => Self::load(path),
      Err(error) => (Self::holding(path, everybody()), Some(error.to_string())),
    }
  }

  /// The app's cuts: on Windows in the folder it shares with the engine, taking over the file at `old`, and
  /// elsewhere at `old`.
  pub fn load_app(old: PathBuf) -> (Self, Option<String>) {
    #[cfg(windows)]
    return match crate::windows::shared_folder() {
      Ok(folder) => Self::load_moved(folder.join(FILE), &old),
      Err(error) => (Self::holding(old, everybody()), Some(error.to_string())),
    };
    #[cfg(not(windows))]
    Self::load(old)
  }

  fn holding(path: PathBuf, kept: Kept) -> Self {
    Self {
      path,
      kept: watch::Sender::new(kept),
      writing: Mutex::new(()),
    }
  }

  /// Read the file again, once another program that wrote it has left. One that does not read cuts everybody,
  /// and the reason is answered.
  pub fn reload(&self) -> Option<String> {
    let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
    match read(&self.path) {
      Ok(Some(kept)) => {
        self.kept.send_replace(kept);
        None
      }
      Ok(None) => None,
      Err(reason) => {
        self.kept.send_replace(everybody());
        Some(reason)
      }
    }
  }

  pub fn is_cut(&self, key: &str) -> bool {
    self.kept.borrow().holds(key)
  }

  /// Whether everybody is cut off.
  pub fn all(&self) -> bool {
    self.kept.borrow().all
  }

  /// The controllers cut one by one, each with its name.
  pub fn named(&self) -> BTreeMap<String, String> {
    self.kept.borrow().cut.clone()
  }

  /// Resolves once the controller is cut.
  pub async fn until_cut(&self, key: &str) {
    if self.kept.subscribe().wait_for(|kept| kept.holds(key)).await.is_err() {
      std::future::pending::<()>().await;
    }
  }

  /// Cut the controller off. The cut holds at once, also where it cannot be written.
  pub fn cut(&self, key: &str, label: &str) -> std::io::Result<()> {
    self.tighten(|kept| {
      kept.cut.insert(key.to_owned(), label.to_owned());
    })
  }

  pub fn cut_all(&self) -> std::io::Result<()> {
    self.tighten(|kept| kept.all = true)
  }

  /// Let one controller back; it stays cut where that cannot be written.
  pub fn allow(&self, key: &str) -> std::io::Result<()> {
    self.loosen(|kept| {
      kept.cut.remove(key);
    })
  }

  /// Lift the cut of everybody; the controllers cut one by one stay cut.
  pub fn allow_all(&self) -> std::io::Result<()> {
    self.loosen(|kept| kept.all = false)
  }

  fn tighten(&self, change: impl FnOnce(&mut Kept)) -> std::io::Result<()> {
    let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
    self.kept.send_modify(change);
    self.write(&self.kept.borrow().clone())
  }

  fn loosen(&self, change: impl FnOnce(&mut Kept)) -> std::io::Result<()> {
    let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
    let mut next = self.kept.borrow().clone();
    change(&mut next);
    self.write(&next)?;
    self.kept.send_replace(next);
    Ok(())
  }

  // Replaced whole by a rename, so a reader never sees half of it.
  fn write(&self, kept: &Kept) -> std::io::Result<()> {
    if let Some(dir) = self.path.parent() {
      std::fs::create_dir_all(dir)?;
    }
    let part = self.path.with_extension("json.part");
    std::fs::write(&part, serde_json::to_vec(kept)?)?;
    std::fs::rename(&part, &self.path)
  }
}
