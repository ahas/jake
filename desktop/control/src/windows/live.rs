// A watched screen on Windows: the monitor's picture, the real mouse and keyboard at places of the desktop, and
// the window a press there reaches.

use windows_sys::Win32::Graphics::Gdi::HMONITOR;
use windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use super::{Windows, borrow, hand, input, locked, screen, windows};
use crate::input::turns;
use crate::listed::{Hit, Named, Reached, Unreached, desktop, reached};
use crate::platform::{Desktop as _, Monitor, Refusal, Unperformed};
use crate::wire::{Button, Code, Input, Spot, Window};

/// What the taskbar and the desktop are taken as.
const DESK: &str = "desktop";

// What a watching of the controller's chosen monitor captures under.
pub(super) fn beside(controller: &str) -> String {
  format!("{controller}\nbeside")
}

fn foreground() -> u64 {
  unsafe { GetForegroundWindow() as usize as u64 }
}

// The listed window in front, or the nearest one that owns it.
fn front() -> Result<Option<Window>, Refusal> {
  let mut open = windows::list()?;
  let chain = input::owners(unsafe { GetForegroundWindow() });
  let at = chain.iter().find_map(|&hwnd| open.iter().position(|one| one.hwnd == hwnd));
  Ok(at.map(|at| open.swap_remove(at).window))
}

impl Windows {
  // The monitor of the window in front, or of `window` where no program's is or where `apart` asks for it; where
  // that has gone too, as after a press that closed it, the one already watched.
  pub(super) async fn watched(
    &self,
    controller: &str,
    window: &str,
    apart: bool,
  ) -> Result<Monitor, Refusal> {
    windows::refuse_on_secure_desktop()?;
    let ahead = foreground();
    let none = ahead == 0 || windows::pid(ahead) == std::process::id() || desktop(&windows::class(ahead));
    let chosen = windows::parse(window).ok().map(|(hwnd, _)| hwnd);
    let hwnd = if apart || none { chosen } else { Some(ahead) };
    // Captured under a name of its own, which a halt of the controller's calls leaves standing.
    let name = if apart { beside(controller) } else { controller.to_owned() };
    let monitor = match hwnd.filter(|&hwnd| windows::exists(hwnd)) {
      Some(hwnd) => windows::monitor_of(hwnd),
      None => {
        let gone = || Refusal::plain("No window is left whose screen to watch.");
        self.streams.watched_by(&name).ok_or_else(gone)? as HMONITOR
      }
    };
    let (number, origin) = windows::monitor_place(monitor)?;
    let feed = self.streams.monitor(&name, monitor as usize, || self.screen.unseen()).await?;
    let unread = || Refusal::plain("The screen's picture cannot be read.");
    let picture = feed.first().await.ok_or_else(unread)?;
    let pointer = borrow::pointer().ok_or_else(|| Refusal::plain("Where the mouse is cannot be read."))?;
    Ok(Monitor {
      number,
      picture,
      origin,
      pointer,
      front: front()?,
    })
  }

  pub(super) async fn pressed_at(&self, at: [i32; 2]) -> Result<String, Refusal> {
    windows::refuse_on_secure_desktop()?;
    let own = std::process::id();
    let mut chain = input::chain_at(at);
    if chain.first().is_some_and(|&hwnd| windows::pid(hwnd) == own) {
      // No cursor answers to an empty key: the panel alone moves off the place.
      self.glide("", at, false).await;
      chain = input::chain_at(at);
    }
    let Some(&top) = chain.first() else {
      return Err(Refusal::plain("No window takes a press there."));
    };
    let listed: Vec<Named> = windows::list()?
      .iter()
      .map(|one| Named {
        hwnd: one.hwnd,
        pid: one.pid,
        bar: one.bar,
      })
      .collect();
    let class = windows::class(top);
    let pid = windows::pid(top);
    let hit = Hit {
      chain: &chain,
      class: &class,
      pid,
      bar: windows::barred(pid),
    };
    match reached(hit, &listed, foreground(), own, windows::shell_pid()) {
      Ok(Reached::Desktop) => Ok(DESK.to_owned()),
      Ok(Reached::Window(hwnd)) => Ok(windows::id(hwnd, windows::pid(hwnd))),
      Err(Unreached::Barred(bar)) => Err(Refusal::coded(Code::Elevated, bar.message())),
      Err(Unreached::Ours) => Err(Refusal::plain("Nothing presses this program's own windows.")),
      Err(Unreached::Nobody) => Err(Refusal::plain("No window that can be named takes a press there.")),
    }
  }

  // Whether the window a press at the place reaches fills its monitor.
  async fn filling(&self, at: [i32; 2]) -> bool {
    self.pressed_at(at).await.is_ok_and(|window| self.fills(&window))
  }

  // A watched screen's wheel is the real one over a window that fills its monitor, and elsewhere goes from
  // behind, to the window at its place.
  async fn watched_wheel(&self, controller: &str, input: &Input, at: [i32; 2]) -> Result<(), Refusal> {
    let Input::Wheel { dx, dy, .. } = *input else {
      return Ok(());
    };
    let none = || Refusal::plain("No window takes a wheel there.");
    let &hwnd = input::chain_at(at).first().ok_or_else(none)?;
    self.note_capped(controller, [dx, dy]);
    self.glide(controller, at, false).await;
    if self.filling(at).await {
      let _lent = borrow::Lent::new(input);
      hand::move_to(at);
      hand::wheel(&turns(dx, dy).0).await;
    } else if !self.posted(hwnd, at, &turns(dx, dy).0)? {
      self.engines.roll(controller, hwnd, at, [dx, dy]).await?;
    }
    Ok(())
  }

  pub(super) async fn hand(&self, controller: &str, input: &Input) -> Result<(), Refusal> {
    windows::refuse_on_secure_desktop()?;
    if matches!(input, Input::Release) {
      locked(&self.held).remove(controller);
      return Ok(());
    }
    // What was read before holds no longer, and which window it was of is not told here.
    if !locked(&self.held).contains_key(controller) {
      locked(&self.kept).clear();
      locked(&self.focus).remove(controller);
      locked(&self.pointed).remove(controller);
    }
    // The window in front may have set a hook of its own since the hold began.
    if !matches!(input, Input::Move { .. } | Input::Release) {
      borrow::rehook().await?;
    }
    if matches!(input, Input::Type { .. } | Input::Keys { .. }) {
      return self.keyboard(controller, input).await;
    }
    let at = input
      .spots()
      .into_iter()
      .map(|spot| match spot {
        Spot::Point { x, y } => Ok([*x, *y]),
        Spot::Control(_) | Spot::Named { .. } => {
          Err(Refusal::plain("A watched screen's places are named by x and y."))
        }
      })
      .collect::<Result<Vec<_>, _>>()?;
    let Some((&first, &last)) = at.first().zip(at.last()) else {
      return Ok(());
    };
    if matches!(input, Input::Wheel { .. }) {
      return self.watched_wheel(controller, input, first).await;
    }
    // An input from behind meanwhile takes the mouse's moves for no stray cursor.
    let _lent = borrow::Lent::new(input);
    match input {
      Input::Move { .. } => {
        self.glide(controller, first, false).await;
        hand::move_to(first);
      }
      Input::Click { button, count, .. } => {
        self.glide(controller, first, true).await;
        let filling = self.filling(first).await;
        hand::move_to(first);
        hand::click(*button, *count, filling).await;
      }
      Input::Drag { .. } => {
        self.glide(controller, first, true).await;
        hand::move_to(first);
        hand::paced().await;
        let _pressed = hand::Pressed::new(Button::Left);
        self.follow(controller, last);
        hand::trace(&at).await;
      }
      Input::Stroke { hold, .. } => {
        let held = locked(&self.held).remove(controller);
        // A stroke that goes on from a held one waits for nothing, so that the line runs on.
        let pressed = match held {
          Some(pressed) => pressed,
          None => {
            self.glide(controller, first, true).await;
            hand::move_to(first);
            hand::paced().await;
            hand::Pressed::new(Button::Left)
          }
        };
        // A held button is the next stroke's or a release's to lift, however this one ends.
        let _lifted = if *hold {
          locked(&self.held).insert(controller.to_owned(), pressed);
          None
        } else {
          Some(pressed)
        };
        self.follow(controller, last);
        hand::trace(&at).await;
      }
      Input::Wheel { .. } | Input::Release | Input::Type { .. } | Input::Keys { .. } => {}
    }
    Ok(())
  }

  // The controller's cursor and the panel make way for a mouse already on its way.
  fn follow(&self, controller: &str, at: [i32; 2]) {
    let key = controller.to_owned();
    self.screen.send(screen::Command::Glide {
      key,
      at,
      press: false,
      done: None,
    });
  }

  // Text and shortcuts go to the window in front.
  async fn keyboard(&self, controller: &str, keyed: &Input) -> Result<(), Refusal> {
    let none = || Refusal::plain("No window is in front to type into.");
    let open = input::target(&front()?.ok_or_else(none)?.id)?;
    // Dropped last, after the engine that types for it.
    let _lent = borrow::Lent::new(keyed);
    let direct = windows::fills(open.hwnd);
    let done = match keyed {
      Input::Type { text } => self.type_real(controller, &open, text, direct).await,
      Input::Keys { keys } => self.press_real(controller, &open, keys, direct).await,
      _ => Ok(()),
    };
    done.map_err(|not| match not {
      Unperformed::Refused(refusal) => refusal,
      Unperformed::NeedsRealInput => Refusal::plain("The real keyboard did not reach the window."),
    })
  }
}
