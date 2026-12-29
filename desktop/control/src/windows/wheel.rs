// A wheel turned without the person's mouse: posted to the innermost window at its place, or through the scroll
// positions UI Automation tells.

use std::thread::sleep;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
  CUIAutomation, IUIAutomation, IUIAutomationScrollPattern, ScrollAmount_NoAmount,
  ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement, TreeScope_Subtree,
  UIA_IsScrollPatternAvailablePropertyId, UIA_ScrollPatternId,
};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::WindowsAndMessaging::{
  CWP_SKIPDISABLED, CWP_SKIPINVISIBLE, CWP_SKIPTRANSPARENT, ChildWindowFromPointEx, PostMessageW,
  WHEEL_DELTA, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
};

use crate::input::Turn;
use crate::platform::Refusal;

/// The deepest visible child of the window that holds `at` of the screen, the window itself where none does;
/// whatever another program has over the point is not looked at.
pub fn innermost(hwnd: u64, [x, y]: [i32; 2]) -> u64 {
  let mut window = hwnd as usize as windows_sys::Win32::Foundation::HWND;
  loop {
    let mut point = windows_sys::Win32::Foundation::POINT { x, y };
    let child = unsafe {
      ScreenToClient(window, &mut point);
      ChildWindowFromPointEx(window, point, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT)
    };
    if child.is_null() || child == window {
      return window as usize as u64;
    }
    window = child;
  }
}

/// Post each notch of `turns` to the window as the system does a real wheel's, with `at` of the screen.
pub fn post(hwnd: u64, [x, y]: [i32; 2], turns: &[Turn]) -> Result<(), Refusal> {
  let window = hwnd as usize as windows_sys::Win32::Foundation::HWND;
  let place = (i32::from(y as i16) << 16 | i32::from(x as u16)) as isize;
  for turn in turns {
    // A wheel turned down counts backward, one turned right forward.
    let (message, sign) = match turn.horizontal {
      true => (WM_MOUSEHWHEEL, 1),
      false => (WM_MOUSEWHEEL, -1),
    };
    let delta = if turn.forward { sign } else { -sign } * WHEEL_DELTA as i32;
    let turned = usize::from(delta as i16 as u16) << 16;
    for _ in 0..turn.notches {
      if unsafe { PostMessageW(window, message, turned, place) } == 0 {
        let error = std::io::Error::last_os_error();
        return Err(Refusal::plain(format!("The window did not take the wheel: {error}.")));
      }
    }
  }
  Ok(())
}

/// The small steps of a scroll position that one notch of a wheel is.
const STEPS_A_NOTCH: u32 = 3;
/// How long a position that has not moved yet is watched: a browser scrolls on a later turn.
const MOVES_MOST: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(25);
/// The longest the steps of one wheel go on, well within the time an engine's call is given.
const STEPPING_MOST: Duration = Duration::from_secs(8);
/// How many steps run under one hold of the shield, and how long it is kept for the window to take them.
const SLICE: u32 = 15;
const SETTLES: Duration = Duration::from_millis(50);

/// Runs steps of a scroll while the window is kept from putting itself forward.
pub type Shield<'a> = &'a dyn Fn(&mut dyn FnMut());

/// Scroll the smallest part of the window at `at` that scrolls along each turn's axis: whether a position moved.
pub fn roll(hwnd: u64, at: [i32; 2], turns: &[Turn], shield: Shield) -> windows::core::Result<bool> {
  let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
  let until = Instant::now() + STEPPING_MOST;
  let mut moved = false;
  let mut failed = None;
  for turn in turns {
    let turned = part_at(&automation, hwnd, at, turn.horizontal)
      .and_then(|part| part.map_or(Ok(false), |part| step(&part, *turn, until, shield)));
    match turned {
      Ok(turned) => moved |= turned,
      Err(error) => failed = Some(error),
    }
  }
  // An axis that moved is told, whatever the other one met.
  match failed {
    Some(error) if !moved => Err(error),
    _ => Ok(moved),
  }
}

fn scrolls(part: &IUIAutomationScrollPattern, horizontal: bool) -> windows::core::Result<bool> {
  let scrolls = unsafe {
    match horizontal {
      true => part.CurrentHorizontallyScrollable(),
      false => part.CurrentVerticallyScrollable(),
    }
  };
  Ok(scrolls?.as_bool())
}

fn position(part: &IUIAutomationScrollPattern, horizontal: bool) -> windows::core::Result<f64> {
  unsafe {
    match horizontal {
      true => part.CurrentHorizontalScrollPercent(),
      false => part.CurrentVerticalScrollPercent(),
    }
  }
}

fn part_at(
  automation: &IUIAutomation,
  hwnd: u64,
  [x, y]: [i32; 2],
  horizontal: bool,
) -> windows::core::Result<Option<IUIAutomationScrollPattern>> {
  let found = unsafe {
    let window = automation.ElementFromHandle(HWND(hwnd as usize as *mut _))?;
    let scrolling =
      automation.CreatePropertyCondition(UIA_IsScrollPatternAvailablePropertyId, &VARIANT::from(true))?;
    window.FindAll(TreeScope_Subtree, &scrolling)?
  };
  let point = POINT { x, y };
  let mut smallest: Option<(i64, IUIAutomationScrollPattern)> = None;
  for index in 0..unsafe { found.Length()? } {
    // A part that went away since it was found is none to scroll.
    let read = || -> windows::core::Result<_> {
      unsafe {
        let element = found.GetElement(index)?;
        let rect = element.CurrentBoundingRectangle()?;
        let holds =
          (rect.left..rect.right).contains(&point.x) && (rect.top..rect.bottom).contains(&point.y);
        let pattern: IUIAutomationScrollPattern = element.GetCurrentPatternAs(UIA_ScrollPatternId)?;
        let area = i64::from(rect.right - rect.left) * i64::from(rect.bottom - rect.top);
        Ok((holds && scrolls(&pattern, horizontal)?).then_some((area, pattern)))
      }
    };
    if let Ok(Some((area, pattern))) = read()
      && smallest.as_ref().is_none_or(|(least, _)| area < *least)
    {
      smallest = Some((area, pattern));
    }
  }
  Ok(smallest.map(|(_, pattern)| pattern))
}

fn step(
  part: &IUIAutomationScrollPattern,
  turn: Turn,
  until: Instant,
  shield: Shield,
) -> windows::core::Result<bool> {
  let amount = if turn.forward { ScrollAmount_SmallIncrement } else { ScrollAmount_SmallDecrement };
  let (across, down) = match turn.horizontal {
    true => (amount, ScrollAmount_NoAmount),
    false => (ScrollAmount_NoAmount, amount),
  };
  let ended = |at: f64| if turn.forward { at >= 100.0 } else { at <= 0.0 };
  let from = position(part, turn.horizontal)?;
  if ended(from) {
    return Ok(false);
  }
  let mut left = turn.notches * STEPS_A_NOTCH;
  let (mut stepped, mut stopped) = (false, false);
  while left > 0 && !stopped && Instant::now() < until {
    let slice = left.min(SLICE);
    shield(&mut || {
      for _ in 0..slice {
        // A part that refuses a step or went away takes no more; where it stands tells what came of it.
        stopped = position(part, turn.horizontal).map_or(true, ended)
          || unsafe { part.Scroll(across, down) }.is_err();
        if stopped {
          break;
        }
        stepped = true;
      }
      sleep(SETTLES);
    });
    left -= slice;
  }
  let waited = Instant::now();
  loop {
    match position(part, turn.horizontal) {
      Ok(at) if at != from => return Ok(true),
      Ok(_) if stepped && waited.elapsed() < MOVES_MOST => sleep(POLL),
      Ok(_) => return Ok(false),
      // A part gone after a step is taken to have scrolled.
      Err(_) => return Ok(stepped),
    }
  }
}
