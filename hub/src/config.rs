// The hub's configuration: its one env file under the data directory, overridden by the process environment.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_HUB_HOST: &str = "0.0.0.0";
const DEFAULT_HUB_PORT: i64 = 8790;
const DEFAULT_CONTROL_PORT: i64 = 8791;
const DEFAULT_MAX_PAYLOAD_BYTES: i64 = 16 * 1024 * 1024;
const DEFAULT_PING_INTERVAL_MS: i64 = 15_000;
const DEFAULT_MISSED_PONG_LIMIT: i64 = 3;
const DEFAULT_SOCKET_BACKLOG_BYTES: i64 = 4 * 1024 * 1024;
const DEFAULT_DESKTOP_FEED_INTERVAL_MS: i64 = 60_000;

pub struct HubConfig {
  pub host: String,
  pub port: u16,
  pub secret: String,
  /// The key a credential of one agent name is made with; none admits the shared secret alone.
  pub agent_key: Option<String>,
  pub control_port: u16,
  pub control_token: String,
  /// The key a control credential scoped to named agents is made with; none admits the control token alone.
  pub control_key: Option<String>,
  pub max_payload_bytes: usize,
  pub ping_interval: Duration,
  pub missed_pong_limit: u32,
  pub socket_backlog_bytes: usize,
  /// Where the departed agents are recorded.
  pub departed_path: PathBuf,
  /// Where the revoked agent names are recorded.
  pub revoked_path: PathBuf,
  /// The `host:port` targets a stream back from an agent may reach; none unless set.
  pub reverse_targets: Vec<String>,
  /// The agent build attached agents are ordered onto; none where the orders are turned off.
  pub agent_update: Option<AgentUpdate>,
  /// Where the control engine handed to PCs stands: the `control` folder of the agent build, orders or none.
  pub engine_dir: PathBuf,
  /// The desktop app's update feeds whose new versions are announced to the attached apps; none where turned off.
  pub desktop_feeds: Vec<String>,
  /// How often the desktop feeds are read.
  pub desktop_feed_interval: Duration,
}

/// Where the agent build the hub orders agents onto stands, and the address the agents download it from.
pub struct AgentUpdate {
  pub build_dir: PathBuf,
  pub download_url: String,
}

/// What a client of the running hub needs to reach its control API, from the hub's own file.
pub struct ControlConfig {
  pub port: u16,
  /// What the client presents: a scoped credential where `JAKE_CONTROL_CREDENTIAL` holds one, else the
  /// control token.
  pub credential: String,
}

/// Where the hub's file is: `JAKE_HUB_ENV` when set, else `hub.env` under the data directory.
fn env_path(process: &HashMap<String, String>) -> PathBuf {
  if let Some(path) = process.get("JAKE_HUB_ENV") {
    return PathBuf::from(path);
  }
  let home = process.get("HOME").cloned().unwrap_or_default();
  PathBuf::from(home).join(".local/share/jake/hub.env")
}

/// The directory the hub's records are kept in: the data directory its file stands in.
fn records_dir(process: &HashMap<String, String>) -> PathBuf {
  env_path(process).parent().map(Path::to_path_buf).unwrap_or_default()
}

/// The release's own agent build: the `agents` folder beside the `bin` folder of the hub's executable.
fn release_agent_build() -> PathBuf {
  std::env::current_exe()
    .ok()
    .and_then(|exe| Some(exe.parent()?.parent()?.join("agents")))
    .unwrap_or_default()
}

/// The environment the hub runs against: its file's values, under the process's own.
fn merged(process: HashMap<String, String>) -> Result<HashMap<String, String>, String> {
  let path = env_path(&process);
  let mut merged = HashMap::new();
  if path.exists() {
    let entries = dotenvy::from_path_iter(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    for entry in entries {
      let (key, value) = entry.map_err(|error| format!("{}: {error}", path.display()))?;
      merged.insert(key, value);
    }
  }
  merged.extend(process);
  Ok(merged)
}

// The leading integer of a value, the way JavaScript's parseInt reads one: "12abc" is 12.
pub fn leading_int(raw: &str) -> Option<i64> {
  let text = raw.trim_start();
  let digits_from = usize::from(text.starts_with(['+', '-']));
  let digits = text[digits_from..].bytes().take_while(u8::is_ascii_digit).count();
  if digits == 0 {
    return None;
  }
  text[..digits_from + digits].parse().ok()
}

struct Source(HashMap<String, String>);

impl Source {
  fn present(&self, name: &str) -> Option<&str> {
    self.0.get(name).map(String::as_str).filter(|value| !value.is_empty())
  }

  fn required(&self, name: &str) -> Result<String, String> {
    self
      .present(name)
      .map(str::to_owned)
      .ok_or_else(|| format!("{name} is not set. Copy the matching .env.example and fill it in."))
  }

  fn positive(&self, name: &str, fallback: i64) -> Result<i64, String> {
    let value = match self.present(name) {
      None => fallback,
      Some(raw) => leading_int(raw).ok_or_else(|| format!("{name} must be an integer."))?,
    };
    if value <= 0 {
      return Err(format!("{name} must be a positive integer."));
    }
    Ok(value)
  }

  fn port(&self, name: &str, fallback: i64) -> Result<u16, String> {
    u16::try_from(self.positive(name, fallback)?).map_err(|_| format!("{name} must be a port number."))
  }

  fn count(&self, name: &str, fallback: i64) -> Result<usize, String> {
    usize::try_from(self.positive(name, fallback)?).map_err(|_| format!("{name} is too large."))
  }
}

/// Read the hub's configuration, naming the first key that is missing or malformed.
pub fn load() -> Result<HubConfig, String> {
  let process: HashMap<String, String> = std::env::vars().collect();
  let records = records_dir(&process);
  read(&Source(merged(process)?), &records, release_agent_build())
}

/// Read the control API's port and what a client presents to it, naming the key that is missing or
/// malformed.
pub fn load_control() -> Result<ControlConfig, String> {
  control(&Source(merged(std::env::vars().collect())?))
}

/// What `jake-hub up` asks the running hub through: where its agent server listens, and its control API.
pub struct UpConfig {
  pub host: String,
  pub port: u16,
  pub control: ControlConfig,
}

/// Read where the running hub answers, as the hub itself reads it, naming the key that is missing or
/// malformed.
pub fn load_up() -> Result<UpConfig, String> {
  let env = Source(merged(std::env::vars().collect())?);
  let (host, port) = agent_address(&env)?;
  Ok(UpConfig {
    host,
    port,
    control: control(&env)?,
  })
}

/// Read the key scoped control credentials are made with, naming it when it is not set.
pub fn load_control_key() -> Result<String, String> {
  let env = Source(merged(std::env::vars().collect())?);
  env.required("JAKE_CONTROL_KEY").map(|key| key.trim().to_owned())
}

// The address the agent server binds: its host and its port.
fn agent_address(env: &Source) -> Result<(String, u16), String> {
  Ok((
    env.present("JAKE_HUB_HOST").unwrap_or(DEFAULT_HUB_HOST).to_owned(),
    env.port("JAKE_HUB_PORT", DEFAULT_HUB_PORT)?,
  ))
}

fn control(env: &Source) -> Result<ControlConfig, String> {
  let credential = match env.present("JAKE_CONTROL_CREDENTIAL") {
    Some(credential) => credential.to_owned(),
    None => env.required("JAKE_CONTROL_TOKEN")?,
  };
  Ok(ControlConfig {
    port: env.port("JAKE_CONTROL_PORT", DEFAULT_CONTROL_PORT)?,
    credential,
  })
}

fn build_dir(env: &Source, release_build: &Path) -> PathBuf {
  env
    .present("JAKE_AGENT_BUILD_DIR")
    .map_or_else(|| release_build.to_path_buf(), PathBuf::from)
}

// Whether and from where the hub orders agents onto an agent build.
fn agent_update(env: &Source, release_build: &Path) -> Result<Option<AgentUpdate>, String> {
  match env.present("JAKE_AGENT_UPDATE").unwrap_or("on") {
    "on" => {}
    "off" => return Ok(None),
    _ => return Err("JAKE_AGENT_UPDATE must be on or off.".into()),
  }
  // No deployment's address stands in for another's: the orders name the one this deployment publishes at.
  let download_url = env.present("JAKE_AGENT_DOWNLOAD_URL").ok_or(
    "JAKE_AGENT_DOWNLOAD_URL is not set: name the address this deployment publishes the agent builds at, or \
     set JAKE_AGENT_UPDATE=off.",
  )?;
  Ok(Some(AgentUpdate {
    build_dir: build_dir(env, release_build),
    download_url: download_url.to_owned(),
  }))
}

// The desktop feeds the hub watches: the official ones, the ones named, or none where turned off.
fn desktop_feeds(env: &Source) -> Vec<String> {
  match env.present("JAKE_DESKTOP_FEEDS").map(str::trim) {
    None => crate::releases::OFFICIAL_FEEDS.iter().map(|feed| (*feed).to_owned()).collect(),
    Some("off") => Vec::new(),
    Some(feeds) => feeds
      .split(',')
      .map(str::trim)
      .filter(|feed| !feed.is_empty())
      .map(str::to_owned)
      .collect(),
  }
}

fn read(env: &Source, records_dir: &Path, release_build: PathBuf) -> Result<HubConfig, String> {
  let agent_key = env.present("JAKE_AGENT_KEY").map(|key| key.trim().to_owned());
  let control_key = env.present("JAKE_CONTROL_KEY").map(|key| key.trim().to_owned());
  if control_key.is_some() && control_key == agent_key {
    return Err("JAKE_CONTROL_KEY must differ from JAKE_AGENT_KEY.".into());
  }
  let (host, port) = agent_address(env)?;
  Ok(HubConfig {
    host,
    port,
    secret: env.required("JAKE_SECRET")?,
    agent_key,
    control_port: env.port("JAKE_CONTROL_PORT", DEFAULT_CONTROL_PORT)?,
    control_token: env.required("JAKE_CONTROL_TOKEN")?,
    control_key,
    max_payload_bytes: env.count("JAKE_MAX_PAYLOAD_BYTES", DEFAULT_MAX_PAYLOAD_BYTES)?,
    ping_interval: Duration::from_millis(
      env.count("JAKE_HUB_PING_INTERVAL_MS", DEFAULT_PING_INTERVAL_MS)? as u64
    ),
    missed_pong_limit: u32::try_from(
      env.positive("JAKE_HUB_MISSED_PONG_LIMIT", DEFAULT_MISSED_PONG_LIMIT)?,
    )
    .map_err(|_| "JAKE_HUB_MISSED_PONG_LIMIT is too large.".to_owned())?,
    socket_backlog_bytes: env.count("JAKE_HUB_SOCKET_BACKLOG_BYTES", DEFAULT_SOCKET_BACKLOG_BYTES)?,
    reverse_targets: env
      .present("JAKE_REVERSE_TARGETS")
      .map(|targets| {
        targets
          .split(',')
          .map(str::trim)
          .filter(|target| !target.is_empty())
          .map(str::to_owned)
          .collect()
      })
      .unwrap_or_default(),
    engine_dir: build_dir(env, &release_build).join("control"),
    agent_update: agent_update(env, &release_build)?,
    desktop_feeds: desktop_feeds(env),
    desktop_feed_interval: Duration::from_millis(
      env.count("JAKE_DESKTOP_FEED_INTERVAL_MS", DEFAULT_DESKTOP_FEED_INTERVAL_MS)? as u64,
    ),
    departed_path: records_dir.join("departed.json"),
    revoked_path: records_dir.join("revoked.json"),
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn source(pairs: &[(&str, &str)]) -> Source {
    Source(pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect())
  }

  const REQUIRED: [(&str, &str); 2] = [("JAKE_SECRET", "s3cr3t"), ("JAKE_CONTROL_TOKEN", "c0nsole")];

  fn error_of(pairs: &[(&str, &str)]) -> String {
    read(&source(pairs), Path::new(""), PathBuf::new()).err().expect("refused")
  }

  #[test]
  fn reads_the_required_keys_and_applies_defaults() {
    let pairs = [REQUIRED[0], REQUIRED[1], ("JAKE_AGENT_DOWNLOAD_URL", "https://x.test/j")];
    let config = read(&source(&pairs), Path::new(""), PathBuf::new()).expect("loads");
    assert_eq!((config.host.as_str(), config.port, config.control_port), ("0.0.0.0", 8790, 8791));
    assert_eq!((config.secret.as_str(), config.control_token.as_str()), ("s3cr3t", "c0nsole"));
    assert_eq!(config.max_payload_bytes, 16 * 1024 * 1024);
    assert_eq!((config.ping_interval, config.missed_pong_limit), (Duration::from_secs(15), 3));
  }

  #[test]
  fn the_official_desktop_feeds_are_watched_unless_others_are_named_or_none() {
    let base = [REQUIRED[0], REQUIRED[1], ("JAKE_AGENT_UPDATE", "off")];
    let config = read(&source(&base), Path::new(""), PathBuf::new()).expect("loads");
    assert_eq!(config.desktop_feeds.len(), crate::releases::OFFICIAL_FEEDS.len());
    assert_eq!(config.desktop_feed_interval, Duration::from_secs(60));

    let named = [
      base[0],
      base[1],
      base[2],
      ("JAKE_DESKTOP_FEEDS", " http://a.test/latest.json , http://b.test/latest.json,"),
      ("JAKE_DESKTOP_FEED_INTERVAL_MS", "500"),
    ];
    let config = read(&source(&named), Path::new(""), PathBuf::new()).expect("loads");
    assert_eq!(config.desktop_feeds, ["http://a.test/latest.json", "http://b.test/latest.json"]);
    assert_eq!(config.desktop_feed_interval, Duration::from_millis(500));

    let off = [base[0], base[1], base[2], ("JAKE_DESKTOP_FEEDS", "off")];
    assert!(
      read(&source(&off), Path::new(""), PathBuf::new())
        .expect("loads")
        .desktop_feeds
        .is_empty()
    );
  }

  #[test]
  fn agent_orders_take_the_release_build_and_the_published_address_unless_told_otherwise() {
    let release = PathBuf::from("/release/agents");
    assert_eq!(
      read(&source(&REQUIRED), Path::new(""), release.clone()).err().expect("refused"),
      "JAKE_AGENT_DOWNLOAD_URL is not set: name the address this deployment publishes the agent builds at, or \
       set JAKE_AGENT_UPDATE=off."
    );
    let published = [REQUIRED[0], REQUIRED[1], ("JAKE_AGENT_DOWNLOAD_URL", "https://downloads.test/jake")];
    let config = read(&source(&published), Path::new(""), release.clone()).expect("loads");
    let update = config.agent_update.expect("on by default");
    assert_eq!(
      (update.build_dir, update.download_url.as_str()),
      (release.clone(), "https://downloads.test/jake")
    );

    let pairs = [
      REQUIRED[0],
      REQUIRED[1],
      ("JAKE_AGENT_BUILD_DIR", "/elsewhere"),
      ("JAKE_AGENT_DOWNLOAD_URL", "https://x.test/j"),
    ];
    let update = read(&source(&pairs), Path::new(""), release.clone())
      .expect("loads")
      .agent_update
      .expect("on");
    assert_eq!(
      (update.build_dir, update.download_url.as_str()),
      (PathBuf::from("/elsewhere"), "https://x.test/j")
    );

    let off = [REQUIRED[0], REQUIRED[1], ("JAKE_AGENT_UPDATE", "off")];
    let unordered = read(&source(&off), Path::new(""), release).expect("loads");
    assert!(unordered.agent_update.is_none());
    assert_eq!(unordered.engine_dir, PathBuf::from("/release/agents/control"));
    assert_eq!(
      error_of(&[REQUIRED[0], REQUIRED[1], ("JAKE_AGENT_UPDATE", "yes")]),
      "JAKE_AGENT_UPDATE must be on or off."
    );
  }

  #[test]
  fn honours_overrides() {
    let pairs = [
      REQUIRED[0],
      REQUIRED[1],
      ("JAKE_HUB_HOST", "127.0.0.1"),
      ("JAKE_HUB_PORT", "9000"),
      ("JAKE_CONTROL_PORT", "9001"),
      ("JAKE_AGENT_UPDATE", "off"),
    ];
    let config = read(&source(&pairs), Path::new(""), PathBuf::new()).expect("loads");
    assert_eq!((config.host.as_str(), config.port, config.control_port), ("127.0.0.1", 9000, 9001));
  }

  #[test]
  fn names_a_missing_or_malformed_key() {
    assert!(error_of(&[REQUIRED[1]]).starts_with("JAKE_SECRET is not set"));
    assert!(
      error_of(&[REQUIRED[0], ("JAKE_CONTROL_TOKEN", "")]).starts_with("JAKE_CONTROL_TOKEN is not set")
    );
    assert_eq!(
      error_of(&[REQUIRED[0], REQUIRED[1], ("JAKE_HUB_PORT", "eighty")]),
      "JAKE_HUB_PORT must be an integer."
    );
    assert_eq!(
      error_of(&[REQUIRED[0], REQUIRED[1], ("JAKE_CONTROL_PORT", "0")]),
      "JAKE_CONTROL_PORT must be a positive integer."
    );
    assert_eq!(
      error_of(&[REQUIRED[0], REQUIRED[1], ("JAKE_HUB_PORT", "70000")]),
      "JAKE_HUB_PORT must be a port number."
    );
  }

  #[test]
  fn the_file_sits_under_the_process_environment() {
    let path = std::env::temp_dir().join(format!("jake-hub-config-{}.env", std::process::id()));
    std::fs::write(
      &path,
      "# hub\nJAKE_SECRET=from-file\nJAKE_CONTROL_TOKEN=\"quoted\"\nJAKE_HUB_PORT=9001\nJAKE_AGENT_UPDATE=off\n",
    )
    .expect("writes");
    let process = HashMap::from([
      ("JAKE_HUB_ENV".to_owned(), path.display().to_string()),
      ("JAKE_SECRET".to_owned(), "from-env".to_owned()),
    ]);
    let config = read(&Source(merged(process).expect("reads")), Path::new(""), PathBuf::new());
    std::fs::remove_file(&path).expect("removes");
    let config = config.expect("loads");
    assert_eq!(
      (config.secret.as_str(), config.control_token.as_str(), config.port),
      ("from-env", "quoted", 9001)
    );
  }

  #[test]
  fn a_control_key_is_refused_where_it_is_the_agent_key() {
    let shared = [REQUIRED[0], REQUIRED[1], ("JAKE_AGENT_KEY", "k"), ("JAKE_CONTROL_KEY", "k")];
    assert_eq!(error_of(&shared), "JAKE_CONTROL_KEY must differ from JAKE_AGENT_KEY.");
    let distinct = [
      REQUIRED[0],
      REQUIRED[1],
      ("JAKE_AGENT_KEY", "k"),
      ("JAKE_CONTROL_KEY", "ck"),
      ("JAKE_AGENT_UPDATE", "off"),
    ];
    let config = read(&source(&distinct), Path::new(""), PathBuf::new()).expect("loads");
    assert_eq!(config.control_key.as_deref(), Some("ck"));
  }

  #[test]
  fn a_client_presents_a_scoped_credential_over_the_control_token() {
    let scoped = control(&source(&[REQUIRED[1], ("JAKE_CONTROL_CREDENTIAL", "u4.ab")])).expect("loads");
    assert_eq!((scoped.credential.as_str(), scoped.port), ("u4.ab", 8791));
    assert_eq!(control(&source(&[REQUIRED[1]])).expect("loads").credential, "c0nsole");
    assert!(
      control(&source(&[]))
        .err()
        .expect("refused")
        .starts_with("JAKE_CONTROL_TOKEN is not set")
    );
  }

  #[test]
  fn an_integer_is_read_from_the_front_of_a_value() {
    assert_eq!(leading_int("8790"), Some(8790));
    assert_eq!(leading_int(" 12abc"), Some(12));
    assert_eq!(leading_int("-3"), Some(-3));
    assert_eq!(leading_int("abc"), None);
    assert_eq!(leading_int("+"), None);
  }
}
