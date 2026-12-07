// What becomes of a file the main window downloads (docs/desktop.md, 「Downloads」).

use std::path::{Path, PathBuf};

use jake_agent::Log;
use serde_json::json;
use tauri::webview::DownloadEvent;
use tauri::{Manager, Runtime, Webview};
use url::Url;

use crate::navigation::{self, Navigation};

/// The name a download is kept under where neither the webview nor the address names one.
const UNNAMED: &str = "download";

/// What the person is told where a download the window let go did not land.
const NOT_SAVED: &str = "파일을 내려받지 못했습니다.";

/// Where a download the window lets go is kept: the whole path the webview suggests, else the person's Downloads
/// folder under the name it suggests, else under the address's last segment.
pub fn destination(suggested: &Path, url: &Url, downloads: Option<&Path>) -> PathBuf {
  if suggested.is_absolute() {
    return suggested.to_path_buf();
  }
  let name = suggested
    .file_name()
    .map(PathBuf::from)
    .or_else(|| {
      url
        .path_segments()?
        .next_back()
        .filter(|segment| !segment.is_empty())
        .map(PathBuf::from)
    })
    .unwrap_or_else(|| PathBuf::from(UNNAMED));
  match downloads {
    Some(folder) => folder.join(name),
    None => name,
  }
}

/// Whether a download the window is asked for goes: only one of the console's own pages, as the window's navigation
/// keeps to them.
pub fn allowed(url: &Url, console: Option<&Url>) -> bool {
  navigation::decide(url, console) == Navigation::Stay
}

/// One download event of the main window: a download of the console's goes to the Downloads folder and the file is
/// shown in its folder once it lands; one that fails is said in a message box. Every step is written to the log
/// where the app keeps one. Whether a download asked for goes ahead.
pub fn handle<R: Runtime>(
  webview: &Webview<R>,
  event: DownloadEvent<'_>,
  console: Option<&Url>,
  log: Option<&Log>,
) -> bool {
  match event {
    DownloadEvent::Requested {
      url,
      destination: path,
    } => {
      if !allowed(&url, console) {
        note(log, true, "download-refused", json!({ "url": url.as_str() }));
        return false;
      }
      let downloads = webview.path().download_dir().ok();
      *path = destination(path, &url, downloads.as_deref());
      note(log, false, "download-started", json!({ "url": url.as_str(), "path": path }));
      true
    }
    DownloadEvent::Finished {
      url,
      path,
      success: true,
    } => {
      note(log, false, "download-finished", json!({ "url": url.as_str(), "path": path }));
      if let Some(path) = path
        && let Err(error) = tauri_plugin_opener::reveal_item_in_dir(&path)
      {
        note(log, true, "download-not-shown", json!({ "path": path, "error": error.to_string() }));
      }
      true
    }
    DownloadEvent::Finished {
      url,
      success: false,
      ..
    } => {
      note(log, true, "download-failed", json!({ "url": url.as_str() }));
      tell_not_saved(webview);
      true
    }
    _ => true,
  }
}

fn note(log: Option<&Log>, warning: bool, event: &str, detail: serde_json::Value) {
  match log {
    Some(log) if warning => log.warn(event, detail),
    Some(log) => log.info(event, detail),
    None => {}
  }
}

// A native message box over the window saying the file did not land, made where the event is heard, on the main
// thread, and waited on apart from it.
fn tell_not_saved<R: Runtime>(webview: &Webview<R>) {
  let shown = rfd::AsyncMessageDialog::new()
    .set_title("BMO")
    .set_description(NOT_SAVED)
    .set_level(rfd::MessageLevel::Warning)
    .set_buttons(rfd::MessageButtons::Ok)
    .set_parent(&webview.window())
    .show();
  std::thread::spawn(move || tauri::async_runtime::block_on(shown));
}

#[cfg(test)]
mod tests {
  use super::*;

  fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
  }

  #[test]
  fn a_whole_suggested_path_is_kept() {
    let suggested = std::env::temp_dir().join("report.xlsx");
    assert_eq!(
      destination(
        &suggested,
        &url("https://console.example/bmo/api/media/document/1/2"),
        Some(Path::new("/d"))
      ),
      suggested
    );
  }

  #[test]
  fn a_bare_name_lands_in_the_downloads_folder() {
    let file = url("https://console.example/bmo/api/media/document/1/2?item=0&as=download");
    let downloads = std::env::temp_dir();
    assert_eq!(
      destination(Path::new("report.xlsx"), &file, Some(&downloads)),
      downloads.join("report.xlsx")
    );
    assert_eq!(destination(Path::new(""), &file, Some(&downloads)), downloads.join("2"));
    assert_eq!(
      destination(Path::new(""), &url("https://console.example/"), Some(&downloads)),
      downloads.join(UNNAMED)
    );
  }

  #[test]
  fn only_the_consoles_own_downloads_go() {
    let console = url("https://console.example/bmo/");
    assert!(allowed(
      &url("https://console.example/bmo/api/media/document/1/2?as=download"),
      Some(&console)
    ));
    assert!(!allowed(&url("https://other.example/file.zip"), Some(&console)));
    assert!(!allowed(&url("https://console.example/elsewhere/file.zip"), Some(&console)));
  }
}
