//! The form body's scroll content: message, field prompt, choice list, and review rows.

use super::FormBody;
use super::render::View;
use crate::mini::blocker::{Block, ChoiceRow, chunk_rows, text_rows};
use crate::mini::cell::{Buffer, StyledChunk};
use crate::mini::form_shared::{form_display, form_visible_fields};
use crate::mini::text::WrapMode;
use crate::ui::form as uf;
use crate::util::locale::width as sw;
use serde_json::Value;

fn text_block(rows: Vec<Vec<StyledChunk>>) -> Block {
    Block {
        x: 0,
        rows,
        buf: None,
    }
}

impl FormBody {
    pub(super) fn content_blocks(&self, v: &View) -> Vec<Block> {
        let (t, f, cw) = (v.t, v.f, v.cw);
        let mut blocks: Vec<Block> = Vec::new();
        if let Some(m) = f
            .form
            .metadata
            .as_ref()
            .and_then(|m| m.get("message"))
            .and_then(|m| m.as_str())
        {
            blocks.push(text_block(text_rows(m, t.muted, cw, WrapMode::Word)));
        }
        if let Some(u) = &v.unsupported {
            blocks.push(text_block(text_rows(u, t.warning, cw, WrapMode::Word)));
            blocks.push(text_block(text_rows(
                "This request remains pending until you dismiss it.",
                t.muted,
                cw,
                WrapMode::Word,
            )));
        }
        if v.unsupported.is_none() {
            if let Some(field) = v.current.as_ref().filter(|c| uf::kind(c) == "external") {
                self.external_blocks(v, field, &mut blocks);
            } else if let Some(field) = v.current.as_ref().filter(|_| !v.confirm) {
                self.field_blocks(v, field, &mut blocks);
            }
            if v.confirm {
                blocks.push(text_block(self.review_rows(v)));
            }
        }
        if sw(&self.state.error) > v.width || self.state.error.contains('\n') {
            blocks.push(text_block(text_rows(
                &self.state.error,
                t.error,
                cw,
                WrapMode::Word,
            )));
        }
        blocks
    }

    /// An external field: its description, URL, and acknowledgement status.
    fn external_blocks(&self, v: &View, field: &Value, blocks: &mut Vec<Block>) {
        let (t, cw) = (v.t, v.cw);
        let key = uf::key(field);
        let desc = field
            .get("description")
            .and_then(|d| d.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| uf::label(field));
        blocks.push(text_block(text_rows(&desc, t.text, cw, WrapMode::Word)));
        blocks.push(text_block(text_rows(
            field
                .get("url")
                .and_then(|u| u.as_str())
                .unwrap_or_default(),
            t.link,
            cw,
            WrapMode::Word,
        )));
        let ack = self.state.answers.get(&key) == Some(&Value::Bool(true));
        let msg = if ack {
            "Acknowledged"
        } else if self.state.external_ready.contains(&key) {
            "Press enter to acknowledge completion"
        } else {
            "Press enter to open the URL"
        };
        blocks.push(text_block(text_rows(
            msg,
            if ack { t.selection } else { t.muted },
            cw,
            WrapMode::Word,
        )));
    }

    /// The current field's prompt and, for a choice field not being typed into, its options.
    fn field_blocks(&self, v: &View, field: &Value, blocks: &mut Vec<Block>) {
        let multiple = uf::kind(field) == "multiselect";
        let desc = field
            .get("description")
            .and_then(|d| d.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| uf::label(field));
        let label = format!(
            "{desc}{}{}",
            if field.get("required").and_then(|r| r.as_bool()) == Some(true) {
                " (required)"
            } else {
                ""
            },
            if multiple {
                " (select all that apply)"
            } else {
                ""
            }
        );
        blocks.push(text_block(text_rows(
            &label,
            v.t.text,
            v.cw,
            WrapMode::Word,
        )));
        if !uf::textual(field) && !self.state.editing {
            let items = self.choice_items(v, field, multiple);
            blocks.push(Block {
                x: 0,
                rows: vec![],
                buf: Some(choices_buffer(v, items)),
            });
        }
    }

    /// One row per option, plus the custom-answer row if the field allows it.
    fn choice_items(&self, v: &View, field: &Value, multiple: bool) -> Vec<ChoiceRow> {
        let (t, cw, mono) = (v.t, v.cw, v.mono);
        let key = uf::key(field);
        let value = self.state.answers.get(&key).cloned();
        // (ordinal, main rows, description rows, inline description, active)
        let mut items: Vec<ChoiceRow> = Vec::new();
        for (i, (val, label, description)) in uf::rows(field).iter().enumerate() {
            let active = self.state.selected == i;
            let picked = match &value {
                Some(Value::Array(a)) => a
                    .iter()
                    .any(|x| x.as_str() == Some(&crate::mini::util::js_string(val))),
                Some(x) => x == val,
                None => false,
            };
            let ordinal = if mono {
                format!("{}{}.", if active { ">" } else { " " }, i + 1)
            } else {
                format!("{}.", i + 1)
            };
            let fg = if active {
                t.formfield_focused_text
            } else {
                t.formfield_text
            };
            let mut main = vec![];
            if multiple {
                main.push(StyledChunk::plain(
                    format!("[{}] ", if picked { "x" } else { " " }),
                    if picked { t.selection } else { fg },
                ));
            }
            main.push(StyledChunk::plain(label.clone(), fg));
            if !multiple && picked {
                main.push(StyledChunk::plain(" *", t.selection));
            }
            let ow = sw(&ordinal) + 1;
            let avail = cw.saturating_sub(ow);
            let inline = description.as_ref().is_some_and(|d| {
                sw(&ordinal)
                    + 2
                    + sw(label)
                    + if multiple {
                        4
                    } else if picked {
                        2
                    } else {
                        0
                    }
                    + sw(d)
                    <= v.width
                        .saturating_sub(if v.compact { 0 } else { 5 })
                        .saturating_sub(if mono { 0 } else { 1 })
            });
            if inline {
                items.push((
                    ordinal,
                    chunk_rows(&main, avail, WrapMode::Word),
                    vec![],
                    Some(vec![StyledChunk::plain(
                        description
                            .clone()
                            .expect("inline implies description is Some"),
                        t.muted,
                    )]),
                    active,
                ));
            } else {
                let d = description
                    .as_ref()
                    .map(|d| text_rows(d, t.muted, avail, WrapMode::Word))
                    .unwrap_or_default();
                items.push((
                    ordinal,
                    chunk_rows(&main, avail, WrapMode::Word),
                    d,
                    None,
                    active,
                ));
            }
        }
        if uf::custom(field) {
            items.push(self.custom_item(v, uf::rows(field).len()));
        }
        items
    }

    /// The `Type your own answer` row after `n` options.
    fn custom_item(&self, v: &View, n: usize) -> ChoiceRow {
        let t = v.t;
        let active = self.state.selected == n;
        let fg = if active {
            t.formfield_focused_text
        } else {
            t.formfield_text
        };
        let ordinal = if v.mono {
            format!("{}{}.", if active { ">" } else { " " }, n + 1)
        } else {
            format!("{}.", n + 1)
        };
        let avail = v.cw.saturating_sub(sw(&ordinal) + 1);
        (
            ordinal,
            text_rows("Type your own answer", fg, avail, WrapMode::Word),
            vec![],
            None,
            active,
        )
    }

    /// The review screen: each visible field's label and answer.
    fn review_rows(&self, v: &View) -> Vec<Vec<StyledChunk>> {
        let mut rows = Vec::new();
        for field in form_visible_fields(&v.f.form, &self.state) {
            let key = uf::key(field);
            let val = if uf::kind(field) == "external" {
                if self.state.answers.get(&key) == Some(&Value::Bool(true)) {
                    "acknowledged".to_string()
                } else {
                    "required".into()
                }
            } else {
                let d = form_display(field, self.state.answers.get(&key));
                if d.is_empty() {
                    "(not answered)".into()
                } else {
                    d
                }
            };
            rows.extend(text_rows(
                &format!("{}: {val}", uf::label(field)),
                v.t.muted,
                v.cw,
                WrapMode::Word,
            ));
        }
        rows
    }
}

/// Draw the choice rows into their own buffer, highlighting the active one.
fn choices_buffer(v: &View, items: Vec<ChoiceRow>) -> Buffer {
    let (t, cw) = (v.t, v.cw);
    let total: usize = items.iter().map(|it| it.1.len() + it.2.len()).sum();
    let mut opt = Buffer::new(cw.max(1) as u16, total.max(1) as u16);
    let mut r = 0;
    for (ordinal, main, desc, inline, active) in items {
        let fg = if active {
            t.formfield_focused_text
        } else {
            t.formfield_text
        };
        let h = main.len() + desc.len();
        if active {
            opt.fill_rect(0, r as i32, cw as i32, h as i32, t.formfield_focused_bg);
        }
        let ow = sw(&ordinal) + 1;
        opt.draw_chunks(0, r as i32, &[StyledChunk::plain(ordinal, fg)], ow);
        for (k, line) in main.iter().enumerate() {
            opt.draw_chunks(ow as i32, (r + k) as i32, line, cw.saturating_sub(ow));
        }
        if let Some(d) = inline {
            let mw: usize = main
                .first()
                .map(|l| l.iter().map(|c| sw(&c.text)).sum())
                .unwrap_or(0);
            opt.draw_chunks(
                (ow + mw + 1) as i32,
                r as i32,
                &d,
                cw.saturating_sub(ow + mw + 1),
            );
        }
        for (k, line) in desc.iter().enumerate() {
            opt.draw_chunks(
                ow as i32,
                (r + main.len() + k) as i32,
                line,
                cw.saturating_sub(ow),
            );
        }
        r += h;
    }
    opt
}
