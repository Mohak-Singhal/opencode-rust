//! The `confirm` prompt (`core/src/prompts/confirm.ts`, `prompts/src/confirm.ts`).

use super::{Ctx, Kind, S_BAR, S_BAR_END, S_RADIO_ACTIVE, S_RADIO_INACTIVE, State, symbol};

pub struct Confirm {
    pub message: String,
    pub value: bool,
}

impl Confirm {
    pub fn new(message: &str, initial: bool) -> Confirm {
        Confirm {
            message: message.into(),
            value: initial,
        }
    }
}

impl Kind for Confirm {
    fn on_cursor(&mut self, _action: &str) {
        self.value = !self.value;
    }
    fn on_confirm(&mut self, yes: bool) -> bool {
        self.value = yes;
        true
    }
    fn render(&self, p: &Ctx) -> String {
        let pc = p.pc;
        let title = format!(
            "{}\n{}  {}\n",
            pc.gray(S_BAR),
            symbol(pc, p.state),
            self.message
        );
        let value = if self.value { "Yes" } else { "No" };
        match p.state {
            State::Submit => format!("{title}{}  {}", pc.gray(S_BAR), pc.dim(value)),
            State::Cancel => format!(
                "{title}{}  {}\n{}",
                pc.gray(S_BAR),
                pc.strikethrough(&pc.dim(value)),
                pc.gray(S_BAR)
            ),
            _ => {
                let option = |on: bool, label: &str| {
                    if on {
                        format!("{} {label}", pc.green(S_RADIO_ACTIVE))
                    } else {
                        format!("{} {}", pc.dim(S_RADIO_INACTIVE), pc.dim(label))
                    }
                };
                format!(
                    "{title}{}  {} {} {}\n{}\n",
                    pc.cyan(S_BAR),
                    option(self.value, "Yes"),
                    pc.dim("/"),
                    option(!self.value, "No"),
                    pc.cyan(S_BAR_END)
                )
            }
        }
    }
}
