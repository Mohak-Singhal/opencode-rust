//! The `Select` prompt: a scrolling list of choices.

use super::{
    Action, Handlers, Theme, UserInput, ansi, erase_text, js_len, render_prompt, reset_line,
};

#[derive(Clone, Debug, Default)]
pub struct Choice {
    pub title: String,
    pub description: Option<String>,
    pub disabled: bool,
}

pub struct Select {
    pub message: Option<String>,
    pub choices: Vec<Choice>,
    pub max_per_page: usize,
    pub theme: Theme,
}

/// `entriesToDisplay`.
fn entries_to_display(cursor: usize, total: usize, max: usize) -> (usize, usize) {
    let start = (total as i64 - max as i64)
        .min(cursor as i64 - (max / 2) as i64)
        .max(0) as usize;
    (start, (start + max).min(total))
}

impl Select {
    pub fn new(message: Option<&str>, choices: Vec<Choice>, theme: &Theme) -> Select {
        Select {
            message: message.map(String::from),
            choices,
            max_per_page: 10,
            theme: theme.clone(),
        }
    }

    fn output(&self, leading: &str, trailing: &str, plain: bool) -> Option<String> {
        self.message
            .as_ref()
            .map(|m| render_prompt("", m, leading, trailing, &self.theme, plain))
    }

    fn render_choices(&self, state: usize, plain: bool) -> String {
        let t = &self.theme;
        let (start, end) = entries_to_display(state, self.choices.len(), self.max_per_page);
        let mut docs = vec![];
        for index in start..end {
            let choice = &self.choices[index];
            let selected = state == index;
            let paging = t.paging_prefix(
                index == start && start > 0,
                index + 1 == end && end < self.choices.len(),
            );
            let blank = " ".repeat(js_len(t.pointer));
            let prefix = if plain {
                if selected {
                    format!("{}{paging}", t.pointer)
                } else {
                    format!("{paging}{blank}")
                }
            } else if choice.disabled {
                if selected {
                    t.annotate_symbol(t.pointer, &[ansi::BOLD, t.muted_color]) + &paging
                } else {
                    format!("{paging}{blank}")
                }
            } else if selected {
                t.annotate_symbol(t.pointer, &[t.primary_color]) + &paging
            } else {
                format!("{paging}{blank}")
            };
            let title = if plain {
                choice.title.clone()
            } else if selected {
                t.annotate(
                    &choice.title,
                    &[
                        ansi::UNDERLINED,
                        if choice.disabled {
                            t.muted_color
                        } else {
                            t.primary_color
                        },
                    ],
                )
            } else if choice.disabled {
                t.annotate(&choice.title, &[ansi::STRIKETHROUGH, t.muted_color])
            } else {
                choice.title.clone()
            };
            let description = match &choice.description {
                Some(d) if !choice.disabled && !d.is_empty() && selected => {
                    let text = format!("{}{d}", t.description_separator);
                    if plain {
                        text
                    } else {
                        t.annotate(&text, &[t.muted_color])
                    }
                }
                _ => String::new(),
            };
            docs.push(format!("{prefix}{title} {description}"));
        }
        docs.join("\n")
    }
}

fn with_header(header: Option<String>, body: String) -> String {
    match header {
        Some(h) => format!("{h}\n{body}"),
        None => body,
    }
}

impl Handlers for Select {
    type State = usize;
    type Output = usize;

    fn initial(&self) -> usize {
        0
    }

    fn render(&self, state: &usize, action: &Action<usize, usize>) -> String {
        let t = &self.theme;
        match action {
            Action::Beep => ansi::BEEP.into(),
            Action::NextFrame(state) => {
                let choices = self.render_choices(*state, false);
                let leading = t.annotate_symbol(t.prefix, &[t.primary_color]);
                let trailing = t.annotate_symbol(t.pointer_small, &[t.muted_color]);
                format!(
                    "{}{}",
                    ansi::CURSOR_HIDE,
                    with_header(self.output(&leading, &trailing, false), choices)
                )
            }
            Action::Submit(_) => {
                let selected = &self.choices[*state].title;
                let leading = t.annotate_symbol(t.tick, &[t.success_color]);
                let trailing = t.annotate_symbol(t.ellipsis, &[t.muted_color]);
                let msg = self.output(&leading, &trailing, false).unwrap_or(leading);
                format!("{msg} {}\n", t.annotate(selected, &[t.submitted_color]))
            }
        }
    }

    fn process(&self, input: &UserInput, state: &usize) -> Action<usize, usize> {
        let n = self.choices.len();
        match input.name.as_str() {
            "k" | "up" => Action::NextFrame(if *state == 0 { n - 1 } else { state - 1 }),
            "j" | "down" => Action::NextFrame(if *state + 1 == n { 0 } else { state + 1 }),
            "tab" => Action::NextFrame((state + 1) % n),
            "enter" | "return" => {
                if self.choices[*state].disabled {
                    Action::Beep
                } else {
                    Action::Submit(*state)
                }
            }
            _ => Action::Beep,
        }
    }

    fn clear(&self, state: &usize, _: &Action<usize, usize>, columns: usize) -> String {
        let t = &self.theme;
        let text = with_header(
            self.output(t.prefix, t.pointer_small, true),
            self.render_choices(*state, true),
        );
        erase_text(&text, columns) + &reset_line()
    }
}
