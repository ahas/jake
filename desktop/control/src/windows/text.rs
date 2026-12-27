// Text and shortcuts: into a browser's page over its debugging protocol where the person has that on, else to
// the window itself.

use serde_json::{Value, json};

use super::{Windows, windows};
use crate::input::{Failure, unperformed};
use crate::platform::{Refusal, Unperformed};
use crate::text::{chord, page_events, pieces};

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
    let tab = self.tab(controller, open).await.map_err(Unperformed::Refused)?;
    for (at, piece) in pieces(text).into_iter().enumerate() {
      if let Some(tab) = &tab {
        let params = json!({ "text": piece });
        let sent = self.browsers.send(&self.engines, tab, "Input.insertText", params).await;
        sent.map_err(Unperformed::Refused)?;
        continue;
      }
      let args = json!({ "text": piece });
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

  pub(super) async fn press(
    &self,
    controller: &str,
    open: &windows::Open,
    keys: &[String],
  ) -> Result<(), Unperformed> {
    let chord = chord(keys).map_err(Unperformed::Refused)?;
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
      let args = json!({ "text": piece });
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
    let args = json!({ "key": chord.key, "modifiers": chord.modifiers });
    self.call(controller, open, "press_key", "foreground", args).await.map_err(unperformed)
  }
}
