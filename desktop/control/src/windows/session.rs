// Whether the person's session is locked, as the system tells this program.

use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use tokio::sync::watch;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::RemoteDesktop::{
  NOTIFY_FOR_THIS_SESSION, WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_SESSIONSTATE_LOCK,
  WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW,
  WTSRegisterSessionNotification, WTSSessionInfoEx,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG, RegisterClassW,
  WM_WTSSESSION_CHANGE, WNDCLASSW, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

use crate::platform::LockNews;

type Tell = Box<dyn Fn(LockNews) + Send + Sync>;

/// Where the window's procedure, which carries no context of its own, sends what it hears.
static HEARD: OnceLock<(watch::Sender<bool>, Tell)> = OnceLock::new();

/// Report the session's lock into `locked` for as long as the program runs.
pub fn report(locked: watch::Sender<bool>, tell: impl Fn(LockNews) + Send + Sync + 'static) {
  if let Some(now) = locked_now() {
    locked.send_replace(now);
  }
  if HEARD.set((locked, Box::new(tell))).is_err() {
    return;
  }
  if let Err(error) = std::thread::Builder::new().name("session-lock".into()).spawn(listen) {
    unread(error.to_string());
  }
}

fn unread(reason: impl Into<String>) {
  if let Some((_, tell)) = HEARD.get() {
    tell(LockNews::Unread(reason.into()));
  }
}

/// Take each change from a message-only window registered for the session's notifications, for as long as
/// the program runs.
fn listen() {
  let class: Vec<u16> = "JakeControlSessionLock\0".encode_utf16().collect();
  // SAFETY: every pointer handed over lives for the call, the class name for the thread's life, and
  // the window and its messages stay on this thread.
  unsafe {
    let instance = GetModuleHandleW(null());
    let window_class = WNDCLASSW {
      lpfnWndProc: Some(procedure),
      hInstance: instance,
      lpszClassName: class.as_ptr(),
      ..Default::default()
    };
    RegisterClassW(&window_class);
    let window =
      CreateWindowExW(0, class.as_ptr(), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), instance, null());
    if window.is_null() {
      unread("no message window");
      return;
    }
    if WTSRegisterSessionNotification(window, NOTIFY_FOR_THIS_SESSION) == 0 {
      unread("session notifications refused");
      return;
    }
    let mut message = MSG::default();
    while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
      DispatchMessageW(&message);
    }
  }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  if message == WM_WTSSESSION_CHANGE {
    let now = match wparam as u32 {
      WTS_SESSION_LOCK => Some(true),
      WTS_SESSION_UNLOCK => Some(false),
      _ => None,
    };
    if let (Some(now), Some((locked, tell))) = (now, HEARD.get()) {
      tell(if now { LockNews::Locked } else { LockNews::Unlocked });
      locked.send_replace(now);
    }
    return 0;
  }
  // SAFETY: the message is handed on as it came.
  unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// Whether this session is locked now, where the system says.
fn locked_now() -> Option<bool> {
  let mut buffer = null_mut();
  let mut length = 0u32;
  // SAFETY: the system writes a buffer of its own, read here as the structure the class names and
  // freed with the call that frees it.
  unsafe {
    if WTSQuerySessionInformationW(
      WTS_CURRENT_SERVER_HANDLE,
      WTS_CURRENT_SESSION,
      WTSSessionInfoEx,
      &mut buffer,
      &mut length,
    ) == 0
    {
      return None;
    }
    let info = &*(buffer as *const WTSINFOEXW);
    let flags = (info.Level == 1).then_some(info.Data.WTSInfoExLevel1.SessionFlags as u32);
    WTSFreeMemory(buffer.cast());
    match flags? {
      WTS_SESSIONSTATE_LOCK => Some(true),
      WTS_SESSIONSTATE_UNLOCK => Some(false),
      _ => None,
    }
  }
}
