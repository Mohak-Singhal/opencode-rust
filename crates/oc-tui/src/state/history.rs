//! Prompt history (`prompt-history.jsonl`) and the prompt stash (`prompt-stash.jsonl`).

use super::{MAX_HISTORY, MAX_STASH, PromptInfo, append_line, read_lines, write_lines};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Prompt history (`prompt-history.jsonl`) and this prompt's place in it. 2.3.0 (#63262): browsing keeps the
/// live draft, so Down past the newest entry brings it back.
#[derive(Clone, Debug, Default)]
pub struct History {
    pub path: Option<PathBuf>,
    pub entries: Vec<PromptInfo>,
    pub index: isize,
    /// The prompt as it was when browsing started (text, mode, pastes, files).
    pub draft: Option<PromptInfo>,
}

impl History {
    pub fn load(path: PathBuf) -> History {
        let mut entries: Vec<PromptInfo> = read_lines(&path)
            .iter()
            .filter_map(PromptInfo::parse)
            .collect();
        if entries.len() > MAX_HISTORY {
            entries = entries.split_off(entries.len() - MAX_HISTORY);
        }
        if !entries.is_empty() {
            write_lines(&path, &entries);
        }
        History {
            path: Some(path),
            entries,
            index: 0,
            draft: None,
        }
    }

    /// Leave the history: the prompt was replaced or cleared.
    pub fn reset(&mut self) {
        self.index = 0;
        self.draft = None;
    }

    /// `move(direction, input)`; `None` when navigation is refused. `current` is the live prompt, saved as the
    /// draft when browsing starts.
    pub fn step(
        &mut self,
        direction: isize,
        input: &str,
        current: impl FnOnce() -> PromptInfo,
    ) -> Option<PromptInfo> {
        let len = self.entries.len() as isize;
        let at = |i: isize| -> Option<&PromptInfo> {
            let idx = if i >= 0 { i } else { len + i };
            if idx < 0 || idx >= len {
                None
            } else {
                self.entries.get(idx as usize)
            }
        };
        let next = self.index + direction;
        if next < -len || next > 0 {
            return None;
        }
        // An edited entry stays put.
        if self.index < 0
            && !input.is_empty()
            && at(self.index).map(|e| e.text.as_str()) != Some(input)
        {
            return None;
        }
        if self.index == 0 {
            self.draft = Some(PromptInfo {
                text: input.to_string(),
                ..current()
            });
        }
        self.index = next;
        if next != 0 {
            let mut entry = at(next).cloned()?;
            // `{ ...emptyPrompt(), ...entry }`.
            entry.skills.get_or_insert_default();
            return Some(entry);
        }
        self.draft.take()
    }

    pub fn append(&mut self, entry: PromptInfo) {
        self.reset();
        if self.entries.last() == Some(&entry) {
            return;
        }
        self.entries.push(entry.clone());
        if self.entries.len() > MAX_HISTORY {
            self.entries = self.entries.split_off(self.entries.len() - MAX_HISTORY);
            if let Some(p) = &self.path {
                write_lines(p, &self.entries);
            }
            return;
        }
        if let Some(p) = &self.path {
            append_line(p, &entry);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StashEntry {
    pub prompt: PromptInfo,
    pub timestamp: i64,
}

/// Prompt stash (`prompt-stash.jsonl`).
#[derive(Clone, Debug, Default)]
pub struct Stash {
    pub path: Option<PathBuf>,
    pub entries: Vec<StashEntry>,
}

impl Stash {
    pub fn load(path: PathBuf) -> Stash {
        let mut entries: Vec<StashEntry> = read_lines(&path)
            .into_iter()
            .filter_map(|v| {
                let prompt = PromptInfo::parse(v.get("prompt")?)?;
                let timestamp = v.get("timestamp")?.as_f64()? as i64;
                Some(StashEntry { prompt, timestamp })
            })
            .collect();
        if entries.len() > MAX_STASH {
            entries = entries.split_off(entries.len() - MAX_STASH);
        }
        if !entries.is_empty() {
            write_lines(&path, &entries);
        }
        Stash {
            path: Some(path),
            entries,
        }
    }
    pub fn push(&mut self, prompt: PromptInfo) {
        let e = StashEntry {
            prompt,
            timestamp: crate::util::locale::now_ms(),
        };
        self.entries.push(e.clone());
        if self.entries.len() > MAX_STASH {
            self.entries = self.entries.split_off(self.entries.len() - MAX_STASH);
            self.save();
            return;
        }
        if let Some(p) = &self.path {
            append_line(p, &e);
        }
    }
    pub fn pop(&mut self) -> Option<PromptInfo> {
        let e = self.entries.pop()?;
        self.save();
        Some(e.prompt)
    }
    pub fn remove(&mut self, index: usize) -> Option<StashEntry> {
        if index >= self.entries.len() {
            return None;
        }
        let e = self.entries.remove(index);
        self.save();
        Some(e)
    }
    fn save(&self) {
        if let Some(p) = &self.path {
            write_lines(p, &self.entries);
        }
    }
}
