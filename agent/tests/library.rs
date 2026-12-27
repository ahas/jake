// The agent's library entry against a stand-in hub, on a runtime of many threads as the desktop app runs it.

use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use jake_agent::{Agent, AgentConfig, Ended, Link, Log, WhenSuperseded};
use jake_protocol::{
  EncodedBytes, Frame, NAME_HELD_REASON, STREAM_CHUNK_BYTES, SUPERSEDED_REASON, decode_bytes, decode_frame,
  machine_held_reason,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _, DuplexStream};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

/// The bound on any one wait; every wait ends on an event long before it.
const BOUND: Duration = Duration::from_secs(10);
const CREDENTIAL: &str = "box.0123abcd";

struct StandInHub {
  listener: TcpListener,
}

impl StandInHub {
  async fn start() -> Self {
    Self {
      listener: TcpListener::bind("127.0.0.1:0").await.unwrap(),
    }
  }

  fn url(&self) -> String {
    format!("ws://{}", self.listener.local_addr().unwrap())
  }

  /// The next agent's socket, with the credential its upgrade presented.
  // The upgrade's callback answers in tungstenite's own error type, whose size is not the test's.
  #[allow(clippy::result_large_err)]
  async fn accept(&self) -> (WebSocketStream<TcpStream>, String) {
    let (tcp, _) = timeout(BOUND, self.listener.accept()).await.expect("the agent dials").unwrap();
    let (presented, read) = oneshot::channel();
    let socket = tokio_tungstenite::accept_hdr_async(tcp, |request: &Request, response: Response| {
      let header = request.headers().get("authorization").map(|value| value.to_str().unwrap().to_owned());
      let _ = presented.send(header.unwrap_or_default());
      Ok(response)
    })
    .await
    .unwrap();
    (socket, read.await.unwrap())
  }

  /// Whether an agent is dialing now; a connection made before the question is already queued.
  async fn dialed_again(&self) -> bool {
    timeout(Duration::ZERO, self.listener.accept()).await.is_ok()
  }
}

async fn hello(socket: &mut WebSocketStream<TcpStream>) -> Frame {
  loop {
    match timeout(BOUND, socket.next()).await.expect("the agent says hello").unwrap().unwrap() {
      Message::Text(text) => return decode_frame(text.as_str(), 1 << 20).unwrap(),
      _ => continue,
    }
  }
}

async fn welcome(socket: &mut WebSocketStream<TcpStream>) {
  let frame = Frame::Welcome {
    hub_version: "stand-in".into(),
  };
  socket.send(Message::Text(frame.encode().into())).await.unwrap();
}

async fn supersede(socket: &mut WebSocketStream<TcpStream>) {
  let close = CloseFrame {
    code: CloseCode::from(4000),
    reason: SUPERSEDED_REASON.into(),
  };
  socket.close(Some(close)).await.unwrap();
}

async fn link_becomes(link: &mut watch::Receiver<Link>, wanted: Link) {
  timeout(BOUND, link.wait_for(|link| *link == wanted))
    .await
    .expect("the link changes")
    .unwrap();
}

fn agent(hub: &StandInHub, test: &str) -> Agent {
  let mut config = AgentConfig::new(hub.url(), CREDENTIAL.into(), "box".into());
  config.redial_base = Duration::from_millis(1);
  config.redial_cap = Duration::from_millis(1);
  let log =
    Log::open(std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("jake-library-{test}.log")));
  Agent::new(config, "0.0.0-test".into(), log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_entry_attaches_under_its_credential_and_stops_when_asked() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "stop");
  let mut link = agent.link();
  let (stop, stopped) = oneshot::channel::<()>();
  let running = tokio::spawn(async move {
    jake_agent::run(&agent, async {
      let _ = stopped.await;
    })
    .await
  });

  let (mut socket, presented) = hub.accept().await;
  assert_eq!(presented, format!("Bearer {CREDENTIAL}"));
  assert!(matches!(hello(&mut socket).await, Frame::Hello { agent, .. } if agent == "box"));
  welcome(&mut socket).await;
  link_becomes(&mut link, Link::Attached).await;

  stop.send(()).unwrap();
  assert_eq!(timeout(BOUND, running).await.unwrap().unwrap(), Ended::Stopped);
  let closed = timeout(BOUND, async {
    while let Some(Ok(message)) = socket.next().await {
      if message.is_close() {
        break;
      }
    }
  });
  closed.await.expect("the socket closes once the agent stops");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_told_to_give_its_name_up_stops_once_superseded() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "give-up").when_superseded(WhenSuperseded::GiveUp);
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut socket, _) = hub.accept().await;
  hello(&mut socket).await;
  welcome(&mut socket).await;
  supersede(&mut socket).await;

  assert_eq!(timeout(BOUND, running).await.unwrap().unwrap(), Ended::Superseded);
  assert!(!hub.dialed_again().await, "an agent that gave its name up dials no more");
}

async fn refuse_as_held(socket: &mut WebSocketStream<TcpStream>) {
  let frame = Frame::Reject {
    reason: NAME_HELD_REASON.into(),
  };
  socket.send(Message::Text(frame.encode().into())).await.unwrap();
  let close = CloseFrame {
    code: CloseCode::from(4009),
    reason: NAME_HELD_REASON.into(),
  };
  socket.close(Some(close)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hello_names_the_instance_the_caller_gave() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "instance").instance("install-a".into());
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut socket, _) = hub.accept().await;
  let said = hello(&mut socket).await;
  assert!(
    matches!(&said, Frame::Hello { instance: Some(instance), .. } if instance == "install-a"),
    "{said:?}"
  );
  running.abort();
}

async fn refuse_for_the_machine(socket: &mut WebSocketStream<TcpStream>, holder: &str) {
  let reason = machine_held_reason(holder);
  let frame = Frame::Reject {
    reason: reason.clone(),
  };
  socket.send(Message::Text(frame.encode().into())).await.unwrap();
  let close = CloseFrame {
    code: CloseCode::from(4009),
    reason: reason.into(),
  };
  socket.close(Some(close)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_hello_names_the_machine_the_caller_gave_and_none_without_one() {
  let hub = StandInHub::start().await;
  let named = agent(&hub, "machine").machine(Some("3f2a9c0d41b7e8f61a2b3c4d5e6f7081".into()));
  let running = tokio::spawn(async move { jake_agent::run(&named, std::future::pending()).await });
  let (mut socket, _) = hub.accept().await;
  let said = hello(&mut socket).await;
  assert!(
    matches!(&said, Frame::Hello { machine: Some(machine), .. } if machine == "3f2a9c0d41b7e8f61a2b3c4d5e6f7081"),
    "{said:?}"
  );
  running.abort();

  let unnamed = agent(&hub, "no-machine");
  let running = tokio::spawn(async move { jake_agent::run(&unnamed, std::future::pending()).await });
  let (mut socket, _) = hub.accept().await;
  assert!(matches!(hello(&mut socket).await, Frame::Hello { machine: None, .. }));
  running.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_told_to_give_up_stops_once_refused_for_a_held_machine_naming_its_holder() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "machine-give-up")
    .machine(Some("m".into()))
    .when_superseded(WhenSuperseded::GiveUp);
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut socket, _) = hub.accept().await;
  hello(&mut socket).await;
  refuse_for_the_machine(&mut socket, "jake-wsl").await;

  assert_eq!(timeout(BOUND, running).await.unwrap().unwrap(), Ended::MachineHeld("jake-wsl".into()));
  assert!(!hub.dialed_again().await, "an agent that gave the machine up dials no more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_installed_agent_refused_for_a_held_machine_dials_again() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "machine-redial").machine(Some("m".into()));
  let mut link = agent.link();
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut first, _) = hub.accept().await;
  hello(&mut first).await;
  refuse_for_the_machine(&mut first, "jake-wsl").await;
  link_becomes(&mut link, Link::Refused(machine_held_reason("jake-wsl"))).await;

  let (mut second, _) = hub.accept().await;
  assert!(matches!(hello(&mut second).await, Frame::Hello { .. }));
  running.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_told_to_give_its_name_up_stops_once_refused_for_a_held_name() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "held-give-up").when_superseded(WhenSuperseded::GiveUp);
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut socket, _) = hub.accept().await;
  hello(&mut socket).await;
  refuse_as_held(&mut socket).await;

  assert_eq!(timeout(BOUND, running).await.unwrap().unwrap(), Ended::Superseded);
  assert!(!hub.dialed_again().await, "an agent that gave its name up dials no more");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_installed_agent_refused_for_a_held_name_dials_again() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "held-redial");
  let mut link = agent.link();
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut first, _) = hub.accept().await;
  hello(&mut first).await;
  refuse_as_held(&mut first).await;
  link_becomes(&mut link, Link::Refused(NAME_HELD_REASON.into())).await;

  let (mut second, _) = hub.accept().await;
  assert!(matches!(hello(&mut second).await, Frame::Hello { .. }));
  running.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_installed_agent_redials_once_superseded() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "redial");
  let mut link = agent.link();
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut first, _) = hub.accept().await;
  hello(&mut first).await;
  welcome(&mut first).await;
  link_becomes(&mut link, Link::Attached).await;
  supersede(&mut first).await;

  let (mut second, _) = hub.accept().await;
  assert!(matches!(hello(&mut second).await, Frame::Hello { .. }));
  running.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hub_that_refuses_the_credential_reads_as_refused() {
  let hub = StandInHub::start().await;
  let agent = agent(&hub, "refused");
  let mut link = agent.link();
  let running = tokio::spawn(async move { jake_agent::run(&agent, std::future::pending()).await });

  let (mut socket, _) = hub.accept().await;
  hello(&mut socket).await;
  let reject = Frame::Reject {
    reason: "unknown agent".into(),
  };
  socket.send(Message::Text(reject.encode().into())).await.unwrap();
  link_becomes(&mut link, Link::Refused("unknown agent".into())).await;
  running.abort();
}

async fn send(socket: &mut WebSocketStream<TcpStream>, frame: Frame) {
  socket.send(Message::Text(frame.encode().into())).await.unwrap();
}

async fn next_frame(socket: &mut WebSocketStream<TcpStream>) -> Frame {
  loop {
    let message = timeout(BOUND, socket.next()).await.expect("the agent answers").unwrap().unwrap();
    if let Message::Text(text) = message {
      match decode_frame(text.as_str(), 1 << 20).unwrap() {
        Frame::Ping { .. } => {}
        frame => return frame,
      }
    }
  }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_served_port_reaches_the_program_and_any_other_is_refused() {
  let hub = StandInHub::start().await;
  let (connections, mut handed) = mpsc::unbounded_channel::<DuplexStream>();
  let mut served = agent(&hub, "served").serves(7575, connections);
  served.config.stream_ports = Vec::new();
  let running = tokio::spawn(async move { jake_agent::run(&served, std::future::pending()).await });
  let (mut socket, _) = hub.accept().await;
  let said = hello(&mut socket).await;
  assert!(
    matches!(&said, Frame::Hello { capabilities, .. } if capabilities.iter().any(|one| one == "stream:7575")),
    "{said:?}"
  );
  welcome(&mut socket).await;

  send(
    &mut socket,
    Frame::StreamOpen {
      id: "other".into(),
      port: 7576,
    },
  )
  .await;
  let refused = next_frame(&mut socket).await;
  assert!(
    matches!(&refused, Frame::Error { code, .. } if code == "port-not-allowed"),
    "{refused:?}"
  );

  send(
    &mut socket,
    Frame::StreamOpen {
      id: "s".into(),
      port: 7575,
    },
  )
  .await;
  assert!(matches!(next_frame(&mut socket).await, Frame::StreamOpened { id } if id == "s"));
  let mut program = timeout(BOUND, handed.recv()).await.unwrap().unwrap();
  send(
    &mut socket,
    Frame::StreamData {
      id: "s".into(),
      seq: 0,
      chunk: EncodedBytes::of(b"ask\n"),
    },
  )
  .await;
  let mut asked = [0; 4];
  timeout(BOUND, program.read_exact(&mut asked)).await.unwrap().unwrap();
  assert_eq!(&asked, b"ask\n");

  // Longer than the pipe holds, and the program's end dropped as soon as it is written.
  let answer = vec![7; STREAM_CHUNK_BYTES * 3];
  let written = answer.clone();
  tokio::spawn(async move { program.write_all(&written).await.unwrap() });
  let mut heard = Vec::new();
  loop {
    match next_frame(&mut socket).await {
      Frame::StreamData { chunk, .. } => {
        let data = decode_bytes(&chunk, 1 << 20).unwrap();
        send(
          &mut socket,
          Frame::StreamAck {
            id: "s".into(),
            bytes: data.len() as u64,
          },
        )
        .await;
        heard.extend(data);
      }
      Frame::StreamClose { .. } => break,
      Frame::StreamAck { .. } => {}
      frame => panic!("{frame:?}"),
    }
  }
  assert_eq!(heard, answer);
  running.abort();
}
