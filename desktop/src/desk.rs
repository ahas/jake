// The pairing desk (docs/desktop.md, 「Signing in on the app」): the account the console says is signed in on the
// app's window, and the PC's open pairing, whose code the console approves for that account. A pairing the console
// approved yields the machine, which the desk keeps for the course to serve.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use jake_agent::Log;
use serde_json::json;
use tokio::sync::{Mutex, watch};
use tokio::time::Instant;

use crate::pairing::{Console, Machine, PAIRING_LIFETIME, Pairing, PairingError, Pc};
use crate::status::PairingFailure;
use crate::vault::{NoStore, Vault};

/// How long before its end an open pairing is no longer handed out, so the sign-in carrying its code still finds it
/// open.
const HANDED_BEFORE_END: Duration = Duration::from_secs(60);

/// Who the console says is signed in on the app's window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Told {
  /// The console has said nothing since the app started.
  Unknown,
  SignedOut,
  /// The account of this user id.
  Account(String),
}

impl Told {
  /// Whether the machine approved for `user` serves while this is told: an account serves its own machine alone,
  /// nobody signed in serves none, and before the console says anything the machine kept serves.
  pub fn fits(&self, user: Option<&str>) -> bool {
    match self {
      Self::Unknown => true,
      Self::SignedOut => false,
      Self::Account(account) => user == Some(account.as_str()),
    }
  }

  fn of(account: Option<String>) -> Self {
    account.map_or(Self::SignedOut, Self::Account)
  }
}

/// The pairing open now.
struct Open {
  serial: u64,
  code: String,
  handed_until: Instant,
}

/// What the commands and the course share of the PC's pairing.
pub struct Desk {
  console: Arc<Console>,
  vault: Arc<Vault>,
  pc: Pc,
  log: Log,
  open: Mutex<Option<Open>>,
  serials: AtomicU64,
  told: watch::Sender<Told>,
  /// Each pairing's end the course acts on: none where it changed the machine kept, else why it gave none.
  outcomes: watch::Sender<Option<PairingFailure>>,
}

impl Desk {
  pub fn new(console: Arc<Console>, vault: Arc<Vault>, pc: Pc, log: Log) -> Arc<Self> {
    Arc::new(Self {
      console,
      vault,
      pc,
      log,
      open: Mutex::new(None),
      serials: AtomicU64::new(0),
      told: watch::Sender::new(Told::Unknown),
      outcomes: watch::Sender::new(None),
    })
  }

  /// Who is signed in, as the console last said.
  pub fn told(&self) -> watch::Receiver<Told> {
    self.told.subscribe()
  }

  pub fn outcomes(&self) -> watch::Receiver<Option<PairingFailure>> {
    self.outcomes.subscribe()
  }

  /// Whether a pairing stands open, waiting on the console's approval.
  pub async fn is_open(&self) -> bool {
    self.open.lock().await.is_some()
  }

  /// The code of the PC's open pairing; a pairing is asked where none is open or the one open ends too soon to be
  /// approved. Its read runs apart and keeps the machine it yields.
  pub async fn code(self: &Arc<Self>) -> Result<String, PairingError> {
    let mut open = self.open.lock().await;
    if let Some(open) = open.as_ref()
      && Instant::now() < open.handed_until
    {
      return Ok(open.code.clone());
    }
    let pairing = self.console.open(&self.pc).await.inspect_err(|error| {
      self.log.warn("pairing-not-opened", json!({ "reason": format!("{error:?}") }));
    })?;
    let serial = self.serials.fetch_add(1, Ordering::SeqCst);
    self.log.info("pairing-opened", json!({ "code": pairing.code }));
    *open = Some(Open {
      serial,
      code: pairing.code.clone(),
      handed_until: Instant::now() + PAIRING_LIFETIME.saturating_sub(HANDED_BEFORE_END),
    });
    let code = pairing.code.clone();
    tokio::spawn(self.clone().read(pairing, serial));
    Ok(code)
  }

  /// The console says who is signed in on the app's window, none where nobody is; the course hears it once the
  /// pairing it needs is open. For an account whose machine the app does not keep, the answer is the code the console
  /// approves for it; a pairing that could not be asked is the course's to show.
  pub async fn tell(self: &Arc<Self>, account: Option<String>) -> Option<String> {
    let code = match &account {
      Some(account) if self.kept_user().await.as_deref() != Some(account.as_str()) => {
        match self.code().await {
          Ok(code) => Some(code),
          Err(error) => {
            self.told.send_replace(Told::of(Some(account.clone())));
            self.outcomes.send_replace(Some(failure_of(&error)));
            return None;
          }
        }
      }
      _ => None,
    };
    self.told.send_replace(Told::of(account));
    code
  }

  async fn kept_user(&self) -> Option<String> {
    let vault = self.vault.clone();
    tokio::task::spawn_blocking(move || vault.load())
      .await
      .ok()
      .and_then(Result::ok)
      .flatten()
      .and_then(|machine| machine.user)
  }

  /// Read the pairing to its end. An approved one is kept unless another account is signed in now than the one that
  /// approved it; one approved for nobody's sign-in ends quietly, unless the account signed in still has no machine.
  async fn read(self: Arc<Self>, pairing: Pairing, serial: u64) {
    let read = self.console.wait(&pairing).await;
    {
      let mut open = self.open.lock().await;
      if open.as_ref().is_some_and(|open| open.serial == serial) {
        *open = None;
      }
    }
    let told = self.told.borrow().clone();
    let outcome = match read {
      Ok(machine) if !matches!(&told, Told::Account(_)) || told.fits(machine.user.as_deref()) => {
        self.keep(machine).await
      }
      Ok(machine) => {
        self
          .log
          .info("paired-for-another-account", json!({ "agent": machine.node, "user": machine.user }));
        return;
      }
      Err(PairingError::Gone) => {
        self.log.info("pairing-ended", json!({ "code": pairing.code }));
        let waiting = matches!(&told, Told::Account(_)) && !told.fits(self.kept_user().await.as_deref());
        if !waiting || self.is_open().await {
          return;
        }
        Some(PairingFailure::Gone)
      }
      Err(error) => {
        self.log.warn("pairing-failed", json!({ "reason": format!("{error:?}") }));
        Some(failure_of(&error))
      }
    };
    self.outcomes.send_replace(outcome);
  }

  /// Keep the machine a pairing yielded; why it was not kept, where it was not.
  async fn keep(&self, machine: Machine) -> Option<PairingFailure> {
    self.log.info("paired", json!({ "agent": machine.node, "user": machine.user }));
    let vault = self.vault.clone();
    let kept = tokio::task::spawn_blocking(move || vault.keep(&machine))
      .await
      .unwrap_or_else(|error| Err(NoStore(error.to_string())));
    match kept {
      Ok(()) => None,
      Err(NoStore(reason)) => {
        self.log.warn("credential-not-kept", json!({ "reason": reason }));
        Some(PairingFailure::NotKept)
      }
    }
  }
}

pub fn failure_of(error: &PairingError) -> PairingFailure {
  match error {
    PairingError::Unreachable(_) => PairingFailure::ConsoleUnreachable,
    PairingError::Gone => PairingFailure::Gone,
    PairingError::Invalid(_) => PairingFailure::Invalid,
  }
}

#[cfg(test)]
mod tests {
  use std::sync::Mutex as Plain;

  use axum::Router;
  use axum::extract::State;
  use axum::http::StatusCode;
  use axum::response::{IntoResponse, Json, Response};
  use axum::routing::{get, post};

  use super::*;

  const MAC: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

  /// A console that opens pairings and approves the open one for the account set in `approver`, holding it open while
  /// that names nobody.
  #[derive(Clone, Default)]
  struct StandIn {
    asked: Arc<AtomicU64>,
    approver: Arc<Plain<Option<String>>>,
  }

  impl StandIn {
    async fn desk(&self) -> (Arc<Desk>, Arc<Vault>) {
      let routes = Router::new()
        .route("/api/desktop/pairings", post(open))
        .route("/api/desktop/pairings/{pairing}", get(read))
        .with_state(self.clone());
      let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
      let address = listener.local_addr().unwrap();
      tokio::spawn(async move { axum::serve(listener, routes).await });
      let base = crate::settings::console_url(&format!("http://{address}/")).unwrap();
      let console = Arc::new(Console::with_poll_floor(base, Duration::ZERO));
      let vault = Arc::new(Vault::in_memory());
      let log =
        Log::open(std::env::temp_dir().join(format!("jake-desktop-desk-{}.log", std::process::id())));
      (Desk::new(console, vault.clone(), Pc::default(), log), vault)
    }

    fn approve_for(&self, user: &str) {
      *self.approver.lock().unwrap() = Some(user.to_owned());
    }
  }

  async fn open(State(stand_in): State<StandIn>) -> Json<serde_json::Value> {
    let asked = stand_in.asked.fetch_add(1, Ordering::SeqCst);
    Json(json!({ "pairing": format!("p-{asked}"), "code": format!("CODE-{asked}"), "pollAfterSeconds": 0 }))
  }

  async fn read(State(stand_in): State<StandIn>) -> Response {
    // The read is asked again at once while it waits, so it is held a moment rather than spun.
    tokio::task::yield_now().await;
    match stand_in.approver.lock().unwrap().clone() {
      Some(user) => Json(json!({
        "user": user,
        "node": format!("u{user}"),
        "credential": format!("u{user}.{MAC}"),
        "hubUrl": "wss://hub.example",
      }))
      .into_response(),
      None => StatusCode::ACCEPTED.into_response(),
    }
  }

  fn machine_of(user: &str) -> Machine {
    Machine {
      user: Some(user.to_owned()),
      node: format!("u{user}"),
      credential: format!("u{user}.{MAC}"),
      hub_url: "wss://hub.example".to_owned(),
    }
  }

  #[tokio::test]
  async fn an_account_with_no_machine_kept_is_answered_a_code_and_its_approval_is_kept() {
    let stand_in = StandIn::default();
    let (desk, vault) = stand_in.desk().await;
    let (mut told, mut outcomes) = (desk.told(), desk.outcomes());

    assert_eq!(desk.tell(Some("7".to_owned())).await.as_deref(), Some("CODE-0"));
    assert_eq!(*told.borrow_and_update(), Told::Account("7".to_owned()));
    assert!(desk.is_open().await);
    // The login page's ask while the pairing is open hands out the same code.
    assert_eq!(desk.code().await.unwrap(), "CODE-0");
    assert_eq!(stand_in.asked.load(Ordering::SeqCst), 1);

    stand_in.approve_for("7");
    outcomes.changed().await.unwrap();
    assert_eq!(*outcomes.borrow_and_update(), None);
    assert!(vault.load().unwrap() == Some(machine_of("7")));
    assert!(!desk.is_open().await);

    // Told again, the account's machine is kept, so nothing is asked.
    assert_eq!(desk.tell(Some("7".to_owned())).await, None);
    assert_eq!(stand_in.asked.load(Ordering::SeqCst), 1);
  }

  #[tokio::test]
  async fn nobody_signed_in_is_told_with_no_code_and_another_account_is_paired_afresh() {
    let stand_in = StandIn::default();
    let (desk, vault) = stand_in.desk().await;
    vault.keep(&machine_of("7")).unwrap();
    let mut told = desk.told();

    assert_eq!(desk.tell(None).await, None);
    assert_eq!(*told.borrow_and_update(), Told::SignedOut);
    assert_eq!(stand_in.asked.load(Ordering::SeqCst), 0);

    assert_eq!(desk.tell(Some("8".to_owned())).await.as_deref(), Some("CODE-0"));
    assert_eq!(*told.borrow_and_update(), Told::Account("8".to_owned()));
  }

  #[tokio::test]
  async fn a_pairing_approved_for_another_account_than_the_one_signed_in_is_not_kept() {
    let stand_in = StandIn::default();
    let (desk, vault) = stand_in.desk().await;
    let outcomes = desk.outcomes();

    assert!(desk.tell(Some("8".to_owned())).await.is_some());
    stand_in.approve_for("7");
    // The pairing ends with nothing kept; the next tell opens another.
    while desk.is_open().await {
      tokio::task::yield_now().await;
    }
    assert!(!outcomes.has_changed().unwrap());
    assert!(vault.load().unwrap().is_none());
  }

  #[tokio::test]
  async fn a_console_that_cannot_be_asked_leaves_the_account_told_and_says_why() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    let base = crate::settings::console_url(&format!("http://{address}/")).unwrap();
    let log = Log::open(std::env::temp_dir().join(format!("jake-desktop-desk-{}.log", std::process::id())));
    let desk = Desk::new(Arc::new(Console::new(base)), Arc::new(Vault::in_memory()), Pc::default(), log);
    let (told, outcomes) = (desk.told(), desk.outcomes());

    assert_eq!(desk.tell(Some("7".to_owned())).await, None);
    assert_eq!(*told.borrow(), Told::Account("7".to_owned()));
    assert_eq!(*outcomes.borrow(), Some(PairingFailure::ConsoleUnreachable));
  }

  #[test]
  fn an_account_serves_its_own_machine_and_nobody_signed_in_serves_none() {
    let account = Told::Account("7".to_owned());
    assert!(account.fits(Some("7")));
    assert!(!account.fits(Some("8")));
    assert!(!account.fits(None));
    assert!(!Told::SignedOut.fits(Some("7")));
    assert!(Told::Unknown.fits(Some("7")));
    assert!(Told::Unknown.fits(None));
    assert_eq!(Told::of(None), Told::SignedOut);
    assert_eq!(Told::of(Some("7".to_owned())), account);
  }
}
