// Starting a program as the person's own desktop does: Explorer is asked to run it, so it and what it opens
// stand as what the person opened.

use std::io;

use windows::Win32::System::Com::{
  CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
  IShellDispatch2, IShellFolderViewDual, IShellWindows, IWebBrowser2, SWC_DESKTOP, SWFO_NEEDDISPATCH,
  ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;
use windows::core::{BSTR, Interface as _};

/// Have the desktop shell open this program again with no argument, without activating it.
pub fn launch_self() -> io::Result<()> {
  let program = std::env::current_exe()?;
  let folder = program.parent().unwrap_or(&program);
  open(&program.to_string_lossy(), &folder.to_string_lossy()).map_err(|error| {
    io::Error::other(format!("The desktop shell (Explorer) did not start the engine: {error}."))
  })
}

fn open(program: &str, folder: &str) -> windows::core::Result<()> {
  // SAFETY: COM is initialised on this thread before it is used, and every argument lives for its call.
  unsafe {
    CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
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
      &BSTR::from(program),
      &VARIANT::from(""),
      &VARIANT::from(folder),
      &VARIANT::from("open"),
      &VARIANT::from(SW_SHOWNOACTIVATE.0),
    )
  }
}
