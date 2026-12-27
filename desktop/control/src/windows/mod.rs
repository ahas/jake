// The PC on Windows: windows from Win32, controls and starting programs from the engine, pictures from Windows
// Graphics Capture.

mod capture;
mod engine;
#[allow(clippy::module_inception)]
mod windows;

use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::{Instant, sleep};
use url::Url;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows_sys::Win32::UI::WindowsAndMessaging::IsIconic;

pub use engine::engine_process;

use crate::controls::{address_bar, elements};
use crate::open::{self, Candidate, Launch};
use crate::platform::{Cursors, Desktop, Hands, Opened, Person, Pictures, Refusal, Screen, Unperformed};
use crate::wire::{Controller, Element, Input, Target, Window};

/// How long a program just started is given to show its window.
const WINDOW_MOST: Duration = Duration::from_secs(15);
/// How long a browser handed an address is watched for the window that takes it.
const TAB_MOST: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(200);
/// The host of packaged apps' windows, which only their titles tell apart.
const FRAME_HOST: &str = "ApplicationFrameHost.exe";

#[derive(Default)]
pub struct Windows {
  engines: engine::Engines,
  streams: capture::Streams,
}

impl Windows {
  async fn state(&self, controller: &str, window: &str) -> Result<(u64, Value), Refusal> {
    let (hwnd, pid) = windows::parse(window)?;
    let args = json!({
      "pid": pid,
      "window_id": hwnd,
      "include_screenshot": false,
      "tree_format": "elements",
    });
    self.engines.call(controller, "get_window_state", args).await
  }

  async fn candidate(&self, controller: &str, open: windows::Open, addressed: bool) -> Candidate {
    let windows::Open {
      window,
      description,
      ..
    } = open;
    let address = if addressed && !window.minimized && open::is_browser(&window.program) {
      // A browser that cannot be read is still one to hand the address to.
      self.state(controller, &window.id).await.ok().and_then(|(_, state)| address_bar(&state))
    } else {
      None
    };
    let title = (window.program == FRAME_HOST).then_some(window.title);
    Candidate {
      window: window.id,
      names: [Some(window.program), description, title].into_iter().flatten().collect(),
      address,
    }
  }
}

struct Launcher<'a> {
  platform: &'a Windows,
  controller: &'a str,
}

impl Launcher<'_> {
  async fn launch(&self, args: Value) -> Result<Value, Refusal> {
    let (_, answer) = self.platform.engines.call(self.controller, "launch_app", args).await?;
    Ok(answer)
  }
}

impl Launch for Launcher<'_> {
  async fn start(&self, target: &Target) -> Result<Opened, Refusal> {
    let before: Vec<String> = windows::list()?.into_iter().map(|open| open.window.id).collect();
    let (args, tab) = match target {
      Target::Program(name) => (json!({ "name": name }), None),
      Target::Address(address) => {
        let url = open::web_address(address)?;
        (json!({ "urls": [url.as_str()] }), Some(url.to_string()))
      }
    };
    let answer = self.launch(args).await?;
    let pid = answer["pid"].as_u64();
    let named: Vec<u64> = answer["windows"]
      .as_array()
      .into_iter()
      .flatten()
      .filter_map(|window| window["window_id"].as_u64())
      .collect();
    let deadline = Instant::now() + WINDOW_MOST;
    loop {
      let open = windows::list()?;
      // The window the system names, else a new one of the process started or of a browser for an address.
      let fresh = |one: &&windows::Open| !before.contains(&one.window.id);
      let found = open.iter().find(|one| named.contains(&one.hwnd)).or_else(|| {
        open.iter().filter(fresh).find(|one| {
          pid == Some(u64::from(one.pid)) || (tab.is_some() && open::is_browser(&one.window.program))
        })
      });
      // A program started through a stub shows its window from another process.
      let late = Instant::now() >= deadline;
      let found = found.or_else(|| open.iter().find(fresh).filter(|_| late));
      if let Some(found) = found {
        return Ok(Opened {
          window: found.window.id.clone(),
          tab,
        });
      }
      if late {
        return Err(Refusal::plain("It was started and showed no window. Look at the window list."));
      }
      sleep(POLL).await;
    }
  }

  async fn show(&self, window: &str, address: &Url) -> Result<String, Refusal> {
    let open = windows::list()?;
    let Some(browser) = open.iter().find(|one| one.window.id == window) else {
      return Err(Refusal::plain("The browser window closed."));
    };
    let titles: HashMap<&str, &str> =
      open.iter().map(|one| (one.window.id.as_str(), one.window.title.as_str())).collect();
    let args = json!({ "path": browser.path, "additional_arguments": [address.as_str()] });
    self.launch(args).await?;
    // The browser chooses which of its windows takes the address: the one whose title changes, or a new one.
    let deadline = Instant::now() + TAB_MOST;
    while Instant::now() < deadline {
      sleep(POLL).await;
      let took = windows::list()?.into_iter().find(|one| {
        one.path == browser.path
          && titles.get(one.window.id.as_str()).is_none_or(|title| *title != one.window.title)
      });
      if let Some(took) = took {
        return Ok(took.window.id);
      }
    }
    Ok(window.to_owned())
  }

  async fn restore(&self, window: &str) -> Result<(), Refusal> {
    let (hwnd, _) = windows::parse(window)?;
    windows::restore(hwnd);
    Ok(())
  }
}

impl Desktop for Windows {
  async fn windows(&self) -> Result<Vec<Window>, Refusal> {
    Ok(windows::list()?.into_iter().map(|open| open.window).collect())
  }

  async fn find(
    &self,
    controller: &str,
    target: &Target,
    last: Option<&Opened>,
  ) -> Result<Option<Opened>, Refusal> {
    let addressed = matches!(target, Target::Address(_));
    let mut candidates = Vec::new();
    for open in windows::list()? {
      candidates.push(self.candidate(controller, open, addressed).await);
    }
    open::find(target, last, &candidates)
  }

  async fn open(
    &self,
    controller: &str,
    target: &Target,
    found: Option<&Opened>,
  ) -> Result<Opened, Refusal> {
    let launcher = Launcher {
      platform: self,
      controller,
    };
    open::bring_up(&launcher, target, found).await
  }

  async fn controls(&self, controller: &str, window: &str) -> Result<Vec<Element>, Refusal> {
    let (hwnd, _) = windows::parse(window)?;
    let [left, top, ..] = windows::bounds(hwnd);
    // A window that will not be read, an elevated or a hung one, still has its picture.
    let read = self.state(controller, window).await;
    Ok(read.map_or_else(|_| Vec::new(), |(generation, state)| elements(&state, [left, top], generation)))
  }
}

impl Screen for Windows {
  async fn settled(&self, controller: &str, window: &str) -> Result<(), Refusal> {
    let (hwnd, _) = windows::parse(window)?;
    self.streams.feed(window, hwnd).await?.settled(controller).await
  }

  async fn pictures(&self, controller: &str, window: &str, whole: bool) -> Result<Pictures, Refusal> {
    windows::refuse_on_secure_desktop()?;
    let (hwnd, _) = windows::parse(window)?;
    // A minimized window draws nothing; the window list says so.
    if unsafe { IsIconic(hwnd as usize as _) } != 0 {
      return Ok(Pictures::default());
    }
    self.streams.feed(window, hwnd).await?.pictures(controller, whole).await
  }
}

fn no_input() -> Refusal {
  Refusal::plain("This app cannot work the mouse and keyboard yet.")
}

impl Hands for Windows {
  async fn perform(&self, _: &str, _: &str, _: &Input) -> Result<(), Unperformed> {
    Err(Unperformed::Refused(no_input()))
  }

  async fn borrow(&self, _: &str, _: &str, _: &Input) -> Result<(), Refusal> {
    Err(no_input())
  }

  async fn halt(&self, controller: &str) {
    self.engines.stop(controller);
    self.streams.forget(controller);
  }
}

impl Cursors for Windows {
  fn appear(&self, _: &Controller) {}

  fn leave(&self, controller: &str) {
    self.engines.stop(controller);
    self.streams.forget(controller);
  }

  async fn borrowing(&self, _: &Controller) -> Result<(), Refusal> {
    Err(no_input())
  }

  fn returned(&self) {}
}

impl Person for Windows {
  fn still_for(&self) -> Duration {
    let mut last = LASTINPUTINFO {
      cbSize: size_of::<LASTINPUTINFO>() as u32,
      dwTime: 0,
    };
    // Unknown reads as in use.
    if unsafe { GetLastInputInfo(&mut last) } == 0 {
      return Duration::ZERO;
    }
    Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(last.dwTime)))
  }

  // Nothing is borrowed while `borrowing` refuses, so there is no touch to listen for.
  fn touched(&self) -> impl Future<Output = ()> + Send {
    std::future::pending()
  }
}
