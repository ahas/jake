// Text and shortcuts: into a browser's page over its debugging protocol where the person has that on, else to
// the window itself.

use serde_json::{Value, json};

use super::{JUDGE, Windows, hand, input, locked, windows};
use crate::controls::empty_field;
use crate::input::{Failure, unperformed};
use crate::open::is_browser;
use crate::platform::{Refusal, Unperformed};
use crate::text::{chord, key, page_events, pieces};
use crate::wire::Code;

impl Windows {
  async fn call(
    &self,
    controller: &str,
    open: &windows::Open,
    tool: &str,
    mode: &str,
    mut args: Value,
  ) -> Result<(), Failure> {
    args["pid"] = json!(open.pid);
    args["window_id"] = json!(open.hwnd);
    args["delivery_mode"] = json!(mode);
    self.engines.call(controller, tool, args, None).await?;
    Ok(())
  }

  pub(super) async fn enter(
    &self,
    controller: &str,
    open: &windows::Open,
    text: &str,
  ) -> Result<(), Unperformed> {
    if self.set_field(controller, open, text).await.map_err(Unperformed::Refused)? {
      return Ok(());
    }
    let tab = self.tab(controller, open).await.map_err(Unperformed::Refused)?;
    for (at, piece) in pieces(text).into_iter().enumerate() {
      if let Some(tab) = &tab {
        let params = json!({ "text": piece });
        let sent = self.browsers.send(&self.engines, tab, "Input.insertText", params).await;
        sent.map_err(Unperformed::Refused)?;
        continue;
      }
      let mut args = json!({ "text": piece, "literal": true });
      // WPF takes text only into an element named.
      if windows::class(open.hwnd).starts_with("HwndWrapper[")
        && let Some((window, _, token)) = locked(&self.focus).get(controller).cloned()
        && window == open.window.id
      {
        args["element_token"] = json!(token);
      }
      if let Err(failure) = self.call(controller, open, "type_text", "background", args).await {
        return Err(match unperformed(failure) {
          // The real keyboard would type again what is already in.
          Unperformed::NeedsRealInput if at > 0 => {
            Unperformed::Refused(Refusal::plain("The window stopped taking text part way through."))
          }
          other => other,
        });
      }
    }
    Ok(())
  }

  // A browser behind other windows drops typed text, and may still take a value set through UI Automation: the
  // field the controller clicked is tried that way first. Whether it took is read off the field's picture, since
  // a browser reads a value back that its page never saw. A value that does not show is taken out again before
  // the text goes another way, which would else enter it twice.
  async fn set_field(&self, controller: &str, open: &windows::Open, text: &str) -> Result<bool, Refusal> {
    if !is_browser(&open.window.program) {
      return Ok(false);
    }
    let Some((window, at)) = locked(&self.pointed).get(controller).cloned() else {
      return Ok(false);
    };
    if window != open.window.id {
      return Ok(false);
    }
    let Ok((generation, state)) = self.state(JUDGE, &window).await else {
      return Ok(false);
    };
    let [left, top, ..] = windows::bounds(open.hwnd);
    let Some(field) = empty_field(&state, [left, top], at) else {
      return Ok(false);
    };
    let Ok(feed) = self.feed(&window, open.hwnd).await else {
      return Ok(false);
    };
    let Some(before) = feed.current() else {
      return Ok(false);
    };
    let args = |value: String| {
      json!({
        "pid": open.pid,
        "window_id": open.hwnd,
        "element_token": field.token,
        "value": value,
        "delivery_mode": "background",
      })
    };
    let value = args(pieces(text).concat());
    if self.engines.call(JUDGE, "set_value", value, Some(generation)).await.is_err() {
      return Ok(false);
    }
    if feed.filled(&before, field.rect).await {
      return Ok(true);
    }
    let empty = args(String::new());
    if self.engines.call(JUDGE, "set_value", empty, Some(generation)).await.is_err() {
      let message = "The text may be in the field already: look before typing again.";
      return Err(Refusal::plain(message));
    }
    Ok(false)
  }

  pub(super) async fn press(
    &self,
    controller: &str,
    open: &windows::Open,
    keys: &[String],
  ) -> Result<(), Unperformed> {
    let chord = chord(keys).map_err(Unperformed::Refused)?;
    // The engine knows no name of the number pad's.
    if key(&chord.key).is_some_and(|key| key.numpad) {
      return Err(Unperformed::NeedsRealInput);
    }
    if let Some(events) = page_events(&chord)
      && let Some(tab) = self.tab(controller, open).await.map_err(Unperformed::Refused)?
    {
      for event in events {
        let sent = self.browsers.send(&self.engines, &tab, "Input.dispatchKeyEvent", event).await;
        sent.map_err(Unperformed::Refused)?;
      }
      return Ok(());
    }
    let args = json!({ "key": chord.key, "modifiers": chord.modifiers });
    self.call(controller, open, "press_key", "background", args).await.map_err(unperformed)
  }

  pub(super) async fn type_real(
    &self,
    controller: &str,
    open: &windows::Open,
    text: &str,
  ) -> Result<(), Unperformed> {
    for piece in pieces(text) {
      let args = json!({ "text": piece, "literal": true });
      self
        .call(controller, open, "type_text", "foreground", args)
        .await
        .map_err(unperformed)?;
    }
    Ok(())
  }

  pub(super) async fn press_real(
    &self,
    controller: &str,
    open: &windows::Open,
    keys: &[String],
  ) -> Result<(), Unperformed> {
    let chord = chord(keys).map_err(Unperformed::Refused)?;
    // A character's key that the keyboard's layout settles is left to the engine.
    if let Some(main) = key(&chord.key)
      && (main.numpad || windows::fills(open.hwnd))
    {
      if !input::in_front(open.hwnd) {
        let message = "The window is not in front, so no key was pressed.";
        return Err(Unperformed::Refused(Refusal::coded(Code::Covered, message)));
      }
      let held = chord.modifiers.iter().filter_map(|name| key(name));
      hand::press(&held.chain([main]).collect::<Vec<_>>()).await;
      return Ok(());
    }
    let args = json!({ "key": chord.key, "modifiers": chord.modifiers });
    self.call(controller, open, "press_key", "foreground", args).await.map_err(unperformed)
  }
}
