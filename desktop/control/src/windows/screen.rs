// What the app draws over the person's screen: one thread that owns every such window and pumps its messages,
// and the little of Win32 drawing those windows share.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock, PoisonError, mpsc as channel};

use tiny_skia::Pixmap;
use tokio::sync::{mpsc, oneshot};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
  AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BITMAPINFO, BLENDFUNCTION, BeginPaint, CLEARTYPE_QUALITY,
  CreateCompatibleDC, CreateDIBSection, CreateFontW, CreatePen, CreateSolidBrush, DIB_RGB_COLORS,
  DT_CALCRECT, DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteDC, DeleteObject, DrawTextW,
  EndPaint, FW_BOLD, FW_NORMAL, GdiFlush, HBITMAP, HDC, HGDIOBJ, InvalidateRect, MONITOR_DEFAULTTONEAREST,
  MonitorFromPoint, PAINTSTRUCT, PS_SOLID, RoundRect, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
  UpdateWindow,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::HiDpi::{
  DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
  SetThreadDpiAwarenessContext,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST, KillTimer,
  MA_NOACTIVATE, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, RegisterClassW, SWP_NOACTIVATE,
  SWP_SHOWWINDOW, SetTimer, SetWindowPos, TranslateMessage, ULW_ALPHA, UpdateLayeredWindow, WM_APP,
  WM_ERASEBKGND, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_TIMER, WNDCLASSW, WS_POPUP,
};

use super::{borrow, overlay, panel, tray};
use crate::draw::{Face, Ink, Letters};
use crate::panel::{Order, Standing};

pub use crate::draw::scaled;

const WM_MOUSELEAVE: u32 = 0x02a3;
/// How often a moving cursor is drawn again.
const FRAME_MS: u32 = 15;

pub enum Command {
  Appear {
    key: String,
    label: String,
    at: [i32; 2],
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
  Panel(Standing),
  Borrowing {
    label: String,
    shown: oneshot::Sender<bool>,
  },
  Returned,
  /// A press or release of the main button anywhere, as the mouse hook heard it.
  Pointer {
    down: bool,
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
    let link = self.link.get_or_init(|| start(self.ordered.clone(), self.tray));
    if let Some(link) = link {
      link.send(command);
    }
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
  borrow::tap(move |down, at, flags| {
    if !tray::menu_open() {
      heard.send(Command::Pointer { down, at, flags });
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
  while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
    if message.hwnd.is_null() && message.message == WM_APP {
      while let Ok(command) = commands.try_recv() {
        match command {
          Command::Appear { key, label, at } => {
            if cursors.appear(key, label, at) {
              panel.refresh(|key| cursors.mark(key));
            }
          }
          Command::Leave { key } => cursors.leave(&key),
          Command::Glide {
            key,
            at,
            press,
            done,
          } => {
            panel.clear_of(at);
            cursors.glide(&key, at, press, done);
          }
          Command::Panel(standing) => {
            if let Some(tray) = &mut tray {
              tray.show(standing.visible);
            }
            panel.show(standing, |key| cursors.mark(key));
          }
          Command::Borrowing { label, shown } => {
            let _ = shown.send(panel.borrowing(&label));
          }
          Command::Returned => panel.returned(),
          Command::Pointer { down, at, flags } => panel.pointer(down, at, flags),
        }
      }
      if let Some((window, at)) = HOVER.take() {
        panel.hover(window, at);
      }
      if let Some(order) = tray.as_mut().and_then(tray::Tray::answer) {
        // The engine has gone where nobody takes it.
        let _ = ordered.send(order);
      }
    } else if message.hwnd.is_null() && message.message == WM_TIMER {
      cursors.step();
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
  }
}

type Paint = Rc<dyn Fn(HDC)>;

thread_local! {
  static PAINTS: RefCell<HashMap<isize, Paint>> = RefCell::default();
  // Where the pointer is over a window of ours, or none where it left.
  static HOVER: Cell<Option<(isize, Option<[i32; 2]>)>> = const { Cell::new(None) };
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
    let window = unsafe {
      CreateWindowExW(
        style,
        name.as_ptr(),
        null(),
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
    (!window.is_null()).then_some(Self(window))
  }

  pub fn handle(&self) -> HWND {
    self.0
  }

  /// Draw the window's inside with `paint` from now on.
  pub fn draw(&self, paint: impl Fn(HDC) + 'static) {
    PAINTS.with_borrow_mut(|paints| paints.insert(self.0 as isize, Rc::new(paint)));
    unsafe { InvalidateRect(self.0, null(), 1) };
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
    unsafe {
      SetWindowPos(self.0, HWND_TOPMOST, left, top, width, height, flags);
      UpdateWindow(self.0);
    }
  }
}

impl Drop for Window {
  fn drop(&mut self) {
    PAINTS.with_borrow_mut(|paints| paints.remove(&(self.0 as isize)));
    unsafe { DestroyWindow(self.0) };
  }
}

unsafe extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
  match message {
    WM_PAINT => {
      let paint = PAINTS.with_borrow(|paints| paints.get(&(window as isize)).cloned());
      let mut painting: PAINTSTRUCT = unsafe { std::mem::zeroed() };
      let dc = unsafe { BeginPaint(window, &mut painting) };
      if let Some(paint) = paint {
        paint(dc);
      }
      unsafe { EndPaint(window, &painting) };
      0
    }
    WM_ERASEBKGND => 1,
    WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
    WM_MOUSEMOVE | WM_MOUSELEAVE => {
      let at = (message == WM_MOUSEMOVE).then(|| {
        let mut track = TRACKMOUSEEVENT {
          cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
          dwFlags: TME_LEAVE,
          hwndTrack: window,
          dwHoverTime: 0,
        };
        unsafe { TrackMouseEvent(&mut track) };
        [i32::from(lparam as u16 as i16), i32::from((lparam >> 16) as u16 as i16)]
      });
      HOVER.set(Some((window as isize, at)));
      unsafe { PostThreadMessageW(GetCurrentThreadId(), WM_APP, 0, 0) };
      0
    }
    _ if tray::heard(message, lparam) => 0,
    _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
  }
}

/// How large a pixel of a 100% screen is on the monitor at `at`.
pub fn scale_at([x, y]: [i32; 2]) -> f64 {
  let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
  let (mut across, mut down) = (96, 96);
  unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut across, &mut down) };
  f64::from(across) / 96.0
}

// The system reads a colour blue first.
pub fn colour(rgb: u32) -> u32 {
  let [_, red, green, blue] = rgb.to_be_bytes();
  u32::from_le_bytes([red, green, blue, 0])
}

pub fn wide(words: &str) -> Vec<u16> {
  words.encode_utf16().chain([0]).collect()
}

/// A box filled with `rgb`, its corners rounded by `radius`.
pub fn fill(dc: HDC, [left, top, width, height]: [i32; 4], radius: i32, rgb: u32) {
  unsafe {
    let brush = CreateSolidBrush(colour(rgb));
    let pen = CreatePen(PS_SOLID, 1, colour(rgb));
    let before = (SelectObject(dc, brush), SelectObject(dc, pen));
    RoundRect(dc, left, top, left + width, top + height, 2 * radius, 2 * radius);
    SelectObject(dc, before.0);
    SelectObject(dc, before.1);
    DeleteObject(brush);
    DeleteObject(pen);
  }
}

/// How a line of words is set: its height in pixels, weight and colour.
#[derive(Clone, Copy)]
pub struct Type {
  pub size: i32,
  pub bold: bool,
  pub rgb: u32,
}

// The system's Korean screen font; the run of `words` is drawn or measured within `rect`.
fn lay(dc: HDC, words: &str, set: Type, rect: &mut RECT, flags: u32, quality: u32) {
  let face = wide("Malgun Gothic");
  let weight = if set.bold { FW_BOLD } else { FW_NORMAL };
  unsafe {
    let font = CreateFontW(-set.size, 0, 0, 0, weight as i32, 0, 0, 0, 1, 0, 0, quality, 0, face.as_ptr());
    let before = SelectObject(dc, font);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, colour(set.rgb));
    let words = wide(words);
    DrawTextW(dc, words.as_ptr(), -1, rect, flags | DT_SINGLELINE | DT_NOPREFIX);
    SelectObject(dc, before);
    DeleteObject(font);
  }
}

/// One line of words, centred between top and bottom and cut with an ellipsis where it does not fit; `centred`
/// centres it from side to side too.
pub fn write(dc: HDC, words: &str, set: Type, [left, top, width, height]: [i32; 4], centred: bool) {
  let mut rect = RECT {
    left,
    top,
    right: left + width,
    bottom: top + height,
  };
  let side = u32::from(centred);
  lay(
    dc,
    words,
    set,
    &mut rect,
    DT_VCENTER | DT_END_ELLIPSIS | side,
    u32::from(CLEARTYPE_QUALITY),
  );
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

/// The system's lettering: white on black, one channel of which is the coverage.
pub struct Gdi;

impl Letters for Gdi {
  fn line(&self, words: &str, face: Face, most: i32) -> Option<Ink> {
    let set = Type {
      size: face.size,
      bold: face.bold,
      rgb: 0xffffff,
    };
    let quality = u32::from(ANTIALIASED_QUALITY);
    let mut measured = RECT {
      left: 0,
      top: 0,
      right: 0,
      bottom: 0,
    };
    lay(Canvas::new(1, 1)?.dc, words, set, &mut measured, DT_CALCRECT, quality);
    let (width, height) = (measured.right.min(most), measured.bottom);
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
    lay(canvas.dc, words, set, &mut rect, DT_END_ELLIPSIS, quality);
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
}
