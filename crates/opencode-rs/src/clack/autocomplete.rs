//! The `autocomplete` prompt (`core/src/prompts/autocomplete.ts`) and upstream's integration picker
//! (`cli/src/ui/integration-picker.ts`) built on it.

use super::keys::Key;
use super::select::{Opt, limit_options};
use super::text::input_with_cursor;
use super::{Ctx, Kind, S_BAR, S_BAR_END, S_RADIO_ACTIVE, S_RADIO_INACTIVE, State, symbol};

/// `AutocompletePrompt` state (single selection) over options identified by their values.
pub struct AutoState {
    values: Vec<String>,
    /// Indices of the options that match the search.
    pub filtered: Vec<usize>,
    /// The option cursor within `filtered`.
    pub cursor: usize,
    pub focused: Option<String>,
    /// `selectedValues`; an entry is `None` where upstream stores `undefined`.
    pub selected: Vec<Option<String>>,
    pub navigating: bool,
    last_user_input: String,
    /// `this.value`, set when Enter is pressed.
    pub value: Option<String>,
}

impl AutoState {
    pub fn new(values: Vec<String>, initial: Option<&str>) -> AutoState {
        let mut st = AutoState {
            filtered: (0..values.len()).collect(),
            values,
            cursor: 0,
            focused: None,
            selected: vec![],
            navigating: false,
            last_user_input: String::new(),
            value: None,
        };
        let initial: Vec<String> = match initial {
            Some(v) => vec![v.to_string()],
            None => st.values.first().cloned().into_iter().collect(),
        };
        for v in initial {
            if let Some(i) = st.values.iter().position(|x| *x == v) {
                st.toggle_selected(Some(v));
                st.cursor = i;
            }
        }
        st.focused = st.values.get(st.cursor).cloned();
        st
    }

    fn toggle_selected(&mut self, value: Option<String>) {
        if !self.filtered.is_empty() {
            self.selected = vec![value];
        }
    }

    fn focused_at(&self, cursor: usize) -> Option<String> {
        self.filtered.get(cursor).map(|&i| self.values[i].clone())
    }

    /// `#onUserInputChanged`.
    fn user_input(&mut self, input: &str, matches: &dyn Fn(&str, usize) -> bool) {
        if input == self.last_user_input {
            return;
        }
        self.last_user_input = input.to_string();
        self.filtered = (0..self.values.len())
            .filter(|&i| input.is_empty() || matches(input, i))
            .collect();
        self.cursor = match &self.focused {
            None => 0,
            Some(f) => self
                .filtered
                .iter()
                .position(|&i| self.values[i] == *f)
                .unwrap_or(0),
        };
        self.focused = self.focused_at(self.cursor);
        match self.focused.clone() {
            Some(f) => self.toggle_selected(Some(f)),
            None => self.selected.clear(),
        }
    }

    /// `#onKey`.
    fn key(&mut self, key: &Key) {
        match key.name.as_deref() {
            Some(n @ ("up" | "down")) => {
                let next = self.cursor as i64 + if n == "up" { -1 } else { 1 };
                self.cursor = next.min(self.filtered.len() as i64 - 1).max(0) as usize;
                self.focused = self.focused_at(self.cursor);
                self.selected = vec![self.focused.clone()];
                self.navigating = true;
            }
            Some("return") => self.value = self.selected.first().cloned().flatten(),
            _ => {
                if let Some(f) = self.focused.clone().filter(|f| !f.is_empty()) {
                    self.selected = vec![Some(f)];
                }
            }
        }
    }

    fn is_selected(&self, value: &str) -> bool {
        self.selected.iter().any(|s| s.as_deref() == Some(value))
    }
}

/// `userInputWithCursor` of `AutocompletePrompt`.
fn search_with_cursor(p: &Ctx) -> String {
    if p.user_input.is_empty() {
        return p.pc.inverse(&p.pc.hidden("_"));
    }
    input_with_cursor(p.pc, &p.user_input, p.cursor)
}

/// `autocomplete` from `prompts/src/autocomplete.ts`.
pub struct Autocomplete {
    pub message: String,
    pub options: Vec<Opt>,
    pub max_items: Option<usize>,
    pub placeholder: Option<String>,
    pub state: AutoState,
}

impl Autocomplete {
    pub fn new(message: &str, options: Vec<Opt>, max_items: Option<usize>) -> Autocomplete {
        let state = AutoState::new(options.iter().map(|o| o.value.clone()).collect(), None);
        Autocomplete {
            message: message.into(),
            options,
            max_items,
            placeholder: None,
            state,
        }
    }
}

impl Kind for Autocomplete {
    fn track(&self) -> bool {
        true
    }
    fn on_user_input(&mut self, input: &str) {
        let options = &self.options;
        // `getFilteredOption`: label, hint or value contains the search, ignoring case.
        let matches = |search: &str, i: usize| {
            let o = &options[i];
            let term = search.to_lowercase();
            o.label.to_lowercase().contains(&term)
                || o.hint
                    .as_deref()
                    .unwrap_or("")
                    .to_lowercase()
                    .contains(&term)
                || o.value.to_lowercase().contains(&term)
        };
        self.state.user_input(input, &matches);
    }
    fn on_key(&mut self, _ch: Option<&str>, key: &Key) {
        self.state.key(key);
    }
    fn render(&self, p: &Ctx) -> String {
        let pc = p.pc;
        let st = &self.state;
        let title = format!(
            "{}\n{}  {}\n",
            pc.gray(S_BAR),
            symbol(pc, p.state),
            self.message
        );
        match p.state {
            State::Submit => {
                let label = self
                    .options
                    .iter()
                    .filter(|o| st.is_selected(&o.value))
                    .map(|o| o.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("{title}{}  {}", pc.gray(S_BAR), pc.dim(&label))
            }
            State::Cancel => format!(
                "{title}{}  {}",
                pc.gray(S_BAR),
                pc.strikethrough(&pc.dim(&p.user_input))
            ),
            _ => {
                let show_placeholder =
                    st.value.as_deref().unwrap_or("").is_empty() && self.placeholder.is_some();
                let search = if st.navigating || show_placeholder {
                    pc.dim(if show_placeholder {
                        self.placeholder.as_deref().unwrap_or("")
                    } else {
                        &p.user_input
                    })
                } else {
                    search_with_cursor(p)
                };
                let n = st.filtered.len();
                let matches = if n != self.options.len() {
                    pc.dim(&format!(" ({n} match{})", if n == 1 { "" } else { "es" }))
                } else {
                    String::new()
                };
                let filtered: Vec<Opt> = st
                    .filtered
                    .iter()
                    .map(|&i| self.options[i].clone())
                    .collect();
                let style = |o: &Opt, active: bool| {
                    let hint = match &o.hint {
                        Some(h)
                            if !h.is_empty() && st.focused.as_deref() == Some(o.value.as_str()) =>
                        {
                            pc.dim(&format!(" ({h})"))
                        }
                        _ => String::new(),
                    };
                    if active {
                        format!("{} {}{hint}", pc.green(S_RADIO_ACTIVE), o.label)
                    } else {
                        format!("{} {}{hint}", pc.dim(S_RADIO_INACTIVE), pc.dim(&o.label))
                    }
                };
                let options = if filtered.is_empty() {
                    vec![]
                } else {
                    limit_options(p, &filtered, st.cursor, self.max_items, &style)
                };
                let instructions = [
                    format!("{} to select", pc.dim("↑/↓")),
                    format!("{} confirm", pc.dim("Enter:")),
                    format!("{} to search", pc.dim("Type:")),
                ];
                let mut lines = vec![
                    title,
                    format!(
                        "{}  {} {search}{matches}",
                        pc.cyan(S_BAR),
                        pc.dim("Search:")
                    ),
                ];
                if filtered.is_empty() && !p.user_input.is_empty() {
                    lines.push(format!(
                        "{}  {}",
                        pc.cyan(S_BAR),
                        pc.yellow("No matches found")
                    ));
                }
                if p.state == State::Error {
                    lines.push(format!("{}  {}", pc.yellow(S_BAR), pc.yellow(&p.error)));
                }
                lines.extend(options.iter().map(|o| format!("{}  {o}", pc.cyan(S_BAR))));
                lines.push(format!(
                    "{}  {}",
                    pc.cyan(S_BAR),
                    pc.dim(&instructions.join(" • "))
                ));
                lines.push(pc.cyan(S_BAR_END));
                lines.join("\n")
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// integration picker (upstream `cli/src/ui/integration-picker.ts`, on `AutocompletePrompt`)

#[derive(Clone, Debug)]
pub struct IntegrationChoice {
    pub value: String,
    pub label: String,
    /// "MCP", "Popular" or "Services".
    pub category: String,
    pub connected: bool,
    pub hint: Option<String>,
}

/// `selectIntegration(choices, kind)`.
pub struct IntegrationPicker {
    pub kind: String,
    pub choices: Vec<IntegrationChoice>,
    pub state: AutoState,
}

impl IntegrationPicker {
    pub fn new(choices: Vec<IntegrationChoice>, kind: &str) -> IntegrationPicker {
        let state = AutoState::new(choices.iter().map(|c| c.value.clone()).collect(), None);
        IntegrationPicker {
            kind: kind.into(),
            choices,
            state,
        }
    }
}

impl Kind for IntegrationPicker {
    fn track(&self) -> bool {
        true
    }
    fn on_user_input(&mut self, input: &str) {
        let choices = &self.choices;
        let matches = |search: &str, i: usize| {
            let c = &choices[i];
            let term = search.to_lowercase();
            [&c.label, &c.value, &c.category]
                .iter()
                .any(|v| v.to_lowercase().contains(&term))
        };
        self.state.user_input(input, &matches);
    }
    fn on_key(&mut self, _ch: Option<&str>, key: &Key) {
        self.state.key(key);
    }
    fn validate(&self) -> Option<String> {
        self.state
            .value
            .as_deref()
            .filter(|v| !v.is_empty())
            .is_none()
            .then(|| format!("Select an {}", self.kind))
    }
    fn render(&self, p: &Ctx) -> String {
        let pc = p.pc;
        let st = &self.state;
        let title = format!(
            "{}\n{}  Select {}",
            pc.gray(S_BAR),
            symbol(pc, p.state),
            self.kind
        );
        match p.state {
            State::Submit => {
                let label = self
                    .choices
                    .iter()
                    .find(|c| Some(c.value.as_str()) == st.value.as_deref())
                    .map(|c| c.label.as_str())
                    .unwrap_or("");
                return format!("{title}\n{}  {}", pc.gray(S_BAR), pc.dim(label));
            }
            State::Cancel => {
                return format!(
                    "{title}\n{}  {}",
                    pc.gray(S_BAR),
                    pc.strikethrough(&pc.dim(&p.user_input))
                );
            }
            _ => {}
        }
        let rows = p.rows.unwrap_or(24) as i64;
        let error = (p.state == State::Error) as i64;
        let max_items = 8.min(2.max(rows - 14 - error));
        let compact = rows < 18;
        let n = st.filtered.len() as i64;
        let start = (st.cursor as i64 - 2.min(max_items - 1))
            .max(0)
            .min((n - max_items).max(0));
        let visible: Vec<&IntegrationChoice> = st
            .filtered
            .iter()
            .skip(start as usize)
            .take(max_items as usize)
            .map(|&i| &self.choices[i])
            .collect();
        let bar = pc.cyan(S_BAR);
        let mut items: Vec<String> = vec![];
        for (index, c) in visible.iter().enumerate() {
            if index == 0 || visible[index - 1].category != c.category {
                if !compact {
                    items.push(format!("{bar}  "));
                }
                items.push(format!("{bar}  {}", pc.bold(&c.category)));
            }
            let active = start + index as i64 == st.cursor as i64;
            items.push(format!(
                "{bar}  {} {}{}{}",
                if active {
                    pc.green(S_RADIO_ACTIVE)
                } else {
                    pc.dim(S_RADIO_INACTIVE)
                },
                if active {
                    c.label.clone()
                } else {
                    pc.dim(&c.label)
                },
                if c.connected {
                    format!(" {}", pc.green("✓"))
                } else {
                    String::new()
                },
                c.hint
                    .as_deref()
                    .filter(|h| !h.is_empty())
                    .map(|h| format!(" {}", pc.dim(&format!("({h})"))))
                    .unwrap_or_default(),
            ));
        }
        let mut lines = vec![
            title,
            format!(
                "{bar}  {} {}",
                pc.dim("Search:"),
                if st.navigating {
                    pc.dim(&p.user_input)
                } else {
                    search_with_cursor(p)
                }
            ),
        ];
        if visible.is_empty() && !p.user_input.is_empty() {
            lines.push(format!(
                "{bar}  {}",
                pc.yellow(&format!("No {}s found", self.kind))
            ));
        }
        if p.state == State::Error && !visible.is_empty() {
            lines.push(format!("{}  {}", pc.yellow(S_BAR), pc.yellow(&p.error)));
        }
        if start > 0 {
            lines.push(format!("{bar}  {}", pc.dim("…")));
        }
        lines.extend(items);
        if start + max_items < n {
            lines.push(format!("{bar}  {}", pc.dim("…")));
        }
        let help = if p.columns.unwrap_or(80) < 50 {
            "↑/↓ navigate • Enter select"
        } else {
            "↑/↓ to select • Enter: confirm • Type: to search"
        };
        lines.push(format!("{bar}  {}", pc.dim(help)));
        lines.push(pc.cyan(S_BAR_END));
        lines.join("\n")
    }
}
