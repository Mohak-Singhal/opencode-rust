//! Options and `limitOptions` (`prompts/src/select.ts`, `limit-options.ts`) and the `select` and
//! `multiselect` prompts.

use super::keys::Key;
use super::{
    Ctx, Kind, Pc, S_BAR, S_BAR_END, S_CHECKBOX_ACTIVE, S_CHECKBOX_INACTIVE, S_CHECKBOX_SELECTED,
    S_RADIO_ACTIVE, S_RADIO_INACTIVE, State, symbol,
};

#[derive(Clone, Debug)]
pub struct Opt {
    pub value: String,
    pub label: String,
    pub hint: Option<String>,
}

pub(super) fn limit_options(
    ctx: &Ctx,
    options: &[Opt],
    cursor: usize,
    max_items: Option<usize>,
    style: &dyn Fn(&Opt, bool) -> String,
) -> Vec<String> {
    let rows = ctx.rows.unwrap_or(10);
    let output_max = rows.saturating_sub(4);
    let max_items = output_max.min(max_items.unwrap_or(usize::MAX).max(5));
    let len = options.len();
    let mut window = 0usize;
    if cursor + 3 >= window + max_items {
        window = (cursor as i64 - max_items as i64 + 3)
            .min(len as i64 - max_items as i64)
            .max(0) as usize;
    } else if cursor < window + 2 {
        window = cursor.saturating_sub(2);
    }
    let top = max_items < len && window > 0;
    let bottom = max_items < len && window + max_items < len;
    let shown = &options[window.min(len)..(window + max_items).min(len)];
    shown
        .iter()
        .enumerate()
        .map(|(i, o)| {
            if (i == 0 && top) || (i == shown.len() - 1 && bottom) {
                ctx.pc.dim("...")
            } else {
                style(o, i + window == cursor)
            }
        })
        .collect()
}

fn hint(pc: Pc, o: &Opt) -> String {
    o.hint
        .as_deref()
        .map(|h| pc.dim(&format!("({h})")))
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------------------------
// select (`core/src/prompts/select.ts`, `prompts/src/select.ts`)

pub struct Select {
    pub message: String,
    pub options: Vec<Opt>,
    pub max_items: Option<usize>,
    pub cursor: usize,
}

impl Select {
    pub fn new(message: &str, options: Vec<Opt>, initial: Option<&str>) -> Select {
        let cursor = options
            .iter()
            .position(|o| Some(o.value.as_str()) == initial)
            .unwrap_or(0);
        Select {
            message: message.into(),
            options,
            max_items: None,
            cursor,
        }
    }
    pub fn value(&self) -> &str {
        &self.options[self.cursor].value
    }
}

impl Kind for Select {
    fn on_cursor(&mut self, action: &str) {
        let last = self.options.len().saturating_sub(1);
        match action {
            "left" | "up" => {
                self.cursor = if self.cursor == 0 {
                    last
                } else {
                    self.cursor - 1
                }
            }
            "down" | "right" => {
                self.cursor = if self.cursor == last {
                    0
                } else {
                    self.cursor + 1
                }
            }
            _ => {}
        }
    }
    fn render(&self, p: &Ctx) -> String {
        let pc = p.pc;
        let title = format!(
            "{}\n{}  {}\n",
            pc.gray(S_BAR),
            symbol(pc, p.state),
            self.message
        );
        let opt = &self.options[self.cursor];
        match p.state {
            State::Submit => format!("{title}{}  {}", pc.gray(S_BAR), pc.dim(&opt.label)),
            State::Cancel => format!(
                "{title}{}  {}\n{}",
                pc.gray(S_BAR),
                pc.strikethrough(&pc.dim(&opt.label)),
                pc.gray(S_BAR)
            ),
            _ => {
                let style = |o: &Opt, active: bool| {
                    if active {
                        format!("{} {} {}", pc.green(S_RADIO_ACTIVE), o.label, hint(pc, o))
                    } else {
                        format!("{} {}", pc.dim(S_RADIO_INACTIVE), pc.dim(&o.label))
                    }
                };
                let bar = pc.cyan(S_BAR);
                format!(
                    "{title}{bar}  {}\n{}\n",
                    limit_options(p, &self.options, self.cursor, self.max_items, &style)
                        .join(&format!("\n{bar}  ")),
                    pc.cyan(S_BAR_END)
                )
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// multiselect (`core/src/prompts/multi-select.ts`, `prompts/src/multi-select.ts`)

pub struct MultiSelect {
    pub message: String,
    pub options: Vec<Opt>,
    pub value: Vec<String>,
    pub required: bool,
    pub max_items: Option<usize>,
    pub cursor: usize,
    pc: Pc,
}

impl MultiSelect {
    pub fn new(
        message: &str,
        options: Vec<Opt>,
        initial: &[String],
        required: bool,
        pc: Pc,
    ) -> MultiSelect {
        MultiSelect {
            message: message.into(),
            options,
            value: initial.to_vec(),
            required,
            max_items: None,
            cursor: 0,
            pc,
        }
    }

    fn opt(&self, o: &Opt, state: &str) -> String {
        let pc = self.pc;
        match state {
            "active" => format!("{} {} {}", pc.cyan(S_CHECKBOX_ACTIVE), o.label, hint(pc, o)),
            "selected" => format!(
                "{} {} {}",
                pc.green(S_CHECKBOX_SELECTED),
                pc.dim(&o.label),
                hint(pc, o)
            ),
            "cancelled" => pc.strikethrough(&pc.dim(&o.label)),
            "active-selected" => format!(
                "{} {} {}",
                pc.green(S_CHECKBOX_SELECTED),
                o.label,
                hint(pc, o)
            ),
            "submitted" => pc.dim(&o.label),
            _ => format!("{} {}", pc.dim(S_CHECKBOX_INACTIVE), pc.dim(&o.label)),
        }
    }

    fn chosen(&self, state: &str) -> Vec<String> {
        self.options
            .iter()
            .filter(|o| self.value.contains(&o.value))
            .map(|o| self.opt(o, state))
            .collect()
    }
}

impl Kind for MultiSelect {
    fn on_cursor(&mut self, action: &str) {
        let last = self.options.len().saturating_sub(1);
        match action {
            "left" | "up" => {
                self.cursor = if self.cursor == 0 {
                    last
                } else {
                    self.cursor - 1
                }
            }
            "down" | "right" => {
                self.cursor = if self.cursor == last {
                    0
                } else {
                    self.cursor + 1
                }
            }
            "space" => {
                let v = self.options[self.cursor].value.clone();
                if self.value.contains(&v) {
                    self.value.retain(|x| *x != v);
                } else {
                    self.value.push(v);
                }
            }
            _ => {}
        }
    }
    fn on_key(&mut self, ch: Option<&str>, _key: &Key) {
        if ch == Some("a") {
            let all = self.value.len() == self.options.len();
            self.value = if all {
                vec![]
            } else {
                self.options.iter().map(|o| o.value.clone()).collect()
            };
        }
    }
    fn validate(&self) -> Option<String> {
        let pc = self.pc;
        let key = |k: &str| pc.gray(&pc.bg_white(&pc.inverse(k)));
        (self.required && self.value.is_empty()).then(|| {
            format!(
                "Please select at least one option.\n{}",
                pc.reset(&pc.dim(&format!(
                    "Press {} to select, {} to submit",
                    key(" space "),
                    key(" enter ")
                )))
            )
        })
    }
    fn render(&self, p: &Ctx) -> String {
        let pc = p.pc;
        let title = format!(
            "{}\n{}  {}\n",
            pc.gray(S_BAR),
            symbol(pc, p.state),
            self.message
        );
        let style = |o: &Opt, active: bool| {
            let selected = self.value.contains(&o.value);
            self.opt(
                o,
                match (active, selected) {
                    (true, true) => "active-selected",
                    (_, true) => "selected",
                    (true, false) => "active",
                    _ => "inactive",
                },
            )
        };
        match p.state {
            State::Submit => {
                let chosen = self.chosen("submitted").join(&pc.dim(", "));
                format!(
                    "{title}{}  {}",
                    pc.gray(S_BAR),
                    if chosen.is_empty() {
                        pc.dim("none")
                    } else {
                        chosen
                    }
                )
            }
            State::Cancel => {
                let label = self.chosen("cancelled").join(&pc.dim(", "));
                let tail = if label.trim().is_empty() {
                    String::new()
                } else {
                    format!("{label}\n{}", pc.gray(S_BAR))
                };
                format!("{title}{}  {tail}", pc.gray(S_BAR))
            }
            State::Error => {
                let footer = p
                    .error
                    .split('\n')
                    .enumerate()
                    .map(|(i, ln)| {
                        if i == 0 {
                            format!("{}  {}", pc.yellow(S_BAR_END), pc.yellow(ln))
                        } else {
                            format!("   {ln}")
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let bar = pc.yellow(S_BAR);
                format!(
                    "{title}{bar}  {}\n{footer}\n",
                    limit_options(p, &self.options, self.cursor, self.max_items, &style)
                        .join(&format!("\n{bar}  "))
                )
            }
            _ => {
                let bar = pc.cyan(S_BAR);
                format!(
                    "{title}{bar}  {}\n{}\n",
                    limit_options(p, &self.options, self.cursor, self.max_items, &style)
                        .join(&format!("\n{bar}  ")),
                    pc.cyan(S_BAR_END)
                )
            }
        }
    }
}
