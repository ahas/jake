// The machine the sign-in on the app's window yielded, held in memory for this run alone.

use std::sync::Mutex;

use keyring::{Entry, Error};
use url::Url;

use crate::pairing::Machine;

/// The service an earlier app kept its machine under in the system's credential store.
const SERVICE: &str = "io.ahas.jake.desktop";

/// The machine approved for the account last signed in on the app, held while the app runs and never written
/// anywhere, so a run ends with nothing left to dial with (docs/desktop.md, 「The credential lives with the run」).
#[derive(Default)]
pub struct Vault {
  machine: Mutex<Option<Machine>>,
}

impl Vault {
  pub fn new() -> Self {
    Self::default()
  }

  /// The machine held, none where none is.
  pub fn load(&self) -> Option<Machine> {
    self.held().clone()
  }

  pub fn keep(&self, machine: &Machine) {
    *self.held() = Some(machine.clone());
  }

  /// Forget the machine held where it is still `machine`, so a pairing that kept another meanwhile stands.
  pub fn forget_if(&self, machine: &Machine) {
    let mut held = self.held();
    if held.as_ref() == Some(machine) {
      *held = None;
    }
  }

  fn held(&self) -> std::sync::MutexGuard<'_, Option<Machine>> {
    self.machine.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
  }
}

/// Delete the machine an earlier app kept in the system's credential store for `console`, so no credential outlives
/// the run that was given it; a store that holds none is left as it is. The reason it could not be deleted, where it
/// could not. It waits on the store, so it is called off the async threads.
pub fn forget_kept(console: &Url) -> Result<(), String> {
  let entry =
    Entry::new(SERVICE, &console.origin().ascii_serialization()).map_err(|error| error.to_string())?;
  match entry.delete_credential() {
    Ok(()) | Err(Error::NoEntry) => Ok(()),
    Err(error) => Err(error.to_string()),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn machine(node: &str) -> Machine {
    Machine {
      user: Some("7".to_owned()),
      node: node.to_owned(),
      credential: format!("{node}.mac"),
      hub_url: "wss://hub.example".to_owned(),
    }
  }

  #[test]
  fn a_machine_is_forgotten_only_while_it_is_the_one_held() {
    let vault = Vault::new();
    vault.keep(&machine("u7"));
    vault.forget_if(&machine("u7-b"));
    assert!(vault.load() == Some(machine("u7")));
    vault.forget_if(&machine("u7"));
    assert!(vault.load().is_none());
  }
}
