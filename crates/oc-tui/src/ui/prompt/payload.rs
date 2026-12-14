//! Conversion between the editor and prompt info or API parts.

use super::{Chip, ChipKind, Editor};
use crate::state::{PastedSource, PastedText, PromptInfo};
use serde_json::{Value, json};

impl Editor {
    /// `expandTrackedPastedText` over the text in `a..b` (bytes): each pasted chip lying wholly inside
    /// the range shows its pasted text, found by position, so identical placeholders keep their own.
    pub fn expand_tracked(&self, a: usize, b: usize) -> String {
        let mut out = self.text[a..b].to_string();
        let mut chips: Vec<&Chip> = self
            .chips
            .iter()
            .filter(|c| c.kind == ChipKind::Paste && c.start >= a && c.end <= b)
            .collect();
        chips.sort_by_key(|c| std::cmp::Reverse(c.start));
        for c in chips {
            if let Some(t) = c.data.get("text").and_then(|t| t.as_str()) {
                out.replace_range(c.start - a..c.end - a, t);
            }
        }
        out
    }

    /// Text with pasted chips expanded (`inputText`).
    pub fn input_text(&self) -> String {
        let mut out = self.text.clone();
        let mut chips: Vec<&Chip> = self
            .chips
            .iter()
            .filter(|c| c.kind == ChipKind::Paste && c.data.get("text").is_some())
            .collect();
        chips.sort_by_key(|c| std::cmp::Reverse(c.start));
        for c in chips {
            let t = c.data.get("text").and_then(|t| t.as_str()).unwrap_or("");
            out.replace_range(c.start..c.end, t);
        }
        out
    }

    fn mention(&self, c: &Chip) -> Value {
        json!({ "start": self.display_offset(c.start), "end": self.display_offset(c.end), "text": &self.text[c.start..c.end] })
    }

    /// Export to `PromptInfo` (history/stash format).
    pub fn info(&self) -> PromptInfo {
        let mut p = PromptInfo::empty();
        p.text = self.text.clone();
        p.mode = Some(if self.shell {
            "shell".into()
        } else {
            "normal".into()
        });
        for c in &self.chips {
            let mention = self.mention(c);
            match c.kind {
                ChipKind::File => {
                    let mut v = c.data.clone();
                    v["mention"] = mention;
                    p.files.push(v);
                }
                ChipKind::Agent => {
                    let mut v = c.data.clone();
                    v["mention"] = mention;
                    p.agents.push(v);
                }
                ChipKind::Skill => {
                    let mut v = c.data.clone();
                    v["mention"] = mention;
                    p.skills.get_or_insert_default().push(v);
                }
                ChipKind::Paste => {
                    if let Some(t) = c.data.get("text").and_then(|t| t.as_str()) {
                        p.pasted.push(PastedText {
                            text: t.to_string(),
                            source: PastedSource {
                                start: self.display_offset(c.start) as f64,
                                end: self.display_offset(c.end) as f64,
                                text: self.text[c.start..c.end].to_string(),
                            },
                        });
                    } else {
                        // Attachment chip ([Image N] / [PDF N]) stored as a file part.
                        let mut v = c.data.clone();
                        v["mention"] = mention;
                        p.files.push(v);
                    }
                }
            }
        }
        p
    }

    /// Restore from `PromptInfo`; chips are rebuilt from mention ranges.
    pub fn set(&mut self, p: &PromptInfo) {
        self.snapshot();
        self.text = p.text.clone();
        self.chips.clear();
        self.shell = p.mode.as_deref() == Some("shell");
        let range = |m: &Value| -> Option<(usize, usize)> {
            let s = m.get("start")?.as_f64()? as usize;
            let e = m.get("end")?.as_f64()? as usize;
            Some((s, e))
        };
        let add = |kind: ChipKind, v: &Value, ed: &mut Editor| {
            if let Some(m) = v.get("mention")
                && let Some((s, e)) = range(m)
            {
                let bs = ed.byte_of_display(s);
                let be = ed.byte_of_display(e);
                if bs < be && be <= ed.text.len() {
                    let mut data = v.clone();
                    if let Some(o) = data.as_object_mut() {
                        o.remove("mention");
                    }
                    let kind = if kind == ChipKind::File
                        && data
                            .get("uri")
                            .and_then(|u| u.as_str())
                            .is_some_and(|u| u.starts_with("data:"))
                    {
                        ChipKind::Paste
                    } else {
                        kind
                    };
                    ed.chips.push(Chip {
                        start: bs,
                        end: be,
                        kind,
                        data,
                    });
                }
            }
        };
        for f in &p.files {
            add(ChipKind::File, f, self);
        }
        for a in &p.agents {
            add(ChipKind::Agent, a, self);
        }
        for s in p.skills.iter().flatten() {
            add(ChipKind::Skill, s, self);
        }
        for pt in &p.pasted {
            let bs = self.byte_of_display(pt.source.start as usize);
            let be = self.byte_of_display(pt.source.end as usize);
            if bs < be {
                self.chips.push(Chip {
                    start: bs,
                    end: be,
                    kind: ChipKind::Paste,
                    data: json!({ "text": pt.text }),
                });
            }
        }
        self.chips.sort_by_key(|c| c.start);
        self.cursor = self.text.len();
    }

    /// API payload parts: (files, agents, skills).
    pub fn api_parts(&self) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let (mut files, mut agents, mut skills) = (Vec::new(), Vec::new(), Vec::new());
        for c in &self.chips {
            let mention = self.mention(c);
            match c.kind {
                ChipKind::File => {
                    let mut v = json!({ "uri": c.data.get("uri").cloned().unwrap_or(Value::Null), "mention": mention });
                    if let Some(n) = c.data.get("name") {
                        v["name"] = n.clone();
                    }
                    files.push(v);
                }
                ChipKind::Paste if c.data.get("uri").is_some() => {
                    let mut v = json!({ "uri": c.data["uri"], "mention": mention });
                    if let Some(n) = c.data.get("name") {
                        v["name"] = n.clone();
                    }
                    // The local source path, turned into `source` (or dropped) by `prompt_files_for_server`.
                    if let Some(p) = c.data.get("path") {
                        v["path"] = p.clone();
                    }
                    files.push(v);
                }
                ChipKind::Agent => agents.push(json!({ "name": c.data.get("name").cloned().unwrap_or(Value::Null), "mention": mention })),
                ChipKind::Skill => skills.push(json!({ "id": c.data.get("id").cloned().unwrap_or(Value::Null), "mention": mention })),
                ChipKind::Paste => {}
            }
        }
        (files, agents, skills)
    }
}
