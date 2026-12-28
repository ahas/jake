// The remote controller: a BMO server's hosted console in a window of its own, carrying a built-in jake
// agent (docs/desktop.md).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use jake_agent::Log;
use jake_control::Control;
use jake_control::cuts::Cuts;
use jake_control::panel::Order;
use jake_control::platform::{LockNews, Native, native, report_lock};
use serde::Serialize;
use serde_json::{Value, json};
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::webview::NewWindowResponse;
use tauri::{App, AppHandle, Manager, RunEvent, State, WebviewUrl, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_deep_link::DeepLinkExt;
use tokio::sync::{mpsc, oneshot, watch};
use url::Url;

use crate::channel::{Channel, Feeds};
use crate::controller::{Controller, show_console, show_page};
use crate::desk::{Desk, Told};
use crate::follow::follow;
use crate::link::{Invitation, Invited};
use crate::navigation::Navigation;
use crate::pairing::{Console, Pc};
use crate::settings::{Change, Key, SettingsFile, SettingsView, Switch, Switches};
use crate::sign_in::{Alignment, Registration};
use crate::status::{AgentState, Status, View};
use crate::updates::{Moment, UpdateView, Updates};
use crate::vault::Vault;
use crate::{
  awake, bridge, controller, download, link, navigation, pause, server, sign_in, updates, vault, windows,
};

const TRAY: &str = "tray";

/// What the commands, the tray and the quit share.
struct Shared {
  /// The console the app runs on, none while the settings name no server.
  console: Option<Arc<Console>>,
  /// The account signed in on the app's window and the PC's pairing, none while the settings name no server.
  desk: Option<Arc<Desk>>,
  log: Log,
  status: watch::Sender<Status>,
  retries: mpsc::Sender<()>,
  quit: watch::Sender<bool>,
  course: Mutex<Option<tauri::async_runtime::JoinHandle<()>>>,
  settings: Mutex<SettingsFile>,
  switches: watch::Sender<Switches>,
  /// The update channel, which the updates follow.
  channel: watch::Sender<Channel>,
  /// Held so the lock's watch stays open on a platform that reports no lock.
  _locked: watch::Sender<bool>,
  /// The tray's starting-at-sign-in item, kept in step with the console's section.
  autostart: CheckMenuItem<Wry>,
  /// The person's sign-in registration, or why it cannot be made.
  registration: Result<Registration, String>,
  /// How much work the built-in agent carries for the hub.
  carrying: watch::Sender<usize>,
  /// The PC's controls, which `bmo/pc` reaches through the built-in agent.
  control: Arc<Control<Native>>,
  /// The app's quiet updates, where its build checks for any.
  updates: Option<Arc<Updates>>,
  /// The invitation a link hands the course for its pairing (docs/desktop.md, 「Opening from a link」).
  invitations: watch::Sender<Option<Invited>>,
  /// Whether a link's question to change the server stands, so a second link is not asked over it.
  asking: AtomicBool,
  /// The number the next additional window's label carries, so no label is ever made twice.
  next_window: AtomicU32,
  /// The app's config directory, where the settings and the pending invitation are kept.
  config_dir: PathBuf,
}

/// The main window, as the controller asks things of it.
struct MainWindow(AppHandle);

impl controller::Window for MainWindow {
  fn open(&self, url: &Url) {
    if let Some(window) = self.0.get_webview_window(windows::FIRST) {
      let _ = window.navigate(url.clone());
    }
  }

  fn open_local(&self) {
    self.open(&navigation::local_page());
    // The bundled page tells of a console that cannot be reached: with the first window hidden and
    // another standing, bring the first out too, so the telling is never left on a hidden window.
    let standing = standing(&self.0);
    let hidden = standing.iter().any(|window| window.label == windows::FIRST && !window.shown);
    let other_shown = standing.iter().any(|window| window.label != windows::FIRST && window.shown);
    if hidden && other_shown {
      show_first(&self.0);
    }
  }

  fn tell(&self, message: String) {
    let app = self.0.clone();
    tauri::async_runtime::spawn(async move {
      message_box(&app, message, Buttons::Ok).await;
    });
  }
}

/// The answers a message box offers.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Buttons {
  Ok,
  YesNo,
}

/// Show a native message box over the window the person is most likely meaning, made on the main thread
/// as the system's toolkit asks and waited on apart from it; whether the person answered yes.
async fn message_box(app: &AppHandle, message: String, buttons: Buttons) -> bool {
  let (answer, answered) = oneshot::channel();
  let handle = app.clone();
  let shown = app.run_on_main_thread(move || {
    let mut dialog = rfd::AsyncMessageDialog::new()
      .set_title("BMO")
      .set_description(message)
      .set_level(match buttons {
        Buttons::Ok => rfd::MessageLevel::Warning,
        Buttons::YesNo => rfd::MessageLevel::Info,
      })
      .set_buttons(match buttons {
        Buttons::Ok => rfd::MessageButtons::Ok,
        Buttons::YesNo => rfd::MessageButtons::YesNo,
      });
    if let Some(label) = windows::to_front(&standing(&handle))
      && let Some(window) = handle.get_webview_window(&label)
    {
      dialog = dialog.set_parent(&window);
    }
    let shown = dialog.show();
    std::thread::spawn(move || {
      let _ = answer.send(tauri::async_runtime::block_on(shown));
    });
  });
  shown.is_ok() && answered.await == Ok(rfd::MessageDialogResult::Yes)
}

/// The status as the bundled page draws it.
#[tauri::command]
fn status(shared: State<'_, Shared>) -> View {
  shared.status.borrow().view()
}

/// Try the console again, and show it if it answers; with no server named there is none to try.
#[tauri::command]
async fn console(app: AppHandle, shared: State<'_, Shared>) -> Result<(), ()> {
  if let Some(console) = &shared.console {
    show_console(console, &MainWindow(app), &shared.status, &shared.log).await;
  }
  Ok(())
}

/// Open another window on the console's first page, signed in as the first window is: the bridge's call
/// behind the console's 새 창 button and shortcut, which says in a message box what it could not open
/// (docs/desktop.md, 「More than one window」).
#[tauri::command]
async fn new_window(app: AppHandle) -> Result<(), ()> {
  open_new_window(app).await;
  Ok(())
}

/// Name the server the app connects to, from the bundled page: true where the app now starts again on
/// it, false where it is the server the app runs on. A refusal says why in the person's words.
#[tauri::command]
async fn set_console(app: AppHandle, address: String) -> Result<bool, String> {
  change_console(&app, &address).await
}

/// Look again for an installed agent.
#[tauri::command]
fn retry(shared: State<'_, Shared>) {
  let _ = shared.retries.try_send(());
}

/// Sign in on the console again from the bundled page, or with another account, which signs the account signed in out
/// first; the console then tells the app who signed in, which connects the PC for them (docs/desktop.md, 「Signing in
/// on the app」).
#[tauri::command]
async fn sign_in(app: AppHandle, shared: State<'_, Shared>, other: bool) -> Result<(), ()> {
  if let Some(console) = &shared.console {
    let page = navigation::login_page(console.base(), other);
    show_page(console, &page, &MainWindow(app), &shared.status, &shared.log).await;
  }
  Ok(())
}

/// What the app answers the console of the PC's pairing: the code the console approves for the account signing in or
/// signed in, none where it needs none.
#[derive(Serialize)]
struct PairingAnswer {
  pairing: Option<String>,
}

/// The code of the PC's open pairing, a pairing asked where none is open, which the sign-in on the app's window carries
/// so the PC connects for the account that signs in (docs/desktop.md, 「Signing in on the app」); none where the
/// console cannot be asked.
#[tauri::command]
async fn desktop_pairing(shared: State<'_, Shared>) -> Result<PairingAnswer, ()> {
  let pairing = match &shared.desk {
    Some(desk) => desk.code().await.ok(),
    None => None,
  };
  Ok(PairingAnswer { pairing })
}

/// The console says who is signed in on the app's window, by the account's user id, none once nobody is: the PC is
/// served for that account, and nobody signed in serves none. For an account whose machine the app does not keep, the
/// answer is the code the console approves for it (docs/desktop.md, 「Signing in on the app」).
#[tauri::command]
async fn desktop_session(shared: State<'_, Shared>, account: Option<String>) -> Result<PairingAnswer, ()> {
  let account = account.filter(|account| !account.is_empty());
  let pairing = match &shared.desk {
    Some(desk) => desk.tell(account).await,
    None => None,
  };
  Ok(PairingAnswer { pairing })
}

/// Leave the machine to the built-in agent from the state an installed agent held it off in: the settings' use of
/// the installed agent is turned off, the installed agent left as it is (docs/desktop.md, 「One agent per name」).
#[tauri::command]
async fn switch_agent(app: AppHandle) -> Result<(), ()> {
  let shared = app.state::<Shared>();
  controller::use_built_in(&shared.status, &shared.retries, &shared.log, || {
    change(&app, Switch::UseInstalledAgent, false)
  });
  Ok(())
}

/// The update the window's top bar offers, none where nothing is kept or the build checks for none
/// (docs/desktop.md, 「Updating quietly」).
#[tauri::command]
fn update(shared: State<'_, Shared>) -> UpdateView {
  shared.updates.as_ref().map(|updates| updates.view()).unwrap_or_default()
}

/// Install the update the top bar offers now, the built-in agent stopped first, and start again on it with the
/// window shown; it answers before the app ends.
#[tauri::command]
fn install_update(app: AppHandle, shared: State<'_, Shared>) -> Result<(), String> {
  let updates = shared.updates.as_ref().ok_or(updates::NOTHING_KEPT)?;
  updates.install_now(&app, |app| async move { stop_agent(&app).await })
}

/// The settings as the console draws them, and who draws the window's controls; the bridge's read.
#[tauri::command]
fn settings(shared: State<'_, Shared>) -> SettingsView {
  settings_view(&shared)
}

/// Change one setting, a switch turned on or off, the update channel chosen or the server named; it is
/// written and takes effect at once, the server by the app starting again on it. The key is read as a
/// switch's, the channel's or the server's and `on` as a boolean, or the call is refused; a key given
/// the other kind's value, or none, a value of the wrong kind and a switch this platform does not offer
/// are refused before anything is written.
#[tauri::command]
async fn change_setting(
  app: AppHandle,
  setting: Key,
  on: Option<bool>,
  value: Option<Value>,
) -> Result<SettingsView, String> {
  match Change::read(setting, on, value)? {
    Change::Switch(switch, on) => change(&app, switch, on)?,
    Change::Channel(channel) => change_channel(&app, channel)?,
    Change::Console(address) => {
      change_console(&app, &address).await?;
    }
  }
  Ok(settings_view(&app.state::<Shared>()))
}

fn settings_view(shared: &Shared) -> SettingsView {
  let file = shared.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
  // The server the file names, which is the one the app runs on until a change starts it again on another.
  let console = file.settings().console;
  shared
    .switches
    .borrow()
    .view(*shared.channel.borrow(), console.as_ref(), file.unreadable(), true)
}

/// Name the server the app connects to: the address is read, asked whether it is a BMO console and
/// written; the credential paired with the server before it is forgotten, and the app starts again on
/// the new one, which pairs anew. The app starts again because the bridge granted to the old server's
/// origin cannot be withdrawn while it runs. The same address changes nothing; whether the app starts
/// again is the answer.
async fn change_console(app: &AppHandle, address: &str) -> Result<bool, String> {
  move_to(app, server::entered(address)?, None).await
}

/// Move to the server at `console`, as a change of server does; an invitation a link carried is kept for the new
/// start, which pairs with it.
async fn move_to(app: &AppHandle, console: Url, invitation: Option<&Invitation>) -> Result<bool, String> {
  let shared = app.state::<Shared>();
  let before = shared.console.as_ref().map(|before| before.base().clone());
  if before.as_ref() == Some(&console) {
    return Ok(false);
  }
  Console::new(console.clone()).answers_as_bmo().await?;
  {
    let mut file = shared.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(reason) = file.unreadable() {
      return Err(format!("설정 파일을 읽을 수 없어 변경할 수 없습니다. {reason}"));
    }
    file.set_console(&console)?;
  }
  shared.log.info(
    "server-changed",
    json!({ "from": before.as_ref().map(Url::as_str), "to": console.as_str() }),
  );
  if let Some(before) = before {
    forget_kept(before, &shared.log).await;
  }
  // An invitation that cannot be kept leaves the new start to pair as any first start does.
  if let Some(invitation) = invitation
    && let Err(error) = link::keep_pending(&shared.config_dir, invitation, SystemTime::now())
  {
    shared.log.warn("invitation-not-kept", json!({ "error": error.to_string() }));
  }
  stop_then(app, restart);
  Ok(true)
}

/// Delete the credential an earlier app kept in the system's store for `console`, which no run reads any more
/// (docs/desktop.md, 「The credential lives with the run」).
async fn forget_kept(console: Url, log: &Log) {
  if let Ok(Err(reason)) = tokio::task::spawn_blocking(move || vault::forget_kept(&console)).await {
    log.warn("credential-not-forgotten", json!({ "reason": reason }));
  }
}

/// What a link's invitation is answered by in an app already connected to its server: the PC stays connected for the
/// account signed in, and a sign-in on the app connects it for another (docs/desktop.md, 「Opening from a link」).
const ALREADY_CONNECTED: &str = "이 PC는 이 BMO 서버에 이미 연결되어 있습니다.\n초대받은 계정으로 연결하려면 앱에서 그 계정으로 로그인합니다.";

/// Start the app again with the arguments it was started with but a link, which the new start must not act on
/// again: what it carries crosses in the pending file alone.
fn restart(app: &AppHandle) {
  let mut env = app.env();
  env.args_os = env
    .args_os
    .into_iter()
    .enumerate()
    .filter(|(at, arg)| *at == 0 || !link::is_link(arg))
    .map(|(_, arg)| arg)
    .collect();
  let handle = app.clone();
  // The runtime's own restart frees what the app holds, the single-instance lock among it, on the main thread
  // before it starts the new process; this does the same with the arguments it is given.
  if app
    .run_on_main_thread(move || {
      handle.cleanup_before_exit();
      tauri::process::restart(&env);
    })
    .is_err()
  {
    app.restart();
  }
}

/// Act on a link the app was handed (docs/desktop.md, 「Opening from a link」): one refused is logged and said; one
/// to the server the app runs on hands its invitation to the course; one to another server asks the person, once,
/// before the app moves to it.
async fn open_link(app: AppHandle, link: String) {
  let shared = app.state::<Shared>();
  reveal(&app);
  let invitation = match link::read(&link) {
    Ok(invitation) => invitation,
    Err(reason) => {
      shared.log.warn("link-refused", json!({ "reason": reason }));
      message_box(&app, format!("이 링크를 열 수 없습니다.\n{reason}"), Buttons::Ok).await;
      return;
    }
  };
  let before = shared.console.as_ref().map(|console| console.base().clone());
  if before.as_ref() == Some(&invitation.server) {
    // An app already connected to the server never passes the link over unsaid.
    if !hand_to_course(&shared, invitation) {
      message_box(&app, ALREADY_CONNECTED.to_owned(), Buttons::Ok).await;
    }
    return;
  }
  if shared.asking.swap(true, Ordering::SeqCst) {
    shared
      .log
      .info("link-ignored-while-asking", json!({ "server": invitation.server.as_str() }));
    return;
  }
  let mut question = format!("이 서버에 연결할까요?\n{}", authority(&invitation.server));
  if let Some(before) = &before {
    question.push_str(&format!(
      "\n\n지금 연결된 서버({})의 연결 정보는 이 앱에서 삭제됩니다.",
      authority(before)
    ));
  }
  let yes = message_box(&app, question, Buttons::YesNo).await;
  shared
    .log
    .info("link-asked", json!({ "server": invitation.server.as_str(), "yes": yes }));
  if yes && let Err(reason) = move_to(&app, invitation.server.clone(), Some(&invitation)).await {
    shared
      .log
      .warn("link-server-refused", json!({ "server": invitation.server.as_str(), "reason": reason }));
    message_box(&app, format!("이 서버에 연결하지 못했습니다.\n{reason}"), Buttons::Ok).await;
  }
  shared.asking.store(false, Ordering::SeqCst);
}

/// A server's host and port, as the person is shown it.
fn authority(server: &Url) -> String {
  match (server.host_str(), server.port()) {
    (Some(host), Some(port)) => format!("{host}:{port}"),
    (Some(host), None) => host.to_owned(),
    (None, _) => server.to_string(),
  }
}

/// Hand an invitation for the server the app runs on to the course, which approves the PC's pairing with it; whether
/// it was handed. A machine serving has nothing to pair, and its caller says the PC is connected already.
fn hand_to_course(shared: &Shared, invitation: Invitation) -> bool {
  let agent = shared.status.borrow().agent.clone();
  match agent {
    AgentState::Starting
    | AgentState::SignedOut
    | AgentState::Joining
    | AgentState::PairingFailed(_)
    | AgentState::Removed => {
      shared.log.info("invitation-handed", json!({ "server": invitation.server.as_str() }));
      shared.invitations.send_replace(Some(Invited::new(invitation.invite)));
      true
    }
    state => {
      shared.log.info(
        "link-nothing-to-pair",
        json!({ "server": invitation.server.as_str(), "state": format!("{state:?}") }),
      );
      false
    }
  }
}

/// Write the update channel and hand it to the updates, which ask its feed at once.
fn change_channel(app: &AppHandle, channel: Channel) -> Result<(), String> {
  let shared = app.state::<Shared>();
  let mut file = shared.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
  if let Some(reason) = file.unreadable() {
    return Err(reason.to_owned());
  }
  file.set_channel(channel)?;
  drop(file);
  shared.channel.send_replace(channel);
  Ok(())
}

/// Write a setting and hand it to what acts on it; starting at sign-in is registered first, and a
/// registration the system refuses changes nothing.
fn change(app: &AppHandle, switch: Switch, on: bool) -> Result<(), String> {
  let shared = app.state::<Shared>();
  let mut file = shared.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
  if let Some(reason) = file.unreadable() {
    return Err(reason.to_owned());
  }
  let signing_in = switch == Switch::StartAtSignIn;
  if signing_in {
    shared.registration.as_ref().map_err(String::clone)?.set(on)?;
  }
  let switches = file.set(switch, on).inspect_err(|_| {
    if let (true, Ok(registration)) = (signing_in, &shared.registration) {
      let _ = registration.set(!on);
    }
  })?;
  drop(file);
  shared.switches.send_replace(switches);
  if signing_in {
    let _ = shared.autostart.set_checked(on);
  }
  Ok(())
}

/// Bring the sign-in registration into line with the setting as the app starts; the switches as they
/// then stand.
fn align_sign_in(
  registration: &Result<Registration, String>,
  file: &mut SettingsFile,
  log: &Log,
) -> Switches {
  let switches = file.settings().switches;
  let registration = match registration {
    Ok(registration) => registration,
    Err(reason) => {
      log.warn("autostart-unavailable", json!({ "reason": reason }));
      return switches;
    }
  };
  let alignment = sign_in::align(switches.stated(Switch::StartAtSignIn), registration.is_set());
  let registering = match alignment {
    Alignment::Adopt(on) => {
      return file
        .set(Switch::StartAtSignIn, on)
        .unwrap_or_else(|_| switches.with(Switch::StartAtSignIn, on));
    }
    Alignment::Keep => return switches,
    Alignment::Register => registration.set(true),
    Alignment::Unregister => registration.set(false),
  };
  if let Err(error) = registering {
    log.warn(
      "autostart-not-aligned",
      json!({ "alignment": format!("{alignment:?}"), "error": error }),
    );
  }
  switches
}

/// How each of the app's windows stands.
fn standing(app: &AppHandle) -> Vec<windows::Standing> {
  app
    .webview_windows()
    .iter()
    .map(|(label, window)| windows::Standing {
      label: label.clone(),
      shown: window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false),
      focused: window.is_focused().unwrap_or(false),
    })
    .collect()
}

/// Bring the window the person is most likely meaning forward: the focused one, else the shown first
/// window, else the most recently opened shown additional window, else the first window itself.
fn reveal(app: &AppHandle) {
  if let Some(label) = windows::to_front(&standing(app))
    && let Some(window) = app.get_webview_window(&label)
  {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
  }
}

/// Show the first window wherever another stands forward: the tray's console and server pages run there.
fn show_first(app: &AppHandle) {
  if let Some(window) = app.get_webview_window(windows::FIRST) {
    let _ = window.unminimize();
    let _ = window.show();
    let _ = window.set_focus();
  }
}

fn open_in_browser(url: &Url, log: &Log) {
  if let Err(error) = tauri_plugin_opener::open_url(url.as_str(), None::<&str>) {
    log.warn("browser-not-opened", json!({ "url": url.as_str(), "error": error.to_string() }));
  }
}

/// Stop the built-in agent and wait for its course to end, then hand over to `then`.
fn stop_then(app: &AppHandle, then: impl FnOnce(&AppHandle) + Send + 'static) {
  let app = app.clone();
  tauri::async_runtime::spawn(async move {
    stop_agent(&app).await;
    then(&app);
  });
}

/// Stop the built-in agent and wait for its course to end.
async fn stop_agent(app: &AppHandle) {
  let course = {
    let shared = app.state::<Shared>();
    shared.quit.send_replace(true);
    shared.course.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take()
  };
  if let Some(course) = course {
    let _ = course.await;
  }
}

/// Quit: the built-in agent stopped, an update kept for its moment installed, then the app ended.
fn quit(app: &AppHandle) {
  let app = app.clone();
  tauri::async_runtime::spawn(async move {
    stop_agent(&app).await;
    let updates = app.state::<Shared>().updates.clone();
    if let Some(updates) = updates {
      updates.install(&app, Moment::Quit, || async {}).await;
    }
    app.exit(0);
  });
}

/// Whether the app is quiet enough to be replaced: no window shown, the PC not being connected, nothing the agent
/// carries and no controller attached to the PC.
fn idle(app: &AppHandle) -> bool {
  let Some(shared) = app.try_state::<Shared>() else {
    return false;
  };
  // No window shown at all: a quiet update must not start the app again while an additional window is
  // in use, the first alone being hidden.
  let hidden = standing(app).iter().all(|window| !window.shown);
  let joining = matches!(shared.status.borrow().agent, AgentState::Joining);
  hidden && !joining && *shared.carrying.borrow() == 0 && !shared.control.attached()
}

/// Act on an item of the tray's menu.
fn on_menu(app: &AppHandle, id: &str) {
  match id {
    "open" => {
      show_first(app);
      let app = app.clone();
      tauri::async_runtime::spawn(async move {
        let shared = app.state::<Shared>();
        if let Some(console) = &shared.console {
          show_console(console, &MainWindow(app.clone()), &shared.status, &shared.log).await;
        }
      });
    }
    "new-window" => {
      // A window is never made inside the tray's event handler: on Windows that stops the app.
      let app = app.clone();
      tauri::async_runtime::spawn(open_new_window(app));
    }
    "server" => {
      show_first(app);
      controller::Window::open(&MainWindow(app.clone()), &navigation::server_page());
    }
    "autostart" => {
      let shared = app.state::<Shared>();
      let wanted = shared.autostart.is_checked().unwrap_or(false);
      if let Err(error) = change(app, Switch::StartAtSignIn, wanted) {
        shared.log.warn("autostart-not-changed", json!({ "error": error }));
        let _ = shared.autostart.set_checked(!wanted);
      }
    }
    "control-cut" => order_control(app, Order::CutAll),
    "control-allow" => order_control(app, Order::AllowAll),
    "quit" => quit(app),
    _ => {}
  }
}

/// The person's cut or return of every controller, from the tray.
fn order_control(app: &AppHandle, order: Order) {
  let app = app.clone();
  tauri::async_runtime::spawn(async move {
    let shared = app.state::<Shared>();
    if let Err(error) = shared.control.obey(order).await {
      shared.log.warn("control-cuts-not-written", json!({ "error": error.to_string() }));
    }
  });
}

/// The window with no native title bar or menu bar (docs/desktop.md, 「The window's frame」): undecorated,
/// the page drawing the controls, where Tauri offers no overlay title bar; on macOS an overlay title
/// bar with its title hidden, the system's buttons inset over the page.
#[cfg(not(target_os = "macos"))]
fn frameless<'a, M: Manager<Wry>>(
  builder: WebviewWindowBuilder<'a, Wry, M>,
) -> WebviewWindowBuilder<'a, Wry, M> {
  builder.decorations(false)
}

#[cfg(target_os = "macos")]
fn frameless<'a, M: Manager<Wry>>(
  builder: WebviewWindowBuilder<'a, Wry, M>,
) -> WebviewWindowBuilder<'a, Wry, M> {
  builder.title_bar_style(tauri::TitleBarStyle::Overlay).hidden_title(true)
}

/// One of the app's windows, the first or an additional one, on the page at `url`, shown or hidden:
/// every window is made here, so each carries the same frame, dropped files, downloads, navigation and
/// outside links. It is called from the `App` as the app sets up and from its `AppHandle` when a window
/// opens later, off the main thread, where Windows asks for it.
fn window<M: Manager<Wry>>(
  manager: &M,
  label: &str,
  url: WebviewUrl,
  visible: bool,
  console: Option<&Url>,
  log: &Log,
) -> tauri::Result<()> {
  let console = console.cloned();
  let label = label.to_owned();
  let first = !windows::is_extra(&label);
  let downloading = (console.clone(), log.clone());
  let navigating = (console.clone(), log.clone());
  let opening = (console, log.clone(), manager.app_handle().clone(), label.clone());
  let builder = frameless(WebviewWindowBuilder::new(manager, label.clone(), url))
    .title("BMO")
    .inner_size(1280.0, 860.0)
    .min_inner_size(360.0, 560.0)
    .visible(visible)
    // Files dropped on the window reach the console's own drop events (docs/desktop.md, 「Dropping files」).
    .disable_drag_drop_handler()
    .on_navigation(move |url| {
      let (console, log) = &navigating;
      match navigation::decide(url, console.as_ref()) {
        Navigation::Stay => true,
        Navigation::Browser => {
          open_in_browser(url, log);
          false
        }
        Navigation::Refuse => false,
      }
    })
    .on_new_window(move |url, _| {
      let (console, log, app, label) = &opening;
      match navigation::decide(&url, console.as_ref()) {
        Navigation::Stay => {
          if let Some(window) = app.get_webview_window(label) {
            let _ = window.navigate(url);
          }
        }
        Navigation::Browser => open_in_browser(&url, log),
        Navigation::Refuse => {}
      }
      NewWindowResponse::Deny
    });
  // A file the console hands over lands in the Downloads folder and is shown there (docs/desktop.md, 「Downloads」).
  // Linux's windows share one web context and stack a download handler per window, so only the first
  // answers a download there; elsewhere each window answers its own.
  let builder = if first || !cfg!(target_os = "linux") {
    builder.on_download(move |webview, event| {
      let (console, log) = &downloading;
      download::handle(&webview, event, console.as_ref(), log)
    })
  } else {
    drop(downloading);
    builder
  };
  let window = builder.build()?;
  // Closing follows what the app holds beside this window: the first hides and an additional one goes,
  // and only the last shown window's close is the settings' to decide.
  let closing = window.clone();
  window.on_window_event(move |event| {
    if let WindowEvent::CloseRequested { api, .. } = event {
      let app = closing.app_handle();
      let other_shown = standing(app).iter().any(|other| other.shown && other.label != label);
      let to_tray = app
        .try_state::<Shared>()
        .is_none_or(|shared| shared.switches.borrow().on(Switch::CloseToTray));
      match windows::closing(first, other_shown, to_tray) {
        windows::Closing::Hide => {
          api.prevent_close();
          let _ = closing.hide();
        }
        // The window goes on its own, the runtime closing it as the event asks.
        windows::Closing::Destroy => {}
        windows::Closing::Quit => {
          api.prevent_close();
          quit(app);
        }
      }
    }
  });
  Ok(())
}

/// Open another window on the console's first page, signed in as the first window is: the windows share
/// the app's web storage, so the person can hold another room or screen beside it. The console is asked
/// whether it answers before the window is made, since a frameless window on a dead address would offer
/// no way out; a console that does not answer and a window that cannot be made are both said. With no
/// server named the bundled page stands in the first window alone, so that is shown instead.
async fn open_new_window(app: AppHandle) {
  let shared = app.state::<Shared>();
  let Some(console) = shared.console.clone() else {
    show_first(&app);
    return;
  };
  let base = console.base().clone();
  let log = shared.log.clone();
  if let Err(reason) = console.reachable().await {
    log.warn("new-window-unreachable", json!({ "reason": reason }));
    message_box(&app, format!("새 창을 열지 못했습니다.\n{reason}"), Buttons::Ok).await;
    return;
  }
  let label = windows::extra(shared.next_window.fetch_add(1, Ordering::SeqCst));
  match window(&app, &label, WebviewUrl::External(base.clone()), true, Some(&base), &log) {
    Ok(()) => log.info("new-window-opened", json!({ "window": label })),
    Err(error) => {
      log.warn("new-window-not-opened", json!({ "window": label, "error": error.to_string() }));
      message_box(&app, format!("새 창을 열지 못했습니다.\n{error}"), Buttons::Ok).await;
    }
  }
}

/// The tray icon and its menu, opening with the quiet line of the version the app updated itself to where it did;
/// the starting-at-sign-in item is handed back to be kept in step.
fn tray(app: &App, starting: bool, updated: Option<&str>) -> tauri::Result<CheckMenuItem<Wry>> {
  let updated = updated
    .map(|version| MenuItem::with_id(app, "updated", updates::updated_line(version), false, None::<&str>))
    .transpose()?;
  let open = MenuItem::with_id(app, "open", "콘솔 열기", true, None::<&str>)?;
  let new_window = MenuItem::with_id(app, "new-window", "새 창", true, None::<&str>)?;
  let server = MenuItem::with_id(app, "server", "서버 변경", true, None::<&str>)?;
  let autostart =
    CheckMenuItem::with_id(app, "autostart", "로그인할 때 시작", true, starting, None::<&str>)?;
  let quit = MenuItem::with_id(app, "quit", "종료", true, None::<&str>)?;
  let (first, second) = (PredefinedMenuItem::separator(app)?, PredefinedMenuItem::separator(app)?);
  let after_update = PredefinedMenuItem::separator(app)?;
  let mut items: Vec<&dyn IsMenuItem<Wry>> = Vec::new();
  if let Some(updated) = &updated {
    items.extend([updated as &dyn IsMenuItem<Wry>, &after_update]);
  }
  items.extend([&open as &dyn IsMenuItem<Wry>, &new_window, &server, &first, &autostart, &second]);
  // Only Windows is seen and worked.
  let (_, [(cut_words, _), (allow_words, _)]) = jake_control::panel::tray();
  let cut = MenuItem::with_id(app, "control-cut", cut_words, true, None::<&str>)?;
  let allow = MenuItem::with_id(app, "control-allow", allow_words, true, None::<&str>)?;
  let third = PredefinedMenuItem::separator(app)?;
  if cfg!(windows) {
    items.extend([&cut as &dyn IsMenuItem<Wry>, &allow, &third]);
  }
  items.push(&quit);
  let menu = Menu::with_items(app, &items)?;
  let icon = app
    .default_window_icon()
    .cloned()
    .ok_or(tauri::Error::InvalidIcon(std::io::Error::other("the app carries no icon")))?;
  TrayIconBuilder::with_id(TRAY)
    .icon(icon)
    .tooltip("BMO")
    .menu(&menu)
    .show_menu_on_left_click(false)
    .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
    .on_tray_icon_event(|tray, event| {
      if let TrayIconEvent::Click {
        button: MouseButton::Left,
        button_state: MouseButtonState::Up,
        ..
      } = event
      {
        reveal(tray.app_handle());
      }
    })
    .build(app)?;
  Ok(autostart)
}

fn setup(app: &mut App, updates: Option<Result<Feeds, String>>) -> Result<(), Box<dyn std::error::Error>> {
  crate::settings::keep_version(app.package_info().version.to_string());
  let log = Log::open(app.path().app_local_data_dir()?.join("agent.log"));
  let mut file = SettingsFile::open(&app.path().app_config_dir()?);
  if let Some(reason) = file.unreadable() {
    log.warn("settings-unreadable", json!({ "reason": reason }));
  }
  let settings = file.settings();
  let registration = Registration::new(&app.package_info().name);
  let switches = align_sign_in(&registration, &mut file, &log);
  let console = settings.console.clone().map(|base| Arc::new(Console::new(base)));
  let base = console.as_ref().map(|console| console.base().clone());
  let status = watch::Sender::new(Status::default());
  if console.is_none() {
    status.send_modify(|status| status.agent = AgentState::NoServer);
  }
  // An invitation carried across the start that moved the app to this server pairs it (docs/desktop.md,
  // 「Opening from a link」); the file is taken whatever it holds, so it is acted on once at most.
  let config_dir = app.path().app_config_dir()?;
  let invitations = watch::Sender::new(None);
  match link::take_pending(&config_dir, SystemTime::now()) {
    Ok(Some(pending)) if Some(&pending.server) == base.as_ref() => {
      log.info("invitation-carried", json!({ "server": pending.server.as_str() }));
      invitations.send_replace(Some(Invited::new(pending.invite)));
    }
    Ok(Some(pending)) => log.warn("invitation-dropped", json!({ "server": pending.server.as_str() })),
    Ok(None) => {}
    Err(reason) => log.warn("invitation-unreadable", json!({ "reason": reason })),
  }
  let (retries, retried) = mpsc::channel(1);
  let (quit, quitting) = watch::channel(false);
  let kept = app.path().app_local_data_dir()?.join("update");
  let updates = updates.map(|feeds| (Updates::new(kept, log.clone()), feeds));
  let started = updates
    .as_ref()
    .map(|(updates, _)| updates.started(&app.package_info().version.to_string()))
    .unwrap_or_default();

  // With no server named the window always opens, since only the person can name one; started again by a quiet
  // update, the app opens none, as its window was hidden when it was replaced, and by an update the person pressed,
  // it opens it.
  let visible = console.is_none()
    || started.shown
    || (!started.hidden && sign_in::opens_window(std::env::args(), &switches));
  window(app, windows::FIRST, WebviewUrl::App("index.html".into()), visible, base.as_ref(), &log)?;
  // The console's pages get the bridge alone, scoped to the address the app opens and to every window
  // the app may open, and no page at all while it names none (docs/desktop.md, 「The window and what
  // the console may call」).
  if let Some(capability) = bridge::for_server(base.as_ref(), &[windows::FIRST, windows::EXTRA_PATTERN]) {
    app.add_capability(capability)?;
  }
  let autostart = tray(app, switches.on(Switch::StartAtSignIn), started.updated.as_deref())?;

  let switches = watch::Sender::new(switches);
  // The channel the settings name, else the one the app's own version came out on (docs/desktop.md, 「The update
  // channel」).
  let channel =
    watch::Sender::new(settings.channel.unwrap_or_else(|| Channel::of_build(&app.package_info().version)));
  let carrying = watch::Sender::new(0);
  let hub_notices = updates::HubNotices::default();
  let locked = watch::Sender::new(false);
  let lock_log = log.clone();
  report_lock(locked.clone(), move |news| match news {
    LockNews::Locked => lock_log.info("session-locked", json!({})),
    LockNews::Unlocked => lock_log.info("session-unlocked", json!({})),
    LockNews::Unread(reason) => lock_log.warn("session-lock-unread", json!({ "reason": reason })),
  });
  let (cuts, unread) = Cuts::load_app(config_dir.join("control-cuts.json"));
  if let Some(reason) = unread {
    log.warn("control-cuts-unread", json!({ "reason": reason }));
  }
  let control = Control::new(native(), cuts, locked.subscribe());
  let (controls, streams) = mpsc::unbounded_channel();
  let control_log = log.clone();
  tauri::async_runtime::spawn(
    control
      .clone()
      .serve_app(streams, move |event, reason| control_log.warn(event, json!({ "reason": reason }))),
  );
  let paused = watch::Sender::new(false);
  let pausing = paused.subscribe();
  tauri::async_runtime::spawn(follow(locked.subscribe(), switches.subscribe(), pause::paused, paused));
  let awake = watch::Sender::new(false);
  let staying_awake = awake.subscribe();
  tauri::async_runtime::spawn(follow(switches.subscribe(), status.subscribe(), awake::wanted, awake));
  tauri::async_runtime::spawn(awake::hold(staying_awake, log.clone()));

  // The built-in agent's hello names the app's own instance, kept beside the settings (docs/desktop.md, 「Signing in on
  // the app」).
  let (instance, unkept) =
    jake_agent::instance::kept_at(&app.path().app_config_dir()?.join("agent-instance"));
  if let Some(reason) = unkept {
    log.warn("instance-not-kept", json!({ "reason": reason }));
  }
  // It names the machine too, kept beside the instance where reading it starts a Windows program (docs/desktop.md,
  // 「Signing in on the app」).
  let machine =
    jake_agent::machine::fingerprint(&app.path().app_config_dir()?.join("agent-machine-fingerprint"));
  if let Some(reason) = &machine.unkept {
    log.warn("machine-not-kept", json!({ "reason": reason }));
  }

  // The PC's pairing is asked with its fingerprint and its computer name, which its node is shown by (docs/desktop.md,
  // 「Signing in on the app」).
  let pc = Pc {
    machine: machine.fingerprint.clone(),
    computer: jake_agent::machine::computer_name(),
  };
  let desk = console.clone().map(|console| {
    let kept = console.base().clone();
    let forgetting = log.clone();
    tauri::async_runtime::spawn(async move { forget_kept(kept, &forgetting).await });
    let vault = Arc::new(Vault::new());
    (Desk::new(console, vault.clone(), pc, log.clone()), vault)
  });

  // The tray's tooltip follows the status, and the console saying nobody is signed in shows the window, since the PC
  // connects only once somebody signs in on it.
  let mut shown = status.subscribe();
  let handle = app.handle().clone();
  let saying = desk.as_ref().map(|(desk, _)| desk.told());
  tauri::async_runtime::spawn(async move {
    let mut signed_out = false;
    loop {
      let now = shown.borrow_and_update().clone();
      let out = now.agent == AgentState::SignedOut
        && saying.as_ref().is_some_and(|told| *told.borrow() == Told::SignedOut);
      if out && !signed_out {
        reveal(&handle);
      }
      signed_out = out;
      if let Some(tray) = handle.tray_by_id(TRAY) {
        let _ = tray.set_tooltip(Some(now.tooltip()));
      }
      if shown.changed().await.is_err() {
        return;
      }
    }
  });

  // The course runs on a named server alone; with none, the bundled page asks for one and the app starts
  // again on it.
  let course = console.clone().zip(desk.clone()).map(|(console, (desk, vault))| {
    tauri::async_runtime::spawn(
      Controller {
        console,
        vault,
        desk,
        log: log.clone(),
        window: Arc::new(MainWindow(app.handle().clone())),
        status: status.clone(),
        quit: quitting,
        paused: pausing,
        retries: retried,
        switches: switches.subscribe(),
        carrying: carrying.clone(),
        controls,
        instance: instance.clone(),
        machine: machine.fingerprint.clone(),
        invitations: invitations.clone(),
        hub_notices: hub_notices.clone(),
        paired_afresh: AtomicBool::new(false),
      }
      .run(),
    )
  });
  let updates = match updates {
    Some((updates, Ok(feeds))) => {
      let handle = app.handle().clone();
      tauri::async_runtime::spawn(updates::keep_updated(
        handle.clone(),
        updates.clone(),
        feeds,
        channel.subscribe(),
        hub_notices,
      ));
      tauri::async_runtime::spawn(updates::install_when_idle(
        handle,
        updates.clone(),
        idle,
        |app| async move {
          stop_agent(&app).await;
        },
      ));
      Some(updates)
    }
    Some((_, Err(reason))) => {
      log.warn("update-feed-unreadable", json!({ "reason": reason }));
      None
    }
    None => None,
  };
  app.manage(Shared {
    console,
    desk: desk.map(|(desk, _)| desk),
    log,
    status,
    retries,
    quit,
    course: Mutex::new(course),
    settings: Mutex::new(file),
    switches,
    channel,
    _locked: locked,
    autostart,
    registration,
    carrying,
    control,
    updates,
    invitations,
    asking: AtomicBool::new(false),
    next_window: AtomicU32::new(1),
    config_dir,
  });
  links(app, started.restarted());
  Ok(())
}

/// Take the app's links (docs/desktop.md, 「Opening from a link」): those a running app is handed, and the one it was
/// started with, unless an update started it again with its first start's arguments. An AppImage, which no
/// installer registers, and a development build register the scheme themselves.
fn links(app: &App, restarted_by_update: bool) {
  let deep_link = app.deep_link();
  let handle = app.handle().clone();
  deep_link.on_open_url(move |event| {
    for url in event.urls() {
      tauri::async_runtime::spawn(open_link(handle.clone(), url.to_string()));
    }
  });
  let started_with = deep_link.get_current().ok().flatten().unwrap_or_default();
  if !restarted_by_update {
    for url in started_with {
      tauri::async_runtime::spawn(open_link(app.handle().clone(), url.to_string()));
    }
  }
  #[cfg(target_os = "linux")]
  let appimage = app.env().appimage.is_some();
  #[cfg(not(target_os = "linux"))]
  let appimage = false;
  let unregistered = cfg!(debug_assertions) || appimage;
  if unregistered && let Err(error) = deep_link.register_all() {
    app
      .state::<Shared>()
      .log
      .warn("link-scheme-not-registered", json!({ "error": error.to_string() }));
  }
}

pub fn main() {
  let context = tauri::generate_context!();
  // The updater runs only once the owner's public key is written into the configuration, and reads the
  // feed of the channel the settings name beside the endpoint it gives (docs/desktop.md, 「The update
  // channel」).
  let updates = context.config().plugins.0.get("updater").map(Feeds::from_updater_config);
  // The single instance comes first, and hands a link a second launch carries to the deep links before it shows
  // the window (docs/desktop.md, 「Opening from a link」).
  let mut builder = tauri::Builder::default()
    .plugin(tauri_plugin_single_instance::init(|app, _, _| reveal(app)))
    .plugin(tauri_plugin_deep_link::init());
  if updates.is_some() {
    builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
  }
  let app = builder
    .invoke_handler(tauri::generate_handler![
      status,
      console,
      new_window,
      retry,
      sign_in,
      switch_agent,
      settings,
      change_setting,
      set_console,
      desktop_pairing,
      desktop_session,
      update,
      install_update
    ])
    .setup(move |app| setup(app, updates))
    .build(context)
    .expect("the app's configuration is valid");
  app.run(|_, event| {
    // The window only hides, so an exit with no code is the runtime's own and is held off.
    if let RunEvent::ExitRequested {
      code: None, api, ..
    } = event
    {
      api.prevent_exit();
    }
  });
}
