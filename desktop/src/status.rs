// What the app shows of itself: the console's and the built-in agent's states, in the words a person reads.

use std::time::Duration;

use jake_agent::Link;
use serde::Serialize;

/// Where the console stands as the window last tried it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConsoleState {
  Checking,
  Shown,
  Unreachable(String),
}

/// Where the built-in agent stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentState {
  Starting,
  /// The app names no server yet, so nothing runs until the person names one.
  NoServer,
  /// No credential store stands on this machine, for the reason given.
  NoStore(String),
  /// Nobody is signed in on the app's window, so no machine serves until somebody signs in (docs/desktop.md, 「Signing
  /// in on the app」).
  SignedOut,
  /// An account is signed in whose machine the app does not keep yet: the console is approving the PC's pairing for
  /// it.
  Joining,
  /// A pairing gave no machine, for the reason given.
  PairingFailed(PairingFailure),
  Link(Link),
  /// The agent panicked and starts again after this pause.
  Restarting(Duration),
  /// The session is locked and control is not kept while it is, so the agent waits for the unlock.
  Paused,
  /// A Jake agent is installed on the machine and the settings leave the machine to it, so the built-in one stays
  /// off.
  HeldOff(String),
  /// Another desktop app's built-in agent of the name given serves this machine, as the hub's refusal names it, so
  /// this one stays off.
  MachineHeld(String),
  /// The settings could not be turned to the built-in agent, for the reason given, so the installed one serves on.
  SwitchFailed {
    name: String,
    reason: String,
  },
  /// Another connection took this name at the hub, so the built-in agent gave it up.
  Yielded(String),
  /// The hub sent a leave: the machine was removed and its credential forgotten.
  Removed,
}

/// Why a pairing gave no machine, as the person is told it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PairingFailure {
  ConsoleUnreachable,
  Gone,
  Invalid,
  NotKept,
}

impl PairingFailure {
  /// What the person does next, after any failure to connect the PC.
  pub const AGAIN: &str = "다시 로그인하거나 다른 계정으로 로그인하면 다시 연결합니다.";

  /// Why the PC was not connected, as the person reads it.
  pub fn reason(self) -> &'static str {
    match self {
      Self::ConsoleUnreachable => "콘솔에 연결되지 않습니다.",
      Self::Gone => "로그인한 계정으로 연결 요청이 처리되지 않았습니다.",
      Self::Invalid => "콘솔의 응답이 올바르지 않습니다.",
      Self::NotKept => "자격 증명을 저장하지 못했습니다.",
    }
  }
}

/// Everything the app shows of itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
  pub console: ConsoleState,
  pub agent: AgentState,
}

impl Default for Status {
  fn default() -> Self {
    Self {
      console: ConsoleState::Checking,
      agent: AgentState::Starting,
    }
  }
}

/// How a state reads at a glance, which the page colours its mark by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Tone {
  Good,
  Working,
  /// Waiting on the person, with nothing wrong and nothing under way.
  Idle,
  Attention,
}

/// What the page offers to do about the state it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
  /// Sign in on the console again, or with another account, which connects the PC for the account signed in.
  SignIn,
  /// Look again for an installed agent, or a credential store, and start the built-in agent if it may.
  LookAgain,
}

/// The status as the bundled page draws it.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
  pub headline: String,
  pub detail: Vec<String>,
  pub tone: Tone,
  pub action: Option<Action>,
  /// Whether the page offers to stop the installed agent and start the built-in one in its place.
  pub offers_switch: bool,
  pub console_shown: bool,
  pub console_detail: Option<String>,
  /// Whether the page asks for the server's address, which it does while the app names none.
  pub asks_server: bool,
}

impl Status {
  pub fn view(&self) -> View {
    let (headline, detail, tone, action) = self.agent.words();
    let (console_shown, console_detail) = match &self.console {
      ConsoleState::Shown => (true, None),
      ConsoleState::Checking => (false, None),
      ConsoleState::Unreachable(_) => (false, Some("콘솔에 연결되지 않습니다.".to_owned())),
    };
    View {
      headline,
      detail,
      tone,
      action,
      offers_switch: self.agent.offers_switch(),
      console_shown,
      console_detail,
      asks_server: self.agent == AgentState::NoServer,
    }
  }

  /// The tray icon's tooltip.
  pub fn tooltip(&self) -> String {
    format!("BMO · {}", self.agent.words().0)
  }
}

impl AgentState {
  /// Whether the course stopped here for the person to act, which the local page is where they do.
  pub fn waits_on_person(&self) -> bool {
    matches!(
      self,
      Self::NoStore(_)
        | Self::PairingFailed(_)
        | Self::HeldOff(_)
        | Self::MachineHeld(_)
        | Self::SwitchFailed { .. }
        | Self::Yielded(_)
        | Self::Removed
    )
  }

  /// Whether the course looks again by itself after a while as well as on the page's ask: a state another agent
  /// holds the built-in one off in, which ends on its own once that agent is gone.
  pub fn looks_again_by_itself(&self) -> bool {
    matches!(self, Self::MachineHeld(_) | Self::Yielded(_) | Self::SwitchFailed { .. })
  }

  /// Whether the page offers to switch from the installed agent to the built-in one.
  pub fn offers_switch(&self) -> bool {
    matches!(self, Self::HeldOff(_) | Self::SwitchFailed { .. })
  }

  fn words(&self) -> (String, Vec<String>, Tone, Option<Action>) {
    let line = |text: &str| vec![text.to_owned()];
    match self {
      Self::Starting => ("에이전트 준비 중".into(), vec![], Tone::Working, None),
      Self::NoServer => (
        "BMO 서버 연결".into(),
        line("이 앱이 연결할 BMO 서버의 주소를 입력합니다."),
        Tone::Idle,
        None,
      ),
      Self::NoStore(_) => (
        "자격 증명을 저장할 수 없습니다".into(),
        vec![
          "자격 증명 저장소가 없어 내장 에이전트를 켜지 않았습니다.".into(),
          "자격 증명은 파일로 저장하지 않습니다.".into(),
        ],
        Tone::Attention,
        Some(Action::LookAgain),
      ),
      Self::SignedOut => (
        "로그인하면 연결됩니다".into(),
        line("앱에서 로그인하면 이 PC가 그 계정의 기기로 연결됩니다."),
        Tone::Idle,
        Some(Action::SignIn),
      ),
      Self::Joining => ("이 PC를 연결하는 중".into(), vec![], Tone::Working, None),
      Self::PairingFailed(failure) => (
        "이 PC를 연결하지 못했습니다".into(),
        vec![failure.reason().to_owned(), PairingFailure::AGAIN.to_owned()],
        Tone::Attention,
        Some(Action::SignIn),
      ),
      Self::Link(Link::Connecting) => ("허브에 연결하는 중".into(), vec![], Tone::Working, None),
      Self::Link(Link::Attached) => ("허브에 연결됨".into(), vec![], Tone::Good, None),
      Self::Link(Link::Refused(_)) => (
        "허브가 연결을 거부했습니다".into(),
        line("자동으로 다시 시도합니다."),
        Tone::Attention,
        None,
      ),
      Self::Link(Link::Unreachable(_)) => (
        "허브에 연결되지 않습니다".into(),
        line("자동으로 다시 시도합니다."),
        Tone::Attention,
        None,
      ),
      Self::Restarting(pause) => (
        "에이전트를 다시 시작합니다".into(),
        vec![format!("오류로 중지되어 {}초 후 다시 실행합니다.", pause.as_secs().max(1))],
        Tone::Attention,
        None,
      ),
      Self::Paused => (
        "PC 잠금 중 일시 중지".into(),
        line("잠금을 해제하면 다시 연결합니다."),
        Tone::Idle,
        None,
      ),
      Self::HeldOff(name) => (
        "설치된 Jake를 사용합니다".into(),
        vec![
          format!(
            "설정의 '설치된 Jake 사용'이 켜져 있어, 이 PC에 설치된 Jake({name})를 쓰고 내장 에이전트는 켜지 않았습니다."
          ),
          "내장 에이전트를 사용해도 설치된 Jake는 그대로 두고 함께 실행합니다.".into(),
        ],
        Tone::Good,
        Some(Action::LookAgain),
      ),
      Self::MachineHeld(holder) => (
        "다른 Jake가 이 PC를 사용합니다".into(),
        vec![
          format!(
            "이 PC에서 다른 BMO 데스크톱 앱의 내장 에이전트({holder})가 이미 실행 중이라 이 앱의 내장 에이전트는 켜지 않았습니다."
          ),
          "그 앱을 닫으면 1분 안에 이 앱의 내장 에이전트가 켜집니다.".into(),
        ],
        Tone::Idle,
        Some(Action::LookAgain),
      ),
      Self::SwitchFailed { name, reason } => (
        "내장 에이전트로 전환하지 못했습니다".into(),
        vec![format!("설치된 Jake({name})를 계속 사용합니다."), reason.clone()],
        Tone::Attention,
        Some(Action::LookAgain),
      ),
      Self::Yielded(name) => (
        "다른 에이전트가 이 이름을 사용합니다".into(),
        vec![
          format!("같은 이름({name})으로 다른 에이전트가 허브에 연결했습니다."),
          "내장 에이전트는 꺼 두었습니다.".into(),
        ],
        Tone::Attention,
        Some(Action::LookAgain),
      ),
      Self::Removed => (
        "이 PC의 연결이 해제되었습니다".into(),
        vec![
          "허브에서 이 기기를 제거했습니다.".into(),
          "다시 로그인하거나 다른 계정으로 로그인하면 다시 연결합니다.".into(),
        ],
        Tone::Attention,
        Some(Action::SignIn),
      ),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_failed_or_ended_connection_offers_a_sign_in_again_and_no_state_shows_a_code() {
    for state in [
      AgentState::SignedOut,
      AgentState::PairingFailed(PairingFailure::Gone),
      AgentState::PairingFailed(PairingFailure::ConsoleUnreachable),
      AgentState::Removed,
    ] {
      let view = Status {
        console: ConsoleState::Shown,
        agent: state.clone(),
      }
      .view();
      assert_eq!(view.action, Some(Action::SignIn), "{state:?}");
    }
    let shown = serde_json::to_value(Status::default().view()).unwrap();
    assert!(shown.get("code").is_none() && shown.get("title").is_none(), "{shown}");
  }

  #[test]
  fn the_page_asks_for_the_server_while_the_app_names_none() {
    let serverless = Status {
      console: ConsoleState::Checking,
      agent: AgentState::NoServer,
    };
    assert!(serverless.view().asks_server);
    assert!(!Status::default().view().asks_server);
  }

  #[test]
  fn the_states_that_wait_on_the_person_are_those_the_page_offers_to_go_on_from() {
    let waiting = [
      AgentState::NoStore("none".to_owned()),
      AgentState::PairingFailed(PairingFailure::Gone),
      AgentState::HeldOff("jake-wsl".to_owned()),
      AgentState::MachineHeld("jake-wsl".to_owned()),
      AgentState::SwitchFailed {
        name: "agent-a".to_owned(),
        reason: "failed".to_owned(),
      },
      AgentState::Yielded("agent-a".to_owned()),
      AgentState::Removed,
    ];
    let going = [
      AgentState::Starting,
      AgentState::NoServer,
      AgentState::SignedOut,
      AgentState::Joining,
      AgentState::Link(Link::Attached),
      AgentState::Paused,
    ];

    for state in waiting {
      assert!(state.waits_on_person(), "{state:?}");
      assert!(state.words().3.is_some(), "{state:?}");
    }
    for state in going {
      assert!(!state.waits_on_person(), "{state:?}");
    }
  }

  #[test]
  fn only_a_state_another_agent_holds_the_built_in_one_off_in_looks_again_by_itself() {
    let held = [
      AgentState::MachineHeld("jake-wsl".to_owned()),
      AgentState::Yielded("agent-a".to_owned()),
      AgentState::SwitchFailed {
        name: "agent-a".to_owned(),
        reason: "failed".to_owned(),
      },
    ];
    let person = [
      AgentState::NoStore("none".to_owned()),
      AgentState::PairingFailed(PairingFailure::Gone),
      AgentState::Removed,
    ];
    for state in held {
      assert!(state.looks_again_by_itself(), "{state:?}");
    }
    for state in person {
      assert!(!state.looks_again_by_itself(), "{state:?}");
    }
  }

  #[test]
  fn an_installed_agent_in_use_offers_the_switch_and_nothing_else_does() {
    let held = AgentState::HeldOff("jake-wsl".to_owned());
    let failed = AgentState::SwitchFailed {
      name: "agent-a".to_owned(),
      reason: "the settings file ended with 1".to_owned(),
    };
    for state in [&held, &failed] {
      let view = Status {
        console: ConsoleState::Shown,
        agent: state.clone(),
      }
      .view();
      assert!(view.offers_switch, "{state:?}");
      assert_eq!(view.action, Some(Action::LookAgain), "{state:?}");
    }
    assert!(failed.words().1.iter().any(|line| line.contains("ended with 1")));
    assert!(held.words().1.iter().any(|line| line.contains("jake-wsl")));
    assert!(held.words().1.iter().any(|line| line.contains("함께 실행")));
    for state in [
      AgentState::MachineHeld("u2-desk".to_owned()),
      AgentState::Link(Link::Attached),
      AgentState::Yielded("agent-a".to_owned()),
    ] {
      assert!(!state.offers_switch(), "{state:?}");
    }
  }
}
