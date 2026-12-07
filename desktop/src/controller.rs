// The app's course: the credential, pairing, the one-name check, and the supervised agent, in turn.

use std::sync::Arc;

use jake_agent::{Agent, AgentConfig, Ended, Link, Log, WhenSuperseded};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use url::Url;

use crate::link::Invited;
use crate::pairing::{Console, Machine, PairingError};
use crate::pause::serve_unpaused;
use crate::settings::{Switch, Switches};
use crate::status::{AgentState, ConsoleState, PairingFailure, Status};
use crate::supervisor::supervise;
use crate::vault::{NoStore, Vault};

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
  pub log: Log,
  pub window: Arc<W>,
  pub status: watch::Sender<Status>,
  pub quit: watch::Receiver<bool>,
  /// Whether the agent is paused while the session is locked.
  pub paused: watch::Receiver<bool>,
  /// The page's asks to try again: pair again, or look again.
  pub retries: mpsc::Receiver<()>,
  /// The app's settings, whose use of an installed Jake agent decides whether the built-in one serves.
  pub switches: watch::Receiver<Switches>,
  /// How much work the built-in agent carries for the hub, 0 while none runs.
  pub carrying: watch::Sender<usize>,
  /// The app's own instance, which the built-in agent's hello names (docs/desktop.md, 「Pairing」).
  pub instance: String,
  /// This machine's fingerprint, which the built-in agent's hello names; none where it could not be read.
  pub machine: Option<String>,
  /// An invitation a link handed over, which approves the next pairing in place of the person (docs/desktop.md,
  /// 「Opening from a link」).
  pub invitations: watch::Sender<Option<Invited>>,
  /// Where the built-in agent tells the app's updates whether it stands attached and of each release the hub
  /// announces (docs/desktop.md, 「Updating quietly」).
  pub hub_notices: crate::updates::HubNotices,
}

/// How long a quit waits for the built-in agent to close its connection.
const QUIT_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// What the built-in agent's version starts with in its hello, telling it from an installed one.
const AGENT_PREFIX: &str = "desktop-";

/// How long a state another agent holds the built-in one off in stands before the course looks again by itself.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_secs(60);

impl<W: Window> Controller<W> {
  /// Run the course until the app quits; a state that needs the person waits for the page's ask.
  pub async fn run(mut self) {
    let mut quit = self.quit.clone();
    // The console is shown before a pairing can open its approval page, so nothing replaces that page.
    show_console(&self.console, self.window.as_ref(), &self.status, &self.log).await;
    // The state the last pass stopped in, so a look the app takes by itself that finds the same state leaves
    // whatever the window shows, the console the person opened among it.
    let mut last: Option<AgentState> = None;
    loop {
      let held = {
        let course = self.course();
        tokio::pin!(course);
        tokio::select! {
          held = &mut course => held,
          () = quitting(&mut quit) => {
            // A serving agent sees the quit too and closes its connection; a pairing is simply dropped.
            let _ = tokio::time::timeout(QUIT_GRACE, course).await;
            return;
          }
        }
      };
      let by_itself = match held {
        Some(state) => {
          let (waits, by_itself) = (state.waits_on_person(), state.looks_again_by_itself());
          let unchanged = last.as_ref() == Some(&state);
          last = Some(state.clone());
          self.set_agent(state);
          if waits && !unchanged {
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
        retry = self.retries.recv() => if retry.is_none() { return },
        () = again => {}
        () = turned => {}
        () = quitting(&mut quit) => return,
      }
    }
  }

  /// One pass: the state it stopped in for the person to act on, or none once the agent stopped
  /// because the app quits.
  async fn course(&self) -> Option<AgentState> {
    self.set_agent(AgentState::Starting);
    let machine = match self.machine().await {
      Ok(machine) => machine,
      Err(state) => return Some(state),
    };
    let (mut paused, mut quit) = (self.paused.clone(), self.quit.clone());
    let pause = || {
      self.log.info("built-in-agent-paused", json!({ "agent": machine.node }));
      self.set_agent(AgentState::Paused);
    };
    serve_unpaused(|stop| self.held_or_serve(&machine, stop), &mut paused, &mut quit, pause)
      .await
      .flatten()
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
      let serving = self.serve(machine, stopped);
      tokio::pin!(serving);
      tokio::select! {
        ended = &mut serving => return self.ended(machine, ended).await,
        () = until(&mut outer, |stop| *stop) => {
          inner.send_replace(true);
          let ended = serving.await;
          return self.ended(machine, ended).await;
        }
        () = until(&mut switches, |switches| switches.on(Switch::UseInstalledAgent)) => {
          inner.send_replace(true);
          let _ = serving.await;
        }
      }
    }
  }

  /// The state a served agent's end leaves the course in; none once it was stopped.
  async fn ended(&self, machine: &Machine, ended: Ended) -> Option<AgentState> {
    match ended {
      Ended::Stopped => None,
      Ended::Left => {
        self.log.warn("machine-removed", json!({ "agent": machine.node }));
        let vault = self.vault.clone();
        if let Ok(Err(NoStore(reason))) = tokio::task::spawn_blocking(move || vault.forget()).await {
          self.log.warn("credential-not-forgotten", json!({ "reason": reason }));
        }
        Some(AgentState::Removed)
      }
      Ended::Superseded => Some(AgentState::Yielded(machine.node.clone())),
      Ended::MachineHeld(holder) => Some(AgentState::MachineHeld(holder)),
    }
  }

  /// The machine kept in the store, or one a new pairing yields and the store keeps.
  async fn machine(&self) -> Result<Machine, AgentState> {
    let vault = self.vault.clone();
    let kept = tokio::task::spawn_blocking(move || vault.load())
      .await
      .unwrap_or_else(|error| Err(NoStore(error.to_string())));
    match kept {
      Ok(Some(machine)) => return Ok(machine),
      Ok(None) => {}
      Err(NoStore(reason)) => {
        self.log.warn("no-credential-store", json!({ "reason": reason }));
        return Err(AgentState::NoStore(reason));
      }
    }
    let (opened, opening) = watch::channel(None);
    let pairing = self.console.pair(|pairing| {
      self.log.info("pairing-opened", json!({ "code": pairing.code }));
      self.set_agent(AgentState::Pairing {
        code: pairing.code.clone(),
        approve_url: pairing.approve_url.clone(),
      });
      // Holding an invitation, the app approves the pairing itself, and shows the approval page only if the
      // invitation is refused.
      let invited = self.invitations.borrow().as_ref().is_some_and(|invited| invited.fresh().is_some());
      if !invited {
        self.window.open(&pairing.approve_url);
      }
      opened.send_replace(Some((pairing.code.clone(), pairing.approve_url.clone())));
    });
    let paired = tokio::select! {
      paired = pairing => paired,
      never = self.approve_by_invitation(opening) => match never {},
    };
    let machine = match paired {
      Ok(machine) => machine,
      Err(error) => {
        self.log.warn("pairing-failed", json!({ "reason": format!("{error:?}") }));
        return Err(AgentState::PairingFailed(match error {
          PairingError::Unreachable(_) => PairingFailure::ConsoleUnreachable,
          PairingError::Gone => PairingFailure::Gone,
          PairingError::Invalid(_) => PairingFailure::Invalid,
        }));
      }
    };
    self.log.info("paired", json!({ "agent": machine.node }));
    self.set_agent(AgentState::Starting);
    let vault = self.vault.clone();
    let kept = machine.clone();
    let stored = tokio::task::spawn_blocking(move || vault.keep(&kept))
      .await
      .unwrap_or_else(|error| Err(NoStore(error.to_string())));
    show_console(&self.console, self.window.as_ref(), &self.status, &self.log).await;
    match stored {
      Ok(()) => Ok(machine),
      Err(NoStore(reason)) => {
        self.log.warn("credential-not-kept", json!({ "reason": reason }));
        Err(AgentState::PairingFailed(PairingFailure::NotKept))
      }
    }
  }

  /// Approve the pairing once it opens with each fresh invitation handed over while it is open, each used once;
  /// one refused opens the approval page and tells the person the console's reason. It runs until the pairing ends
  /// and drops it.
  async fn approve_by_invitation(
    &self,
    mut opening: watch::Receiver<Option<(String, Url)>>,
  ) -> std::convert::Infallible {
    let mut handed = self.invitations.subscribe();
    let opened = opening.wait_for(Option::is_some).await.ok().and_then(|opened| opened.clone());
    let Some((code, approve_url)) = opened else {
      return std::future::pending().await;
    };
    loop {
      // Taking one tells the watch, and taking none leaves it quiet, so the wait below sees only a new hand-over.
      let mut taken = None;
      self.invitations.send_if_modified(|handed| {
        taken = handed.take();
        taken.is_some()
      });
      let invite = taken.and_then(|invited| invited.fresh().map(str::to_owned));
      if let Some(invite) = invite {
        match self.console.approve(&invite, &code).await {
          Ok(()) => self.log.info("pairing-approved-by-invitation", json!({ "code": code })),
          Err(reason) => {
            self.log.warn("invitation-refused", json!({ "code": code, "reason": reason }));
            self.window.open(&approve_url);
            self.window.tell(format!(
              "초대로 이 기기를 연결하지 못했습니다.\n{reason}\n열린 승인 페이지에서 로그인해 연결해 주세요."
            ));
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
        .takes_releases();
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

/// Resolves once the watch holds what `holds` says; a watch whose sender is gone never changes again.
async fn until<T>(watch: &mut watch::Receiver<T>, holds: impl FnMut(&T) -> bool) {
  if watch.wait_for(holds).await.is_err() {
    std::future::pending::<()>().await;
  }
}

/// Show the console if it answers, the bundled page with the reason if it does not; while a pairing
/// is open, the console's page is its approval page.
pub async fn show_console<W: Window>(
  console: &Console,
  window: &W,
  status: &watch::Sender<Status>,
  log: &Log,
) {
  status.send_modify(|status| status.console = ConsoleState::Checking);
  match console.reachable().await {
    Ok(()) => {
      let page = match &status.borrow().agent {
        AgentState::Pairing { approve_url, .. } => approve_url.clone(),
        _ => console.base().clone(),
      };
      window.open(&page);
      status.send_modify(|status| status.console = ConsoleState::Shown);
    }
    Err(reason) => {
      log.warn("console-unreachable", json!({ "reason": reason }));
      window.open_local();
      status.send_modify(|status| status.console = ConsoleState::Unreachable(reason));
    }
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
