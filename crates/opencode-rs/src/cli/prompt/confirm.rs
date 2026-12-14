//! The `Confirm` and `Toggle` yes/no prompts.

use super::{
    Action, Handlers, Theme, UserInput, ansi, erase_text, render_prompt, reset_line,
    separate_symbol,
};

pub struct Confirm {
    pub message: String,
    pub initial: bool,
    pub label_confirm: String,
    pub label_deny: String,
    pub placeholder_confirm: String,
    pub placeholder_deny: String,
    pub theme: Theme,
}

impl Confirm {
    /// `Prompt.Confirm({ message, initial })` with the default labels and placeholders.
    pub fn new(message: &str, initial: bool, theme: &Theme) -> Confirm {
        Confirm {
            message: message.into(),
            initial,
            label_confirm: "yes".into(),
            label_deny: "no".into(),
            placeholder_confirm: "(Y/n)".into(),
            placeholder_deny: "(y/N)".into(),
            theme: theme.clone(),
        }
    }

    fn placeholder(&self, value: bool) -> &str {
        if value {
            &self.placeholder_confirm
        } else {
            &self.placeholder_deny
        }
    }
}

impl Handlers for Confirm {
    type State = bool;
    type Output = bool;

    fn initial(&self) -> bool {
        self.initial
    }

    fn render(&self, _: &bool, action: &Action<bool, bool>) -> String {
        let t = &self.theme;
        match action {
            Action::Beep => ansi::BEEP.into(),
            Action::NextFrame(state) => {
                let leading = t.annotate_symbol(t.prefix, &[t.primary_color]);
                let trailing = t.annotate_symbol(t.pointer_small, &[t.muted_color]);
                let confirm = t.annotate(self.placeholder(*state), &[t.muted_color]);
                format!(
                    "{}{}",
                    ansi::CURSOR_HIDE,
                    render_prompt(&confirm, &self.message, &leading, &trailing, t, false)
                )
            }
            Action::Submit(value) => {
                let leading = t.annotate_symbol(t.tick, &[t.success_color]);
                let trailing = t.annotate_symbol(t.ellipsis, &[t.muted_color]);
                let label = if *value {
                    &self.label_confirm
                } else {
                    &self.label_deny
                };
                render_prompt(label, &self.message, &leading, &trailing, t, false) + "\n"
            }
        }
    }

    fn process(&self, input: &UserInput, _: &bool) -> Action<bool, bool> {
        if input.name == "enter" || input.name == "return" {
            return Action::Submit(self.initial);
        }
        // `/^y|t$/` and `/^n|f$/`: starts with y / ends with t, starts with n / ends with f.
        let value = input.text().to_lowercase();
        if value.starts_with('y') || value.ends_with('t') {
            return Action::Submit(true);
        }
        if value.starts_with('n') || value.ends_with('f') {
            return Action::Submit(false);
        }
        Action::Beep
    }

    fn clear(&self, state: &bool, _: &Action<bool, bool>, columns: usize) -> String {
        let t = &self.theme;
        let text = render_prompt(
            self.placeholder(*state),
            &self.message,
            t.prefix,
            t.pointer_small,
            t,
            true,
        );
        erase_text(&text, columns) + &reset_line()
    }
}

// ---------------------------------------------------------------------------------------------
// Toggle

pub struct Toggle {
    pub message: String,
    pub initial: bool,
    pub active: String,
    pub inactive: String,
    pub theme: Theme,
}

impl Toggle {
    fn render_toggle(&self, value: bool, submitted: bool) -> String {
        let t = &self.theme;
        let separator = t.annotate_symbol(t.toggle_separator, &[t.muted_color]);
        let selected = [
            ansi::UNDERLINED,
            if submitted {
                t.submitted_color
            } else {
                t.primary_color
            },
        ];
        let inactive = if value {
            self.inactive.clone()
        } else {
            t.annotate(&self.inactive, &selected)
        };
        let active = if value {
            t.annotate(&self.active, &selected)
        } else {
            self.active.clone()
        };
        format!("{active} {}", separate_symbol(&separator, &inactive))
    }
}

impl Handlers for Toggle {
    type State = bool;
    type Output = bool;

    fn initial(&self) -> bool {
        self.initial
    }

    fn render(&self, state: &bool, action: &Action<bool, bool>) -> String {
        let t = &self.theme;
        match action {
            Action::Beep => ansi::BEEP.into(),
            Action::NextFrame(_) => {
                let leading = t.annotate_symbol(t.prefix, &[t.primary_color]);
                let trailing = t.annotate_symbol(t.pointer_small, &[t.muted_color]);
                let toggle = self.render_toggle(*state, false);
                format!(
                    "{}{}",
                    ansi::CURSOR_HIDE,
                    render_prompt(&toggle, &self.message, &leading, &trailing, t, false)
                )
            }
            Action::Submit(_) => {
                let leading = t.annotate_symbol(t.tick, &[t.success_color]);
                let trailing = t.annotate_symbol(t.ellipsis, &[t.muted_color]);
                let toggle = self.render_toggle(*state, true);
                render_prompt(&toggle, &self.message, &leading, &trailing, t, false) + "\n"
            }
        }
    }

    fn process(&self, input: &UserInput, state: &bool) -> Action<bool, bool> {
        match input.name.as_str() {
            "0" | "j" | "delete" | "right" | "down" => Action::NextFrame(false),
            "1" | "k" | "left" | "up" => Action::NextFrame(true),
            // `" "` never matches: readline names the space key "space".
            " " | "tab" => Action::NextFrame(!state),
            "enter" | "return" => Action::Submit(*state),
            _ => Action::Beep,
        }
    }

    fn clear(&self, _: &bool, _: &Action<bool, bool>, columns: usize) -> String {
        let t = &self.theme;
        let toggle = format!(
            "{} {}",
            self.active,
            separate_symbol(t.toggle_separator, &self.inactive)
        );
        let text = render_prompt(&toggle, &self.message, t.prefix, t.pointer_small, t, true);
        erase_text(&text, columns) + &reset_line()
    }
}
