// The sign-ins of this PC: whose each is, whether it is on a screen and whether it is locked.

use std::io;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows_sys::Win32::Security::{LookupAccountNameW, SID_NAME_USE};
use windows_sys::Win32::System::RemoteDesktop::{
  WTS_CURRENT_SERVER_HANDLE, WTS_SESSION_INFOW, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSActive,
  WTSEnumerateSessionsW, WTSFreeMemory, WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx,
};

use super::pipe::wide_string;
use crate::relay::Session;

/// What the system says of one session.
pub struct Told {
  /// The signed-in account as `domain\name`; none where nobody is.
  pub account: Option<String>,
  pub locked: Option<bool>,
}

/// What the system says of the session `id`; none where it may not be asked.
pub fn told(id: u32) -> Option<Told> {
  let mut buffer = null_mut();
  let mut length = 0u32;
  // SAFETY: the system writes a buffer of its own, read here as the structure the class names and
  // freed with the call that frees it.
  unsafe {
    if WTSQuerySessionInformationW(
      WTS_CURRENT_SERVER_HANDLE,
      id,
      WTSSessionInfoEx,
      &mut buffer,
      &mut length,
    ) == 0
    {
      return None;
    }
    let info = &*(buffer as *const WTSINFOEXW);
    let told = (info.Level == 1).then(|| {
      let level = &info.Data.WTSInfoExLevel1;
      let text = |held: &[u16]| {
        let end = held.iter().position(|&unit| unit == 0).unwrap_or(held.len());
        String::from_utf16_lossy(&held[..end])
      };
      let name = text(&level.UserName);
      Told {
        account: (!name.is_empty()).then(|| format!("{}\\{name}", text(&level.DomainName))),
        locked: match level.SessionFlags as u32 {
          WTS_SESSIONSTATE_LOCK => Some(true),
          WTS_SESSIONSTATE_UNLOCK => Some(false),
          _ => None,
        },
      }
    });
    WTSFreeMemory(buffer.cast());
    told
  }
}

/// Every signed-in session, `own` for those of the account `user`, a SID's string. One on a screen that may not
/// be asked about, or whose account cannot be read, counts as somebody else's.
pub fn signed_in(user: &str) -> io::Result<Vec<Session>> {
  let mut listed: *mut WTS_SESSION_INFOW = null_mut();
  let mut count = 0u32;
  // SAFETY: the system writes an array of `count` entries, copied out and freed with the call that frees it.
  let sessions: Vec<(u32, bool)> = unsafe {
    if WTSEnumerateSessionsW(WTS_CURRENT_SERVER_HANDLE, 0, 1, &mut listed, &mut count) == 0 {
      return Err(io::Error::last_os_error());
    }
    let sessions = std::slice::from_raw_parts(listed, count as usize)
      .iter()
      .map(|session| (session.SessionId, session.State == WTSActive))
      .collect();
    WTSFreeMemory(listed.cast());
    sessions
  };
  Ok(
    sessions
      .into_iter()
      .filter_map(|(id, on_screen)| match told(id) {
        Some(Told {
          account: Some(account),
          locked,
        }) => Some(Session {
          own: sid_of(&account).is_some_and(|sid| sid == user),
          on_screen,
          locked,
        }),
        Some(Told { account: None, .. }) => None,
        None => on_screen.then_some(Session {
          own: false,
          on_screen,
          locked: None,
        }),
      })
      .collect(),
  )
}

// The SID's string of the account named.
fn sid_of(account: &str) -> Option<String> {
  let name: Vec<u16> = account.encode_utf16().chain([0]).collect();
  // Room for the longest SID, aligned as it asks, and for the domain's name.
  let mut sid = [0u64; 16];
  let mut domain = [0u16; 256];
  let (mut sid_length, mut domain_length) = (size_of_val(&sid) as u32, domain.len() as u32);
  let mut used: SID_NAME_USE = 0;
  let mut text = null_mut();
  // SAFETY: each buffer is as long as the call is told, and the string the system writes is read to its NUL
  // and freed.
  unsafe {
    if LookupAccountNameW(
      std::ptr::null(),
      name.as_ptr(),
      sid.as_mut_ptr().cast(),
      &mut sid_length,
      domain.as_mut_ptr(),
      &mut domain_length,
      &mut used,
    ) == 0
      || ConvertSidToStringSidW(sid.as_mut_ptr().cast(), &mut text) == 0
    {
      return None;
    }
    let written = wide_string(text);
    LocalFree(text.cast());
    Some(written)
  }
}
