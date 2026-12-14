//! Prompt autocomplete (spec §4.7): slash commands, `@` references, and selection.

use crate::app::{AcItem, App, Autocomplete};
use crate::keymap::{Match, Stroke};
use crate::ui::dialog;
use crate::ui::prompt::ChipKind;
use serde_json::{Value, json};

impl App {
    pub fn after_edit(&mut self) {
        self.dirty = true;
        if self.editor.shell {
            self.autocomplete = None;
            return;
        }
        let text = self.editor.text.clone();
        if self.dismissed_text.as_deref() == Some(text.as_str()) {
            return;
        }
        self.dismissed_text = None;
        let cursor = self.editor.cursor;
        let before = &text[..cursor];
        // /cd directory argument mode.
        if let Some(rest) = before.strip_prefix("/cd ") {
            let query = rest.to_string();
            self.open_autocomplete("directory", 4, &query);
            return;
        }
        if let Some(ac) = &self.autocomplete {
            let trig = ac.index;
            if cursor <= trig
                || text
                    .get(trig..cursor)
                    .is_none_or(|s| s.contains(char::is_whitespace))
            {
                self.autocomplete = None;
            }
        }
        if cursor == 0 {
            self.autocomplete = None;
            return;
        }
        // `/` trigger: only at the start of the prompt.
        if let Some(q) = before.strip_prefix('/')
            && !q.contains(char::is_whitespace)
            && !q.contains('/')
        {
            self.open_autocomplete("command", 0, q);
            return;
        }
        if let Some(i) = before.rfind('@') {
            let ok_start = i == 0 || before[..i].ends_with(char::is_whitespace);
            let q = &before[i + 1..];
            if ok_start && !q.contains(char::is_whitespace) {
                self.open_autocomplete("reference", i, q);
                return;
            }
        }
        self.autocomplete = None;
    }

    fn open_autocomplete(&mut self, mode: &str, index: usize, query: &str) {
        let mut ac = Autocomplete {
            mode: mode.into(),
            index,
            query: query.into(),
            ..Default::default()
        };
        match mode {
            "command" => {
                if index == 0 {
                    ac.items = self.slash_items(query);
                }
            }
            "reference" => {
                ac.items = self.reference_items(query);
                ac.loading = true;
                let c = self.client.clone();
                // `parseFileLineRange`: `#` stays part of the path unless it introduces a valid line range.
                let (base, range) = crate::util::prompt_parse::parse_file_line_range(query);
                let dir = self.location_dir();
                let q = query.to_string();
                self.spawn(
                    async move { c.file_find(&base, 20, Some(&dir)).await },
                    move |app, r| {
                        let dir = app.location_dir();
                        let Some(ac) = app.autocomplete.as_mut() else {
                            return;
                        };
                        if ac.mode != "reference" || ac.query != q {
                            return;
                        }
                        ac.loading = false;
                        match r {
                            Ok(entries) => {
                                use crate::util::prompt_parse::{
                                    line_range_query, with_line_range,
                                };
                                for e in entries {
                                    if ac.items.len() >= 10 {
                                        break;
                                    }
                                    let directory = e.kind == "directory";
                                    // `createFilePart`: only files take the range, in the name and as `?start=&end=`.
                                    let range = range.filter(|_| !directory);
                                    let filename = range
                                        .map(|r| with_line_range(&e.path, r))
                                        .unwrap_or_else(|| e.path.clone());
                                    let mut uri =
                                        format!("file://{}/{}", dir.trim_end_matches('/'), e.path);
                                    if let Some(r) = range {
                                        uri.push_str(&line_range_query(r));
                                    }
                                    ac.items.push(AcItem {
                                        display: if directory {
                                            format!("{}/", e.path)
                                        } else {
                                            filename.clone()
                                        },
                                        value: filename.clone(),
                                        kind: "file".into(),
                                        directory,
                                        data: json!({ "uri": uri, "name": filename }),
                                        path: Some(e.path.clone()),
                                        ..Default::default()
                                    });
                                }
                            }
                            Err(_) => ac.error = true,
                        }
                        app.dirty = true;
                    },
                );
            }
            "directory" => {
                ac.loading = true;
                let c = self.client.clone();
                let dir = self.location_dir();
                let q = query.to_string();
                let (parent, leaf) = match q.rfind('/') {
                    Some(i) => (q[..=i].to_string(), q[i + 1..].to_string()),
                    None => (String::new(), q.clone()),
                };
                let path = if parent.starts_with('~') {
                    format!(
                        "{}{}",
                        oc_util::global::os_home().to_string_lossy(),
                        parent.strip_prefix('~').unwrap_or_default()
                    )
                } else {
                    parent.clone()
                };
                self.spawn(
                    async move {
                        c.file_list(if path.is_empty() { None } else { Some(&path) }, Some(&dir))
                            .await
                    },
                    move |app, r| {
                        let Some(ac) = app.autocomplete.as_mut() else {
                            return;
                        };
                        if ac.mode != "directory" || ac.query != q {
                            return;
                        }
                        ac.loading = false;
                        match r {
                            Ok((_, entries)) => {
                                for e in entries.into_iter().filter(|e| e.kind == "directory") {
                                    let name = e
                                        .path
                                        .trim_end_matches('/')
                                        .rsplit('/')
                                        .next()
                                        .unwrap_or("")
                                        .to_string();
                                    if name.starts_with('.') && leaf.is_empty() {
                                        continue;
                                    }
                                    if !name.to_lowercase().starts_with(&leaf.to_lowercase()) {
                                        continue;
                                    }
                                    ac.items.push(AcItem {
                                        display: format!("{parent}{name}/"),
                                        value: format!("{parent}{name}/"),
                                        kind: "directory".into(),
                                        directory: true,
                                        ..Default::default()
                                    });
                                }
                            }
                            Err(_) => ac.error = true,
                        }
                        app.dirty = true;
                    },
                );
            }
            _ => {}
        }
        self.autocomplete = Some(ac);
    }

    fn slash_items(&self, query: &str) -> Vec<AcItem> {
        let mut items: Vec<AcItem> = Vec::new();
        for c in self.commands() {
            let Some(name) = c.slash else { continue };
            items.push(AcItem {
                display: format!("/{name}"),
                description: Some(c.description.clone().unwrap_or_else(|| c.title.clone())),
                value: c.id.clone(),
                kind: if c.args {
                    "command-args".into()
                } else {
                    "command".into()
                },
                // Keep aliases on the canonical row; a matching alias is shown only while searching it.
                data: json!({ "name": name, "aliases": c.aliases }),
                ..Default::default()
            });
        }
        for c in self
            .loc()
            .and_then(|l| l.commands.clone())
            .unwrap_or_default()
        {
            items.push(AcItem {
                display: format!("/{}", c.name),
                description: c.description.clone(),
                value: c.name.clone(),
                kind: "server".into(),
                data: json!({ "name": c.name, "aliases": [] }),
                ..Default::default()
            });
        }
        items.sort_by(|a, b| a.display.cmp(&b.display));
        let max = items
            .iter()
            .map(|item| {
                let canonical = crate::util::locale::width(&item.display);
                let aliases = item
                    .data
                    .get("aliases")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(|alias| crate::util::locale::width(&format!("/{alias}")))
                    .max()
                    .unwrap_or(0);
                canonical.max(aliases)
            })
            .max()
            .unwrap_or(0);
        for item in &mut items {
            item.display = format!("{:<w$}", item.display, w = max + 2);
        }
        if query.is_empty() {
            return items;
        }
        let mut scored: Vec<(f64, AcItem)> = items
            .into_iter()
            .filter_map(|mut item| {
                let canonical = item.display.trim().trim_start_matches('/').to_string();
                let aliases: Vec<String> = item
                    .data
                    .get("aliases")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                let name_score = dialog::fuzzy(query, &canonical).unwrap_or(0.0);
                let alias_score = aliases
                    .iter()
                    .filter_map(|alias| dialog::fuzzy(query, alias))
                    .fold(0.0_f64, f64::max);
                let description_score = item
                    .description
                    .as_deref()
                    .and_then(|description| dialog::fuzzy(query, description))
                    .unwrap_or(0.0)
                    * 0.5;
                let best = name_score.max(alias_score).max(description_score);
                if best == 0.0 {
                    return None;
                }
                let matched_alias = aliases
                    .iter()
                    .find(|alias| alias.as_str() == query)
                    .or_else(|| aliases.iter().find(|alias| alias.starts_with(query)))
                    .cloned();
                if let Some(alias) = matched_alias {
                    item.display = format!("/{alias:<width$}", width = max.saturating_sub(1));
                    item.data["name"] = json!(alias);
                }
                let named = canonical.starts_with(query)
                    || aliases.iter().any(|alias| alias.starts_with(query));
                let bonus = if named { 2.0 } else { 1.0 };
                Some((best * bonus, item))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.into_iter().take(10).map(|(_, item)| item).collect()
    }

    fn reference_items(&self, query: &str) -> Vec<AcItem> {
        let mut items = Vec::new();
        let loc = self.loc();
        for s in loc.and_then(|l| l.skills.clone()).unwrap_or_default() {
            items.push(AcItem {
                display: format!("@{}", s.id),
                description: s.description.clone(),
                label: Some("skill".into()),
                value: s.id.clone(),
                kind: "skill".into(),
                data: json!({ "id": s.id, "name": s.name }),
                ..Default::default()
            });
        }
        for r in loc
            .and_then(|l| l.references.clone())
            .unwrap_or_default()
            .into_iter()
            .filter(|r| !r.hidden)
        {
            items.push(AcItem {
                display: format!("@{}", r.name),
                description: Some(r.description.clone().unwrap_or(r.path.clone())),
                label: Some("reference".into()),
                value: r.name.clone(),
                kind: "reference".into(),
                data: json!({ "uri": format!("file://{}", r.path), "name": r.name }),
                ..Default::default()
            });
        }
        for a in self
            .all_agents()
            .into_iter()
            .filter(|a| !a.hidden && a.mode != "primary")
        {
            items.push(AcItem {
                display: format!("@{}", a.id),
                label: Some("agent".into()),
                value: a.id.clone(),
                kind: "agent".into(),
                data: json!({ "name": a.id }),
                ..Default::default()
            });
        }
        if query.is_empty() {
            return items;
        }
        let stripped = crate::util::prompt_parse::strip_file_line_range(query);
        let mut scored: Vec<(f64, AcItem)> = items
            .into_iter()
            .filter_map(|i| {
                let s = dialog::fuzzy(
                    &stripped,
                    &crate::util::prompt_parse::strip_file_line_range(i.value.trim_end()),
                )?;
                if s < 0.5 {
                    return None;
                }
                let bonus = if i.display.starts_with(&format!("@{query}")) {
                    2.0
                } else {
                    1.0
                };
                Some((s * bonus, i))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scored.into_iter().take(10).map(|(_, i)| i).collect()
    }

    pub(super) fn autocomplete_key(&mut self, s: &Stroke) -> bool {
        let kb = self.keybinds.clone();
        let is = |id: &str| kb.match_command(id, std::slice::from_ref(s)) == Match::Full;
        let n = self
            .autocomplete
            .as_ref()
            .map(|a| a.items.len())
            .unwrap_or(0);
        if is("prompt.autocomplete.prev") {
            if let Some(a) = self.autocomplete.as_mut()
                && n > 0
            {
                a.selected = (a.selected + n - 1) % n;
                a.armed = None;
            }
            return true;
        }
        if is("prompt.autocomplete.next") {
            if let Some(a) = self.autocomplete.as_mut()
                && n > 0
            {
                a.selected = (a.selected + 1) % n;
                a.armed = None;
            }
            return true;
        }
        if is("prompt.autocomplete.hide") {
            self.dismissed_text = Some(self.editor.text.clone());
            self.autocomplete = None;
            return true;
        }
        if is("prompt.clear") {
            let ac = self
                .autocomplete
                .take()
                .expect("prompt.clear is only bound while autocomplete is open");
            if ac.mode == "command" {
                let end = self.editor.cursor;
                self.editor.delete_range(ac.index, end);
            }
            self.dismissed_text = Some(self.editor.text.clone());
            return true;
        }
        if is("prompt.autocomplete.select") {
            self.autocomplete_select(false);
            return true;
        }
        if is("prompt.autocomplete.complete") {
            self.autocomplete_select(true);
            return true;
        }
        if s.name == "d" && s.ctrl {
            return true;
        }
        if is("prompt.queue") {
            let is_server = self
                .autocomplete
                .as_ref()
                .and_then(|a| a.items.get(a.selected))
                .is_some_and(|i| i.kind == "server");
            if is_server {
                self.autocomplete_select(false);
                self.submit("queue");
            }
            return true;
        }
        false
    }

    fn autocomplete_select(&mut self, complete: bool) {
        let Some(ac) = self.autocomplete.clone() else {
            return;
        };
        let Some(item) = ac.items.get(ac.selected).cloned() else {
            self.autocomplete = None;
            return;
        };
        let cursor = self.editor.cursor;
        match ac.mode.as_str() {
            "command" => {
                self.autocomplete = None;
                self.editor.delete_range(ac.index, cursor);
                let name = item
                    .data
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                if item.kind == "command" {
                    self.run_command(&item.value, None);
                } else {
                    let end = self.editor.cursor;
                    self.editor.replace_range(0, end, &format!("/{name} "));
                    self.dismissed_text = Some(self.editor.text.clone());
                }
            }
            "directory" => {
                self.editor.replace_range(4, cursor, &item.value);
                if complete && item.directory {
                    self.after_edit();
                } else {
                    self.autocomplete = None;
                    self.dismissed_text = Some(self.editor.text.clone());
                }
            }
            _ => {
                if complete && item.directory {
                    self.editor
                        .replace_range(ac.index, cursor, &format!("@{}", item.display));
                    self.after_edit();
                    return;
                }
                self.autocomplete = None;
                self.editor.delete_range(ac.index, cursor);
                let (kind, text) = match item.kind.as_str() {
                    "skill" => {
                        if self.editor.chips.iter().any(|c| {
                            c.kind == ChipKind::Skill && c.data.get("id") == item.data.get("id")
                        }) {
                            return;
                        }
                        (ChipKind::Skill, format!("@{}", item.value))
                    }
                    "agent" => (ChipKind::Agent, format!("@{}", item.value)),
                    _ => (ChipKind::File, format!("@{}", item.value)),
                };
                if kind == ChipKind::File
                    && let Some(path) = &item.path
                {
                    crate::state::frecency_touch(
                        &crate::util::paths::state_dir().join("frecency.jsonl"),
                        path,
                    );
                }
                self.editor
                    .insert_chip(&text, kind, item.data.clone(), true);
            }
        }
        self.dirty = true;
    }
}
