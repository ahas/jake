// Byte streams to and from the machine's own ports, each one connection paced by its window.

use std::collections::HashMap;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use jake_protocol::{EncodedBytes, Frame, ReceiveWindow, STREAM_CHUNK_BYTES, SendWindow, decode_bytes};
use serde_json::json;
use tokio::io::{
  AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, ReadHalf, WriteHalf,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::log::Log;

/// How long the port may take to accept the connection before the open fails.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The ports the program running the agent answers itself, each with where its connections are handed.
pub type Served = HashMap<u16, mpsc::UnboundedSender<DuplexStream>>;

// One stream as the connection holds it. Dropping it ends the stream: the task that owns the
// connection is stopped, which closes the connection.
struct Open {
  task: Option<JoinHandle<()>>,
  inbound: mpsc::UnboundedSender<Vec<u8>>,
  receive: Arc<Mutex<ReceiveWindow>>,
  send: Arc<SendWindow>,
}

impl Open {
  fn new(
    task: JoinHandle<()>,
    inbound: mpsc::UnboundedSender<Vec<u8>>,
    receive: Arc<Mutex<ReceiveWindow>>,
    send: Arc<SendWindow>,
  ) -> Self {
    Self {
      task: Some(task),
      inbound,
      receive,
      send,
    }
  }

  fn is_finished(&self) -> bool {
    self.task.as_ref().is_none_or(JoinHandle::is_finished)
  }

  // End the stream as the hub closed it: the task goes on until it has written every piece already
  // handed to it, then closes the connection. The task is handed back so it can still be stopped.
  fn finish(mut self) -> Option<Task> {
    self.task.take().map(Task)
  }
}

impl Drop for Open {
  fn drop(&mut self) {
    if let Some(task) = self.task.take() {
      self.send.close();
      task.abort();
    }
  }
}

/// A connection accepted on a listened port: the stream id the agent gives it, the listen's id and the socket.
pub struct Accepted {
  id: String,
  listen: String,
  socket: TcpStream,
}

// A task the connection owns, a listen or a stream finishing its writes; dropping it stops the task.
struct Task(JoinHandle<()>);

impl Task {
  // Stop the task and wait until it is gone, so what it held, a listened port above all, is released.
  async fn stop(mut self) {
    self.0.abort();
    let _ = (&mut self.0).await;
  }
}

impl Drop for Task {
  fn drop(&mut self) {
    self.0.abort();
  }
}

/// Every stream open on one connection, and every port listened on for streams back. The connection
/// feeds it the stream frames in order.
pub struct Streams {
  out: mpsc::Sender<Frame>,
  allowed: Vec<u16>,
  served: Served,
  listen_ports: Vec<u16>,
  accepts: mpsc::UnboundedSender<Accepted>,
  max_payload_bytes: usize,
  log: Log,
  open: HashMap<String, Open>,
  // The streams the hub closed whose connections are still being written what the hub sent first.
  closing: Vec<Task>,
  listens: HashMap<String, Task>,
}

impl Streams {
  /// How many streams are open or still writing what the hub sent them; a listened port waiting for a connection
  /// carries nothing.
  pub fn in_flight(&self) -> usize {
    self.open.values().filter(|stream| !stream.is_finished()).count()
      + self.closing.iter().filter(|task| !task.0.is_finished()).count()
  }

  pub fn new(
    out: mpsc::Sender<Frame>,
    allowed: Vec<u16>,
    served: Served,
    listen_ports: Vec<u16>,
    accepts: mpsc::UnboundedSender<Accepted>,
    max_payload_bytes: usize,
    log: Log,
  ) -> Self {
    Self {
      out,
      allowed,
      served,
      listen_ports,
      accepts,
      max_payload_bytes,
      log,
      open: HashMap::new(),
      closing: Vec::new(),
      listens: HashMap::new(),
    }
  }

  /// Listen on `port` at this machine's loopback, if the machine's config lets the agent listen there; each
  /// connection accepted is handed to the connection as a stream back.
  pub async fn listen(&mut self, id: String, port: u16) {
    if !self.listen_ports.contains(&port) {
      let message = format!("port {port} is not among this machine's listen ports");
      return self.refuse(id, "port-not-allowed", message).await;
    }
    // A listen already standing is kept: binding the port again would find it still held by that listen.
    if self.listens.get(&id).is_some_and(|task| !task.0.is_finished()) {
      let _ = self.out.send(Frame::Listening { id }).await;
      return;
    }
    let listener = match TcpListener::bind(("127.0.0.1", port)).await {
      Ok(listener) => listener,
      Err(error) => return self.refuse(id, "bind-failed", format!("127.0.0.1:{port}: {error}")).await,
    };
    let accepts = self.accepts.clone();
    let listen = id.clone();
    let task = tokio::spawn(async move {
      let mut count = 0u64;
      while let Ok((socket, _)) = listener.accept().await {
        count += 1;
        let accepted = Accepted {
          id: format!("{listen}.{count}"),
          listen: listen.clone(),
          socket,
        };
        if accepts.send(accepted).is_err() {
          return;
        }
      }
    });
    self.listens.insert(id.clone(), Task(task));
    self.log.info("listening", json!({ "id": id, "port": port }));
    let _ = self.out.send(Frame::Listening { id }).await;
  }

  /// Stop listening, and release the port before the next frame is read, so a listen asked for at once
  /// after binds it again; streams already accepted go on.
  pub async fn unlisten(&mut self, id: &str) {
    if let Some(task) = self.listens.remove(id) {
      task.stop().await;
    }
  }

  /// A connection accepted on a listened port, told to the hub and carried as a stream like any other.
  pub async fn adopt(&mut self, accepted: Accepted) {
    let Accepted { id, listen, socket } = accepted;
    let frame = Frame::StreamAccept {
      id: id.clone(),
      listen,
    };
    if self.out.send(frame).await.is_err() {
      return;
    }
    let (inbound, inbound_rx) = mpsc::unbounded_channel();
    let receive = Arc::new(Mutex::new(ReceiveWindow::default()));
    let send = Arc::new(SendWindow::default());
    let carrier = Carrier {
      id: id.clone(),
      out: self.out.clone(),
      receive: Arc::clone(&receive),
      send: Arc::clone(&send),
      log: self.log.clone(),
    };
    let _ = socket.set_nodelay(true);
    let task = tokio::spawn(carrier.carry(socket, inbound_rx));
    self.open.insert(id, Open::new(task, inbound, receive, send));
  }

  async fn refuse(&self, id: String, code: &str, message: String) {
    let frame = Frame::Error {
      id,
      code: code.into(),
      message,
    };
    let _ = self.out.send(frame).await;
  }

  /// Open a connection to `port`: one the program serves itself, else one on this machine that the config lets a
  /// stream reach.
  pub async fn open(&mut self, id: String, port: u16) {
    self.open.retain(|_, stream| !stream.is_finished());
    if self.open.contains_key(&id) {
      let message = "a stream with this id is already open".to_owned();
      return self.refuse(id, "duplicate", message).await;
    }
    let served = self.served.get(&port).cloned();
    if served.is_none() && !self.allowed.contains(&port) {
      let message = format!("port {port} is not among this machine's stream ports");
      return self.refuse(id, "port-not-allowed", message).await;
    }
    let (inbound, inbound_rx) = mpsc::unbounded_channel();
    let receive = Arc::new(Mutex::new(ReceiveWindow::default()));
    let send = Arc::new(SendWindow::default());
    let carrier = Carrier {
      id: id.clone(),
      out: self.out.clone(),
      receive: Arc::clone(&receive),
      send: Arc::clone(&send),
      log: self.log.clone(),
    };
    let task = match served {
      Some(served) => tokio::spawn(carrier.hand(port, served, inbound_rx)),
      None => tokio::spawn(carrier.serve(port, inbound_rx)),
    };
    self.open.insert(id, Open::new(task, inbound, receive, send));
  }

  /// One piece of the hub's bytes for a stream's connection.
  pub async fn data(&mut self, id: &str, seq: u64, chunk: &EncodedBytes) {
    let Some(stream) = self.open.get(id) else { return };
    let accepted =
      decode_bytes(chunk, self.max_payload_bytes)
        .map_err(|error| error.message)
        .and_then(|data| {
          let mut receive = stream.receive.lock().unwrap_or_else(PoisonError::into_inner);
          receive.accept(seq, data.len() as u64).map(|()| data)
        });
    match accepted {
      Ok(data) => {
        let _ = stream.inbound.send(data);
      }
      Err(reason) => {
        self.open.remove(id);
        let frame = Frame::StreamClose {
          id: id.to_owned(),
          reason,
        };
        let _ = self.out.send(frame).await;
      }
    }
  }

  /// The hub has handed on `bytes` of a stream; its window reopens by that many.
  pub fn ack(&self, id: &str, bytes: u64) {
    if let Some(stream) = self.open.get(id) {
      stream.send.grant(bytes);
    }
  }

  /// The hub has closed a stream: what it sent before the close is still written to the connection,
  /// which then closes; nothing is answered.
  pub fn close(&mut self, id: &str) {
    self.closing.retain(|task| !task.0.is_finished());
    if let Some(task) = self.open.remove(id).and_then(Open::finish) {
      self.closing.push(task);
    }
  }

  /// Drop every stream and stop every listen, the socket they belonged to being gone.
  pub fn abandon(&mut self) {
    self.open.clear();
    self.closing.clear();
    self.listens.clear();
  }
}

// A local port dialed at the IPv4 loopback first and the IPv6 one after. The name `localhost` gives the IPv6
// address first on Windows, where a port mirrored from WSL answers on IPv4 alone and an IPv6 dial of it never
// ends, so dialing by the name would spend the whole wait on an address nothing answers.
async fn dial(port: u16) -> std::io::Result<TcpStream> {
  match TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await {
    Ok(socket) => Ok(socket),
    Err(refused) => TcpStream::connect((Ipv6Addr::LOCALHOST, port)).await.map_err(|_| refused),
  }
}

// The task that owns one stream's connection and carries its bytes both ways.
struct Carrier {
  id: String,
  out: mpsc::Sender<Frame>,
  receive: Arc<Mutex<ReceiveWindow>>,
  send: Arc<SendWindow>,
  log: Log,
}

impl Carrier {
  async fn serve(self, port: u16, inbound: mpsc::UnboundedReceiver<Vec<u8>>) {
    let socket = match timeout(CONNECT_TIMEOUT, dial(port)).await {
      Ok(Ok(socket)) => socket,
      Ok(Err(error)) => return self.refuse(format!("localhost:{port}: {error}")).await,
      Err(_) => {
        return self.refuse(format!("localhost:{port} did not accept within {CONNECT_TIMEOUT:?}")).await;
      }
    };
    let _ = socket.set_nodelay(true);
    self.opened(port, socket, inbound).await;
  }

  // A served port's connection is a pipe inside this process, one end handed to the program.
  async fn hand(
    self,
    port: u16,
    served: mpsc::UnboundedSender<DuplexStream>,
    inbound: mpsc::UnboundedReceiver<Vec<u8>>,
  ) {
    let (near, far) = tokio::io::duplex(STREAM_CHUNK_BYTES);
    if served.send(far).is_err() {
      return self.refuse(format!("the program serving port {port} is gone")).await;
    }
    self.opened(port, near, inbound).await;
  }

  async fn opened(
    self,
    port: u16,
    connection: impl AsyncRead + AsyncWrite,
    inbound: mpsc::UnboundedReceiver<Vec<u8>>,
  ) {
    if self
      .out
      .send(Frame::StreamOpened {
        id: self.id.clone(),
      })
      .await
      .is_err()
    {
      return;
    }
    self.log.info("stream-opened", json!({ "id": self.id, "port": port }));
    self.carry(connection, inbound).await;
  }

  // The connection's bytes carried both ways until either way ends, then the stream closed.
  async fn carry(self, connection: impl AsyncRead + AsyncWrite, inbound: mpsc::UnboundedReceiver<Vec<u8>>) {
    let (reader, writer) = tokio::io::split(connection);
    // Whichever way ends first ends the stream; the other is dropped with the connection.
    let reason = tokio::select! {
      reason = self.outward(reader) => reason,
      reason = self.inward(writer, inbound) => reason,
    };
    self.log.info("stream-closed", json!({ "id": self.id, "reason": reason }));
    let frame = Frame::StreamClose {
      id: self.id.clone(),
      reason,
    };
    let _ = self.out.send(frame).await;
  }

  async fn refuse(&self, message: String) {
    let frame = Frame::Error {
      id: self.id.clone(),
      code: "connect-failed".into(),
      message,
    };
    let _ = self.out.send(frame).await;
  }

  // The port's bytes to the hub, as fast as the window lets them go.
  async fn outward(&self, mut reader: ReadHalf<impl AsyncRead>) -> String {
    let mut buffer = vec![0; STREAM_CHUNK_BYTES];
    let mut seq = 0;
    loop {
      let read = match reader.read(&mut buffer).await {
        Ok(0) => return "the port closed the connection".into(),
        Ok(read) => read,
        Err(error) => return format!("reading from the port failed: {error}"),
      };
      let mut sent = 0;
      while sent < read {
        let Some(room) = self.send.take(read - sent).await else {
          return "the stream was closed".into();
        };
        let frame = Frame::StreamData {
          id: self.id.clone(),
          seq,
          chunk: EncodedBytes::of(&buffer[sent..sent + room]),
        };
        seq += 1;
        sent += room;
        if self.out.send(frame).await.is_err() {
          return "the hub connection is gone".into();
        }
      }
    }
  }

  // The hub's bytes to the port, each batch acknowledged once written.
  async fn inward(
    &self,
    mut writer: WriteHalf<impl AsyncWrite>,
    mut inbound: mpsc::UnboundedReceiver<Vec<u8>>,
  ) -> String {
    while let Some(data) = inbound.recv().await {
      if let Err(error) = writer.write_all(&data).await {
        return format!("writing to the port failed: {error}");
      }
      let ack = self.receive.lock().unwrap_or_else(PoisonError::into_inner).handed_on(data.len() as u64);
      if let Some(bytes) = ack {
        let frame = Frame::StreamAck {
          id: self.id.clone(),
          bytes,
        };
        if self.out.send(frame).await.is_err() {
          return "the hub connection is gone".into();
        }
      }
    }
    "the stream was closed".into()
  }
}
