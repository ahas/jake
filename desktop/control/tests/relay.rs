// The relay over a stand-in PC: who may have an engine started, and what is sent once.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jake_control::platform::Refusal;
use jake_control::relay::{Host, Session, admit, carry, may_start, serve};
use jake_control::wire::Code;
use serde_json::{Value, json};
use tokio::io::{
  AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader, DuplexStream, Lines, ReadHalf,
  WriteHalf,
};
use tokio::net::{TcpListener, TcpStream};

/// A PC where each link answers with the next of `answers`, breaks without one for none, or for `hold` stays
/// silent until it is let go. A `live` one sends a picture, tells back each line it takes, and answers
/// `engine-outdated` at `end`.
#[derive(Default)]
struct Pc {
  answers: Mutex<Vec<Option<&'static str>>>,
  held: bool,
  sessions: Vec<Session>,
  started: AtomicUsize,
  sent: Arc<AtomicUsize>,
  let_go: Arc<AtomicUsize>,
}

impl Pc {
  fn link(&self) -> DuplexStream {
    let answer = self.answers.lock().unwrap().remove(0);
    let sent = self.sent.clone();
    let let_go = self.let_go.clone();
    let (near, far) = tokio::io::duplex(4096);
    tokio::spawn(async move {
      let mut far = BufReader::new(far);
      let mut line = String::new();
      if far.read_line(&mut line).await.unwrap_or(0) == 0 {
        return;
      }
      sent.fetch_add(1, Ordering::Relaxed);
      if answer == Some("live") {
        // Split with its buffer, which may hold the next line already.
        let (from, mut to) = tokio::io::split(far);
        let mut from = BufReader::new(from).lines();
        let _ = to.write_all(b"{\"live\":\"frame\"}\n").await;
        while let Ok(Some(said)) = from.next_line().await {
          if said.contains("end") {
            let _ = to.write_all(format!("{}\n", json!({ "code": "engine-outdated" })).as_bytes()).await;
            return;
          }
          let _ = to.write_all(format!("{{\"live\":\"took\",\"said\":{said}}}\n").as_bytes()).await;
        }
        let_go.fetch_add(1, Ordering::Relaxed);
      } else if answer == Some("hold") {
        let _ = far.read_line(&mut line).await;
        let_go.fetch_add(1, Ordering::Relaxed);
      } else if let Some(code) = answer {
        let _ = far.write_all(format!("{}\n", json!({ "code": code })).as_bytes()).await;
      }
    });
    near
  }
}

impl Host for Pc {
  type Link = DuplexStream;

  async fn open(&self) -> Result<Option<DuplexStream>, Refusal> {
    Ok(self.held.then(|| self.link()))
  }

  fn sessions(&self) -> Result<Vec<Session>, Refusal> {
    Ok(self.sessions.clone())
  }

  async fn start(&self) -> Result<DuplexStream, Refusal> {
    self.started.fetch_add(1, Ordering::Relaxed);
    Ok(self.link())
  }
}

const OWN: Session = Session {
  own: true,
  on_screen: true,
  locked: Some(false),
};

fn pc(held: bool, answers: &[Option<&'static str>]) -> Pc {
  Pc {
    answers: Mutex::new(answers.to_vec()),
    held,
    sessions: vec![OWN],
    ..Pc::default()
  }
}

// The answer's line, empty where the relay closed without one.
async fn asked(pc: &Pc, engine: &str) -> String {
  let (mut near, far) = tokio::io::duplex(4096);
  let (reader, writer) = tokio::io::split(far);
  near.write_all(format!("{}\n", json!({ "engine": engine })).as_bytes()).await.unwrap();
  let answer = async {
    let mut answer = String::new();
    BufReader::new(near).read_line(&mut answer).await.unwrap();
    answer
  };
  let carried = carry(pc, "new", BufReader::new(reader), writer);
  tokio::pin!(carried, answer);
  tokio::select! {
    answer = &mut answer => answer,
    () = &mut carried => answer.await,
  }
}

fn code(answer: &str) -> Value {
  serde_json::from_str::<Value>(answer).unwrap()["code"].clone()
}

#[test]
fn an_engine_starts_only_for_the_own_account_at_an_unlocked_screen() {
  let other = Session { own: false, ..OWN };
  let locked = Session {
    locked: Some(true),
    ..OWN
  };
  let unknown = Session {
    locked: None,
    ..OWN
  };
  let away = Session {
    on_screen: false,
    ..OWN
  };
  let refused = |sessions: &[Session]| may_start(sessions).err().and_then(|refusal| refusal.code);
  assert_eq!(
    refused(&[
      OWN,
      Session {
        on_screen: false,
        ..other
      }
    ]),
    None
  );
  assert_eq!(refused(&[locked]), Some(Code::Locked));
  assert_eq!(refused(&[unknown]), Some(Code::EngineNotStarted));
  assert_eq!(refused(&[away]), Some(Code::Locked));
  assert_eq!(refused(&[away, other]), Some(Code::OtherPerson));
  assert_eq!(
    refused(&[Session {
      on_screen: false,
      ..other
    }]),
    Some(Code::SignedOut)
  );
  assert_eq!(refused(&[]), Some(Code::SignedOut));
}

#[tokio::test(start_paused = true)]
async fn a_refused_session_and_another_version_start_nothing_and_send_nothing() {
  let mut nobody = pc(false, &[]);
  nobody.sessions.clear();
  assert_eq!(code(&asked(&nobody, "new").await), "signed-out");
  let older = pc(true, &[]);
  assert_eq!(code(&asked(&older, "newer").await), "engine-outdated");
  assert_eq!(nobody.started.load(Ordering::Relaxed) + older.sent.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn an_outdated_answer_is_asked_again_once() {
  let once = pc(false, &[Some("engine-outdated"), Some("done")]);
  assert_eq!(code(&asked(&once, "new").await), "done");
  assert_eq!((once.started.load(Ordering::Relaxed), once.sent.load(Ordering::Relaxed)), (2, 2));

  let twice = pc(true, &[Some("engine-outdated"), Some("engine-outdated"), Some("done")]);
  assert_eq!(code(&asked(&twice, "new").await), "engine-outdated");
  assert_eq!(twice.sent.load(Ordering::Relaxed), 2);
}

#[tokio::test(start_paused = true)]
async fn a_link_that_breaks_after_the_request_is_not_sent_again_and_answers_nothing() {
  let broken = pc(true, &[None, Some("done")]);
  assert_eq!(asked(&broken, "new").await, "");
  assert_eq!(broken.sent.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_caller_with_the_wrong_token_is_not_admitted() {
  for (sent, admitted) in [("secret", true), ("guess", false)] {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    let caller = tokio::spawn(async move {
      let mut stream = TcpStream::connect(at).await.unwrap();
      stream.write_all(format!("{sent}\n").as_bytes()).await.unwrap();
      let _ = stream.read_to_end(&mut Vec::new()).await;
    });
    assert_eq!(admit(listener, "secret").await.is_some(), admitted, "{sent}");
    caller.await.unwrap();
  }
}

/// The far side of a serving relay, as whoever started it sees it.
struct Served {
  to: WriteHalf<DuplexStream>,
  from: Lines<BufReader<ReadHalf<DuplexStream>>>,
  ended: tokio::task::JoinHandle<()>,
}

impl Served {
  async fn by(pc: &Arc<Pc>) -> Served {
    let (near, far) = tokio::io::duplex(4096);
    let (input, output) = tokio::io::split(far);
    let host = pc.clone();
    let ended = tokio::spawn(async move {
      serve(host, "new", BufReader::new(input), output).await.unwrap();
    });
    let (from, to) = tokio::io::split(near);
    let mut served = Served {
      to,
      from: BufReader::new(from).lines(),
      ended,
    };
    assert_eq!(served.line().await, "@@ready");
    served
  }

  async fn line(&mut self) -> String {
    self.from.next_line().await.unwrap().unwrap()
  }

  async fn send(&mut self, line: &str) {
    self.to.write_all(format!("{line}\n").as_bytes()).await.unwrap();
  }

  async fn ask(&mut self, number: u64) {
    self.send(&format!("{number} {}", json!({ "engine": "new" }))).await;
  }
}

async fn reaches(count: &AtomicUsize, most: usize) {
  while count.load(Ordering::Relaxed) < most {
    tokio::task::yield_now().await;
  }
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stands_holds_up_no_other_and_each_ends_with_its_caller() {
  let pc = Arc::new(pc(true, &[Some("hold"), Some("done"), Some("hold")]));
  let mut served = Served::by(&pc).await;
  served.ask(1).await;
  reaches(&pc.sent, 1).await;
  served.ask(2).await;
  assert_eq!(served.line().await, format!("2 {}", json!({ "code": "done" })));
  served.ask(3).await;
  reaches(&pc.sent, 3).await;

  served.send("1").await;
  assert_eq!(served.line().await, "1");
  assert_eq!(pc.let_go.load(Ordering::Relaxed), 1);

  served.to.shutdown().await.unwrap();
  assert_eq!(served.line().await, "3");
  served.ended.await.unwrap();
  reaches(&pc.let_go, 2).await;
  assert_eq!(pc.sent.load(Ordering::Relaxed), 3);
}

#[tokio::test(start_paused = true)]
async fn a_served_request_whose_link_breaks_is_not_sent_again() {
  let pc = Arc::new(pc(true, &[None, Some("done")]));
  let mut served = Served::by(&pc).await;
  served.ask(1).await;
  assert_eq!(served.line().await, "1");
  served.ask(2).await;
  assert_eq!(served.line().await, format!("2 {}", json!({ "code": "done" })));
  assert_eq!(pc.sent.load(Ordering::Relaxed), 2);
}

#[tokio::test(start_paused = true)]
async fn the_lines_of_two_live_calls_reach_each_its_own_link_until_its_caller_leaves() {
  let pc = Arc::new(pc(true, &[Some("live"), Some("live")]));
  let mut served = Served::by(&pc).await;
  for number in [1, 2] {
    served.ask(number).await;
    assert_eq!(served.line().await, format!("{number} {{\"live\":\"frame\"}}"));
  }
  // A tool may put `live` anywhere in its line.
  for (number, said) in [(2, r#"{"live":"act","id":2}"#), (1, r#"{"frame":1,"live":"seen"}"#)] {
    served.send(&format!("{number} {said}")).await;
    assert_eq!(served.line().await, format!("{number} {{\"live\":\"took\",\"said\":{said}}}"));
  }

  served.send(r#"2 {"live":"end"}"#).await;
  assert_eq!(served.line().await, format!("2 {}", json!({ "code": "engine-outdated" })));
  // What comes for a call that has ended asks for nothing, and one that watched is not asked again.
  served.send(r#"2 {"frame":1,"live":"seen"}"#).await;
  served.send("1").await;
  assert_eq!(served.line().await, "1");
  reaches(&pc.let_go, 1).await;
  assert_eq!((pc.sent.load(Ordering::Relaxed), pc.started.load(Ordering::Relaxed)), (2, 0));
}

#[tokio::test(start_paused = true)]
async fn a_live_call_alone_carries_lines_both_ways_and_ends_at_the_answer_that_is_not_live() {
  let pc = pc(true, &[Some("live"), Some("done")]);
  let (near, far) = tokio::io::duplex(4096);
  let (reader, writer) = tokio::io::split(far);
  let (from, mut to) = tokio::io::split(near);
  let caller = async {
    let mut from = BufReader::new(from).lines();
    // The line behind the request is read with it and still reaches the engine.
    to.write_all(b"{\"engine\":\"new\"}\n{\"live\":\"seen\"}\n").await.unwrap();
    let mut heard = Vec::new();
    for _ in 0..2 {
      heard.push(from.next_line().await.unwrap().unwrap());
    }
    to.write_all(b"{\"live\":\"end\"}\n").await.unwrap();
    heard.push(from.next_line().await.unwrap().unwrap());
    to.shutdown().await.unwrap();
    heard
  };
  let (heard, ()) = tokio::join!(caller, carry(&pc, "new", BufReader::new(reader), writer));
  assert_eq!(
    heard,
    [
      r#"{"live":"frame"}"#.to_owned(),
      r#"{"live":"took","said":{"live":"seen"}}"#.to_owned(),
      json!({ "code": "engine-outdated" }).to_string(),
    ]
  );
  assert_eq!(pc.sent.load(Ordering::Relaxed), 1);
}
