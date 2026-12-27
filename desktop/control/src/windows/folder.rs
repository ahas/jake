// The folder of the person's where the app and the engine keep what they share.

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt as _;
use std::path::PathBuf;
use std::ptr::{null_mut, slice_from_raw_parts};

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath};

/// `bmo\control` in the local application data, the folder the engine is laid into.
pub fn shared_folder() -> io::Result<PathBuf> {
  let mut path = null_mut();
  // SAFETY: the system writes a NUL-ended string of its own, read to its end and freed with the call that
  // frees it, whether or not the folder was found.
  unsafe {
    let answered = SHGetKnownFolderPath(&FOLDERID_LocalAppData, 0, null_mut(), &mut path);
    let found = (answered >= 0).then(|| {
      let length = (0..).take_while(|&at| *path.add(at) != 0).count();
      PathBuf::from(OsString::from_wide(&*slice_from_raw_parts(path, length)))
    });
    CoTaskMemFree(path.cast());
    let found = found.ok_or_else(|| io::Error::other("The local application data folder is not known."))?;
    Ok(found.join("bmo").join("control"))
  }
}
