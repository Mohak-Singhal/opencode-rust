//! Compatibility shim for the old asynchronous Plan reminder listener.
//!
//! OpenCode 2.4.2 delivers Plan mode through `Agent.Info.instructions` and the synchronous
//! `core/agent` instruction source. The engine no longer installs this listener; keeping a no-op
//! symbol avoids breaking internal callers while preventing duplicate synthetic plan messages.

use std::sync::Arc;

use crate::app::App;

#[deprecated(note = "Plan instructions are synchronous through core/agent in OpenCode 2.4.2")]
pub fn spawn(_app: Arc<App>) {}
