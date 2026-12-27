// The notification-area icon of a standalone engine (docs/desktop.md, 「Operating the PC」): the person's way to
// stop it by touch or pen, which the panel does not take. It stands while the panel does.

use std::cell::Cell;
use std::ptr::null;
use std::sync::LazyLock;

use windows_sys::Win32::Foundation::{LPARAM, POINT};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::{
  NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, DestroyMenu, GetCursorPos, HICON,
  LR_DEFAULTCOLOR, MF_STRING, PostThreadMessageW, RegisterWindowMessageW, SetForegroundWindow,
  TPM_NONOTIFY, TPM_RETURNCMD, TrackPopupMenu, WM_APP, WM_LBUTTONUP, WM_RBUTTONUP, WS_EX_TOOLWINDOW,
};

use super::screen::{Window, wide};
use crate::panel::{Order, tray};

/// What the system sends the icon's window about the icon.
const ICON: u32 = WM_APP + 1;
const PICTURE: &[u8] = include_bytes!("../../../icons/32x32.png");

/// What a taskbar made anew, as after the shell restarts, tells every window: its icons are gone.
static TASKBAR_MADE: LazyLock<u32> =
  LazyLock::new(|| unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) });

thread_local! {
  static PRESSED: Cell<bool> = const { Cell::new(false) };
  static LOST: Cell<bool> = const { Cell::new(false) };
}

/// Take note of a message of a window of the drawing thread that concerns the icon; the thread answers it
/// with `Tray::answer`.
pub fn heard(message: u32, lparam: LPARAM) -> bool {
  let pressed = message == ICON && [WM_LBUTTONUP, WM_RBUTTONUP].contains(&(lparam as u32));
  let lost = message == *TASKBAR_MADE;
  if pressed {
    PRESSED.set(true);
  }
  if lost {
    LOST.set(true);
  }
  if pressed || lost {
    unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
  }
  pressed || lost
}

pub struct Tray {
  window: Window,
  icon: HICON,
  shown: bool,
}

impl Tray {
  pub fn new() -> Option<Self> {
    // SAFETY: the picture is a whole PNG, which the call reads and does not keep.
    let icon = unsafe {
      CreateIconFromResourceEx(
        PICTURE.as_ptr(),
        PICTURE.len() as u32,
        1,
        0x0003_0000,
        0,
        0,
        LR_DEFAULTCOLOR,
      )
    };
    Some(Self {
      window: Window::new(WS_EX_TOOLWINDOW)?,
      icon,
      shown: false,
    })
  }

  pub fn show(&mut self, visible: bool) {
    if visible == self.shown {
      return;
    }
    let change = if visible { NIM_ADD } else { NIM_DELETE };
    // A change the shell did not take is asked again with the next standing.
    if unsafe { Shell_NotifyIconW(change, &self.data()) } != 0 {
      self.shown = visible;
    }
  }

  fn data(&self) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = self.window.handle();
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = ICON;
    data.hIcon = self.icon;
    let room = data.szTip.len() - 1;
    for (to, unit) in data.szTip[..room].iter_mut().zip(tray().0.encode_utf16()) {
      *to = unit;
    }
    data
  }

  /// Do what was heard of the icon: put it back on a new taskbar, or show its menu and give what the person
  /// chose. The menu holds the thread until it closes and drops what was posted to the thread meanwhile.
  pub fn answer(&mut self) -> Option<Order> {
    if LOST.take() && self.shown {
      self.shown = false;
      self.show(true);
    }
    if !PRESSED.take() || !self.shown {
      return None;
    }
    let chosen = self.menu();
    PRESSED.set(false);
    unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
    chosen
  }

  fn menu(&self) -> Option<Order> {
    let (_, items) = tray();
    let mut at = POINT { x: 0, y: 0 };
    let chosen = unsafe {
      let menu = CreatePopupMenu();
      if menu.is_null() {
        return None;
      }
      for (number, (words, _)) in items.iter().enumerate() {
        AppendMenuW(menu, MF_STRING, number + 1, wide(words).as_ptr());
      }
      GetCursorPos(&mut at);
      // Without the front, a press elsewhere would not close the menu.
      SetForegroundWindow(self.window.handle());
      let flags = TPM_RETURNCMD | TPM_NONOTIFY;
      let chosen = TrackPopupMenu(menu, flags, at.x, at.y, 0, self.window.handle(), null());
      DestroyMenu(menu);
      chosen
    };
    let number = usize::try_from(chosen).ok()?.checked_sub(1)?;
    items.into_iter().nth(number).map(|(_, order)| order)
  }
}

impl Drop for Tray {
  fn drop(&mut self) {
    self.show(false);
  }
}
