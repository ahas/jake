// The controllers the person cut off, kept in a file so a cut outlives the app. Only the app's own screen code
// lifts one: no request reaches `allow` or `allow_all`.

use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::PathBuf;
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

pub struct Cuts {
  path: PathBuf,
  kept: watch::Sender<Kept>,
  writing: Mutex<()>,
}

impl Cuts {
  /// The cuts kept at `path`. A file that is there and cannot be read cuts everybody, and the reason is
  /// answered beside.
  pub fn load(path: PathBuf) -> (Self, Option<String>) {
    let read = match std::fs::read(&path) {
      Ok(bytes) => serde_json::from_slice::<Kept>(&bytes).map_err(|error| error.to_string()),
      Err(error) if error.kind() == ErrorKind::NotFound => Ok(Kept::default()),
      Err(error) => Err(error.to_string()),
    };
    let (kept, unread) = match read {
      Ok(kept) => (kept, None),
      Err(reason) => {
        let all = Kept {
          all: true,
          ..Kept::default()
        };
        (all, Some(reason))
      }
    };
    let cuts = Self {
      path,
      kept: watch::Sender::new(kept),
      writing: Mutex::new(()),
    };
    (cuts, unread)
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
