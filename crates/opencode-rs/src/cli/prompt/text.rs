//! The `Text` prompt (`String`, `Password` and `Hidden`).

use super::{
    Action, Handlers, Theme, UserInput, ansi, clear_output_with_error, js_len, render_error,
    render_prompt, reset_line,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextKind {
    Text,
    /// `Prompt.Password` (`Redacted` parameters, which opencode-rs's commands do not have).
    #[cfg_attr(not(test), allow(dead_code))]
    Password,
    /// `Prompt.Hidden`.
    #[cfg_attr(not(test), allow(dead_code))]
    Hidden,
}

pub type TextValidate = Box<dyn Fn(&str) -> Result<String, String>>;

pub struct Text {
    pub message: String,
    pub default: String,
    pub kind: TextKind,
    pub validate: TextValidate,
    pub theme: Theme,
}

/// Text state: the value and cursor in UTF-16 code units, like the JS string it ports.
#[derive(Clone, Debug)]
pub struct TextState {
    pub(super) cursor: usize,
    value: Vec<u16>,
    error: Option<String>,
}

impl Text {
    pub fn new(message: &str, kind: TextKind, theme: &Theme) -> Text {
        Text {
            message: message.into(),
            default: String::new(),
            kind,
            validate: Box::new(|v| Ok(v.to_string())),
            theme: theme.clone(),
        }
    }

    fn input(&self, state: &TextState, submitted: bool, plain: bool) -> String {
        let t = &self.theme;
        let text = String::from_utf16_lossy(&state.value);
        if plain {
            return match self.kind {
                TextKind::Hidden => String::new(),
                TextKind::Password => t.password_mask.repeat(state.value.len()),
                TextKind::Text => text,
            };
        }
        if state.value.is_empty() {
            return String::new();
        }
        let annotation: Vec<&str> = if state.error.is_some() {
            vec![t.error_color]
        } else if submitted {
            vec![t.submitted_color]
        } else {
            vec![ansi::UNDERLINED, t.primary_color]
        };
        match self.kind {
            TextKind::Hidden => String::new(),
            TextKind::Password => {
                t.annotate_symbol(&t.password_mask.repeat(state.value.len()), &annotation)
            }
            TextKind::Text => t.annotate(&text, &annotation),
        }
    }

    fn output(
        &self,
        state: &TextState,
        leading: &str,
        trailing: &str,
        plain: bool,
        submitted: bool,
    ) -> String {
        render_prompt(
            &self.input(state, submitted, plain),
            &self.message,
            leading,
            trailing,
            &self.theme,
            plain,
        )
    }

    fn next(state: &TextState, cursor: usize, value: Vec<u16>) -> Action<TextState, String> {
        let _ = state;
        Action::NextFrame(TextState {
            cursor,
            value,
            error: None,
        })
    }
}

impl Handlers for Text {
    type State = TextState;
    type Output = String;

    fn initial(&self) -> TextState {
        let value: Vec<u16> = self.default.encode_utf16().collect();
        TextState {
            cursor: value.len(),
            value,
            error: None,
        }
    }

    fn render(&self, state: &TextState, action: &Action<TextState, String>) -> String {
        let t = &self.theme;
        match action {
            Action::Beep => ansi::BEEP.into(),
            Action::NextFrame(state) => {
                let leading = t.annotate_symbol(t.prefix, &[t.primary_color]);
                let trailing = t.annotate_symbol(t.pointer_small, &[t.muted_color]);
                let prompt = self.output(state, &leading, &trailing, false, false);
                let error = render_error(state.error.as_deref(), t, false);
                let width = if self.kind == TextKind::Password {
                    js_len(t.password_mask)
                } else {
                    1
                } as i64;
                let offset = (state.cursor as i64 - state.value.len() as i64) * width;
                format!("{prompt}{error}{}", ansi::cursor_move(offset))
            }
            Action::Submit(_) => {
                let leading = t.annotate_symbol(t.tick, &[t.success_color]);
                let trailing = t.annotate_symbol(t.ellipsis, &[t.muted_color]);
                self.output(state, &leading, &trailing, false, true) + "\n"
            }
        }
    }

    fn process(&self, input: &UserInput, state: &TextState) -> Action<TextState, String> {
        if input.ctrl {
            return match input.name.as_str() {
                "u" => Text::next(state, 0, vec![]),
                "a" => Action::NextFrame(TextState {
                    cursor: 0,
                    error: None,
                    ..state.clone()
                }),
                "e" => Action::NextFrame(TextState {
                    cursor: state.value.len(),
                    error: None,
                    ..state.clone()
                }),
                _ => Action::Beep,
            };
        }
        match input.name.as_str() {
            "backspace" => {
                if state.cursor == 0 {
                    return Action::Beep;
                }
                let mut value = state.value[..state.cursor - 1].to_vec();
                value.extend_from_slice(&state.value[state.cursor..]);
                Text::next(state, state.cursor - 1, value)
            }
            "left" => {
                if state.cursor == 0 {
                    return Action::Beep;
                }
                Action::NextFrame(TextState {
                    cursor: state.cursor - 1,
                    error: None,
                    ..state.clone()
                })
            }
            "right" => {
                if state.cursor >= state.value.len() {
                    return Action::Beep;
                }
                Action::NextFrame(TextState {
                    cursor: state.cursor + 1,
                    error: None,
                    ..state.clone()
                })
            }
            "home" => Action::NextFrame(TextState {
                cursor: 0,
                error: None,
                ..state.clone()
            }),
            "end" => Action::NextFrame(TextState {
                cursor: state.value.len(),
                error: None,
                ..state.clone()
            }),
            "enter" | "return" => match (self.validate)(&String::from_utf16_lossy(&state.value)) {
                Ok(value) => Action::Submit(value),
                Err(error) => Action::NextFrame(TextState {
                    error: Some(error),
                    ..state.clone()
                }),
            },
            "tab" => {
                let default: Vec<u16> = self.default.encode_utf16().collect();
                if state.value == default {
                    return Action::Beep;
                }
                let value = if state.value.is_empty() {
                    default
                } else {
                    state.value.clone()
                };
                Text::next(state, value.len(), value)
            }
            _ => {
                let typed: Vec<u16> = input.text().encode_utf16().collect();
                let mut value = state.value[..state.cursor].to_vec();
                value.extend_from_slice(&typed);
                value.extend_from_slice(&state.value[state.cursor..]);
                Text::next(state, state.cursor + typed.len(), value)
            }
        }
    }

    fn clear(&self, state: &TextState, _: &Action<TextState, String>, columns: usize) -> String {
        let t = &self.theme;
        let error = render_error(state.error.as_deref(), t, true);
        clear_output_with_error(
            &self.output(state, t.prefix, t.pointer_small, true, false),
            columns,
            &error,
        ) + &reset_line()
    }
}
