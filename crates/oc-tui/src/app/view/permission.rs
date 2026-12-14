//! Permission prompt lines.

use super::{pad, s};
use crate::api::types::{Content, PermissionRequest};
use crate::app::App;
use crate::theme::Theme;
use crate::ui::text::{SLine, Seg, Wrap, fg_bg, wrap};
use crate::ui::{form as F, transcript};
use ratatui::style::Style;

impl App {
    /// The request's metadata with the input of its source tool call (`source` in `permission.tsx`: the call's part,
    /// once it is no longer streaming) under `input` when the metadata has none, so a shell ask shows `$ <command>`.
    fn permission_metadata(&self, req: &PermissionRequest) -> Option<serde_json::Value> {
        let input = req.source.as_ref().and_then(|src| {
            let (mid, tid) = (src.get("messageID")?.as_str()?, src.get("id")?.as_str()?);
            let message = self
                .store
                .messages
                .get(&req.session_id)?
                .iter()
                .find(|m| m.id == mid && m.kind == "assistant")?;
            message.content.iter().find_map(|c| match c {
                Content::Tool(t)
                    if t.id == tid
                        && t.state.status != "streaming"
                        && t.state.input.is_object() =>
                {
                    Some(t.state.input.clone())
                }
                _ => None,
            })
        });
        let mut metadata = req.metadata.clone();
        if let Some(input) = input
            && let serde_json::Value::Object(m) =
                metadata.get_or_insert_with(|| serde_json::json!({}))
        {
            m.entry("input").or_insert(input);
        }
        metadata
    }

    pub(in crate::app) fn permission_lines(
        &self,
        t: &Theme,
        width: usize,
        req: &PermissionRequest,
    ) -> Vec<SLine> {
        let ui = self
            .permission_ui
            .clone()
            .filter(|u| u.id == req.id)
            .unwrap_or_default();
        let bg = t.background.raised.base;
        let bar_c = if ui.rejecting {
            t.text.feedback.error.base
        } else {
            t.background.action.primary.focused
        };
        let bar = Seg::new("┃", Style::default().fg(bar_c.tui()).bg(bg.tui()));
        let inner = width.saturating_sub(5).max(1);
        let mut body: Vec<SLine> = Vec::new();
        let fmt = |p: &str| transcript::format_path(p, Some(&self.location_dir()));
        let metadata = self.permission_metadata(req);
        let (icon, title, lines, diff) =
            F::permission_presentation(&req.action, &req.resources, metadata.as_ref(), &fmt);
        // The header sits in a box with its own 1-cell padding, one column right of the bar's padding.
        if ui.rejecting {
            body.push(SLine::new(vec![
                pad(1),
                s("△", t.text.feedback.error.base),
                s(" Reject permission", t.text.base),
            ]));
            body.push(SLine::blank());
            body.push(SLine::new(vec![
                pad(1),
                s("Tell OpenCode what to do differently", t.text.muted),
            ]));
        } else {
            body.push(SLine::new(vec![
                pad(1),
                s("△", t.text.feedback.warning.base),
                s(" Permission required", t.text.base),
            ]));
            if req.action != "shell" {
                body.push(SLine::new(vec![
                    pad(3),
                    s(format!("{icon} "), t.text.muted),
                    s(title, t.text.base),
                ]));
            }
        }
        let options: Vec<&str> = if req.save.as_ref().is_some_and(|s| !s.is_empty()) {
            vec!["once", "always", "reject"]
        } else {
            vec!["once", "reject"]
        };
        if !ui.rejecting {
            body.push(SLine::blank());
            let selected = options.get(ui.selected).copied().unwrap_or("once");
            if selected == "always" {
                for (i, l) in F::always_lines(&req.action, req.save.as_deref().unwrap_or(&[]))
                    .into_iter()
                    .enumerate()
                {
                    body.extend(
                        wrap(
                            &[s(l, if i == 0 { t.text.muted } else { t.text.base })],
                            inner,
                            Wrap::Word,
                        )
                        .into_iter()
                        .map(|x| SLine::new(x).prefixed(&[pad(1)])),
                    );
                }
            } else if let Some(d) = diff {
                let o = crate::ui::diff::DiffOpts {
                    theme: t,
                    syntax: &self.syntax,
                    filetype: &crate::ui::highlight::filetype(
                        req.resources.first().map(|s| s.as_str()),
                    ),
                    split: match self.config.diffs_view() {
                        "split" => true,
                        "unified" => false,
                        _ => self.size.0 > 120,
                    },
                    wrap: true,
                };
                let max = if ui.expanded { 200 } else { 8 };
                body.extend(
                    crate::ui::diff::render(&crate::ui::diff::parse(&d), inner, &o)
                        .into_iter()
                        .take(max),
                );
            } else if req.action == "edit" {
                body.push(SLine::new(vec![
                    pad(1),
                    s("No diff provided", t.text.muted),
                ]));
            } else {
                let base_lines =
                    matches!(req.action.as_str(), "bash" | "shell" | "task" | "subagent");
                for l in lines {
                    body.extend(
                        wrap(
                            &[s(
                                l,
                                if base_lines {
                                    t.text.base
                                } else {
                                    t.text.muted
                                },
                            )],
                            inner,
                            Wrap::Word,
                        )
                        .into_iter()
                        .map(|x| SLine::new(x).prefixed(&[pad(1)])),
                    );
                }
            }
        }
        let max_body = if ui.expanded {
            1000
        } else {
            15usize.saturating_sub(5)
        };
        let mut out: Vec<SLine> = vec![SLine::new(vec![bar.clone()]).with_bg(Some(bg.tui()))];
        for l in body.into_iter().take(max_body) {
            out.push(l.prefixed(&[bar.clone(), pad(1)]).with_bg(Some(bg.tui())));
        }
        out.push(SLine::new(vec![bar.clone()]).with_bg(Some(bg.tui())));
        // Footer band.
        let band = t.dec(bg);
        let mut left: Vec<Seg> = Vec::new();
        let mut right: Vec<Seg> = Vec::new();
        if ui.rejecting {
            let text = if ui.reject_text.is_empty() {
                String::new()
            } else {
                ui.reject_text.clone()
            };
            left.push(s(text, t.text.base));
            right.push(s("enter", t.text.base));
            right.push(s(" confirm", t.text.muted));
            right.push(pad(2));
            right.push(s("esc", t.text.base));
            right.push(s(" cancel", t.text.muted));
        } else {
            for (i, o) in options.iter().enumerate() {
                let label = match *o {
                    "once" => "Allow once",
                    "always" => "Always allow",
                    _ => "Reject",
                };
                // The choices sit one cell apart (`gap={1}`).
                if i > 0 {
                    left.push(pad(1));
                }
                if i == ui.selected {
                    left.push(Seg::new(
                        format!(" {label} "),
                        fg_bg(
                            t.text.action.primary.focused,
                            t.background.action.primary.focused,
                        ),
                    ));
                } else {
                    left.push(s(format!(" {label} "), t.text.action.primary.base));
                }
            }
            let fk = self.keybinds.shortcut("permission.prompt.fullscreen");
            right.push(s(fk, t.text.base));
            right.push(s(
                if ui.expanded {
                    " minimize"
                } else {
                    " fullscreen"
                },
                t.text.muted,
            ));
            if options.len() > 1 {
                right.push(pad(2));
                right.push(s("⇆", t.text.base));
                right.push(s(" select", t.text.muted));
            }
            right.push(pad(2));
            right.push(s("enter", t.text.base));
            right.push(s(" confirm", t.text.muted));
        }
        let lw: usize = left.iter().map(|x| x.width()).sum();
        let rw: usize = right.iter().map(|x| x.width()).sum();
        let band_line = |segs: Vec<Seg>| {
            SLine::new(segs)
                .prefixed(&[bar.clone(), pad(2)])
                .with_bg(Some(band.tui()))
        };
        out.push(SLine::new(vec![bar.clone()]).with_bg(Some(band.tui())));
        if self.size.0 < 80 {
            out.push(band_line(left));
            out.push(band_line(right));
        } else {
            let mut segs = left;
            segs.push(pad(width.saturating_sub(3 + 3 + lw + rw)));
            segs.extend(right);
            out.push(band_line(segs));
        }
        out.push(SLine::new(vec![bar]).with_bg(Some(band.tui())));
        out
    }
}
