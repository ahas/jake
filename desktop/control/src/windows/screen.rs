// What the app draws over the person's screen: one thread that owns every such window and pumps its messages,
// and the little of Win32 drawing those windows share.

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock, PoisonError, mpsc as channel};

use tiny_skia::Pixmap;
use tokio::sync::{mpsc, oneshot};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
  AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BLENDFUNCTION, CreateCompatibleDC,
  CreateDIBSection, CreateFontW, DIB_RGB_COLORS, DT_CALCRECT, DT_END_ELLIPSIS, DT_NOCLIP, DT_NOPREFIX,
  DT_SINGLELINE, DeleteDC, DeleteObject, DrawTextW, FW_BOLD, FW_NORMAL, GdiFlush, HBITMAP, HDC, HGDIOBJ,
  HMONITOR, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
  SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
  TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST, KillTimer,
  MA_NOACTIVATE, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, RegisterClassW, SWP_NOACTIVATE,
  SWP_SHOWWINDOW, SetTimer, SetWindowDisplayAffinity, SetWindowPos, TranslateMessage, ULW_ALPHA,
  UpdateLayeredWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_TIMER,
  WNDCLASSW, WS_POPUP,
};

use super::{borrow, overlay, panel, tray};
use crate::draw::{Face, Ink, Letters};
use crate::panel::{Order, Standing};

pub use crate::draw::scaled;

const WM_MOUSEHOVER: u32 = 0x02a1;
/// The system's own wait before a pointer at rest counts as hovering.
const HOVER_DEFAULT: u32 = u32::MAX;
const WM_MOUSELEAVE: u32 = 0x02a3;
/// How often a moving cursor is drawn again.
const FRAME_MS: u32 = 15;

pub enum Command {
  Join {
    key: String,
    label: String,
    /// The window it comes to work, left, top, right and bottom.
    window: [i32; 4],
  },
  Leave {
    key: String,
  },
  /// Move the controller's cursor to `at` on the screen, and show a press there where `press` asks.
  Glide {
    key: String,
    at: [i32; 2],
    press: bool,
    done: Option<oneshot::Sender<()>>,
  },
  /// Keep the controller's cursor up while the person's yes is waited for.
  Stay {
    key: String,
  },
  Panel(Standing),
  Borrowing {
    label: String,
    /// Whether the screen is seen too.
    watching: bool,
    shown: oneshot::Sender<bool>,
  },
  Returned,
  /// Whether the borrowing notice, where one is up, is still where the person sees it.
  Noticed {
    seen: oneshot::Sender<bool>,
  },
  /// Show that the controller sees the screen.
  Seeing {
    key: String,
    label: String,
    shown: oneshot::Sender<bool>,
  },
  Unseeing {
    key: String,
  },
  /// Keep every window drawn here out of screen capture, or stop doing so; each asking is counted.
  Unseen(bool),
  /// The main button or a dragged pointer anywhere, as the mouse hook heard it.
  Pointer {
    act: borrow::Act,
    at: [i32; 2],
    flags: u32,
  },
}

#[derive(Clone)]
struct Link {
  commands: channel::Sender<Command>,
  thread: u32,
}

impl Link {
  fn send(&self, command: Command) {
    if self.commands.send(command).is_ok() {
      unsafe { PostThreadMessageW(self.thread, WM_APP, 0, 0) };
    }
  }
}

/// While it lives, nothing drawn here shows in a capture of the screen.
pub struct Unseen(Link);

impl Drop for Unseen {
  fn drop(&mut self) {
    self.0.send(Command::Unseen(false));
  }
}

/// The handle on the drawing thread, started at its first use.
pub struct Screen {
  link: OnceLock<Option<Link>>,
  ordered: mpsc::UnboundedSender<Order>,
  orders: Mutex<Option<mpsc::UnboundedReceiver<Order>>>,
  tray: bool,
}

impl Default for Screen {
  fn default() -> Self {
    let (ordered, orders) = mpsc::unbounded_channel();
    Self {
      link: OnceLock::new(),
      ordered,
      orders: Mutex::new(Some(orders)),
      tray: false,
    }
  }
}

impl Screen {
  /// Carry the notification icon; asked before anything is drawn.
  pub fn carry_tray(&mut self) {
    self.tray = true;
  }

  pub fn send(&self, command: Command) {
    if let Some(link) = self.drawing() {
      link.send(command);
    }
  }

  pub fn unseen(&self) -> Option<Unseen> {
    let link = self.drawing()?.clone();
    link.send(Command::Unseen(true));
    Some(Unseen(link))
  }

  fn drawing(&self) -> Option<&Link> {
    self.link.get_or_init(|| start(self.ordered.clone(), self.tray)).as_ref()
  }

  /// Whether anything was ever drawn.
  pub fn started(&self) -> bool {
    self.link.get().is_some()
  }

  pub fn orders(&self) -> Option<mpsc::UnboundedReceiver<Order>> {
    self.orders.lock().unwrap_or_else(PoisonError::into_inner).take()
  }
}

fn start(ordered: mpsc::UnboundedSender<Order>, tray: bool) -> Option<Link> {
  let (commands, taken) = channel::channel();
  let (ready, thread) = channel::channel();
  std::thread::spawn(move || run(&taken, &ready, ordered, tray));
  let link = Link {
    commands,
    thread: thread.recv().ok()?,
  };
  let heard = link.clone();
  borrow::tap(move |act, at, flags| {
    if !tray::menu_open() {
      heard.send(Command::Pointer { act, at, flags });
    }
  });
  Some(link)
}

fn run(
  commands: &channel::Receiver<Command>,
  ready: &channel::Sender<u32>,
  ordered: mpsc::UnboundedSender<Order>,
  tray: bool,
) {
  let mut message: MSG = unsafe { std::mem::zeroed() };
  unsafe {
    SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    // The queue exists before anybody posts to it.
    PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE);
  }
  if ready.send(unsafe { GetCurrentThreadId() }).is_err() {
    return;
  }
  let mut cursors = overlay::Cursors::default();
  let mut panel = panel::Panel::new(ordered.clone());
  let mut tray = tray.then(tray::Tray::new).flatten();
  let mut timer = 0;
  // Fires once, when a resting cursor is due to go.
  let mut rest = 0;
  while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
    if message.hwnd.is_null() && message.message == WM_APP {
      while let Ok(command) = commands.try_recv() {
        match command {
          Command::Join { key, label, window } => {
            let moved = panel.works(key.clone(), Some(window));
            if cursors.join(key, label) {
              panel.refresh(|key| cursors.mark(key));
            } else if moved {
              panel.arrange();
            }
          }
          Command::Leave { key } => {
            cursors.leave(&key);
            if panel.works(key, None) {
              panel.arrange();
            }
          }
          Command::Glide {
            key,
            at,
            press,
            done,
          } => {
            panel.clear_of(at);
            cursors.glide(&key, at, press, done);
          }
          Command::Stay { key } => cursors.stay(&key),
          Command::Panel(standing) => {
            if standing.checks.is_empty() {
              cursors.unstay();
            }
            if let Some(tray) = &mut tray {
              tray.show(standing.visible);
            }
            panel.show(standing, |key| cursors.mark(key));
          }
          Command::Borrowing {
            label,
            watching,
            shown,
          } => {
            let _ = shown.send(panel.borrowing(&label, watching));
          }
          Command::Returned => panel.returned(),
          Command::Noticed { seen } => {
            let _ = seen.send(panel.noticed_in_sight());
          }
          Command::Seeing { key, label, shown } => {
            let _ = shown.send(panel.seeing(key, &label));
          }
          Command::Unseeing { key } => panel.unseeing(&key),
          Command::Unseen(more) => unseen(more),
          Command::Pointer { act, at, flags } => panel.pointer(act, at, flags),
        }
      }
      if let Some((window, at)) = HOVER.take() {
        panel.hover(window, at);
      }
      if let Some((window, at)) = REST.take() {
        panel.rest(window, at);
      }
      if let Some(order) = tray.as_mut().and_then(tray::Tray::answer) {
        // The engine has gone where nobody takes it.
        let _ = ordered.send(order);
      }
    } else if message.hwnd.is_null() && message.message == WM_TIMER {
      if rest != 0 && message.wParam == rest {
        unsafe { KillTimer(null_mut(), rest) };
        rest = 0;
        cursors.step();
      } else if !panel.expired(message.wParam) {
        cursors.step();
      }
    } else {
      unsafe {
        TranslateMessage(&message);
        DispatchMessageW(&message);
      }
    }
    if cursors.moving() && timer == 0 {
      timer = unsafe { SetTimer(null_mut(), 0, FRAME_MS, None) };
    } else if !cursors.moving() && timer != 0 {
      unsafe { KillTimer(null_mut(), timer) };
      timer = 0;
    }
    if rest == 0
      && let Some(left) = cursors.rests()
    {
      rest = unsafe { SetTimer(null_mut(), 0, left.as_millis() as u32, None) };
    }
  }
}

// Keep the window out of screen capture, or let it back in.
fn capture(window: HWND, out: bool) {
  let affinity = if out { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
  unsafe { SetWindowDisplayAffinity(window, affinity) };
}

fn unseen(more: bool) {
  let before = UNSEEN.get();
  let now = if more { before + 1 } else { before.saturating_sub(1) };
  UNSEEN.set(now);
  if (before == 0) != (now == 0) {
    DRAWN.with_borrow(|drawn| drawn.iter().for_each(|&window| capture(window as HWND, now > 0)));
  }
}

thread_local! {
  // The windows of this thread, and how many ask for them to stay out of captures.
  static DRAWN: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
  static UNSEEN: Cell<usize> = const { Cell::new(0) };
  // Where the pointer is over a window of ours, or none where it left.
  static HOVER: Cell<Option<(isize, Option<[i32; 2]>)>> = const { Cell::new(None) };
  // Where the pointer has come to rest over one.
  static REST: Cell<Option<(isize, [i32; 2])>> = const { Cell::new(None) };
}

/// A borderless window above the others that never takes the keyboard; destroyed when dropped.
pub struct Window(HWND);

impl Window {
  pub fn new(style: u32) -> Option<Self> {
    let name = wide("BmoControlScreen");
    let class = WNDCLASSW {
      lpfnWndProc: Some(procedure),
      hInstance: unsafe { GetModuleHandleW(null()) },
      lpszClassName: name.as_ptr(),
      ..unsafe { std::mem::zeroed() }
    };
    // Registering the class again fails, and the first registration serves.
    unsafe { RegisterClassW(&class) };
    let title = wide(crate::panel::name());
    let window = unsafe {
      CreateWindowExW(
        style,
        name.as_ptr(),
        title.as_ptr(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        null_mut(),
        null_mut(),
        class.hInstance,
        null(),
      )
    };
    (!window.is_null()).then(|| {
      DRAWN.with_borrow_mut(|drawn| drawn.push(window as isize));
      if UNSEEN.get() > 0 {
        capture(window, true);
      }
      Self(window)
    })
  }

  pub fn handle(&self) -> HWND {
    self.0
  }

  /// Lay `picture` as the whole of a layered window with its corner at the place; whether the system took it.
  pub fn picture(&self, [left, top]: [i32; 2], picture: &Pixmap) -> bool {
    let size = SIZE {
      cx: picture.width() as i32,
      cy: picture.height() as i32,
    };
    let Some(mut canvas) = Canvas::new(size.cx, size.cy) else {
      return false;
    };
    // The system reads a pixel blue first.
    for (into, from) in
      canvas.pixels().as_chunks_mut::<4>().0.iter_mut().zip(picture.data().as_chunks::<4>().0)
    {
      into.copy_from_slice(&[from[2], from[1], from[0], from[3]]);
    }
    let (corner, from) = (POINT { x: left, y: top }, POINT { x: 0, y: 0 });
    let blend = BLENDFUNCTION {
      BlendOp: AC_SRC_OVER as u8,
      BlendFlags: 0,
      SourceConstantAlpha: 255,
      AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let taken = unsafe {
      UpdateLayeredWindow(self.0, null_mut(), &corner, &size, canvas.dc, &from, 0, &blend, ULW_ALPHA)
    };
    taken != 0
  }

  /// Show the window at the place, above the others, without the keyboard.
  pub fn place(&self, [left, top, width, height]: [i32; 4]) {
    let flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
    unsafe { SetWindowPos(self.0, HWND_TOPMOST, left, top, width, height, flags) };
  }
}

impl Drop for Window {
  fn drop(&mut self) {
    DRAWN.with_borrow_mut(|drawn| drawn.retain(|&window| window != self.0 as isize));
    unsafe { DestroyWindow(self.0) };
  }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  match message {
    WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
    WM_MOUSEMOVE | WM_MOUSELEAVE => {
      let at = (message == WM_MOUSEMOVE).then(|| {
        let mut track = TRACKMOUSEEVENT {
          cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
          dwFlags: TME_LEAVE | TME_HOVER,
          hwndTrack: window,
          dwHoverTime: HOVER_DEFAULT,
        };
        unsafe { TrackMouseEvent(&mut track) };
        point(lparam)
      });
      if at.is_none() {
        REST.set(None);
      }
      HOVER.set(Some((window as isize, at)));
      unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
      0
    }
    WM_MOUSEHOVER => {
      REST.set(Some((window as isize, point(lparam))));
      unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
      0
    }
    _ if tray::heard(message, lparam) => 0,
    _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
  }
}

// The place in a mouse message, from the window's corner.
fn point(lparam: LPARAM) -> [i32; 2] {
  [i32::from(lparam as u16 as i16), i32::from((lparam >> 16) as u16 as i16)]
}

/// How large a pixel of a 100% screen is on the monitor at `at`.
pub fn scale_at([x, y]: [i32; 2]) -> f64 {
  scale_of(unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) })
}

/// How large a pixel of a 100% screen is on `monitor`.
pub fn scale_of(monitor: HMONITOR) -> f64 {
  let (mut across, mut down) = (96, 96);
  unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut across, &mut down) };
  f64::from(across) / 96.0
}

pub fn wide(words: &str) -> Vec<u16> {
  words.encode_utf16().chain([0]).collect()
}

// The system's Korean screen font; a run of `words` in white, drawn or measured from `rect`.
fn lay(dc: HDC, words: &str, face: Face, rect: &mut RECT, flags: u32) {
  let name = wide("Malgun Gothic");
  let weight = if face.bold { FW_BOLD } else { FW_NORMAL };
  let quality = u32::from(ANTIALIASED_QUALITY);
  unsafe {
    let font = CreateFontW(-face.size, 0, 0, 0, weight as i32, 0, 0, 0, 1, 0, 0, quality, 0, name.as_ptr());
    let before = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, 0xffffff);
    let words = wide(words);
    DrawTextW(dc, words.as_ptr(), -1, rect, flags | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(dc, before);
    DeleteObject(font);
  }
}

/// A memory context holding a top-down picture of 32 bits a pixel, black until drawn on.
struct Canvas {
  dc: HDC,
  bitmap: HBITMAP,
  before: HGDIOBJ,
  bits: *mut u8,
  length: usize,
}

impl Canvas {
  fn new(width: i32, height: i32) -> Option<Self> {
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader.biSize = size_of_val(&info.bmiHeader) as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let dc = unsafe { CreateCompatibleDC(null_mut()) };
    if dc.is_null() {
      return None;
    }
    let mut bits = null_mut();
    let bitmap = unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    if bitmap.is_null() {
      unsafe { DeleteDC(dc) };
      return None;
    }
    Some(Self {
      dc,
      bitmap,
      before: unsafe { SelectObject(dc, bitmap) },
      bits: bits.cast(),
      length: 4 * width as usize * height as usize,
    })
  }

  fn pixels(&mut self) -> &mut [u8] {
    // SAFETY: the section holds `length` bytes and lives as long as `self`.
    unsafe { std::slice::from_raw_parts_mut(self.bits, self.length) }
  }
}

impl Drop for Canvas {
  fn drop(&mut self) {
    unsafe {
      SelectObject(self.dc, self.before);
      DeleteObject(self.bitmap);
      DeleteDC(self.dc);
    }
  }
}

// The words drawn into `width`, trimmed to what is inked.
fn inked(words: &str, face: Face, [width, height]: [i32; 2], flags: u32) -> Option<Ink> {
  // A letter may hang over its place at either side.
  let spare = face.size / 2;
  let across = width + 2 * spare;
  let mut canvas = Canvas::new(across, height)?;
  let mut rect = RECT {
    left: spare,
    top: 0,
    right: spare + width,
    bottom: height,
  };
  lay(canvas.dc, words, face, &mut rect, flags | DT_NOCLIP);
  unsafe { GdiFlush() };
  let across = across as usize;
  let cover: Vec<u8> = canvas.pixels().as_chunks::<4>().0.iter().map(|pixel| pixel[1]).collect();
  let inked = |x: usize| cover.iter().skip(x).step_by(across).any(|&cover| cover > 0);
  let first = (0..across).find(|&x| inked(x)).unwrap_or(across);
  let end = (first..across).rfind(|&x| inked(x)).map_or(first, |last| last + 1);
  Some(Ink {
    width: (end - first) as u32,
    height: height as u32,
    cover: cover.chunks_exact(across).flat_map(|row| &row[first..end]).copied().collect(),
  })
}

/// The system's lettering: white on black, one channel of which is the coverage.
pub struct Gdi;

impl Letters for Gdi {
  fn line(&self, words: &str, face: Face, most: i32) -> Option<Ink> {
    let mut measured = RECT {
      left: 0,
      top: 0,
      right: 0,
      bottom: 0,
    };
    lay(Canvas::new(1, 1)?.dc, words, face, &mut measured, DT_CALCRECT);
    let whole = inked(words, face, [measured.right, measured.bottom], 0)?;
    // What is cut is what is inked too wide: a line's advance is a little more than its ink.
    if whole.width as i32 <= most {
      return Some(whole);
    }
    inked(words, face, [most, measured.bottom], DT_END_ELLIPSIS)
  }
}
