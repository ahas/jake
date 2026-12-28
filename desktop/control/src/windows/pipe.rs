// The one named pipe of this user's on the PC, held by the app or by the resident engine, so that cursors,
// turns and borrowing are never split in two.

use std::io;
use std::os::windows::io::AsRawHandle as _;
use std::ptr::null_mut;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions};
use tokio::time::{Instant, sleep, timeout};
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, LocalFree};
use windows_sys::Win32::Security::Authorization::{
  ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
  SDDL_REVISION_1, SE_KERNEL_OBJECT,
};
use windows_sys::Win32::Security::{
  GetTokenInformation, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
  TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

use crate::Control;
use crate::platform::Platform;
use crate::wire::YIELD;

/// How long a holder that agreed to yield is waited for: the longest wait a call may ask for, and more.
pub(super) const TAKE_MOST: Duration = Duration::from_secs(900);
const TAKE_POLL: Duration = Duration::from_millis(500);
const ANSWER_MOST: Duration = Duration::from_secs(5);
/// How many tries in a row may fail to reach any holder before the pipe counts as one that cannot be made.
const MISSES_MOST: u32 = 5;

pub struct Pipe {
  name: String,
  user: String,
  // The instance the next caller connects to.
  next: NamedPipeServer,
}

/// The pipe's name for this user.
pub fn name() -> io::Result<String> {
  Ok(named(&user()?))
}

/// A connection to whoever holds the pipe, refused where that is another user's.
pub fn open(name: &str) -> io::Result<NamedPipeClient> {
  let client = ClientOptions::new().open(name)?;
  if owner(&client)? != user()? {
    let why = "The pipe is another user's.";
    return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
  }
  Ok(client)
}

// The SID's string of the user who made the pipe: only that user can have named themselves its owner.
fn owner(pipe: &NamedPipeClient) -> io::Result<String> {
  let mut sid: PSID = null_mut();
  let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
  // SAFETY: the handle is the open client's; the descriptor the system writes holds the SID and is freed below.
  unsafe {
    let failed = GetSecurityInfo(
      pipe.as_raw_handle(),
      SE_KERNEL_OBJECT,
      OWNER_SECURITY_INFORMATION,
      &mut sid,
      null_mut(),
      null_mut(),
      null_mut(),
      &mut descriptor,
    );
    if failed != 0 {
      return Err(io::Error::from_raw_os_error(failed as i32));
    }
    let written = sid_string(sid);
    LocalFree(descriptor);
    written
  }
}

// SAFETY: `sid` points to a SID for the length of the call.
unsafe fn sid_string(sid: PSID) -> io::Result<String> {
  let mut text = null_mut();
  // SAFETY: the string the system writes is read to its NUL and freed.
  unsafe {
    if ConvertSidToStringSidW(sid, &mut text) == 0 {
      return Err(io::Error::last_os_error());
    }
    let written = wide_string(text);
    LocalFree(text.cast());
    Ok(written)
  }
}

/// The words of a NUL-ended string of the system's.
///
/// # Safety
///
/// `text` points to such a string.
pub(super) unsafe fn wide_string(text: *const u16) -> String {
  // SAFETY: read up to the NUL the caller promises.
  unsafe {
    let length = (0..).take_while(|&at| *text.add(at) != 0).count();
    String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
  }
}

fn named(user: &str) -> String {
  format!(r"\\.\pipe\bmo-control-{user}")
}

/// The pipe, where nobody holds it; none where its first instance is refused, as where another holds it.
pub fn claim() -> io::Result<Option<Pipe>> {
  let user = user()?;
  let name = named(&user);
  match instance(&name, &user, true) {
    Ok(next) => Ok(Some(Pipe { name, user, next })),
    Err(error) if error.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => Ok(None),
    Err(error) => Err(error),
  }
}

/// The pipe, from whoever holds it once that one yields; why not, where it cannot be had.
pub async fn take() -> Result<Pipe, String> {
  let deadline = Instant::now() + TAKE_MOST;
  let mut misses = 0;
  loop {
    if let Some(pipe) = claim().map_err(|error| error.to_string())? {
      return Ok(pipe);
    }
    match ask_to_yield(&name().map_err(|error| error.to_string())?).await {
      Ok(Some(false)) => return Err("Its holder does not yield.".to_owned()),
      // A holder that is leaving listens no more, and its pipe reads as busy.
      Err(error) if error.raw_os_error() != Some(ERROR_PIPE_BUSY as i32) => {
        misses += 1;
        if misses == MISSES_MOST {
          return Err(error.to_string());
        }
      }
      _ => misses = 0,
    }
    if Instant::now() >= deadline {
      return Err("Its holder did not leave it in time.".to_owned());
    }
    sleep(TAKE_POLL).await;
  }
}

// Whether the holder agreed; none where it answered nothing that reads.
async fn ask_to_yield(name: &str) -> io::Result<Option<bool>> {
  let mut holder = BufReader::new(open(name)?);
  let mut line = String::new();
  let asked = async {
    holder.write_all(YIELD.as_bytes()).await?;
    holder.read_line(&mut line).await
  };
  if !matches!(timeout(ANSWER_MOST, asked).await, Ok(Ok(_))) {
    return Ok(None);
  }
  Ok(serde_json::from_str::<Value>(&line).ok().and_then(|answer| answer["ok"].as_bool()))
}

impl Pipe {
  /// Hand every caller's connection to `control`, until it is leaving or no further instance can be made.
  pub async fn serve<P: Platform>(mut self, control: Arc<Control<P>>) -> io::Result<()> {
    loop {
      let connected = tokio::select! {
        biased;
        // A caller already connected is handed on, to be told the engine is leaving.
        connected = self.next.connect() => connected,
        () = control.leaving() => return Ok(()),
      };
      // The next instance stands before this one is handed on, so the name never goes free between callers.
      let next = instance(&self.name, &self.user, false)?;
      let caller = std::mem::replace(&mut self.next, next);
      if connected.is_ok() {
        control.receive(caller);
      }
    }
  }
}

// An instance only this user can open, from this PC alone, and that no child process inherits.
fn instance(name: &str, user: &str, first: bool) -> io::Result<NamedPipeServer> {
  let access: Vec<u16> = format!("O:{user}D:P(A;;GA;;;{user})").encode_utf16().chain([0]).collect();
  let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
  // SAFETY: the text is NUL-ended, and the descriptor the system writes is freed below.
  let converted = unsafe {
    ConvertStringSecurityDescriptorToSecurityDescriptorW(
      access.as_ptr(),
      SDDL_REVISION_1,
      &mut descriptor,
      null_mut(),
    )
  };
  if converted == 0 {
    return Err(io::Error::last_os_error());
  }
  let mut attributes = SECURITY_ATTRIBUTES {
    nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
    lpSecurityDescriptor: descriptor,
    bInheritHandle: 0,
  };
  // SAFETY: the attributes and their descriptor live for the call, which copies them.
  let made = unsafe {
    ServerOptions::new()
      .first_pipe_instance(first)
      .reject_remote_clients(true)
      .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
  };
  // SAFETY: the descriptor is the system's own allocation and is not used past here.
  unsafe { LocalFree(descriptor) };
  made
}

// The string form of the user's SID this process runs as.
pub(super) fn user() -> io::Result<String> {
  let mut token = null_mut();
  // SAFETY: the handle written is closed below.
  if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
    return Err(io::Error::last_os_error());
  }
  // Room for the structure and the longest SID, aligned as the structure asks.
  let mut held = [0u64; 32];
  let mut length = 0;
  // SAFETY: the buffer is as long as the call is told.
  let read = unsafe {
    GetTokenInformation(token, TokenUser, held.as_mut_ptr().cast(), size_of_val(&held) as u32, &mut length)
  };
  let read = if read == 0 { Err(io::Error::last_os_error()) } else { Ok(()) };
  // SAFETY: the handle was opened above and is used no further.
  unsafe { CloseHandle(token) };
  read?;
  // SAFETY: the buffer holds a TOKEN_USER whose SID points into it.
  unsafe { sid_string((*held.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
}
