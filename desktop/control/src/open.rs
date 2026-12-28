// `open` goes on in what is already open: the window used last, then one that matches, and a new one only where
// none does. Nothing is ever closed.

use std::future::Future;

use url::Url;

use crate::platform::{Opened, Refusal};
use crate::wire::Target;

/// The programs whose windows show web addresses, by their executable's name.
const BROWSERS: [&str; 7] = ["chrome", "msedge", "firefox", "brave", "opera", "vivaldi", "whale"];

/// An open window as `open` weighs it.
#[derive(Debug, Default)]
pub struct Candidate {
  pub window: String,
  /// The executable's name first, then whatever else the program is called.
  pub names: Vec<String>,
  /// The address a browser window shows now, as its address bar words it.
  pub address: Option<String>,
}

impl Candidate {
  fn is_browser(&self) -> bool {
    self.names.first().is_some_and(|name| BROWSERS.contains(&stem(name).as_str()))
  }
}

/// Whether a window's program shows web addresses.
pub fn is_browser(program: &str) -> bool {
  BROWSERS.contains(&stem(program).as_str())
}

/// The web address `text` asks for; only `http` and `https` are opened.
pub fn web_address(text: &str) -> Result<Url, Refusal> {
  let url = if text.contains("://") {
    Url::parse(text)
  } else {
    Url::parse(&format!("https://{text}"))
  };
  url
    .ok()
    .filter(|url| matches!(url.scheme(), "http" | "https") && url.host_str().is_some())
    .ok_or_else(|| Refusal::plain(format!("{text} is not a web address this PC opens.")))
}

/// The address as one argument of a command line.
pub fn argument(url: &Url) -> String {
  // A host may hold a quote, and a backslash before the closing quote would take it for a letter.
  let url = url.as_str().replace('"', "%22");
  let trailing = url.len() - url.trim_end_matches('\\').len();
  format!("\"{url}{}\"", "\\".repeat(trailing))
}

// A program as it is named to be found: no folder, no `.exe`, one case.
fn stem(program: &str) -> String {
  let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_lowercase();
  name.strip_suffix(".exe").map_or_else(|| name.clone(), str::to_owned)
}

fn site(url: &Url) -> Option<&str> {
  url.host_str().map(|host| host.strip_prefix("www.").unwrap_or(host))
}

// The same page, whichever scheme or `www.` an address bar leaves out. A fragment asked for is part of the page.
pub fn same_page(shown: &Url, wanted: &Url) -> bool {
  site(shown) == site(wanted)
    && shown.path() == wanted.path()
    && shown.query() == wanted.query()
    && wanted.fragment().is_none_or(|fragment| shown.fragment() == Some(fragment))
}

/// Whether an address bar that reads `shown` is on the site of `wanted`.
pub fn on_site(shown: &str, wanted: &Url) -> bool {
  web_address(shown).is_ok_and(|shown| site(&shown) == site(wanted))
}

/// The window that already serves `target`, `last` preferred among equals. For an address: one showing that
/// page, then one of its site, then any browser window; `tab` is the address the window shows.
pub fn find(target: &Target, last: Option<&Opened>, open: &[Candidate]) -> Result<Option<Opened>, Refusal> {
  let mut ordered: Vec<&Candidate> = open.iter().collect();
  ordered.sort_by_key(|candidate| last.is_none_or(|last| last.window != candidate.window));
  let found = match target {
    Target::Program(program) => {
      let wanted = stem(program);
      ordered
        .into_iter()
        .find(|candidate| candidate.names.iter().any(|name| stem(name) == wanted))
    }
    Target::Address(address) => {
      let wanted = web_address(address)?;
      let shows = |candidate: &Candidate, fits: &dyn Fn(&Url) -> bool| {
        candidate
          .address
          .as_deref()
          .and_then(|shown| web_address(shown).ok())
          .is_some_and(|url| fits(&url))
      };
      let browsers: Vec<&Candidate> =
        ordered.into_iter().filter(|candidate| candidate.is_browser()).collect();
      let pick = |fits: &dyn Fn(&Candidate) -> bool| browsers.iter().copied().find(|one| fits(one));
      pick(&|one| shows(one, &|url| same_page(url, &wanted)))
        .or_else(|| pick(&|one| shows(one, &|url| site(url) == site(&wanted))))
        .or_else(|| pick(&|_| true))
    }
  };
  Ok(found.map(|candidate| Opened {
    window: candidate.window.clone(),
    tab: candidate.address.clone(),
  }))
}

/// What a platform does to bring a target up.
pub trait Launch {
  /// Start the target in a window of its own and answer that window.
  fn start(&self, target: &Target) -> impl Future<Output = Result<Opened, Refusal>> + Send;

  /// Hand `address` to the browser of an open window and answer the window that shows it.
  fn show(&self, window: &str, address: &Url) -> impl Future<Output = Result<String, Refusal>> + Send;

  /// Bring a minimized window back without giving it the keyboard or raising it over the person's.
  fn restore(&self, window: &str) -> impl Future<Output = Result<(), Refusal>> + Send;
}

/// Bring `target` up in the window `find` answered, or start it where it answered none.
pub async fn bring_up(
  launch: &(impl Launch + Sync),
  target: &Target,
  found: Option<&Opened>,
) -> Result<Opened, Refusal> {
  let Some(found) = found else {
    if let Target::Address(address) = target {
      web_address(address)?;
    }
    return launch.start(target).await;
  };
  launch.restore(&found.window).await?;
  if let Target::Address(address) = target {
    let wanted = web_address(address)?;
    let shown = found.tab.as_deref().and_then(|shown| web_address(shown).ok());
    if !shown.is_some_and(|shown| same_page(&shown, &wanted)) {
      return Ok(Opened {
        window: launch.show(&found.window, &wanted).await?,
        tab: Some(wanted.into()),
      });
    }
  }
  Ok(found.clone())
}

#[cfg(test)]
mod tests {
  use std::sync::Mutex;

  use super::*;

  #[derive(Default)]
  struct Calls(Mutex<Vec<String>>);

  impl Launch for Calls {
    async fn start(&self, target: &Target) -> Result<Opened, Refusal> {
      self.0.lock().unwrap().push(format!("start {target:?}"));
      Ok(Opened {
        window: "new".into(),
        tab: None,
      })
    }

    async fn show(&self, window: &str, address: &Url) -> Result<String, Refusal> {
      self.0.lock().unwrap().push(format!("show {address} in {window}"));
      Ok(window.to_owned())
    }

    async fn restore(&self, _: &str) -> Result<(), Refusal> {
      Ok(())
    }
  }

  fn candidate(window: &str, names: &[&str], address: Option<&str>) -> Candidate {
    Candidate {
      window: window.into(),
      names: names.iter().map(|name| (*name).to_owned()).collect(),
      address: address.map(str::to_owned),
    }
  }

  fn desk() -> Vec<Candidate> {
    vec![
      candidate("1", &["notepad.exe", "Notepad"], None),
      candidate("2", &["chrome.exe", "Google Chrome"], Some("news.example/today")),
      candidate("3", &["chrome.exe", "Google Chrome"], Some("docs.example/a")),
      candidate("4", &["notepad.exe", "Notepad"], None),
    ]
  }

  async fn opened(target: Target, last: Option<&str>) -> (String, Vec<String>) {
    let calls = Calls::default();
    let last = last.map(|window| Opened {
      window: window.into(),
      tab: None,
    });
    let found = find(&target, last.as_ref(), &desk()).unwrap();
    let window = bring_up(&calls, &target, found.as_ref()).await.unwrap().window;
    (window, calls.0.into_inner().unwrap())
  }

  fn program(name: &str) -> Target {
    Target::Program(name.into())
  }

  fn address(text: &str) -> Target {
    Target::Address(text.into())
  }

  #[tokio::test]
  async fn a_matching_window_is_used_again_and_nothing_new_is_started() {
    for (target, last, window) in [
      (program("notepad"), None, "1"),
      (program("C:\\Windows\\Notepad.exe"), Some("4"), "4"),
      (program("Google Chrome"), Some("1"), "2"),
      (address("https://www.docs.example/a"), Some("2"), "3"),
    ] {
      assert_eq!(opened(target, last).await, (window.to_owned(), vec![]));
    }
  }

  #[tokio::test]
  async fn an_address_not_shown_goes_to_an_open_browser_of_its_site_first() {
    let shown = "show https://docs.example/b in 3".to_owned();
    assert_eq!(opened(address("docs.example/b"), Some("2")).await, ("3".to_owned(), vec![shown]));
    let shown = "show https://docs.example/a#part in 3".to_owned();
    assert_eq!(opened(address("docs.example/a#part"), None).await, ("3".to_owned(), vec![shown]));
    let shown = "show https://other.example/ in 3".to_owned();
    assert_eq!(opened(address("other.example"), Some("3")).await, ("3".to_owned(), vec![shown]));
  }

  #[test]
  fn an_address_stays_one_argument_whatever_it_holds() {
    for (address, argument) in [
      ("https://a.example/b c?q=\" --x", r#""https://a.example/b%20c?q=%22%20--x""#),
      ("https://a.example/#end\\", r#""https://a.example/#end\\""#),
    ] {
      assert_eq!(super::argument(&web_address(address).unwrap()), argument);
    }
  }

  #[tokio::test]
  async fn only_what_is_not_open_is_started_and_only_a_web_address_is_taken() {
    let (window, calls) = opened(program("paint"), Some("1")).await;
    assert_eq!((window.as_str(), calls.len()), ("new", 1));
    for text in ["file:///C:/secrets", "javascript://alert(1)", ""] {
      assert!(find(&address(text), None, &desk()).is_err(), "{text}");
    }
  }
}
