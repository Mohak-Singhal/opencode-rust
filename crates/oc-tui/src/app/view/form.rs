//! Form prompt lines.

use super::{pad, s};
use crate::app::App;
use crate::theme::Theme;
use crate::ui::form as F;
use crate::ui::text::{SLine, Seg, Wrap, bold, fg, wrap};
use crate::util::locale::{self, width as sw};
use ratatui::style::Style;

impl App {
    pub(in crate::app) fn form_lines(&self, t: &Theme, width: usize) -> Vec<SLine> {
        let Some((form, _)) = self.active_form() else {
            return vec![];
        };
        let ui = self
            .form_ui
            .clone()
            .filter(|u| u.id == form.id)
            .unwrap_or_else(|| super::super::FormUi {
                id: form.id.clone(),
                answers: F::initial(&form.fields),
                ..Default::default()
            });
        let fields = F::visible(&form.fields, &ui.answers);
        let single = fields.len() == 1
            && (F::kind(&fields[0]) == "boolean"
                || (F::kind(&fields[0]) == "string" && F::options(&fields[0]).is_some()));
        let tabs = if single { 1 } else { fields.len() + 1 };
        let tab = ui.tab.min(tabs - 1);
        let bg = t.background.raised.base;
        let bar = Seg::new(
            "┃",
            Style::default()
                .fg(t.background.action.primary.focused.tui())
                .bg(bg.tui()),
        );
        let inner = width.saturating_sub(5).max(1);
        let mut body: Vec<SLine> = Vec::new();
        body.push(SLine::new(vec![s(form.title.clone(), t.text.muted)]));
        if let Some(m) = form
            .metadata
            .as_ref()
            .and_then(|m| m.get("message"))
            .and_then(|m| m.as_str())
        {
            body.extend(
                wrap(&[s(m, t.text.base)], inner, Wrap::Word)
                    .into_iter()
                    .map(SLine::new),
            );
        }
        if !single {
            let strip: usize = fields
                .iter()
                .map(|f| sw(&F::label(f)).min(24) + 3)
                .sum::<usize>()
                + 6
                + 3;
            if strip <= (self.size.0 as usize).saturating_sub(8) {
                let mut segs = Vec::new();
                for (i, f) in fields.iter().enumerate() {
                    let l = locale::truncate_width(&F::label(f), 24);
                    let st = if i == tab {
                        bold(fg(t.text.base))
                    } else {
                        fg(t.text.muted)
                    };
                    segs.push(Seg::new(l, st));
                    segs.push(pad(2));
                }
                segs.push(Seg::new(
                    "Submit",
                    if tab == fields.len() {
                        bold(fg(t.text.base))
                    } else {
                        fg(t.text.muted)
                    },
                ));
                body.push(SLine::new(segs));
            } else {
                let answered = fields
                    .iter()
                    .filter(|f| ui.answers.contains_key(&F::key(f)))
                    .count();
                let label = if tab == fields.len() {
                    "Review".to_string()
                } else {
                    format!("Field {} of {}", tab + 1, fields.len())
                };
                body.push(SLine::new(vec![s(
                    format!("{label} · {answered}/{} completed", fields.len()),
                    t.text.muted,
                )]));
            }
        }
        body.push(SLine::blank());
        let mut action = "confirm";
        match fields.get(tab) {
            None => {
                action = "submit";
                for f in &fields {
                    let k = F::key(f);
                    let (text, c) = if F::kind(f) == "external" {
                        if ui.acknowledged.contains(&k) {
                            ("Acknowledged".to_string(), t.text.base)
                        } else {
                            (
                                "(acknowledgement required)".to_string(),
                                t.text.feedback.error.base,
                            )
                        }
                    } else {
                        let v = ui.answers.get(&k);
                        match F::validate(f, v) {
                            Some(e) => (
                                if v.is_none() { "(required)".into() } else { e },
                                t.text.feedback.error.base,
                            ),
                            None => match v {
                                Some(v) => (F::display(f, Some(v), "(none)"), t.text.base),
                                None => ("(not answered)".to_string(), t.text.muted),
                            },
                        }
                    };
                    body.push(SLine::new(vec![
                        s(
                            format!("{}:", locale::truncate(&F::label(f), 40)),
                            t.text.muted,
                        ),
                        pad(1),
                        s(text, c),
                    ]));
                }
            }
            Some(f) => {
                let prompt = f
                    .get("description")
                    .and_then(|d| d.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| F::label(f));
                body.extend(
                    wrap(&[s(prompt, t.text.base)], inner, Wrap::Word)
                        .into_iter()
                        .map(SLine::new),
                );
                if F::kind(f) == "external" {
                    let url = f.get("url").and_then(|u| u.as_str()).unwrap_or("");
                    body.push(SLine::new(vec![s(url, t.text.action.primary.base)]));
                    let ack = ui.acknowledged.contains(&F::key(f));
                    body.push(SLine::new(vec![if ack {
                        s("✓ Acknowledged", t.text.feedback.success.base)
                    } else {
                        s(
                            "Open or copy the URL, complete the external action, then confirm.",
                            t.text.muted,
                        )
                    }]));
                    action = if ack { "continue" } else { "open link" };
                } else if F::textual(f) {
                    let text = if ui.text.is_empty() {
                        s(F::placeholder(f), t.text.muted)
                    } else {
                        s(ui.text.clone(), t.text.formfield.focused)
                    };
                    body.push(SLine::new(vec![pad(1), text]));
                } else {
                    let multi = F::kind(f) == "multiselect";
                    let value = ui.answers.get(&F::key(f));
                    let rows = F::rows(f);
                    for (i, (v, label, desc)) in rows.iter().enumerate() {
                        let active = i == ui.row;
                        let picked = if multi {
                            value
                                .and_then(|x| x.as_array())
                                .is_some_and(|a| a.contains(v))
                        } else {
                            value == Some(v)
                        };
                        let mut segs = vec![s(
                            format!("{}. ", i + 1),
                            if active {
                                t.text.formfield.focused
                            } else {
                                t.text.muted
                            },
                        )];
                        if multi {
                            segs.push(s(
                                if picked { "[✓] " } else { "[ ] " },
                                if active {
                                    t.text.formfield.focused
                                } else if picked {
                                    t.text.formfield.selected
                                } else {
                                    t.text.muted
                                },
                            ));
                        }
                        segs.push(s(
                            label.clone(),
                            if active {
                                t.text.formfield.focused
                            } else {
                                t.text.formfield.base
                            },
                        ));
                        if !multi && picked {
                            segs.push(s(" ✓", t.text.formfield.selected));
                        }
                        body.push(SLine::new(segs));
                        if let Some(d) = desc {
                            body.push(SLine::new(vec![
                                pad(if multi { 7 } else { 3 }),
                                s(d.clone(), t.text.muted),
                            ]));
                        }
                    }
                    if F::custom(f) {
                        let i = rows.len();
                        let text = if ui.editing || !ui.text.is_empty() {
                            ui.text.clone()
                        } else {
                            "Type your own answer".into()
                        };
                        let active = i == ui.row;
                        body.push(SLine::new(vec![
                            s(
                                format!("{}. ", i + 1),
                                if active {
                                    t.text.formfield.focused
                                } else {
                                    t.text.muted
                                },
                            ),
                            s(
                                text,
                                if ui.editing {
                                    t.text.formfield.focused
                                } else {
                                    t.text.muted
                                },
                            ),
                        ]));
                    }
                    action = if multi {
                        if ui.row >= rows.len() {
                            "edit"
                        } else {
                            "toggle"
                        }
                    } else {
                        "confirm"
                    };
                }
            }
        }
        if single {
            action = "submit";
        }
        let mut out: Vec<SLine> = vec![SLine::new(vec![bar.clone()]).with_bg(Some(bg.tui()))];
        for l in body {
            out.push(l.prefixed(&[bar.clone(), pad(1)]).with_bg(Some(bg.tui())));
        }
        out.push(SLine::new(vec![bar.clone()]).with_bg(Some(bg.tui())));
        let mut hints: Vec<Seg> = Vec::new();
        let mut hint = |k: &str, label: &str| {
            if !hints.is_empty() {
                hints.push(pad(2));
            }
            hints.push(s(k.to_string(), t.text.base));
            hints.push(s(format!(" {label}"), t.text.muted));
        };
        if !single {
            hint("⇆", "tab");
        }
        if fields
            .get(tab)
            .is_some_and(|f| !F::textual(f) && F::kind(f) != "external")
            && !ui.editing
        {
            hint("↑↓", "select");
        }
        hint("enter", action);
        if fields.get(tab).is_some_and(|f| F::kind(f) == "external") {
            hint("c", "copy");
        }
        hint("esc", if ui.editing { "close" } else { "dismiss" });
        let mut segs = hints;
        if let Some(e) = &ui.error {
            let used: usize = segs.iter().map(|x| x.width()).sum();
            segs.push(pad(width.saturating_sub(used + sw(e) + 6)));
            segs.push(s(e.clone(), t.text.feedback.error.base));
        }
        out.push(
            SLine::new(segs)
                .prefixed(&[bar.clone(), pad(1)])
                .with_bg(Some(bg.tui())),
        );
        out.push(SLine::new(vec![bar]).with_bg(Some(bg.tui())));
        out
    }
}
