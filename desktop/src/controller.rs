// The app's course: the account signed in on the app's window, the credential its sign-in yields, the one-name
// check, and the supervised agent, in turn.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use jake_agent::{Agent, AgentConfig, Ended, Link, Log, WhenSuperseded};
use serde_json::json;
use tokio::io::DuplexStream;
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::desk::{Desk, Told, failure_of};
use crate::link::Invited;
use crate::pairing::{Console, Machine};
use crate::pause::serve_unpaused;
use crate::settings::{Switch, Switches};
use crate::status::{AgentState, ConsoleState, PairingFailure, Status};
use crate::supervisor::supervise;
use crate::vault::Vault;

/// What the controller asks of the window it does not own.
pub trait Window: Send + Sync + 'static {
  /// Open a page of the console's origin in the main window.
  fn open(&self, url: &Url);
  /// Show the bundled page in the main window.
  fn open_local(&self);
  /// Tell the person something they must read, in a native message box.
  fn tell(&self, message: String);
}

/// Everything the course runs with.
pub struct Controller<W: Window> {
  pub console: Arc<Console>,
  pub vault: Arc<Vault>,
  /// The account signed in on the app's window and the PC's pairing (docs/desktop.md, 「Signing in on the app」).
  pub desk: Arc<Desk>,
  pub log: Log,
  pub window: Arc<W>,
  pub status: watch::Sender<Status>,
  pub quit: watch::Receiver<bool>,
  /// Whether the agent is paused while the session is locked.
  pub paused: watch::Receiver<bool>,
  /// The page's asks to look again.
  pub retries: mpsc::Receiver<()>,
  /// The app's settings, whose use of an installed Jake agent decides whether the built-in one serves.
  pub switches: watch::Receiver<Switches>,
  /// How much work the built-in agent carries for the hub, 0 while none runs.
  pub carrying: watch::Sender<usize>,
  /// Where the built-in agent hands the streams to the PC's controls.
  pub controls: mpsc::UnboundedSender<DuplexStream>,
  /// The app's own instance, which the built-in agent's hello names (docs/desktop.md, 「Pairing」).
  pub instance: String,
  /// This machine's fingerprint, which the built-in agent's hello names; none where it could not be read.
  pub machine: Option<String>,
  /// An invitation a link handed over, which approves the PC's pairing in place of a sign-in (docs/desktop.md,
  /// 「Opening from a link」).
  pub invitations: watch::Sender<Option<Invited>>,
  /// Where the built-in agent tells the app's updates whether it stands attached and of each release the hub
  /// announces (docs/desktop.md, 「Updating quietly」).
  pub hub_notices: crate::updates::HubNotices,
  /// Whether the PC was paired afresh after the hub last refused or removed its machine, with no attach since, so a
  /// credential refused right after its own pairing is not paired again in a loop (docs/desktop.md, 「Signing in on
  /// the app」).
  pub paired_afresh: AtomicBool,
}

/// How long a quit waits for the built-in agent to close its connection.
const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// What the built-in agent's version starts with in its hello, telling it from an installed one.
const AGENT_PREFIX: &str = "desktop-";

/// How long a state another agent holds the built-in one off in stands before the course looks again by itself.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(60);

/// What the course hears of the console while it runs: who is signed in, and how the last pairing ended.
struct Heard {
  told: watch::Receiver<Told>,
  outcomes: watch::Receiver<Option<PairingFailure>>,
  /// Why the last pairing gave the account signed in no machine, until the console names somebody again.
  failure: Option<PairingFailure>,
  /// Whether a pass served a machine since the run's loop last read it.
  served: bool,
}

impl Heard {
  /// Resolves once the console names who is signed in, or a pairing ends.
  async fn news(&mut self) {
    tokio::select! {
      () = changed(&mut self.told) => self.failure = None,
      () = changed(&mut self.outcomes) => self.failure = *self.outcomes.borrow_and_update(),
    }
  }
}

/// How a served machine stopped: the state it stopped in, none once the app quits; or the course goes on, since the
/// account signed in or the machine held changed.
enum Served {
  Held(Option<AgentState>),
  Changed,
}

impl<W: Window> Controller<W> {
  /// Run the course until the app quits; a state that needs the person waits for the page's ask or the console's word.
  pub async fn run(mut self) {
    let mut quit = self.quit.clone();
    // Taken out, so the page's asks are read while the invitations borrow the rest.
    let mut retries = std::mem::replace(&mut self.retries, mpsc::channel(1).1);
    show_console(&self.console, self.window.as_ref(), &self.status, &self.log).await;
    let mut heard = Heard {
      told: self.desk.told(),
      outcomes: self.desk.outcomes(),
      failure: None,
      served: false,
    };
    let invitations = self.approve_by_invitation();
    tokio::pin!(invitations);
    // The kind of state the last pass stopped in, so a look the app takes by itself, or a failure that comes back, finds
    // the same kind and leaves whatever the window shows, the console the person opened among it.
    let mut last = None;
    loop {
      let held = {
        let course = self.course(&mut heard);
        tokio::pin!(course);
        tokio::select! {
          held = &mut course => held,
          never = &mut invitations => match never {},
          () = quitting(&mut quit) => {
            // A serving agent sees the quit too and closes its connection.
            let _ = tokio::time::timeout(QUIT_GRACE, course).await;
            return;
          }
        }
      };
      let by_itself = match held {
        Some(state) => {
          let served = std::mem::take(&mut heard.served);
          let (opens, by_itself) = (opens_local(&mut last, &state, served), state.looks_again_by_itself());
          self.set_agent(state);
          if opens {
            self.window.open_local();
          }
          by_itself
        }
        None => return,
      };
      // A state another agent holds the built-in one off in is looked at again after a while as well, so the
      // built-in agent comes back by itself once that agent is gone (docs/desktop.md, 「One agent per name」).
      let again = async {
        if by_itself {
          tokio::time::sleep(LOOK_AGAIN).await;
        } else {
          std::future::pending::<()>().await;
        }
      };
      let mut switches = self.switches.clone();
      let using_installed = switches.borrow_and_update().on(Switch::UseInstalledAgent);
      let turned =
        until(&mut switches, |switches| switches.on(Switch::UseInstalledAgent) != using_installed);
      tokio::select! {
        retry = retries.recv() => if retry.is_none() { return },
        () = again => {}
        () = turned => {}
        () = heard.news() => {}
        never = &mut invitations => match never {},
        () = quitting(&mut quit) => return,
      }
    }
  }

  /// One pass: the machine held served while it fits the account signed in, the course going on as that account or
  /// the machine held changes; the state it stopped in for the person or the console, or none once the app quits.
  async fn course(&self, heard: &mut Heard) -> Option<AgentState> {
    self.set_agent(AgentState::Starting);
    loop {
      let told = heard.told.borrow_and_update().clone();
      let machine = match self.vault.load() {
        Some(machine) if told.fits(machine.user.as_deref()) => machine,
        _ => {
          return Some(match told {
            Told::Account(_) => heard.failure.map_or(AgentState::Joining, AgentState::PairingFailed),
            Told::Unknown | Told::SignedOut => AgentState::SignedOut,
          });
        }
      };
      heard.served = true;
      match self.serve_while_fitting(&machine, heard).await {
        Served::Held(state) => return state,
        Served::Changed => self.set_agent(AgentState::Starting),
      }
    }
  }

  /// The machine served until it stops of itself, the app quits, the account signed in no longer fits it, or a
  /// pairing holds another machine.
  async fn serve_while_fitting(&self, machine: &Machine, heard: &mut Heard) -> Served {
    let (leave, mut leaving) = watch::channel(false);
    let (mut paused, mut quit) = (self.paused.clone(), self.quit.clone());
    let pause = || {
      self.log.info("built-in-agent-paused", json!({ "agent": machine.node }));
      self.set_agent(AgentState::Paused);
    };
    let serving =
      serve_unpaused(|stop| self.held_or_serve(machine, stop), &mut paused, &mut leaving, pause);
    tokio::pin!(serving);
    let changed = loop {
      tokio::select! {
        held = &mut serving => return Served::Held(held.flatten()),
        () = quitting(&mut quit) => break false,
        () = heard.news() => {
          let fits = heard.told.borrow().fits(machine.user.as_deref());
          let another = heard.failure.is_none() && self.vault.load().as_ref() != Some(machine);
          if !fits || another {
            break true;
          }
        }
      }
    };
    leave.send_replace(true);
    let _ = serving.await;
    if changed {
      self.log.info("built-in-agent-left", json!({ "agent": machine.node }));
      Served::Changed
    } else {
      Served::Held(None)
    }
  }

  /// The machine's agent served until `stop`, or the state it was held off in; none once stopped. While the settings
  /// leave the machine to an installed Jake agent and one is found, the built-in agent stays off; otherwise it serves
  /// beside whatever is installed, and a turn of that setting to the installed agent stops it and looks again
  /// (docs/desktop.md, 「One agent per name」).
  async fn held_or_serve(&self, machine: &Machine, stop: watch::Receiver<bool>) -> Option<AgentState> {
    loop {
      if self.switches.borrow().on(Switch::UseInstalledAgent) {
        let installed = tokio::task::spawn_blocking(jake_agent::installed::installed_agent)
          .await
          .ok()
          .flatten()
          .map(|installed| installed.name);
        if let Some(name) = installed {
          self
            .log
            .info("built-in-agent-held-off", json!({ "agent": machine.node, "installed": name }));
          return Some(AgentState::HeldOff(name));
        }
      }
      let (inner, stopped) = watch::channel(false);
      let (mut outer, mut switches) = (stop.clone(), self.switches.clone());
      let mut link = self.status.subscribe();
      let serving = self.serve(machine, stopped);
      tokio::pin!(serving);
      tokio::select! {
        ended = &mut serving => return self.ended(machine, ended).await,
        () = until(&mut outer, |stop| *stop) => {
          inner.send_replace(true);
          let ended = serving.await;
          return self.ended(machine, ended).await;
        }
        () = self.refused_once(&mut link) => {
          inner.send_replace(true);
          let _ = serving.await;
          self.log.warn("credential-refused", json!({ "agent": machine.node }));
          return Some(self.pair_afresh(machine).await);
        }
        () = until(&mut switches, |switches| switches.on(Switch::UseInstalledAgent)) => {
          inner.send_replace(true);
          let _ = serving.await;
        }
      }
    }
  }

  /// The state a served agent's end leaves the course in; none once it was stopped. A machine the hub removed is
  /// paired afresh once, since the console gives a removed PC a fresh name; removed again before it attached, it
  /// waits on the person.
  async fn ended(&self, machine: &Machine, ended: Ended) -> Option<AgentState> {
    match ended {
      Ended::Stopped => None,
      Ended::Left => {
        self.log.warn("machine-removed", json!({ "agent": machine.node }));
        if !self.paired_afresh.swap(true, Ordering::SeqCst) {
          return Some(self.pair_afresh(machine).await);
        }
        self.vault.forget_if(machine);
        Some(AgentState::Removed)
      }
      Ended::Superseded => Some(AgentState::Yielded(machine.node.clone())),
      Ended::MachineHeld(holder) => Some(AgentState::MachineHeld(holder)),
    }
  }

  /// Resolves once the hub refuses the served credential while the PC was not paired afresh since its last attach;
  /// an attach makes the next refusal pair afresh again.
  async fn refused_once(&self, link: &mut watch::Receiver<Status>) {
    loop {
      changed(link).await;
      if pairs_afresh(&link.borrow_and_update().agent, &self.paired_afresh) {
        return;
      }
    }
  }

  /// Forget the machine the hub turned away and show the console again, whose page tells the app the account signed
  /// in once more and approves the fresh pairing the app answers with that account's session, so the PC attaches
  /// again with no step of the person's (docs/desktop.md, 「Signing in on the app」).
  async fn pair_afresh(&self, machine: &Machine) -> AgentState {
    self.vault.forget_if(machine);
    self.log.info("pairing-afresh", json!({ "agent": machine.node }));
    show_console(&self.console, self.window.as_ref(), &self.status, &self.log).await;
    AgentState::Joining
  }

  /// Approve the PC's pairing with each fresh invitation a link hands over, each used once, for as long as the course
  /// runs (docs/desktop.md, 「Opening from a link」); one refused shows the console and tells the person the console's
  /// reason, the sign-in on the app connecting the PC in its place.
  async fn approve_by_invitation(&self) -> std::convert::Infallible {
    let mut handed = self.invitations.subscribe();
    loop {
      // Taking one tells the watch, and taking none leaves it quiet, so the wait below sees only a new hand-over.
      let mut taken = None;
      self.invitations.send_if_modified(|handed| {
        taken = handed.take();
        taken.is_some()
      });
      let invite = taken.and_then(|invited| invited.fresh().map(str::to_owned));
      if let Some(invite) = invite {
        let approved = match self.desk.code().await {
          Ok(code) => self.console.approve(&invite, &code).await,
          Err(error) => {
            self.log.warn("invitation-not-asked", json!({ "reason": format!("{error:?}") }));
            Err(failure_of(&error).reason().to_owned())
          }
        };
        match approved {
          Ok(()) => self.log.info("pairing-approved-by-invitation", json!({})),
          Err(reason) => {
            self.log.warn("invitation-refused", json!({ "reason": reason }));
            show_console(&self.console, self.window.as_ref(), &self.status, &self.log).await;
            self
              .window
              .tell(format!("초대로 이 PC를 연결하지 못했습니다.\n{reason}\n{}", PairingFailure::AGAIN));
          }
        }
      }
      if handed.changed().await.is_err() {
        return std::future::pending().await;
      }
    }
  }

  /// Run the built-in agent under the machine's credential, supervised, until it ends or `stop` turns
  /// true.
  async fn serve(&self, machine: &Machine, mut stop: watch::Receiver<bool>) -> Ended {
    let (status, log, halt) = (self.status.clone(), self.log.clone(), stop.clone());
    let carrying = self.carrying.clone();
    let hub_notices = self.hub_notices.clone();
    let start = || {
      status.send_modify(|status| status.agent = AgentState::Link(Link::Connecting));
      let config =
        AgentConfig::new(machine.hub_url.clone(), machine.credential.clone(), machine.node.clone());
      let agent = Agent::new(config, format!("{AGENT_PREFIX}{}", crate::VERSION), log.clone())
        .instance(self.instance.clone())
        .machine(self.machine.clone())
        .when_superseded(WhenSuperseded::GiveUp)
        .takes_releases()
        .serves(jake_control::PORT, self.controls.clone());
      let mut released = agent.released();
      let noticed = hub_notices.clone();
      tokio::spawn(async move {
        while released.changed().await.is_ok() {
          noticed.noticed();
        }
      });
      let mut link = agent.link();
      let mut carried = agent.carrying();
      let carrying = carrying.clone();
      // The count goes back to 0 once the agent's watch closes, whichever way its task ended.
      tokio::spawn(async move {
        while carried.changed().await.is_ok() {
          carrying.send_replace(*carried.borrow_and_update());
        }
        carrying.send_replace(0);
      });
      let status = status.clone();
      let attached = hub_notices.clone();
      // The watch's sender goes with the agent, so this ends with the task however the task ends. A
      // link reported once the agent is stopped never covers the state the stop left.
      tokio::spawn(async move {
        while link.changed().await.is_ok() {
          let now = link.borrow_and_update().clone();
          attached.attached(now == Link::Attached);
          status.send_if_modified(|status| {
            let serving = matches!(status.agent, AgentState::Link(_));
            if serving {
              status.agent = AgentState::Link(now);
            }
            serving
          });
        }
        attached.attached(false);
      });
      let mut halt = halt.clone();
      tokio::spawn(async move {
        let stop = async move {
          let _ = halt.wait_for(|halt| *halt).await;
        };
        jake_agent::run(&agent, stop).await
      })
    };
    let restarting = |pause: std::time::Duration, message: String| {
      self
        .log
        .warn("agent-panicked", json!({ "message": message, "restartInMs": pause.as_millis() as u64 }));
      self.status.send_modify(|status| status.agent = AgentState::Restarting(pause));
    };
    supervise(start, &mut stop, restarting).await
  }

  fn set_agent(&self, state: AgentState) {
    self.status.send_modify(|status| status.agent = state);
  }
}

/// Leave the machine to the built-in agent from the state an installed agent held it off in: `turn_off` turns the
/// settings' use of the installed agent off, the installed agent left as it is, and the course looks again, which
/// starts the built-in agent beside it. A setting that cannot be written leaves the state, and the page says why.
/// Asked in any other state, it does nothing.
pub fn use_built_in(
  status: &watch::Sender<Status>,
  retries: &mpsc::Sender<()>,
  log: &Log,
  turn_off: impl FnOnce() -> Result<(), String>,
) {
  let name = match &status.borrow().agent {
    AgentState::HeldOff(name) | AgentState::SwitchFailed { name, .. } => name.clone(),
    _ => return,
  };
  match turn_off() {
    Ok(()) => {
      log.info("built-in-agent-chosen", json!({ "installed": name }));
      let _ = retries.try_send(());
    }
    Err(reason) => {
      log.warn("built-in-agent-not-chosen", json!({ "installed": name, "reason": reason }));
      status.send_modify(|status| status.agent = AgentState::SwitchFailed { name, reason });
    }
  }
}

/// Whether the local page opens by itself over the window for the state a pass stopped in: a state that waits on the
/// person, unless the last pass stopped in one of its kind with no machine served since. A pairing that fails again
/// after the person went back to the console so leaves the console to them, never covering it each time
/// (docs/desktop.md, 「Signing in on the app」); a passing state, starting or joining, leaves the last kind as it is.
fn opens_local(
  last: &mut Option<std::mem::Discriminant<AgentState>>,
  state: &AgentState,
  served: bool,
) -> bool {
  if served {
    *last = None;
  }
  if matches!(state, AgentState::Starting | AgentState::Joining) {
    return false;
  }
  let kind = std::mem::discriminant(state);
  let repeated = last.replace(kind) == Some(kind);
  state.waits_on_person() && !repeated
}

/// Whether the state a serving agent reports asks a fresh pairing: a refusal while the PC was not paired afresh since
/// its last attach, which it then marks as paired afresh. An attach clears the mark.
fn pairs_afresh(state: &AgentState, paired_afresh: &AtomicBool) -> bool {
  match state {
    AgentState::Link(Link::Attached) => {
      paired_afresh.store(false, Ordering::SeqCst);
      false
    }
    AgentState::Link(Link::Refused(_)) => !paired_afresh.swap(true, Ordering::SeqCst),
    _ => false,
  }
}

/// Resolves once the watch holds what `holds` says; a watch whose sender is gone never changes again.
async fn until<T>(watch: &mut watch::Receiver<T>, holds: impl FnMut(&T) -> bool) {
  if watch.wait_for(holds).await.is_err() {
    std::future::pending::<()>().await;
  }
}

/// Show the console if it answers, the bundled page with the reason if it does not.
pub async fn show_console<W: Window>(
  console: &Console,
  window: &W,
  status: &watch::Sender<Status>,
  log: &Log,
) {
  show_page(console, console.base(), window, status, log).await;
}

/// Show the console's page at `page` if the console answers, the bundled page with the reason if it does not.
pub async fn show_page<W: Window>(
  console: &Console,
  page: &Url,
  window: &W,
  status: &watch::Sender<Status>,
  log: &Log,
) {
  status.send_modify(|status| status.console = ConsoleState::Checking);
  match console.reachable().await {
    Ok(()) => {
      window.open(page);
      status.send_modify(|status| status.console = ConsoleState::Shown);
    }
    Err(reason) => {
      log.warn("console-unreachable", json!({ "reason": reason }));
      window.open_local();
      status.send_modify(|status| status.console = ConsoleState::Unreachable(reason));
    }
  }
}

/// Resolves once the watch changes; a watch whose sender is gone never changes again.
async fn changed<T>(watch: &mut watch::Receiver<T>) {
  if watch.changed().await.is_err() {
    std::future::pending::<()>().await;
  }
}

/// Resolves once the app quits, holding no borrow of the watch past that moment.
async fn quitting(quit: &mut watch::Receiver<bool>) {
  let _ = quit.wait_for(|quit| *quit).await;
}

#[cfg(test)]
mod tests {
  use super::*;

  fn log() -> Log {
    Log::open(std::env::temp_dir().join(format!("jake-desktop-switch-{}.log", std::process::id())))
  }

  fn in_state(agent: AgentState) -> watch::Sender<Status> {
    watch::Sender::new(Status {
      console: ConsoleState::Shown,
      agent,
    })
  }

  #[test]
  fn a_refusal_pairs_afresh_once_until_the_fresh_machine_attaches() {
    let paired_afresh = AtomicBool::new(false);
    let refused = AgentState::Link(Link::Refused("401".to_owned()));

    assert!(pairs_afresh(&refused, &paired_afresh));
    assert!(!pairs_afresh(&refused, &paired_afresh));
    assert!(!pairs_afresh(&AgentState::Link(Link::Connecting), &paired_afresh));
    assert!(!pairs_afresh(&AgentState::Link(Link::Attached), &paired_afresh));
    assert!(pairs_afresh(&refused, &paired_afresh));
  }

  #[test]
  fn a_failed_pairing_covers_the_console_once_however_often_it_fails_again() {
    let mut last = None;
    let failed = AgentState::PairingFailed(PairingFailure::Gone);

    assert!(opens_local(&mut last, &failed, false));
    for again in [
      AgentState::Joining,
      failed.clone(),
      AgentState::Starting,
      AgentState::PairingFailed(PairingFailure::ConsoleUnreachable),
    ] {
      assert!(!opens_local(&mut last, &again, false), "{again:?}");
    }
    assert!(!opens_local(&mut last, &AgentState::SignedOut, false));
    assert!(opens_local(&mut last, &failed, false));
    assert!(opens_local(&mut last, &AgentState::Removed, false));
    assert!(!opens_local(&mut last, &AgentState::Removed, false));
  }

  #[test]
  fn a_failure_after_a_machine_was_served_covers_the_console_again() {
    let mut last = None;
    let failed = AgentState::PairingFailed(PairingFailure::Gone);

    assert!(opens_local(&mut last, &failed, false));
    assert!(!opens_local(&mut last, &AgentState::Joining, false));
    assert!(opens_local(&mut last, &failed, true));
  }

  #[test]
  fn choosing_the_built_in_agent_turns_the_setting_off_and_looks_again_leaving_the_install() {
    let status = in_state(AgentState::HeldOff("jake-wsl".to_owned()));
    let (retries, mut retried) = mpsc::channel(1);
    let mut turned = false;
    use_built_in(&status, &retries, &log(), || {
      turned = true;
      Ok(())
    });

    assert!(turned);
    assert!(retried.try_recv().is_ok());
  }

  #[test]
  fn a_setting_that_cannot_be_written_says_why_and_any_other_state_does_nothing() {
    let status = in_state(AgentState::HeldOff("jake-wsl".to_owned()));
    let (retries, mut retried) = mpsc::channel(1);
    use_built_in(&status, &retries, &log(), || Err("the settings file is read-only".to_owned()));

    assert!(retried.try_recv().is_err());
    assert_eq!(
      status.borrow().agent,
      AgentState::SwitchFailed {
        name: "jake-wsl".to_owned(),
        reason: "the settings file is read-only".to_owned(),
      }
    );

    let serving = in_state(AgentState::Link(Link::Attached));
    use_built_in(&serving, &retries, &log(), || panic!("nothing is written"));
    assert!(retried.try_recv().is_err());
    assert_eq!(serving.borrow().agent, AgentState::Link(Link::Attached));
  }
}
