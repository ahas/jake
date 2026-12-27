// The person's open browser: the current tab over the debugging protocol where they turned that on, and the
// tabs the tool opened itself where they did not. Nothing here turns it on or starts a browser.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use super::engine::Engines;
use super::windows::Open;
use crate::input::Failure;
use crate::open;
use crate::platform::Refusal;

/// The engine every controller shares for the browser, so the browser asks its person only once. No
/// controller's key holds a NUL.
const SHARED: &str = "\0browser";
const SESSION: &str = "control";

/// The current tab of a window, reached over the debugging protocol.
pub struct Tab {
  target: String,
  tab: String,
}

#[derive(Default)]
pub struct Browsers {
  /// The name of the tab the tool last opened in each window.
  opened: Mutex<HashMap<String, String>>,
}

/// Whether the program speaks the debugging protocol at all.
pub fn debuggable(program: &str) -> bool {
  open::is_browser(program) && !program.eq_ignore_ascii_case("firefox.exe")
}

// Run apart from the caller: a controller cut off stops asking, and the shared connection stays.
async fn ask(engines: &Arc<Engines>, tool: &'static str, args: Value) -> Result<Value, Failure> {
  let engines = Arc::clone(engines);
  let asked = tokio::spawn(async move { engines.call(SHARED, tool, args, None).await });
  match asked.await {
    Ok(answer) => answer.map(|(_, structured)| structured),
    Err(error) => Err(Failure {
      message: format!("The browser was not reached: {error}."),
      ..Failure::default()
    }),
  }
}

impl Browsers {
  /// The window's current tab, or none where the person has remote debugging off.
  pub async fn current(&self, engines: &Arc<Engines>, window: &Open) -> Result<Option<Tab>, Refusal> {
    let prepare = json!({
      "pid": window.pid,
      "window_id": window.hwnd,
      "strategy": { "kind": "existing_profile" },
      "session": SESSION,
    });
    if let Err(failure) = ask(engines, "browser_prepare", prepare).await {
      return if failure.debugging_off() { Ok(None) } else { Err(failure.into()) };
    }
    let asked = json!({ "pid": window.pid, "window_id": window.hwnd, "session": SESSION });
    let state = ask(engines, "get_browser_state", asked).await?;
    let current = state["tabs"].as_array().into_iter().flatten().find(|tab| tab["active"] == true);
    match (state["target_id"].as_str(), current.and_then(|tab| tab["tab_id"].as_str())) {
      (Some(target), Some(tab)) => Ok(Some(Tab {
        target: target.to_owned(),
        tab: tab.to_owned(),
      })),
      _ => Err(Refusal::plain("The browser names no current tab in that window.")),
    }
  }

  /// Send one command of the debugging protocol to the tab.
  pub async fn send(
    &self,
    engines: &Arc<Engines>,
    tab: &Tab,
    method: &str,
    params: Value,
  ) -> Result<(), Refusal> {
    let args = json!({
      "target_id": tab.target,
      "tab_id": tab.tab,
      "method": method,
      "params": params,
      "session": SESSION,
    });
    ask(engines, "browser_cdp", args).await?;
    Ok(())
  }

  /// Remember `name` as the tab the tool opened in the window, and answer the one it opened there before.
  pub fn replaced(&self, window: &str, name: String) -> Option<String> {
    let mut opened = self.opened.lock().unwrap_or_else(PoisonError::into_inner);
    opened.insert(window.to_owned(), name)
  }
}
