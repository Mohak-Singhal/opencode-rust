//! The sidebar's getting-started card.

use super::{ONBOARDING, has_connected_provider};
use crate::app::App;
use crate::ui::text::{SLine, Seg, Wrap, fg, seg, wrap};
use serde_json::json;

impl App {
    /// `SidebarOnboarding`: shown while nothing is connected (and not dismissed) on tall terminals.
    pub fn onboarding_visible(&self) -> bool {
        if self.size.1 < 22 {
            return false;
        }
        // Every list has loaded (`integration`, `provider`, `model`).
        let Some(loc) = self.loc() else { return false };
        let (Some(list), Some(providers), Some(models)) =
            (&loc.integrations, &loc.providers, &loc.models)
        else {
            return false;
        };
        let dismissed = self
            .keyed
            .get(ONBOARDING)
            .and_then(|v| v.get("dismissed").and_then(|d| d.as_bool()))
            == Some(true);
        !dismissed && !has_connected_provider(list, providers, models)
    }

    /// The card's rows for a sidebar content width of `w`: a raised band (padding 1/2) with the
    /// `⬖` mark, the bold title and its `✕`, two muted notes and "Connect provider  /connect".
    pub fn onboarding_lines(&self, w: usize) -> Vec<SLine> {
        use crate::ui::text::bold;
        let t = self.theme();
        let bg = t.background.raised.high.tui();
        let inner = w.saturating_sub(4);
        let text_w = inner.saturating_sub(2).max(1);
        let pad = |n: usize| Seg::new(" ".repeat(n), ratatui::style::Style::default());
        let row = |segs: Vec<Seg>, first: bool| {
            let mut v = vec![
                pad(2),
                if first {
                    seg("⬖", fg(t.text.base))
                } else {
                    pad(1)
                },
                pad(1),
            ];
            v.extend(segs);
            SLine::new(v).with_bg(Some(bg))
        };
        let mut out = vec![SLine::blank().with_bg(Some(bg))];
        let title = "Getting started";
        let gap = text_w.saturating_sub(title.len() + 1);
        out.push(
            row(
                vec![
                    Seg::new(title, bold(fg(t.text.base))),
                    pad(gap),
                    seg("✕", fg(t.text.muted)),
                ],
                true,
            )
            .on_click(Some(crate::ui::text::Click::Custom(
                "onboarding:dismiss".into(),
            ))),
        );
        out.push(row(vec![], false));
        for note in [
            "OpenCode includes free models so you can start immediately.",
            "Connect from 75+ providers to use other models, including Claude, GPT, Gemini etc",
        ] {
            for l in wrap(&[seg(note, fg(t.text.muted))], text_w, Wrap::Word) {
                out.push(row(l, false));
            }
            out.push(row(vec![], false));
        }
        let label = "Connect provider";
        let gap = text_w.saturating_sub(label.len() + "/connect".len());
        out.push(
            row(
                vec![
                    seg(label, fg(t.text.base)),
                    pad(gap),
                    seg("/connect", fg(t.text.muted)),
                ],
                false,
            )
            .on_click(Some(crate::ui::text::Click::Custom(
                "onboarding:connect".into(),
            ))),
        );
        out.push(SLine::blank().with_bg(Some(bg)));
        out
    }

    pub fn onboarding_click(&mut self, what: &str) {
        match what {
            "dismiss" => {
                self.keyed.update(ONBOARDING, |v| {
                    if !v.is_object() {
                        *v = json!({});
                    }
                    v["dismissed"] = json!(true);
                });
            }
            _ => {
                self.run_command("provider.connect", None);
            }
        }
        self.dirty = true;
    }
}
