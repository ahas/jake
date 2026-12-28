// The relay's judgement: each request carried from a caller to whoever holds the PC's pipe, starting the engine
// where nobody does and the person at the screen is the caller's own.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::{
  AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _,
  BufReader,
};
use tokio::net::TcpListener;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{sleep, timeout};

use crate::platform::Refusal;
use crate::wire::{Answer, Code, LIVE_LINE};

/// How long a caller is waited for, to connect and to send a line.
const CALLER_MOST: Duration = Duration::from_secs(60);
/// How long a caller is given to close once its answer is written.
const CLOSE_MOST: Duration = Duration::from_secs(5);
const REQUEST_MOST: u64 = 1024 * 1024;
const TOKEN_MOST: u64 = 256;
/// What a numbered line takes over its request: the number and the space.
const NUMBER_MOST: u64 = 24;
const PIPE: usize = 64 * 1024;
/// How long a leaving engine is given to stop listening before the pipe is opened again.
const LEAVE_MOST: Duration = Duration::from_millis(500);

/// One sign-in to the PC, as far as it decides whether an engine may be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
  /// Whether it is the account the relay runs as.
  pub own: bool,
  pub on_screen: bool,
  /// None where the system does not say.
  pub locked: Option<bool>,
}

/// Whether an engine may be started: the relay's own account is on the screen and not locked.
pub fn may_start(sessions: &[Session]) -> Result<(), Refusal> {
  let refused = |code, message: &str| Err(Refusal::coded(code, message));
  if let Some(own) = sessions.iter().find(|session| session.own && session.on_screen) {
    return match own.locked {
      Some(false) => Ok(()),
      Some(true) => refused(Code::Locked, "The PC is locked."),
      None => refused(Code::EngineNotStarted, "Whether the PC is locked cannot be read."),
    };
  }
  if sessions.iter().any(|session| session.on_screen) {
    return refused(
      Code::OtherPerson,
      "Somebody else than this connection's account is at the PC's screen.",
    );
  }
  if sessions.iter().any(|session| session.own) {
    return refused(Code::Locked, "This connection's account is signed in but not on the PC's screen.");
  }
  refused(Code::SignedOut, "Nobody is signed in to the PC.")
}

/// What the relay reaches on its PC.
pub trait Host: Sync {
  type Link: AsyncRead + AsyncWrite + Send + Unpin;

  /// A connection to whoever holds the pipe, waited for while it is busy; none where nobody does.
  fn open(&self) -> impl Future<Output = Result<Option<Self::Link>, Refusal>> + Send;

  fn sessions(&self) -> Result<Vec<Session>, Refusal>;

  /// Start an engine and connect to it.
  fn start(&self) -> impl Future<Output = Result<Self::Link, Refusal>> + Send;
}

/// The version an engine or a relay is: the name of the folder its program was laid into.
pub fn own_version() -> io::Result<String> {
  let program = std::env::current_exe()?;
  let folder = program.parent().and_then(|folder| folder.file_name());
  folder
    .and_then(|name| name.to_str())
    .map(str::to_owned)
    .ok_or_else(|| io::Error::other("The program stands in no version's folder."))
}

/// The one connection a listening relay takes; none where nobody came in time or its first line is not `token`.
pub async fn admit(
  listener: TcpListener,
  token: &str,
) -> Option<(BufReader<OwnedReadHalf>, OwnedWriteHalf)> {
  let (stream, _) = timeout(CALLER_MOST, listener.accept()).await.ok()?.ok()?;
  drop(listener);
  let (reader, writer) = stream.into_split();
  let mut reader = BufReader::new(reader);
  let first = line(&mut reader, TOKEN_MOST).await?;
  (first.trim_ascii_end() == token.as_bytes()).then_some((reader, writer))
}

/// Carry the caller's one request and its answer, and between them the lines a live call sends each way. A
/// caller that leaves takes its connection to the engine with it, and a connection that breaks under a request
/// sent ends with no answer, since what ran is not known.
pub async fn carry<H: Host>(
  host: &H,
  version: &str,
  mut caller: impl AsyncBufRead + Unpin,
  mut back: impl AsyncWrite + Unpin,
) {
  let Some(request) = line(&mut caller, REQUEST_MOST).await else {
    return;
  };
  let answer = if wants(&request).is_some_and(|wanted| wanted != version) {
    Some(refused(Refusal::coded(
      Code::EngineOutdated,
      "The engine here is another version than asked for; nothing was done.",
    )))
  } else {
    deliver(host, &request, &mut caller, &mut back).await
  };
  let Some(answer) = answer else {
    return;
  };
  if write(&mut back, &answer).await.is_ok() && back.shutdown().await.is_ok() {
    let _ = timeout(CLOSE_MOST, gone(&mut caller)).await;
  }
}

/// Carry many callers' requests over one input and output, after a line saying `@@ready`. A line in is
/// `<number> <line>`: a number's first is its request, and those after go to that call while it runs. The number
/// alone says that caller has left. A line out is `<number> <line>`, of which the last does not start as a live
/// line does, or the number alone where there is no answer. The end of the input is every caller leaving.
pub async fn serve<H: Host + Send + 'static>(
  host: Arc<H>,
  version: &str,
  mut input: impl AsyncBufRead + Unpin,
  mut output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
  write(&mut output, b"@@ready\n").await?;
  let version: Arc<str> = version.into();
  let (told, mut answers) = mpsc::unbounded_channel::<Vec<u8>>();
  let taken = async move {
    // Dropping a caller's senders is that caller leaving.
    let mut staying = HashMap::<u64, Staying>::new();
    loop {
      let mut line = Vec::new();
      let mut bounded = (&mut input).take(NUMBER_MOST + REQUEST_MOST);
      if bounded.read_until(b'\n', &mut line).await.is_err() {
        break;
      }
      let Some((number, request)) = numbered(&line) else {
        break;
      };
      if request.is_empty() {
        staying.remove(&number);
        continue;
      }
      staying.retain(|_, stays| !stays.left.is_closed());
      if let Some(stays) = staying.get(&number) {
        // One that ends as this is sent takes no more of it.
        let _ = stays.lines.send(request.to_vec());
        continue;
      }
      // A live call's line that comes after its call has ended asks for nothing.
      if late(request) {
        continue;
      }
      let (stays, left) = oneshot::channel();
      let (lines, more) = mpsc::unbounded_channel();
      staying.insert(number, Staying { lines, left: stays });
      let (host, version, told) = (Arc::clone(&host), Arc::clone(&version), told.clone());
      let request = request.to_vec();
      tokio::spawn(async move {
        if !carried(&*host, &version, number, request, more, left, &told).await {
          // The receiver stands until every sender is gone.
          let _ = told.send(format!("{number}\n").into_bytes());
        }
      });
    }
  };
  let given = async {
    let mut written = Ok(());
    // A caller that takes no more still has its requests run to their end.
    while let Some(line) = answers.recv().await {
      if written.is_ok() {
        written = write(&mut output, &line).await;
      }
    }
    written
  };
  tokio::join!(taken, given).1
}

// A call under way on a serving relay.
struct Staying {
  lines: mpsc::UnboundedSender<Vec<u8>>,
  left: oneshot::Sender<()>,
}

// One numbered call carried as a caller of its own, over a pipe in memory; whether it was answered.
async fn carried<H: Host>(
  host: &H,
  version: &str,
  number: u64,
  request: Vec<u8>,
  mut more: mpsc::UnboundedReceiver<Vec<u8>>,
  left: oneshot::Receiver<()>,
  told: &mpsc::UnboundedSender<Vec<u8>>,
) -> bool {
  let (near, far) = tokio::io::duplex(PIPE);
  let (reader, writer) = tokio::io::split(far);
  let caller = async move {
    let (from, mut to) = tokio::io::split(near);
    let up = async {
      let mut next = Some(request);
      while let Some(line) = next {
        if to.write_all(&line).await.is_err() {
          break;
        }
        next = more.recv().await;
      }
      // Only `left` says the caller is gone, and the answer may still wait to be read.
      std::future::pending::<()>().await;
    };
    let down = async {
      let mut from = BufReader::new(from);
      loop {
        let mut line = Vec::new();
        if from.read_until(b'\n', &mut line).await.is_err() || !line.ends_with(b"\n") {
          return false;
        }
        let last = !live(&line);
        let _ = told.send([format!("{number} ").into_bytes(), line].concat());
        if last {
          return true;
        }
      }
    };
    tokio::select! {
      biased;
      _ = left => false,
      () = up => false,
      answered = down => answered,
    }
  };
  tokio::join!(caller, carry(host, version, BufReader::new(reader), writer)).0
}

// Whether the line is one of a live call's but its last answer.
fn live(line: &[u8]) -> bool {
  line.starts_with(LIVE_LINE.as_bytes())
}

// Whether the line is one a caller sends while it watches, read by its `live` in any place of the object.
fn late(line: &[u8]) -> bool {
  #[derive(Deserialize)]
  struct Said {
    #[serde(rename = "live")]
    _live: String,
  }
  serde_json::from_slice::<Said>(line).is_ok()
}

// A whole line's number and what follows it; none where it is not one.
fn numbered(line: &[u8]) -> Option<(u64, &[u8])> {
  let whole = line.strip_suffix(b"\n")?;
  let space = whole.iter().position(|byte| *byte == b' ');
  let number = std::str::from_utf8(&whole[..space.unwrap_or(whole.len())]).ok()?.parse().ok()?;
  Some((number, space.map_or(&[][..], |space| &line[space + 1..])))
}

async fn write(to: &mut (impl AsyncWrite + Unpin), line: &[u8]) -> io::Result<()> {
  to.write_all(line).await?;
  to.flush().await
}

// The last answer to the request; the lines before it have gone to `back`.
async fn deliver<H: Host>(
  host: &H,
  request: &[u8],
  caller: &mut (impl AsyncBufRead + Unpin),
  back: &mut (impl AsyncWrite + Unpin),
) -> Option<Vec<u8>> {
  let mut resent = false;
  loop {
    let opened = tokio::select! {
      biased;
      () = closed(caller) => return None,
      opened = host.open() => opened,
    };
    let link = match opened {
      Ok(Some(link)) => Ok(link),
      // A start runs to its end also where the caller leaves, so nothing of it is left behind.
      Ok(None) => match host.sessions().and_then(|sessions| may_start(&sessions)) {
        Ok(()) => host.start().await,
        Err(refusal) => Err(refusal),
      },
      Err(refusal) => Err(refusal),
    };
    let link = match link {
      Ok(link) => link,
      Err(refusal) => return Some(refused(refusal)),
    };
    let (answer, watched) = exchange(link, request, caller, back).await?;
    // Nothing was done: the engine that said so is leaving, and the next one is asked once.
    if resent || watched || !outdated(&answer) {
      return Some(answer);
    }
    resent = true;
    sleep(LEAVE_MOST).await;
  }
}

// The engine's last answer, and whether any live line went to the caller before it.
async fn exchange(
  link: impl AsyncRead + AsyncWrite + Unpin,
  request: &[u8],
  caller: &mut (impl AsyncBufRead + Unpin),
  back: &mut (impl AsyncWrite + Unpin),
) -> Option<(Vec<u8>, bool)> {
  let (from, mut to) = tokio::io::split(link);
  // Resolves where nothing is to be answered: the caller left, or its request did not go.
  let up = async {
    if to.write_all(request).await.is_err() {
      return;
    }
    loop {
      // Only the first line is waited for in a set time: a caller says nothing while the engine waits for it.
      let mut line = Vec::new();
      let read = (&mut *caller).take(REQUEST_MOST).read_until(b'\n', &mut line).await;
      if read.is_err() || !line.ends_with(b"\n") {
        return;
      }
      if to.write_all(&line).await.is_err() {
        // The last answer may still wait to be read.
        std::future::pending::<()>().await;
      }
    }
  };
  let down = async {
    let mut from = BufReader::new(from);
    let mut watched = false;
    loop {
      let mut line = Vec::new();
      from.read_until(b'\n', &mut line).await.ok()?;
      if !line.ends_with(b"\n") {
        return None;
      }
      if !live(&line) {
        return Some((line, watched));
      }
      watched = true;
      write(back, &line).await.ok()?;
    }
  };
  tokio::select! {
    biased;
    () = up => None,
    answer = down => answer,
  }
}

// A whole line within its bound and its time.
async fn line(reader: &mut (impl AsyncBufRead + Unpin), most: u64) -> Option<Vec<u8>> {
  let mut line = Vec::new();
  let mut bounded = reader.take(most);
  let read = timeout(CALLER_MOST, bounded.read_until(b'\n', &mut line)).await;
  (matches!(read, Ok(Ok(_))) && line.ends_with(b"\n")).then_some(line)
}

// Resolves once the caller has closed its side, taking nothing it sent; never while something of it waits.
async fn closed(caller: &mut (impl AsyncBufRead + Unpin)) {
  if caller.fill_buf().await.is_ok_and(|waiting| !waiting.is_empty()) {
    std::future::pending::<()>().await;
  }
}

// Resolves once the caller has closed its side.
async fn gone(caller: &mut (impl AsyncRead + Unpin)) {
  let mut rest = [0; 256];
  while !matches!(caller.read(&mut rest).await, Ok(0) | Err(_)) {}
}

// A request that does not read is the engine's to answer.
fn wants(request: &[u8]) -> Option<String> {
  #[derive(Deserialize)]
  struct Wanted {
    engine: Option<String>,
  }
  serde_json::from_slice::<Wanted>(request).ok()?.engine
}

fn outdated(answer: &[u8]) -> bool {
  #[derive(Deserialize)]
  struct Told {
    code: Option<String>,
  }
  serde_json::from_slice::<Told>(answer).is_ok_and(|told| told.code.as_deref() == Some("engine-outdated"))
}

fn refused(refusal: Refusal) -> Vec<u8> {
  let answer = Answer {
    code: refusal.code,
    message: Some(refusal.message),
    ..Answer::default()
  };
  // An answer of strings, numbers and lists always writes.
  let mut line = serde_json::to_vec(&answer).unwrap_or_default();
  line.push(b'\n');
  line
}
