// The standalone engine: started by the person's desktop shell, it holds the PC's pipe and serves until another
// takes over or it has been still long enough.

use std::io::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use tokio::io::DuplexStream;
use tokio::sync::{mpsc, watch};
use windows_sys::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};

use super::{pipe, shared_folder, shell, tray, windows};
use crate::cuts::{self, Cuts};
use crate::platform::{LockNews, native, report_lock};
use crate::relay::own_version;
use crate::{Control, former};

/// How long nobody is attached and no panel stands before the engine ends.
const IDLE_MOST: Duration = Duration::from_secs(30 * 60);
/// Why the last start came to nothing, for the relay that asked for it.
pub const START_FAILURE: &str = "launch-error.txt";
const LOG: &str = "engine.log";
/// How long between tries at what the former program still holds.
const FORMER_POLL: Duration = Duration::from_secs(10);

/// Run as the engine's program was asked to, and answer its exit code.
pub fn engine_main() -> i32 {
  let Ok(folder) = shared_folder() else {
    return 1;
  };
  let done = if std::env::args_os().nth(1).is_some_and(|arg| arg == "--launch") {
    shell::launch_self()
  } else {
    serve(&folder)
  };
  match done {
    Ok(()) => 0,
    Err(error) => {
      // Where even this cannot be written, the relay tells that the engine did not come up.
      let _ = std::fs::create_dir_all(&folder)
        .and_then(|()| std::fs::write(folder.join(START_FAILURE), error.to_string()));
      1
    }
  }
}

fn serve(folder: &Path) -> std::io::Result<()> {
  // SAFETY: the call takes a constant and nothing else.
  unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
  platform_windows::keep_mta_alive().map_err(std::io::Error::other)?;
  let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
  let served = runtime.block_on(async {
    let Some(pipe) = pipe::claim()? else {
      return Ok(());
    };
    let root = folder.to_path_buf();
    std::thread::spawn(move || clear_former(&root));
    let version = own_version()?;
    let (cuts, unread) = Cuts::load(folder.join(cuts::FILE));
    let log = folder.join(LOG);
    if let Some(reason) = unread {
      record(&log, &format!("the cuts cannot be read, so everybody is cut: {reason}"));
    }
    let locked = watch::Sender::new(false);
    report_lock(locked.clone(), move |news| {
      if let LockNews::Unread(reason) = news {
        record(&log, &format!("the session's lock cannot be read: {reason}"));
      }
    });
    let control = Control::resident(native().with_tray(), cuts, locked.subscribe(), version);
    // Nothing is handed over this way; the sender is held so that serving lasts.
    let (_streams, handed) = mpsc::unbounded_channel::<DuplexStream>();
    let idle = control.clone();
    tokio::spawn(async move { idle.leave_when_idle(IDLE_MOST).await });
    let piped = async {
      pipe.serve(control.clone()).await?;
      control.left().await;
      Ok(())
    };
    tokio::select! {
      () = control.clone().serve(handed) => Ok(()),
      lost = piped => lost,
    }
  });
  // The drawing thread ends with the process, its icon still on the taskbar.
  tray::remove();
  // A blocking call still under way must not hold the process open.
  runtime.shutdown_background();
  served
}

// Takes away what the program left under its former names, and ends what still runs from there once the longest
// call a holder is waited for has had its time.
fn clear_former(root: &Path) {
  let since = Instant::now();
  let mut left = former::folders(root);
  while !left.is_empty() {
    if since.elapsed() >= pipe::TAKE_MOST {
      windows::end_programs_in(&left);
    }
    left = former::clear(left);
    if !left.is_empty() {
      std::thread::sleep(FORMER_POLL);
    }
  }
}

fn record(log: &Path, line: &str) {
  // The engine has no other place to say it could not write.
  let _ = std::fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(log)
    .and_then(|mut file| writeln!(file, "{line}"));
}
