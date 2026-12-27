// The agent's tunnel: dialing the hub, serving one connection's frames, and redialing without end.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use jake_protocol::{
  Frame, MACHINE_HELD_BY_HEADER, NAME_BUILT_IN_HEADER, NAME_HELD_REASON, RELEASE_CAPABILITY,
  SUPERSEDED_REASON, decode_frame, machine_holder,
};
use serde_json::{Number, json};
use tokio::io::DuplexStream;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{Instant, interval_at, sleep, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::http::{HeaderValue, Uri};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::config::AgentConfig;
use crate::exec::{self, ExecRequest, Limits, RunHandle};
use crate::log::Log;
use crate::platform::Platform;
use crate::stream::{Accepted, Served, Streams};
use crate::transfer::Transfers;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// How many heartbeat windows of silence from the hub mark a connection dead.
const MISSED_HEARTBEAT_LIMIT: u32 = 3;
/// How long a dial may take before it counts as failed.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the uninstaller's leave notice may take in all, dial and answer together; a hub silent past it is
/// given up as not told, so a removal never waits on a hub that does not answer.
const LEAVE_TIMEOUT: Duration = Duration::from_secs(5);
/// How many frames may wait for the socket; a producer past it waits, so memory stays bounded.
const OUTBOUND_FRAMES: usize = 16;
/// How long a closing socket may take to carry its close frame.
const CLOSE_GRACE: Duration = Duration::from_secs(1);
// The attempt counter stops growing here; the delay reached the cap long before.
const MAX_ATTEMPT: u32 = 30;

/// Who this agent is and what it serves with.
#[derive(Clone)]
pub struct Agent {
  pub config: AgentConfig,
  pub version: String,
  pub log: Log,
  // The install the agent runs from, named in its hello; none names no instance.
  instance: Option<String>,
  // The fingerprint of the machine the agent runs on, named in its hello; none names no machine.
  machine: Option<String>,
  when_superseded: WhenSuperseded,
  link: watch::Sender<Link>,
  carrying: watch::Sender<usize>,
  // Whether the hello offers to take the hub's release notices.
  takes_releases: bool,
  released: watch::Sender<Option<String>>,
  served: Served,
}

/// Where the agent's link to the hub stands, as a caller watching it reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
  /// Dialing the hub, or about to dial it again after a connection ended.
  Connecting,
  /// Welcomed by the hub.
  Attached,
  /// The hub turned the credential or the name away, for the reason given.
  Refused(String),
  /// The hub could not be reached, for the reason given.
  Unreachable(String),
}

/// What the agent does once the hub hands its name to a newer connection, or refuses it because another
/// instance holds the name or an agent of another name holds its machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WhenSuperseded {
  /// Dial again, as an installed agent does after a half-dead connection was replaced.
  Redial,
  /// Stop, leaving the name to the connection that holds it.
  GiveUp,
}

/// Why the agent stopped serving the hub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
  /// The caller asked it to stop.
  Stopped,
  /// The hub sent a leave.
  Left,
  /// The hub handed its name to a newer connection, or refused it because another instance holds the name,
  /// and it was told to give the name up.
  Superseded,
  /// The hub refused it because the named agent of another name holds its machine, and it was told to give the
  /// machine up.
  MachineHeld(String),
}

/// How the hub learned of a leave the uninstaller announced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeaveNotice {
  /// The hub welcomed the hello and was sent the leave.
  Sent,
  /// The hub answered the hello with a leave of its own: the name is revoked, and the hub has
  /// recorded the departure already.
  AlreadyRecorded,
}

enum DialError {
  /// The hub answered the upgrade and turned the credential away with this status.
  Refused(u16),
  Failed(String),
}

impl Agent {
  /// An agent that redials when superseded, its link starting as connecting.
  pub fn new(config: AgentConfig, version: String, log: Log) -> Self {
    Self {
      config,
      version,
      log,
      instance: None,
      machine: None,
      when_superseded: WhenSuperseded::Redial,
      link: watch::Sender::new(Link::Connecting),
      carrying: watch::Sender::new(0),
      takes_releases: false,
      released: watch::Sender::new(None),
      served: Served::new(),
    }
  }

  /// The same agent, offering in its hello to take the hub's release notices, which `released` reports
  /// (docs/protocol.md, 「Release notices」).
  pub fn takes_releases(self) -> Self {
    Self {
      takes_releases: true,
      ..self
    }
  }

  /// The same agent, doing this once the hub hands its name to a newer connection.
  pub fn when_superseded(self, when: WhenSuperseded) -> Self {
    Self {
      when_superseded: when,
      ..self
    }
  }

  /// The same agent, naming the install it runs from in its hello (docs/architecture.md, 「Many agents, one
  /// hub」).
  pub fn instance(self, instance: String) -> Self {
    Self {
      instance: Some(instance),
      ..self
    }
  }

  /// The same agent, naming the machine it runs on in its hello by its fingerprint (docs/architecture.md, 「The
  /// machine's fingerprint」); none leaves the hello naming no machine.
  pub fn machine(self, machine: Option<String>) -> Self {
    Self { machine, ..self }
  }

  /// The same agent, answering streams to `port` itself: each is handed to `connections` as a pipe inside this
  /// process, and no TCP port is opened for it.
  pub fn serves(mut self, port: u16, connections: mpsc::UnboundedSender<DuplexStream>) -> Self {
    self.served.insert(port, connections);
    self
  }

  /// A watch on the agent's link, current from the moment it is taken.
  pub fn link(&self) -> watch::Receiver<Link> {
    self.link.subscribe()
  }

  /// A watch on how much work the agent carries for the hub: the commands still running, the transfers under way
  /// and the streams open. It reads 0 while no connection stands.
  pub fn carrying(&self) -> watch::Receiver<usize> {
    self.carrying.subscribe()
  }

  /// A watch on the version the hub's latest release notice named; none until one arrives. It changes on every
  /// notice, the same version again among them, so a caller is woken by each.
  pub fn released(&self) -> watch::Receiver<Option<String>> {
    self.released.subscribe()
  }

  fn capabilities(&self) -> Vec<String> {
    let windows = crate::exec::wsl_powershell().map(|_| "powershell");
    let shells = Platform::HOST
      .shells()
      .iter()
      .copied()
      .chain(windows)
      .map(|shell| format!("exec:{shell}"));
    let configured = &self.config.stream_ports;
    let served = self.served.keys().filter(|port| !configured.contains(port));
    let ports = configured.iter().chain(served).map(|port| format!("stream:{port}"));
    let listens = self.config.listen_ports.iter().map(|port| format!("listen:{port}"));
    let release = self.takes_releases.then(|| RELEASE_CAPABILITY.to_owned());
    shells
      .chain(["transfer".to_owned()])
      .chain(ports)
      .chain(listens)
      .chain(release)
      .collect()
  }

  fn hello(&self) -> Frame {
    Frame::Hello {
      agent: self.config.agent_name.clone(),
      agent_version: self.version.clone(),
      capabilities: self.capabilities(),
      instance: self.instance.clone(),
      machine: self.machine.clone(),
    }
  }

  async fn dial(&self) -> Result<Socket, DialError> {
    let mut request = self
      .config
      .hub_url
      .as_str()
      .into_client_request()
      .map_err(|error| DialError::Failed(error.to_string()))?;
    let credential = HeaderValue::from_str(&format!("Bearer {}", self.config.secret))
      .map_err(|_| DialError::Failed("the shared secret cannot be sent as a header".into()))?;
    request.headers_mut().insert(AUTHORIZATION, credential);
    // A frame carries at most one payload at the cap, grown by a third in base64, plus its envelope.
    let frame_limit = self.config.max_payload_bytes / 3 * 4 + 1024 * 1024;
    let settings = WebSocketConfig::default()
      .max_message_size(Some(frame_limit))
      .max_frame_size(Some(frame_limit));
    let dialing = tokio_tungstenite::connect_async_with_config(request, Some(settings), true);
    match timeout(DIAL_TIMEOUT, dialing).await {
      Ok(Ok((socket, _))) => Ok(socket),
      Ok(Err(WsError::Http(response))) if response.status() == 401 => Err(DialError::Refused(401)),
      Ok(Err(error)) => Err(DialError::Failed(error.to_string())),
      Err(_) => Err(DialError::Failed(format!("no answer within {DIAL_TIMEOUT:?}"))),
    }
  }

  /// Dial and redial for ever, one connection at a time; it returns only when the hub sends a leave,
  /// or supersedes an agent told to give its name up.
  pub(crate) async fn run(&self) -> Ended {
    let stable = self.config.heartbeat * 2;
    let mut attempt: u32 = 0;
    loop {
      match self.dial().await {
        Ok(socket) => {
          let started = Instant::now();
          let session = Session::new(self, socket).run().await;
          if session.leave {
            return Ended::Left;
          }
          let giving_up = self.when_superseded == WhenSuperseded::GiveUp;
          if (session.superseded || session.name_held) && giving_up {
            self.log.warn("name-given-up", json!({ "agent": self.config.agent_name }));
            return Ended::Superseded;
          }
          if let Some(holder) = session.machine_held.filter(|_| giving_up) {
            self
              .log
              .warn("machine-given-up", json!({ "agent": self.config.agent_name, "holder": holder }));
            return Ended::MachineHeld(holder);
          }
          if session.welcomed && started.elapsed() >= stable {
            attempt = 0;
          }
        }
        Err(DialError::Refused(status)) => {
          let reason = "the hub refused the shared secret";
          self.log.warn("rejected", json!({ "status": status, "reason": reason }));
          self.link.send_replace(Link::Refused(format!("{reason} (HTTP {status})")));
        }
        Err(DialError::Failed(error)) => {
          self.log.warn("dial-failed", json!({ "error": error }));
          self.link.send_replace(Link::Unreachable(error));
        }
      }
      let delay = self.backoff(attempt);
      attempt = (attempt + 1).min(MAX_ATTEMPT);
      self
        .log
        .info("redial-scheduled", json!({ "attempt": attempt, "delayMs": delay.as_millis() as u64 }));
      sleep(delay).await;
    }
  }

  fn backoff(&self, attempt: u32) -> Duration {
    backoff(self.config.redial_base, self.config.redial_cap, attempt, rand::random::<f64>())
  }

  /// Ask the hub which attached agent holds this agent's machine, and whether a desktop app's built-in agent is
  /// attached under this agent's name, before an install puts a second agent on it (docs/architecture.md, 「Many
  /// agents, one hub」): a request to the agent address carrying the credential, the machine's fingerprint and the
  /// name, which the hub answers in place of an upgrade.
  pub async fn machine_check(&self) -> Result<MachineAnswer, String> {
    let machine = self.machine.as_deref().ok_or("this machine's fingerprint could not be read")?;
    let address = machine_query(&self.config.hub_url, machine, &self.config.agent_name)?;
    let mut request = address.as_str().into_client_request().map_err(|error| error.to_string())?;
    let credential = HeaderValue::from_str(&format!("Bearer {}", self.config.secret))
      .map_err(|_| "the shared secret cannot be sent as a header".to_owned())?;
    request.headers_mut().insert(AUTHORIZATION, credential);
    match timeout(DIAL_TIMEOUT, tokio_tungstenite::connect_async_with_config(request, None, true)).await {
      Ok(Err(WsError::Http(response))) if response.status() == 200 => {
        let headers = response.headers();
        Ok(MachineAnswer {
          held_by: headers
            .get(MACHINE_HELD_BY_HEADER)
            .and_then(|holder| holder.to_str().ok())
            .map(str::to_owned),
          name_built_in: headers.get(NAME_BUILT_IN_HEADER).is_some_and(|value| value.as_bytes() == b"yes"),
        })
      }
      Ok(Err(WsError::Http(response))) => Err(format!("the hub answered HTTP {}", response.status())),
      Ok(Err(error)) => Err(format!("the hub could not be reached: {error}")),
      Ok(Ok((mut socket, _))) => {
        let _ = timeout(CLOSE_GRACE, socket.close(None)).await;
        Err("the hub does not answer machine queries".to_owned())
      }
      Err(_) => Err(format!("the hub did not answer within {DIAL_TIMEOUT:?}")),
    }
  }

  /// Tell the hub this agent is uninstalled, so it is forgotten rather than counted as disconnected.
  pub async fn announce_leave(&self) -> Result<LeaveNotice, String> {
    timeout(LEAVE_TIMEOUT, self.send_leave_notice())
      .await
      .map_err(|_| format!("the hub did not answer within {LEAVE_TIMEOUT:?}"))?
  }

  async fn send_leave_notice(&self) -> Result<LeaveNotice, String> {
    let socket = self.dial().await.map_err(|error| match error {
      DialError::Refused(status) => format!("the hub refused the shared secret (HTTP {status})"),
      DialError::Failed(error) => format!("the hub could not be reached: {error}"),
    })?;
    let (mut sink, mut stream) = socket.split();
    let send = async |sink: &mut SplitSink<Socket, Message>, frame: Frame| {
      sink.send(Message::Text(frame.encode().into())).await.map_err(|error| error.to_string())
    };
    send(&mut sink, self.hello()).await?;
    let answer = timeout(DIAL_TIMEOUT, async {
      while let Some(Ok(message)) = stream.next().await {
        if let Message::Text(text) = message {
          match decode_frame(text.as_str(), self.config.max_payload_bytes) {
            Ok(Frame::Welcome { .. }) => return Ok(LeaveNotice::Sent),
            Ok(Frame::Leave) => return Ok(LeaveNotice::AlreadyRecorded),
            Ok(Frame::Reject { reason }) => return Err(format!("the hub refused the agent: {reason}")),
            _ => {}
          }
        }
      }
      Err("the hub closed the connection before welcoming it".to_owned())
    });
    let notice = answer.await.map_err(|_| "the hub did not answer the hello".to_owned())??;
    if notice == LeaveNotice::Sent {
      send(&mut sink, Frame::Leave).await?;
    }
    let _ = timeout(CLOSE_GRACE, sink.close()).await;
    let event = match notice {
      LeaveNotice::Sent => "leave-announced",
      LeaveNotice::AlreadyRecorded => "leave-already-recorded",
    };
    self.log.warn(event, json!({ "agent": self.config.agent_name }));
    Ok(notice)
  }
}

// The hub's address asking after `machine` and `name`: its own path, `/` where it names none, and its query with
// the machine's and the name's added.
fn machine_query(hub_url: &str, machine: &str, name: &str) -> Result<String, String> {
  let uri: Uri = hub_url.parse().map_err(|error| format!("{hub_url}: {error}"))?;
  let (scheme, authority) = match (uri.scheme_str(), uri.authority()) {
    (Some(scheme), Some(authority)) => (scheme, authority.as_str()),
    _ => return Err(format!("{hub_url} names no scheme and host")),
  };
  let path = if uri.path().is_empty() { "/" } else { uri.path() };
  let query = uri.query().map_or(String::new(), |query| format!("{query}&"));
  let asked = form_urlencoded::Serializer::new(String::new())
    .append_pair("machine", machine)
    .append_pair("name", name)
    .finish();
  Ok(format!("{scheme}://{authority}{path}?{query}{asked}"))
}

/// The hub's answer to a machine query.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct MachineAnswer {
  /// The installed agent attached from this machine, where one is.
  pub held_by: Option<String>,
  /// Whether a desktop app's built-in agent is attached under the name asked after.
  pub name_built_in: bool,
}

// The one task that writes to the socket, so no handler ever waits on the writer it would block.
fn writer(
  mut sink: SplitSink<Socket, Message>,
  mut frames: mpsc::Receiver<Frame>,
  close: oneshot::Receiver<()>,
) -> JoinHandle<()> {
  tokio::spawn(async move {
    tokio::pin!(close);
    loop {
      tokio::select! {
        frame = frames.recv() => {
          let Some(frame) = frame else { break };
          if sink.send(Message::Text(frame.encode().into())).await.is_err() {
            return;
          }
        }
        _ = &mut close => break,
      }
    }
    let _ = timeout(CLOSE_GRACE, sink.close()).await;
  })
}

struct Outcome {
  welcomed: bool,
  leave: bool,
  superseded: bool,
  // The hub refused the hello because another instance holds the name.
  name_held: bool,
  // The agent of another name the hub refused the hello for, holding the machine.
  machine_held: Option<String>,
}

struct Session<'a> {
  agent: &'a Agent,
  stream: SplitStream<Socket>,
  out: mpsc::Sender<Frame>,
  writer: JoinHandle<()>,
  close: Option<oneshot::Sender<()>>,
  runs: HashMap<String, RunHandle>,
  transfers: Transfers,
  streams: Streams,
  // The connections accepted on the ports the hub asked the agent to listen on, each a stream back.
  accepted: mpsc::UnboundedReceiver<Accepted>,
  welcomed: bool,
  leave: bool,
  superseded: bool,
  name_held: bool,
  machine_held: Option<String>,
  last_inbound: Instant,
}

impl<'a> Session<'a> {
  fn new(agent: &'a Agent, socket: Socket) -> Self {
    let (sink, stream) = socket.split();
    let (out, frames) = mpsc::channel(OUTBOUND_FRAMES);
    let (close, closed) = oneshot::channel();
    let (accepts, accepted) = mpsc::unbounded_channel();
    Self {
      agent,
      stream,
      writer: writer(sink, frames, closed),
      close: Some(close),
      transfers: Transfers::new(
        out.clone(),
        agent.config.max_payload_bytes,
        agent.log.clone(),
        crate::transfer::maps_windows_paths,
      ),
      streams: Streams::new(
        out.clone(),
        agent.config.stream_ports.clone(),
        agent.served.clone(),
        agent.config.listen_ports.clone(),
        accepts,
        agent.config.max_payload_bytes,
        agent.log.clone(),
      ),
      accepted,
      out,
      runs: HashMap::new(),
      welcomed: false,
      leave: false,
      superseded: false,
      name_held: false,
      machine_held: None,
      last_inbound: Instant::now(),
    }
  }

  async fn send(&self, frame: Frame) {
    let _ = self.out.send(frame).await;
  }

  async fn run(mut self) -> Outcome {
    let log = self.agent.log.clone();
    log.info(
      "connecting",
      json!({ "agent": self.agent.config.agent_name, "capabilities": self.agent.capabilities() }),
    );
    self.send(self.agent.hello()).await;
    let beat = self.agent.config.heartbeat;
    let mut heartbeat = interval_at(Instant::now() + beat, beat);
    let reason = loop {
      tokio::select! {
        message = self.stream.next() => match message {
          None => break "socket closed".to_owned(),
          Some(Err(error)) => break format!("socket error: {error}"),
          Some(Ok(Message::Close(frame))) => {
            self.superseded = frame.as_ref().is_some_and(|frame| frame.reason == SUPERSEDED_REASON);
            break match frame {
              Some(frame) => format!("socket closed (code {}: {})", u16::from(frame.code), frame.reason),
              None => "socket closed".to_owned(),
            };
          }
          Some(Ok(Message::Text(text))) => {
            if let Some(reason) = self.receive(text.as_str()).await {
              break reason;
            }
          }
          Some(Ok(_)) => {}
        },
        _ = heartbeat.tick() => {
          if self.last_inbound.elapsed() > beat * MISSED_HEARTBEAT_LIMIT {
            break "no traffic from the hub within the liveness window".to_owned();
          }
          self.send(Frame::Ping { ts: Number::from(epoch_ms()) }).await;
        }
        Some(accepted) = self.accepted.recv() => self.streams.adopt(accepted).await,
        _ = &mut self.writer => break "a send failed: the socket is gone".to_owned(),
      }
      self.report_carrying();
    };
    self.end().await;
    log.info("connection-ended", json!({ "reason": reason, "welcomed": self.welcomed }));
    // A link that was up is down now, and the agent dials again; a refusal stands until it does.
    if self.welcomed {
      self.agent.link.send_replace(Link::Connecting);
    }
    Outcome {
      welcomed: self.welcomed,
      leave: self.leave,
      superseded: self.superseded,
      name_held: self.name_held,
      machine_held: self.machine_held.clone(),
    }
  }

  /// Tell the agent's watchers how much work the connection carries now.
  fn report_carrying(&self) {
    let runs = self.runs.values().filter(|run| !run.finished()).count();
    let carrying = runs + self.transfers.in_flight() + self.streams.in_flight();
    self.agent.carrying.send_if_modified(|now| std::mem::replace(now, carrying) != carrying);
  }

  // Nothing in flight outlives the socket it streamed over: every run's tree is ended, every
  // transfer dropped and every stream's connection closed, and output a run produces afterwards
  // goes nowhere.
  async fn end(&mut self) {
    for (_, run) in self.runs.drain() {
      run.end_now();
    }
    self.transfers.abandon().await;
    self.streams.abandon();
    self.agent.carrying.send_replace(0);
    if let Some(close) = self.close.take() {
      let _ = close.send(());
    }
    if !self.writer.is_finished() {
      let _ = timeout(CLOSE_GRACE * 2, &mut self.writer).await;
    }
    self.writer.abort();
  }

  /// Act on one received text; the reason the connection ends, when it does.
  async fn receive(&mut self, text: &str) -> Option<String> {
    let log = &self.agent.log;
    let frame = match decode_frame(text, self.agent.config.max_payload_bytes) {
      Ok(frame) => frame,
      Err(error) => {
        log.warn("frame-rejected", json!({ "code": error.code, "message": error.message }));
        return None;
      }
    };
    // Any well-formed frame proves the hub alive, which is what lets silence alone end a connection.
    self.last_inbound = Instant::now();
    match frame {
      Frame::Welcome { hub_version } => {
        self.welcomed = true;
        log.info("welcomed", json!({ "hubVersion": hub_version }));
        self.agent.link.send_replace(Link::Attached);
      }
      Frame::Reject { reason } => {
        log.warn("rejected", json!({ "reason": reason }));
        self.name_held = reason == NAME_HELD_REASON;
        self.machine_held = machine_holder(&reason).map(str::to_owned);
        self.agent.link.send_replace(Link::Refused(reason.clone()));
        return Some(format!("hub rejected the connection: {reason}"));
      }
      Frame::Ping { ts } => self.send(Frame::Pong { ts }).await,
      exec @ Frame::Exec { .. } => {
        if let Some(request) = ExecRequest::from_frame(exec) {
          self.exec(request).await;
        }
      }
      // A cancel for a run that already ended reaches nothing.
      Frame::Cancel { id } => {
        if let Some(run) = self.runs.remove(&id) {
          run.cancel();
        }
      }
      Frame::Leave => {
        log.warn("leave-received", json!({}));
        self.leave = true;
        return Some("the hub asked this agent to leave".to_owned());
      }
      // The agent asks nothing of the hub, so an error names a transfer the hub has given up.
      Frame::Error { id, code, message } => {
        log.warn("hub-error", json!({ "id": id, "code": code, "message": message }));
        self.transfers.discard(&id).await;
      }
      Frame::TransferBegin {
        id,
        direction,
        path,
        ..
      } => self.transfers.begin(id, direction, path).await,
      Frame::TransferChunk { id, seq, chunk } => self.transfers.chunk(&id, seq, &chunk).await,
      Frame::TransferEnd {
        id,
        total,
        checksum,
      } => self.transfers.end(&id, total, &checksum).await,
      Frame::StreamOpen { id, port } => self.streams.open(id, port).await,
      Frame::StreamData { id, seq, chunk } => self.streams.data(&id, seq, &chunk).await,
      Frame::StreamAck { id, bytes } => self.streams.ack(&id, bytes),
      Frame::StreamClose { id, .. } => self.streams.close(&id),
      Frame::Listen { id, port } => self.streams.listen(id, port).await,
      Frame::Unlisten { id } => self.streams.unlisten(&id).await,
      Frame::Release { version } => {
        log.info("release-noticed", json!({ "version": version }));
        self.agent.released.send_replace(Some(version));
      }
      // The agent's own kinds, arriving from the hub, are not the agent's to act on.
      Frame::Hello { .. }
      | Frame::Stdout { .. }
      | Frame::Stderr { .. }
      | Frame::Exit { .. }
      | Frame::StreamOpened { .. }
      | Frame::Listening { .. }
      | Frame::StreamAccept { .. }
      | Frame::Pong { .. } => {}
    }
    None
  }

  async fn exec(&mut self, request: ExecRequest) {
    let id = request.id.clone();
    let limits = Limits {
      max_output_bytes: self.agent.config.exec_max_output_bytes,
      timeout: self.agent.config.exec_timeout,
    };
    match exec::start(request, limits, self.out.clone(), self.agent.log.clone()) {
      Ok(run) => {
        self.runs.retain(|_, run| !run.finished());
        self.runs.insert(id, run);
      }
      Err(message) => {
        self
          .send(Frame::Error {
            id,
            code: "spawn-failed".into(),
            message,
          })
          .await
      }
    }
  }
}

// A session dropped mid-flight — the agent told to stop — still ends every tree it started.
impl Drop for Session<'_> {
  fn drop(&mut self) {
    for (_, run) in self.runs.drain() {
      run.end_now();
    }
  }
}

/// Full jitter over an exponential window clamped to the cap, so retries neither fall into lockstep
/// nor drift toward hours apart; `draw` is the jitter, from zero up to one.
pub fn backoff(base: Duration, cap: Duration, attempt: u32, draw: f64) -> Duration {
  base.saturating_mul(2u32.saturating_pow(attempt)).min(cap).mul_f64(draw)
}

fn epoch_ms() -> u64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map_or(0, |since| since.as_millis() as u64)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_machine_query_keeps_the_hubs_path_and_query_and_names_a_path_where_it_has_none() {
    assert_eq!(
      machine_query("ws://127.0.0.1:7000", "m1", "n").unwrap(),
      "ws://127.0.0.1:7000/?machine=m1&name=n"
    );
    assert_eq!(
      machine_query("wss://hub.example/agent", "m1", "n").unwrap(),
      "wss://hub.example/agent?machine=m1&name=n"
    );
    assert_eq!(
      machine_query("wss://hub.example/a?x=1", "m1", "a b&c").unwrap(),
      "wss://hub.example/a?x=1&machine=m1&name=a+b%26c"
    );
    assert!(machine_query("not a url", "m1", "n").is_err());
  }

  #[tokio::test(start_paused = true)]
  async fn a_leave_notice_to_a_hub_that_never_answers_is_given_up_at_its_bound() {
    // A port that takes the connection and never answers the upgrade, as a closed loopback port on some
    // WSL machines hangs instead of refusing.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hub_url = format!("ws://{}", silent.local_addr().unwrap());
    let log = Log::open(std::env::temp_dir().join("jake-leave-notice-test.log"));
    let agent = Agent::new(AgentConfig::new(hub_url, "s".into(), "box".into()), "test".into(), log);
    let started = Instant::now();
    let notice = agent.announce_leave().await;
    assert_eq!(notice, Err(format!("the hub did not answer within {LEAVE_TIMEOUT:?}")));
    assert_eq!(started.elapsed(), LEAVE_TIMEOUT);
  }

  #[test]
  fn the_redial_window_doubles_per_attempt_and_settles_at_the_cap() {
    let (base, cap) = (Duration::from_secs(1), Duration::from_secs(60));
    assert_eq!(backoff(base, cap, 0, 1.0), Duration::from_secs(1));
    assert_eq!(backoff(base, cap, 3, 1.0), Duration::from_secs(8));
    assert_eq!(backoff(base, cap, 30, 1.0), cap);
    assert_eq!(backoff(base, cap, 30, 0.5), Duration::from_secs(30));
    assert_eq!(backoff(base, cap, 2, 0.0), Duration::ZERO);
  }
}
