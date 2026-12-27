// The open windows as Win32 reports them, read without asking any program that could hang.

use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Dwm::{
  DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
  ClientToScreen, EnumDisplayMonitors, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromWindow,
};
use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows_sys::Win32::Storage::FileSystem::{
  GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows_sys::Win32::System::StationsAndDesktops::{
  CloseDesktop, DESKTOP_READOBJECTS, GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
  OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  EnumWindows, GW_ENABLEDPOPUP, GWL_EXSTYLE, GetClassNameW, GetClientRect, GetForegroundWindow, GetWindow,
  GetWindowLongW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
  IsIconic, IsWindow, IsWindowVisible, SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
  SWP_NOSIZE, SetWindowPos, ShowWindowAsync, WS_EX_TOOLWINDOW,
};
use windows_sys::core::BOOL;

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

/// The window as it is seen, left, top, right and bottom on the screen: the origin of its picture.
pub fn bounds(hwnd: u64) -> [i32; 4] {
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

// A process this one may not look into runs with rights it lacks.
fn elevated(process: HANDLE) -> bool {
  let mut token: HANDLE = null_mut();
  if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
    return true;
  }
  let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
  let mut length = 0;
  let size = size_of::<TOKEN_ELEVATION>() as u32;
  let read =
    unsafe { GetTokenInformation(token, TokenElevation, (&raw mut elevation).cast(), size, &mut length) };
  unsafe { CloseHandle(token) };
  read != 0 && elevation.TokenIsElevated != 0
}

struct Process {
  path: String,
  elevated: bool,
}

fn process(pid: u32) -> Process {
  let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
  if process.is_null() {
    return Process {
      path: String::new(),
      elevated: true,
    };
  }
  let found = Process {
    path: image_path(process),
    elevated: elevated(process),
  };
  unsafe { CloseHandle(process) };
  found
}

// The `FileDescription` of the executable's version resource, in the first language it carries.
fn description(path: &str) -> Option<String> {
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

/// The person's windows from the front one back. The app's own are left out, so that no controller reaches the
/// screen that lifts cuts.
pub fn list() -> Result<Vec<Open>, Refusal> {
  refuse_on_secure_desktop()?;
  let mut handles: Vec<u64> = Vec::new();
  let mut monitors: Vec<HMONITOR> = Vec::new();
  unsafe {
    EnumWindows(Some(collect_window), (&raw mut handles) as LPARAM);
    let into = (&raw mut monitors) as LPARAM;
    EnumDisplayMonitors(null_mut(), null(), Some(collect_monitor), into);
  }
  let mut above: Vec<[i32; 4]> = Vec::new();
  let mut list = Vec::new();
  for hwnd in handles {
    let window = handle(hwnd);
    let pid = process_of(hwnd);
    let title = title(window);
    let listed = unsafe { IsWindowVisible(window) } != 0
      && !title.is_empty()
      && pid != std::process::id()
      && unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW == 0
      && attribute::<u32>(window, DWMWA_CLOAKED).unwrap_or(0) == 0;
    if !listed {
      continue;
    }
    let minimized = unsafe { IsIconic(window) } != 0;
    let bounds = bounds(hwnd);
    let covered = !minimized && above.iter().any(|other| overlap(*other, bounds));
    if !minimized {
      above.push(bounds);
    }
    let monitor = unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) };
    let monitor = monitors.iter().position(|one| *one == monitor).map_or(1, |at| at as u32 + 1);
    let popup = unsafe { GetWindow(window, GW_ENABLEDPOPUP) };
    let blocked_by = (!popup.is_null() && popup != window && disabled(window)).then(|| self::title(popup));
    let process = process(pid);
    let program = process.path.rsplit('\\').next().unwrap_or_default().to_owned();
    list.push(Open {
      hwnd,
      pid,
      description: description(&process.path),
      window: Window {
        id: id(hwnd, pid),
        program,
        title,
        monitor,
        minimized,
        covered,
        elevated: process.elevated,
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
