// Starting a program as the person's own desktop does: Explorer is asked to run it, so it and what it opens
// stand as what the person opened.

use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::timeout;
use windows::Win32::System::Com::{
  CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
  IShellDispatch2, IShellFolderViewDual, IShellWindows, IWebBrowser2, SWC_DESKTOP, SWFO_NEEDDISPATCH,
  ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;
use windows::core::{BSTR, Interface as _};

/// How long the desktop shell is given to take a request.
const ASKED_MOST: Duration = Duration::from_secs(5);

/// Have the desktop shell open this program again with no argument, without activating it.
pub fn launch_self() -> io::Result<()> {
  let program = std::env::current_exe()?;
  open(&program, "").map_err(|error| {
    io::Error::other(format!("The desktop shell (Explorer) did not start the engine: {error}."))
  })
}

/// Have the desktop shell start `program` with these arguments, as the person starting it would.
pub async fn hand(program: String, arguments: String) -> Result<(), String> {
  let (done, answered) = oneshot::channel();
  // A thread of its own: COM is set up for it alone, and a shell that hangs holds up nothing else.
  std::thread::spawn(move || {
    let _ = done.send(open(Path::new(&program), &arguments).map_err(|error| error.to_string()));
  });
  match timeout(ASKED_MOST, answered).await {
    Ok(Ok(done)) => done,
    Ok(Err(_)) => Err("the request to it broke off".to_owned()),
    Err(_) => Err("it did not answer in time".to_owned()),
  }
}

fn open(program: &Path, arguments: &str) -> windows::core::Result<()> {
  // SAFETY: COM is initialised on this thread before `execute` uses it, and left once its interfaces are gone.
  unsafe {
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
    let done = execute(program, arguments);
    CoUninitialize();
    done
  }
}

// SAFETY: the caller has initialised COM on this thread.
unsafe fn execute(program: &Path, arguments: &str) -> windows::core::Result<()> {
  let folder = program.parent().unwrap_or(program);
  // SAFETY: every argument lives for its call.
  unsafe {
    let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
    let mut window = 0;
    // The desktop, which Explorer lists under CSIDL_DESKTOP, 0.
    let desktop = windows.FindWindowSW(
      &VARIANT::from(0i32),
      &VARIANT::default(),
      SWC_DESKTOP,
      &mut window,
      SWFO_NEEDDISPATCH,
    )?;
    let view: IShellFolderViewDual = desktop.cast::<IWebBrowser2>()?.Document()?.cast()?;
    let shell: IShellDispatch2 = view.Application()?.cast()?;
    shell.ShellExecute(
      &BSTR::from(program.to_string_lossy().as_ref()),
      &VARIANT::from(arguments),
      &VARIANT::from(folder.to_string_lossy().as_ref()),
      &VARIANT::from("open"),
      &VARIANT::from(SW_SHOWNOACTIVATE.0),
    )
  }
}
