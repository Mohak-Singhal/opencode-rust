//! The `text` and `password` prompts (`core/src/prompts/text.ts`, `password.ts`, `prompts/src/text.ts`,
//! `password.ts`).

use super::{Ctx, Kind, Pc, S_BAR, S_BAR_END, S_PASSWORD_MASK, State, symbol};

pub type Validate<'a> = &'a dyn Fn(Option<&str>) -> Option<String>;

pub struct Text<'a> {
    pub message: String,
    pub placeholder: Option<String>,
    pub default_value: Option<String>,
    pub value: Option<String>,
    pub validate: Option<Validate<'a>>,
}

impl<'a> Text<'a> {
    pub fn new(message: &str, validate: Option<Validate<'a>>) -> Text<'a> {
        Text {
            message: message.into(),
            placeholder: None,
            default_value: None,
            value: None,
            validate,
        }
    }
}

pub(super) fn input_with_cursor(pc: Pc, input: &str, cursor: usize) -> String {
    let chars: Vec<char> = input.chars().collect();
    if cursor >= chars.len() {
        return format!("{input}█");
    }
    let before: String = chars[..cursor].iter().collect();
    let after: String = chars[cursor + 1..].iter().collect();
    format!("{before}{}{after}", pc.inverse(&chars[cursor].to_string()))
}

impl Kind for Text<'_> {
    fn track(&self) -> bool {
        true
    }
    fn on_user_input(&mut self, input: &str) {
        self.value = Some(input.to_string());
    }
    fn validate(&self) -> Option<String> {
        self.validate.and_then(|v| v(self.value.as_deref()))
    }
    fn finalize(&mut self) {
        if self.value.as_deref().unwrap_or("").is_empty() {
            self.value = self.default_value.clone();
        }
        if self.value.is_none() {
            self.value = Some(String::new());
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
        let placeholder = match self.placeholder.as_deref().filter(|s| !s.is_empty()) {
            Some(ph) => {
                let mut chars = ph.chars();
                let first = chars.next().map(String::from).unwrap_or_default();
                format!("{}{}", pc.inverse(&first), pc.dim(chars.as_str()))
            }
            None => pc.inverse(&pc.hidden("_")),
        };
        let user_input = if p.user_input.is_empty() {
            placeholder
        } else if p.state == State::Submit {
            p.user_input.clone()
        } else {
            input_with_cursor(pc, &p.user_input, p.cursor)
        };
        let value = self.value.clone().unwrap_or_default();
        match p.state {
            State::Error => format!(
                "{}\n{}  {user_input}\n{}  {}\n",
                title.trim(),
                pc.yellow(S_BAR),
                pc.yellow(S_BAR_END),
                pc.yellow(&p.error)
            ),
            State::Submit => format!("{title}{}  {}", pc.gray(S_BAR), pc.dim(&value)),
            State::Cancel => {
                let tail = if value.trim().is_empty() {
                    String::new()
                } else {
                    format!("\n{}", pc.gray(S_BAR))
                };
                format!(
                    "{title}{}  {}{tail}",
                    pc.gray(S_BAR),
                    pc.strikethrough(&pc.dim(&value))
                )
            }
            _ => format!(
                "{title}{}  {user_input}\n{}\n",
                pc.cyan(S_BAR),
                pc.cyan(S_BAR_END)
            ),
        }
    }
}

pub struct Password<'a> {
    pub message: String,
    pub value: Option<String>,
    pub validate: Option<Validate<'a>>,
}

impl<'a> Password<'a> {
    pub fn new(message: &str, validate: Option<Validate<'a>>) -> Password<'a> {
        Password {
            message: message.into(),
            value: None,
            validate,
        }
    }
}

impl Kind for Password<'_> {
    fn track(&self) -> bool {
        true
    }
    fn on_user_input(&mut self, input: &str) {
        self.value = Some(input.to_string());
    }
    fn validate(&self) -> Option<String> {
        self.validate.and_then(|v| v(self.value.as_deref()))
    }
    fn render(&self, p: &Ctx) -> String {
        let pc = p.pc;
        let title = format!(
            "{}\n{}  {}\n",
            pc.gray(S_BAR),
            symbol(pc, p.state),
            self.message
        );
        let n = p.user_input.chars().count();
        let masked = S_PASSWORD_MASK.repeat(n);
        let user_input = if matches!(p.state, State::Submit | State::Cancel) {
            masked.clone()
        } else if p.cursor >= n {
            format!("{masked}{}", pc.inverse(&pc.hidden("_")))
        } else {
            format!(
                "{}{}{}",
                S_PASSWORD_MASK.repeat(p.cursor),
                pc.inverse(S_PASSWORD_MASK),
                S_PASSWORD_MASK.repeat(n - p.cursor - 1)
            )
        };
        match p.state {
            State::Error => format!(
                "{}\n{}  {masked}\n{}  {}\n",
                title.trim(),
                pc.yellow(S_BAR),
                pc.yellow(S_BAR_END),
                pc.yellow(&p.error)
            ),
            State::Submit => format!("{title}{}  {}", pc.gray(S_BAR), pc.dim(&masked)),
            State::Cancel => {
                let tail = if masked.is_empty() {
                    String::new()
                } else {
                    format!("\n{}", pc.gray(S_BAR))
                };
                format!(
                    "{title}{}  {}{tail}",
                    pc.gray(S_BAR),
                    pc.strikethrough(&pc.dim(&masked))
                )
            }
            _ => format!(
                "{title}{}  {user_input}\n{}\n",
                pc.cyan(S_BAR),
                pc.cyan(S_BAR_END)
            ),
        }
    }
}
