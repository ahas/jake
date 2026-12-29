// A control pressed by its own action through UI Automation. The driver is not asked for it: where the action
// fails it goes on to press with a pen, which drags the person's cursor along.

use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
  CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
  IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
  TreeScope_Subtree, UIA_ExpandCollapsePatternId, UIA_InvokePatternId,
  UIA_IsExpandCollapsePatternAvailablePropertyId, UIA_IsInvokePatternAvailablePropertyId,
  UIA_IsSelectionItemPatternAvailablePropertyId, UIA_IsTogglePatternAvailablePropertyId,
  UIA_SelectionItemPatternId, UIA_TabItemControlTypeId, UIA_TogglePatternId,
};

use crate::wire::Rect;

/// How long a control is waited for; one that opens a dialog answers only once that is closed.
const ANSWER_MOST: Duration = Duration::from_secs(5);

/// Press the control of the window that stands in `at` of the screen: false where none with an action does.
pub fn press(hwnd: u64, at: Rect) -> Result<bool, String> {
  let (done, answer) = channel();
  // Left to itself where the control does not answer, so the engine takes its next order.
  std::thread::spawn(move || {
    let _ = done.send(pressed(hwnd, at).map_err(|error| error.to_string()));
  });
  match answer.recv_timeout(ANSWER_MOST) {
    Ok(pressed) => pressed.map_err(|why| format!("The control did not take the press: {why}.")),
    Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
      Err("The control has not answered the press: look before doing anything more.".to_owned())
    }
  }
}

fn pressed(hwnd: u64, at: Rect) -> windows::core::Result<bool> {
  let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
  let found = unsafe {
    let window = automation.ElementFromHandle(HWND(hwnd as usize as *mut _))?;
    let has = |property| automation.CreatePropertyCondition(property, &VARIANT::from(true));
    let invoked_or_toggled = automation.CreateOrCondition(
      &has(UIA_IsInvokePatternAvailablePropertyId)?,
      &has(UIA_IsTogglePatternAvailablePropertyId)?,
    )?;
    let selected_or_expanded = automation.CreateOrCondition(
      &has(UIA_IsSelectionItemPatternAvailablePropertyId)?,
      &has(UIA_IsExpandCollapsePatternAvailablePropertyId)?,
    )?;
    let acting = automation.CreateOrCondition(&invoked_or_toggled, &selected_or_expanded)?;
    window.FindAll(TreeScope_Subtree, &acting)?
  };
  for index in 0..unsafe { found.Length()? } {
    // One that went away since it was found is not the one.
    let read = || -> windows::core::Result<(IUIAutomationElement, RECT)> {
      unsafe {
        let element = found.GetElement(index)?;
        let rect = element.CurrentBoundingRectangle()?;
        Ok((element, rect))
      }
    };
    if let Ok((element, rect)) = read()
      && stands_in(rect, at)
    {
      act(&element)?;
      return Ok(true);
    }
  }
  Ok(false)
}

// The read rounds each side on its own, so a pixel either way is the same place.
fn stands_in(rect: RECT, [left, top, width, height]: Rect) -> bool {
  [
    (rect.left, left),
    (rect.top, top),
    (rect.right, left + width),
    (rect.bottom, top + height),
  ]
  .into_iter()
  .all(|(one, other)| (one - other).abs() <= 1)
}

// The first action the control has, and no other after it: one that failed may still have been taken. A tab
// is selected, since its invoke is not its click.
fn act(element: &IUIAutomationElement) -> windows::core::Result<()> {
  unsafe {
    let invoke = || element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId);
    let toggle = || element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId);
    let select =
      || element.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId);
    if element.CurrentControlType()? == UIA_TabItemControlTypeId
      && let Ok(tab) = select()
    {
      return tab.Select();
    }
    if let Ok(button) = invoke() {
      return button.Invoke();
    }
    if let Ok(check) = toggle() {
      return check.Toggle();
    }
    if let Ok(choice) = select() {
      return choice.Select();
    }
    element
      .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)?
      .Expand()
  }
}
