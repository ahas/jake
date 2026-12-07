// Watching the desktop app's update feeds, and telling the attached apps the moment one names a new version.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::core::Hub;

/// How long one read of a feed may take.
const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// The official feeds of the remote controller, the app whose built-in agent attaches to a hub (docs/desktop.md,
/// 「Where releases are kept」), one on each channel.
pub const OFFICIAL_FEEDS: [&str; 3] = [
  "https://github.com/ahas/jake/releases/latest/download/latest.json",
  "https://github.com/ahas/jake/releases/download/desktop-preview/latest.json",
  "https://github.com/ahas/jake/releases/download/desktop-nightly/latest.json",
];

/// What each feed named when it was last read: a version, or none while it held no release.
#[derive(Default)]
struct Seen(HashMap<String, Option<String>>);

impl Seen {
  /// Record what `feed` names now; the version to announce where it names another than before. A feed's first
  /// read only sets where it stands, so a hub that starts announces nothing already published.
  fn read(&mut self, feed: &str, named: Option<String>) -> Option<String> {
    match self.0.insert(feed.to_owned(), named.clone()) {
      Some(before) if before != named => named,
      _ => None,
    }
  }
}

/// The version a feed's answer names: none where the feed holds no release yet (GitHub answers 404 until one is
/// published).
async fn read_feed(client: &reqwest::Client, feed: &str) -> Result<Option<String>, String> {
  let answer = client.get(feed).send().await.map_err(|error| error.to_string())?;
  if answer.status() == reqwest::StatusCode::NOT_FOUND {
    return Ok(None);
  }
  if !answer.status().is_success() {
    return Err(format!("answered {}", answer.status()));
  }
  let body: Value = answer.json().await.map_err(|error| error.to_string())?;
  body
    .get("version")
    .and_then(Value::as_str)
    .map(|version| Some(version.to_owned()))
    .ok_or_else(|| "names no version".to_owned())
}

/// Read every feed now and every `every` after, announcing each new version a feed names to the attached apps
/// that take release notices. A feed that cannot be read is said once, and again once it reads.
pub async fn watch(hub: Arc<Hub>, feeds: Vec<String>, every: Duration) {
  let _ = rustls::crypto::ring::default_provider().install_default();
  let client = match reqwest::Client::builder().timeout(READ_TIMEOUT).user_agent("jake-hub").build() {
    Ok(client) => client,
    Err(error) => {
      eprintln!("jake hub: the desktop feeds cannot be watched: {error}");
      return;
    }
  };
  let mut seen = Seen::default();
  let mut failing: HashSet<String> = HashSet::new();
  let mut ticks = tokio::time::interval(every);
  ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
  loop {
    ticks.tick().await;
    for feed in &feeds {
      match read_feed(&client, feed).await {
        Ok(named) => {
          if failing.remove(feed) {
            eprintln!("jake hub: the desktop feed {feed} reads again");
          }
          if let Some(version) = seen.read(feed, named) {
            let told = hub.announce_release(&version);
            eprintln!("jake hub: desktop release {version} on {feed} announced to {told} app(s)");
          }
        }
        Err(error) => {
          if failing.insert(feed.clone()) {
            eprintln!("jake hub: the desktop feed {feed} cannot be read: {error}");
          }
        }
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_feed_announces_only_a_version_it_did_not_name_before() {
    let mut seen = Seen::default();
    assert_eq!(seen.read("a", Some("1.0.0".into())), None, "the first read sets where the feed stands");
    assert_eq!(seen.read("a", Some("1.0.0".into())), None);
    assert_eq!(seen.read("a", Some("1.1.0".into())), Some("1.1.0".into()));
    assert_eq!(seen.read("b", None), None);
    assert_eq!(
      seen.read("b", Some("1.1.0".into())),
      Some("1.1.0".into()),
      "a first release is announced"
    );
    assert_eq!(seen.read("b", None), None, "a withdrawn release is not");
  }
}
