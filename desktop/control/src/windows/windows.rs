// The open windows as Win32 reports them, read without asking any program that could hang.

use std::collections::{BTreeSet, HashMap};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{LazyLock, Mutex, PoisonError};

use windows_sys::Win32::Foundation::{
  CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, POINT, RECT,
};
use windows_sys::Win32::Graphics::Dwm::{
  DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
  ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST,
  MONITORINFO, MonitorFromWindow,
};
use windows_sys::Win32::Security::{
  GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_ELEVATION_TYPE,
  TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenElevationType, TokenElevationTypeFull,
  TokenIntegrityLevel,
};
use windows_sys::Win32::Storage::FileSystem::{
  GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
  CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::StationsAndDesktops::{
  CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
  GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
  QueryFullProcessImageNameW, TerminateProcess,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  EnumChildWindows, EnumWindows, GW_ENABLEDPOPUP, GWL_EXSTYLE, GWL_STYLE, GetClassNameW, GetClientRect,
  GetForegroundWindow, GetShellWindow, GetWindow, GetWindowLongW, GetWindowRect, GetWindowTextW,
  GetWindowThreadProcessId, HWND_BOTTOM, HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindow, IsWindowVisible,
  SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
  ShowWindowAsync,
};
use windows_sys::core::BOOL;

use crate::changes::Desk;
use crate::level;
use crate::listed::{Listed, Seen, listed};
use crate::platform::Refusal;
use crate::wire::{Code, Window};

/// One window of the list, with what the other parts of the platform need of it.
pub struct Open {
  pub hwnd: u64,
  pub pid: u32,
  pub window: Window,
  /// The executable's path, empty where the system does not tell it.
  pub path: String,
  /// The program's own description of itself.
  pub description: Option<String>,
  /// Why only the person works the window, where that is so.
  pub bar: Option<level::Bar>,
  /// Whether the desktop shell hands an address to the window's program.
  pub through_shell: bool,
}

fn handle(hwnd: u64) -> HWND {
  hwnd as usize as HWND
}

fn text(wide: &[u16]) -> String {
  let end = wide.iter().position(|unit| *unit == 0).unwrap_or(wide.len());
  String::from_utf16_lossy(&wide[..end])
}

fn wide(text: &str) -> Vec<u16> {
  text.encode_utf16().chain([0]).collect()
}

/// The window's id: its handle and its process, so a handle used again is not taken for the window that had it.
pub fn id(hwnd: u64, pid: u32) -> String {
  format!("{hwnd:x}.{pid}")
}

/// The handle and process of a window that is still open.
pub fn parse(id: &str) -> Result<(u64, u32), Refusal> {
  let parsed = id
    .split_once('.')
    .and_then(|(hwnd, pid)| Some((u64::from_str_radix(hwnd, 16).ok()?, pid.parse::<u32>().ok()?)));
  parsed
    // The app's own windows are never worked: they hold what lifts a cut.
    .filter(|&(hwnd, pid)| pid != std::process::id() && unsafe { IsWindow(handle(hwnd)) } != 0)
    .filter(|&(hwnd, pid)| process_of(hwnd) == pid)
    .ok_or_else(|| Refusal::coded(Code::Stale, format!("No window {id} is open now.")))
}

/// The window's class, by which some programs are told apart.
pub fn class(hwnd: u64) -> String {
  let mut class = [0u16; 256];
  unsafe { GetClassNameW(handle(hwnd), class.as_mut_ptr(), class.len() as i32) };
  text(&class)
}

/// Whether the window, or one within it, is a browser engine's, which shows web pages in any program.
pub fn holds_browser(hwnd: u64) -> bool {
  unsafe extern "system" fn found(window: HWND, held: LPARAM) -> BOOL {
    if browser_class(&class(window as usize as u64)) {
      unsafe { *(held as *mut bool) = true };
      return 0;
    }
    1
  }
  let mut held = browser_class(&class(hwnd));
  if !held {
    unsafe { EnumChildWindows(handle(hwnd), Some(found), (&raw mut held) as LPARAM) };
  }
  held
}

// The window classes of Chromium and what is built on it, Gecko, the embedded Chromium framework and the old
// system browser control.
fn browser_class(class: &str) -> bool {
  ["Chrome_", "Mozilla", "Cef", "Internet Explorer_Server"]
    .iter()
    .any(|start| class.starts_with(start))
}

/// Refuses while a secure desktop, a consent prompt or the lock screen, has the input.
pub fn refuse_on_secure_desktop() -> Result<(), Refusal> {
  let mut name = [0u16; 64];
  let default = unsafe {
    let desktop = OpenInputDesktop(0, 0, DESKTOP_READOBJECTS);
    if desktop.is_null() {
      false
    } else {
      let size = size_of_val(&name) as u32;
      let read =
        GetUserObjectInformationW(desktop, UOI_NAME, name.as_mut_ptr().cast(), size, null_mut()) != 0;
      CloseDesktop(desktop);
      read && text(&name).eq_ignore_ascii_case("Default")
    }
  };
  if default {
    return Ok(());
  }
  Err(Refusal::coded(
    Code::SecureDesktop,
    "Windows is showing a secure screen; only the person can act on it.",
  ))
}

fn process_of(hwnd: u64) -> u32 {
  let mut pid = 0;
  unsafe { GetWindowThreadProcessId(handle(hwnd), &mut pid) };
  pid
}

fn title(hwnd: HWND) -> String {
  let mut title = [0u16; 512];
  unsafe { GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32) };
  text(&title)
}

fn attribute<T: Default>(hwnd: HWND, attribute: i32) -> Option<T> {
  let mut value = T::default();
  let size = size_of::<T>() as u32;
  let done = unsafe { DwmGetWindowAttribute(hwnd, attribute as u32, (&raw mut value).cast(), size) };
  (done == 0).then_some(value)
}

#[derive(Default)]
#[repr(transparent)]
struct Bounds([i32; 4]);

/// What is pictured of the window, left, top, right and bottom on the screen: the whole monitor under one that
/// covers it, else its frame.
pub fn bounds(hwnd: u64) -> [i32; 4] {
  covering(hwnd).map_or_else(|| frame(hwnd), |(_, monitor)| monitor)
}

/// The window as it is seen, left, top, right and bottom on the screen.
pub fn frame(hwnd: u64) -> [i32; 4] {
  let hwnd = handle(hwnd);
  if let Some(Bounds(bounds)) = attribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS) {
    return bounds;
  }
  let mut rect = RECT {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
  };
  unsafe { GetWindowRect(hwnd, &mut rect) };
  [rect.left, rect.top, rect.right, rect.bottom]
}

fn cloaked(window: HWND) -> bool {
  attribute::<u32>(window, DWMWA_CLOAKED).unwrap_or(0) != 0
}

// Whether the monitor told its place, and that place.
fn area(monitor: HMONITOR) -> (bool, [i32; 4]) {
  let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
  info.cbSize = size_of::<MONITORINFO>() as u32;
  let read = unsafe { GetMonitorInfoW(monitor, &mut info) } != 0;
  let RECT {
    left,
    top,
    right,
    bottom,
  } = info.rcMonitor;
  (read, [left, top, right, bottom])
}

/// Whether the window fills the monitor nearest it.
pub fn fills(hwnd: u64) -> bool {
  let (read, area) = area(monitor_of(hwnd));
  let style = unsafe { GetWindowLongW(handle(hwnd), GWL_STYLE) } as u32;
  read && crate::listed::fills(&class(hwnd), style, frame(hwnd), area)
}

// The monitor nearest the window, and how the window is listed on it.
fn standing(hwnd: u64, title: &str) -> (HMONITOR, [i32; 4], Option<Listed>) {
  let window = handle(hwnd);
  let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
  let (read, area) = area(monitor);
  let class = class(hwnd);
  let seen = Seen {
    visible: unsafe { IsWindowVisible(window) } != 0,
    titled: !title.is_empty(),
    ours: process_of(hwnd) == std::process::id(),
    style: unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32,
    cloaked: cloaked(window),
    class: &class,
    bounds: frame(hwnd),
  };
  // A monitor that does not tell its place is covered by nothing.
  let listed = listed(seen, area).filter(|listed| read || *listed == Listed::Window);
  (monitor, area, listed)
}

/// The monitor a window lies over as a whole and where it is, for a window listed as doing so.
pub fn covering(hwnd: u64) -> Option<(HMONITOR, [i32; 4])> {
  let (monitor, area, listed) = standing(hwnd, &title(handle(hwnd)));
  (listed == Some(Listed::Overlay)).then_some((monitor, area))
}

/// The monitor nearest the window.
pub fn monitor_of(hwnd: u64) -> HMONITOR {
  unsafe { MonitorFromWindow(handle(hwnd), MONITOR_DEFAULTTONEAREST) }
}

/// The number the window list gives the monitor, and its top left corner.
pub fn monitor_place(monitor: HMONITOR) -> Result<(u32, [i32; 2]), Refusal> {
  let mut info: MONITORINFO = unsafe { std::mem::zeroed() };
  info.cbSize = size_of::<MONITORINFO>() as u32;
  if unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
    return Err(Refusal::plain("The monitor does not tell where it lies."));
  }
  Ok((number(&monitors(), monitor), [info.rcMonitor.left, info.rcMonitor.top]))
}

/// The monitors, in the system's order.
pub fn monitors() -> Vec<HMONITOR> {
  let mut monitors: Vec<HMONITOR> = Vec::new();
  unsafe {
    let into = (&raw mut monitors) as LPARAM;
    EnumDisplayMonitors(null_mut(), null(), Some(collect_monitor), into);
  }
  monitors
}

fn number(monitors: &[HMONITOR], monitor: HMONITOR) -> u32 {
  monitors.iter().position(|one| *one == monitor).map_or(1, |at| at as u32 + 1)
}

/// The inside of the window, apart from its frame, as left, top, right and bottom on the screen.
pub fn inside(hwnd: u64) -> [i32; 4] {
  let hwnd = handle(hwnd);
  let mut rect = RECT {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
  };
  let mut corner = POINT { x: 0, y: 0 };
  unsafe {
    GetClientRect(hwnd, &mut rect);
    ClientToScreen(hwnd, &mut corner);
  }
  [corner.x, corner.y, corner.x + rect.right, corner.y + rect.bottom]
}

/// Bring the window above the others without giving it the keyboard.
pub fn raise(hwnd: u64) {
  let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
  unsafe {
    SetWindowPos(handle(hwnd), HWND_TOPMOST, 0, 0, 0, 0, flags);
    SetWindowPos(handle(hwnd), HWND_NOTOPMOST, 0, 0, 0, 0, flags);
  }
}

/// Send the window behind every other without giving or taking the keyboard.
pub fn lower(hwnd: u64) {
  let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
  unsafe { SetWindowPos(handle(hwnd), HWND_BOTTOM, 0, 0, 0, 0, flags) };
}

unsafe extern "system" fn collect_window(hwnd: HWND, into: LPARAM) -> BOOL {
  let windows = unsafe { &mut *(into as *mut Vec<u64>) };
  windows.push(hwnd as usize as u64);
  1
}

unsafe extern "system" fn collect_monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, into: LPARAM) -> BOOL {
  let monitors = unsafe { &mut *(into as *mut Vec<HMONITOR>) };
  monitors.push(monitor);
  1
}

fn image_path(process: HANDLE) -> String {
  let mut path = [0u16; 1024];
  let mut length = path.len() as u32;
  let done = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) };
  if done == 0 { String::new() } else { text(&path) }
}

// One fact of a token, read into room aligned as the structures the system writes there ask. The room is the
// caller's: a fact may point into it.
fn information(token: HANDLE, class: TOKEN_INFORMATION_CLASS, held: &mut [u64; 16]) -> bool {
  let size = size_of_val(held) as u32;
  let mut length = 0;
  unsafe { GetTokenInformation(token, class, held.as_mut_ptr().cast(), size, &mut length) != 0 }
}

// None where either fact cannot be read, as of a process with rights this one lacks.
fn token(process: HANDLE) -> Option<level::Token> {
  let mut token: HANDLE = null_mut();
  if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
    return None;
  }
  let mut label = [0u64; 16];
  let mut elevation = [0u64; 16];
  let read = information(token, TokenIntegrityLevel, &mut label)
    && information(token, TokenElevationType, &mut elevation);
  unsafe { CloseHandle(token) };
  if !read {
    return None;
  }
  // SAFETY: the buffers hold what was asked, and stay where they were written while the label's SID, which
  // points into its own, is read.
  unsafe {
    let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
    // An integrity SID's last sub-authority is its level.
    let last = u32::from(*GetSidSubAuthorityCount(sid)).checked_sub(1)?;
    Some(level::Token {
      level: *GetSidSubAuthority(sid, last),
      full: *elevation.as_ptr().cast::<TOKEN_ELEVATION_TYPE>() == TokenElevationTypeFull,
    })
  }
}

struct Process {
  path: String,
  token: Option<level::Token>,
}

fn process(pid: u32) -> Process {
  let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
  if process.is_null() {
    return Process {
      path: String::new(),
      token: None,
    };
  }
  let found = Process {
    path: image_path(process),
    token: token(process),
  };
  unsafe { CloseHandle(process) };
  found
}

/// Why a press on a window of this process is the person's alone, where it is.
pub fn barred(pid: u32) -> Option<level::Bar> {
  let (engine, shell) = levels();
  level::bar(process(pid).token, engine, shell)
}

/// The process of the window.
pub fn pid(hwnd: u64) -> u32 {
  process_of(hwnd)
}

/// The process of the desktop shell.
pub fn shell_pid() -> u32 {
  process_of(unsafe { GetShellWindow() } as usize as u64)
}

/// Ends every program running from one of `folders`.
pub fn end_programs_in(folders: &[PathBuf]) {
  let lower = |path: &Path| path.to_string_lossy().to_lowercase();
  let folders: Vec<String> = folders.iter().map(|folder| lower(folder)).collect();
  let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
  if snapshot == INVALID_HANDLE_VALUE {
    return;
  }
  let mut entry = PROCESSENTRY32W {
    dwSize: size_of::<PROCESSENTRY32W>() as u32,
    ..unsafe { std::mem::zeroed() }
  };
  let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
  while more {
    // One handle for both, so that the process ended is the one whose path was read.
    let rights = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
    let process = unsafe { OpenProcess(rights, 0, entry.th32ProcessID) };
    if !process.is_null() {
      let path = image_path(process);
      if Path::new(&path).parent().is_some_and(|folder| folders.contains(&lower(folder))) {
        unsafe { TerminateProcess(process, 0) };
      }
      unsafe { CloseHandle(process) };
    }
    more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
  }
  unsafe { CloseHandle(snapshot) };
}

/// Whether the window can be given the front: shown, and not minimized.
pub fn returnable(hwnd: u64) -> bool {
  shown(handle(hwnd)) && !minimized(hwnd)
}

/// The menus and popups of the window's program: what it shows that the list of windows does not name, its
/// tooltips and the frames drawn around a window aside.
pub fn popups(hwnd: u64) -> BTreeSet<u64> {
  let mut handles: Vec<u64> = Vec::new();
  unsafe { EnumWindows(Some(collect_window), (&raw mut handles) as LPARAM) };
  let pid = process_of(hwnd);
  let listed: BTreeSet<u64> = list().unwrap_or_default().into_iter().map(|open| open.hwnd).collect();
  handles
    .into_iter()
    .filter(|&window| process_of(window) == pid && shown(handle(window)) && !listed.contains(&window))
    .filter(|&window| {
      let class = class(window).to_ascii_lowercase();
      !class.contains("tooltip") && !class.contains("bordereffect")
    })
    .collect()
}

/// The path of a program by its process, empty where the system does not tell it.
pub fn path_of(pid: u32) -> String {
  process(pid).path
}

/// The path of the program a window is of, empty where the system does not tell it.
pub fn program_path(hwnd: u64) -> String {
  process(process_of(hwnd)).path
}

// The level the engine runs at and that of the desktop shell's program.
fn levels() -> (Option<u32>, Option<u32>) {
  let own = token(unsafe { GetCurrentProcess() });
  let shell = unsafe { GetShellWindow() };
  let shell = (!shell.is_null()).then(|| process(process_of(shell as usize as u64)));
  (own.map(|own| own.level), shell.and_then(|shell| shell.token).map(|shell| shell.level))
}

// A program's description, read once for each path: every window list asks for every window's.
fn description(path: &str) -> Option<String> {
  static READ: LazyLock<Mutex<HashMap<String, Option<String>>>> = LazyLock::new(Mutex::default);
  let mut read = READ.lock().unwrap_or_else(PoisonError::into_inner);
  read.entry(path.to_owned()).or_insert_with(|| file_description(path)).clone()
}

// The `FileDescription` of the executable's version resource, in the first language it carries.
fn file_description(path: &str) -> Option<String> {
  let path = wide(path);
  let size = unsafe { GetFileVersionInfoSizeW(path.as_ptr(), null_mut()) };
  if size == 0 {
    return None;
  }
  let mut data = vec![0u8; size as usize];
  if unsafe { GetFileVersionInfoW(path.as_ptr(), 0, size, data.as_mut_ptr().cast()) } == 0 {
    return None;
  }
  let query = |key: &str| -> Option<(*const u16, usize)> {
    let mut value: *mut c_void = null_mut();
    let mut length = 0;
    let found =
      unsafe { VerQueryValueW(data.as_ptr().cast(), wide(key).as_ptr(), &mut value, &mut length) };
    (found != 0 && length != 0).then_some((value.cast_const().cast(), length as usize))
  };
  let (translation, _) = query("\\VarFileInfo\\Translation")?;
  let (language, codepage) = unsafe { (translation.read_unaligned(), translation.add(1).read_unaligned()) };
  let (value, length) = query(&format!("\\StringFileInfo\\{language:04x}{codepage:04x}\\FileDescription"))?;
  let value: Vec<u16> = (0..length).map(|at| unsafe { value.add(at).read_unaligned() }).collect();
  Some(text(&value)).filter(|value| !value.is_empty())
}

pub fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
  a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Whether a window standing before this one lies over some of it.
pub fn covered(hwnd: u64) -> bool {
  let mut handles: Vec<u64> = Vec::new();
  // The system lists the windows from the front one back.
  unsafe { EnumWindows(Some(collect_window), (&raw mut handles) as LPARAM) };
  let above = handles.into_iter().take_while(|&window| window != hwnd).map(|window| Seen {
    visible: unsafe { IsWindowVisible(handle(window)) } != 0,
    titled: false,
    ours: process_of(window) == std::process::id(),
    style: unsafe { GetWindowLongW(handle(window), GWL_EXSTYLE) } as u32,
    cloaked: cloaked(handle(window)),
    class: "",
    bounds: frame(window),
  });
  crate::listed::hidden(frame(hwnd), above)
}

/// What an input into the window may change beside its picture, and whether another window lies over it.
pub fn desk(hwnd: u64) -> (Desk, bool) {
  let mut handles: Vec<u64> = Vec::new();
  unsafe { EnumWindows(Some(collect_window), (&raw mut handles) as LPARAM) };
  let pid = process_of(hwnd);
  let own: BTreeSet<(u64, String)> = handles
    .into_iter()
    .filter(|&window| process_of(window) == pid && shown(handle(window)))
    .map(|window| (window, title(handle(window))))
    .collect();
  // A list that cannot be read, as under a secure desktop, names nothing.
  let open = list().unwrap_or_default();
  let covered = open.iter().any(|one| one.hwnd == hwnd && one.window.covered);
  let listed = open.into_iter().map(|one| one.window.id).collect();
  (Desk { own, listed }, covered)
}

fn shown(window: HWND) -> bool {
  let visible = unsafe { IsWindowVisible(window) } != 0;
  visible && !cloaked(window)
}

/// The person's windows from the front one back. The app's own are left out, so that no controller reaches the
/// screen that lifts cuts.
pub fn list() -> Result<Vec<Open>, Refusal> {
  refuse_on_secure_desktop()?;
  let mut handles: Vec<u64> = Vec::new();
  unsafe { EnumWindows(Some(collect_window), (&raw mut handles) as LPARAM) };
  let monitors = monitors();
  let (engine, shell) = levels();
  let mut above: Vec<[i32; 4]> = Vec::new();
  let mut list = Vec::new();
  for hwnd in handles {
    let window = handle(hwnd);
    let pid = process_of(hwnd);
    let title = title(window);
    let (monitor, _, Some(listed)) = standing(hwnd, &title) else {
      continue;
    };
    let minimized = unsafe { IsIconic(window) } != 0;
    let bounds = bounds(hwnd);
    let covered = !minimized && above.iter().any(|other| overlap(*other, bounds));
    if !minimized {
      above.push(bounds);
    }
    let monitor = number(&monitors, monitor);
    let popup = unsafe { GetWindow(window, GW_ENABLEDPOPUP) };
    let blocked_by = (!popup.is_null() && popup != window && disabled(window)).then(|| self::title(popup));
    let process = process(pid);
    let program = process.path.rsplit('\\').next().unwrap_or_default().to_owned();
    let bar = level::bar(process.token, engine, shell);
    let description = description(&process.path);
    let title = match title.is_empty() {
      true => description.clone().unwrap_or_else(|| program.clone()),
      false => title,
    };
    list.push(Open {
      hwnd,
      pid,
      description,
      bar,
      through_shell: level::through_shell(bar, process.token),
      window: Window {
        id: id(hwnd, pid),
        program,
        title,
        monitor,
        minimized,
        covered,
        elevated: bar.is_some(),
        overlay: listed == Listed::Overlay,
        blocked_by,
      },
      path: process.path,
    });
  }
  Ok(list)
}

fn disabled(window: HWND) -> bool {
  use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_STYLE, WS_DISABLED};
  unsafe { GetWindowLongW(window, GWL_STYLE) as u32 & WS_DISABLED != 0 }
}

pub fn exists(hwnd: u64) -> bool {
  unsafe { IsWindow(handle(hwnd)) != 0 }
}

pub fn minimized(hwnd: u64) -> bool {
  unsafe { IsIconic(handle(hwnd)) != 0 }
}

/// Ask a minimized window to come back behind the one the person works in, without giving it the keyboard.
pub fn restore(hwnd: u64) {
  let window = handle(hwnd);
  unsafe {
    let foreground = GetForegroundWindow();
    ShowWindowAsync(window, SW_SHOWNOACTIVATE);
    if !foreground.is_null() {
      let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
      SetWindowPos(window, foreground, 0, 0, 0, 0, flags);
    }
  }
}
