//! `effect/cli` 4.1.0 prompts (`Prompt.ts`, `internal/ansi.ts`) as the command wizard runs them through
//! `@effect/platform-node-shared` 4.1.0 `NodeTerminal`: `Confirm`, `Toggle`, `Select`, `String`,
//! `Password`, `Hidden`, `Int`, `Number` and `Date`, each a render/process/clear state machine driven by
//! [`run`] exactly like `runLoop` (render, read a key, beep / next frame / submit, clear the previous
//! frame by its plain text measured at the current width). Not clack: effect's prompts redraw the whole
//! frame on every key, never re-render on resize, and quit on escape, ctrl+c and ctrl+d.

mod confirm;
mod date;
mod number;
mod select;
mod terminal;
mod text;

pub use confirm::{Confirm, Toggle};
#[cfg_attr(not(test), allow(unused_imports))]
pub use date::{DatePrompt, Fields, JsDate};
pub use number::{Number, js_number};
pub use select::{Choice, Select};
pub use terminal::TtyTerminal;
#[cfg(test)]
pub use terminal::{ScriptTerminal, platform_figures};
pub use text::{Text, TextKind};

/// `internal/ansi.ts`.
pub mod ansi {
    pub const RESET: &str = "\x1b[0m";
    pub const BOLD: &str = "\x1b[1m";
    pub const ITALICIZED: &str = "\x1b[3m";
    pub const UNDERLINED: &str = "\x1b[4m";
    pub const STRIKETHROUGH: &str = "\x1b[9m";
    pub const CURSOR_SHOW: &str = "\x1b[?25h";
    pub const CURSOR_HIDE: &str = "\x1b[?25l";
    pub const CURSOR_LEFT: &str = "\x1b[G";
    pub const CURSOR_SAVE_POSITION: &str = "\x1b[s";
    pub const CURSOR_RESTORE_POSITION: &str = "\x1b[u";
    pub const ERASE_LINE: &str = "\x1b[2K";
    pub const BEEP: &str = "\x07";
    pub const RED: &str = "\x1b[31m";
    pub const GREEN: &str = "\x1b[32m";
    pub const MAGENTA: &str = "\x1b[35m";
    pub const WHITE: &str = "\x1b[37m";
    pub const BLACK_BRIGHT: &str = "\x1b[90m";
    pub const CYAN_BRIGHT: &str = "\x1b[96m";

    /// `annotate`: the styles, the text and a reset; the bare text when colors are off.
    pub fn annotate(colors: bool, text: &str, styles: &[&str]) -> String {
        if !colors {
            return text.to_string();
        }
        format!("{}{text}{RESET}", styles.concat())
    }

    /// `cursorTo(column)` (no row).
    pub fn cursor_to(column: i64) -> String {
        format!("\x1b[{}G", (column + 1).max(0))
    }

    pub fn cursor_down(lines: usize) -> String {
        format!("\x1b[{lines}B")
    }

    /// `cursorMove(column)` (row 0).
    pub fn cursor_move(column: i64) -> String {
        if column > 0 {
            format!("\x1b[{column}C")
        } else if column < 0 {
            format!("\x1b[{}D", -column)
        } else {
            String::new()
        }
    }

    pub fn erase_lines(rows: usize) -> String {
        let mut command = String::new();
        for i in 0..rows {
            command.push_str("\x1b[2K");
            if i + 1 < rows {
                command.push_str("\x1b[1A");
            }
        }
        if rows > 0 {
            command.push_str("\x1b[G");
        }
        command
    }

    /// `detectColors`, the default `Prompt.Theme` colors (read once): stdout is a TTY and `NO_COLOR` is unset
    /// or empty. Unlike help (`TerminalCapabilities`), `FORCE_COLOR` and `TERM=dumb` play no part.
    pub fn detect_colors() -> bool {
        crate::term::stdout_is_tty()
            && std::env::var("NO_COLOR")
                .map(|v| v.is_empty())
                .unwrap_or(true)
    }
}

/// JS `string.length` (UTF-16 code units).
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `Prompt.Theme` (the platform defaults of `makeTheme`).
#[derive(Clone, Debug)]
pub struct Theme {
    pub prefix: &'static str,
    pub pointer: &'static str,
    pub pointer_small: &'static str,
    pub ellipsis: &'static str,
    pub tick: &'static str,
    pub arrow_up: &'static str,
    pub arrow_down: &'static str,
    pub description_separator: &'static str,
    pub password_mask: &'static str,
    pub toggle_separator: &'static str,
    pub primary_color: &'static str,
    pub muted_color: &'static str,
    pub success_color: &'static str,
    pub error_color: &'static str,
    pub submitted_color: &'static str,
    pub colors: bool,
}

impl Theme {
    /// `defaultTheme`, or `windowsTheme` on Windows.
    pub fn new(colors: bool) -> Theme {
        let windows = cfg!(windows);
        Theme {
            prefix: "?",
            pointer: if windows { ">" } else { "❯" },
            pointer_small: if windows { "»" } else { "›" },
            ellipsis: if windows { "..." } else { "…" },
            tick: if windows { "√" } else { "✔" },
            arrow_up: "↑",
            arrow_down: "↓",
            description_separator: "- ",
            password_mask: "*",
            toggle_separator: "/",
            primary_color: ansi::CYAN_BRIGHT,
            muted_color: ansi::BLACK_BRIGHT,
            success_color: ansi::GREEN,
            error_color: ansi::RED,
            submitted_color: ansi::WHITE,
            colors,
        }
    }

    fn annotate(&self, text: &str, styles: &[&str]) -> String {
        ansi::annotate(self.colors, text, styles)
    }

    fn annotate_error_line(&self, line: &str) -> String {
        self.annotate(line, &[ansi::ITALICIZED, self.error_color])
    }

    fn annotate_symbol(&self, symbol: &str, styles: &[&str]) -> String {
        if symbol.is_empty() {
            String::new()
        } else {
            self.annotate(symbol, styles)
        }
    }

    fn paging_prefix(&self, show_up: bool, show_down: bool) -> String {
        let width = js_len(self.arrow_up).max(js_len(self.arrow_down));
        let pad = |s: &str| format!("{s}{}", " ".repeat(width.saturating_sub(js_len(s))));
        if show_up {
            pad(self.arrow_up)
        } else if show_down {
            pad(self.arrow_down)
        } else {
            " ".repeat(width)
        }
    }
}

fn separate_symbol(symbol: &str, text: &str) -> String {
    if symbol.is_empty() {
        text.to_string()
    } else {
        format!("{symbol} {text}")
    }
}

/// `text.split(/\r?\n/)`.
fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect()
}

/// `renderPrompt`: `<leading> <message> <trailing> <confirm>`, the message bold unless plain.
fn render_prompt(
    confirm: &str,
    message: &str,
    leading: &str,
    trailing: &str,
    theme: &Theme,
    plain: bool,
) -> String {
    let prefix = if leading.is_empty() {
        String::new()
    } else {
        format!("{leading} ")
    };
    let lines: Vec<String> = split_lines(message)
        .into_iter()
        .map(|line| {
            if plain {
                line.to_string()
            } else {
                theme.annotate(line, &[ansi::BOLD])
            }
        })
        .collect();
    let mut output = prefix + &lines.join("\n");
    if !trailing.is_empty() {
        output.push(' ');
        output.push_str(trailing);
    }
    if !confirm.is_empty() {
        output.push(' ');
        output.push_str(confirm);
    } else if !trailing.is_empty() {
        output.push(' ');
    }
    output
}

/// `eraseText`: clears every row the plain `text` takes at `columns`.
fn erase_text(text: &str, columns: usize) -> String {
    if columns == 0 {
        return format!("{}{}", ansi::ERASE_LINE, ansi::cursor_to(0));
    }
    let rows: usize = split_lines(text)
        .iter()
        .map(|line| 1 + js_len(line).saturating_sub(1) / columns)
        .sum();
    ansi::erase_lines(rows)
}

/// `lines`: rows the text takes (`ceil(length / columns)` per line).
fn count_lines(text: &str, columns: usize) -> usize {
    let lines = split_lines(text);
    if columns == 0 {
        return lines.len();
    }
    lines
        .iter()
        .map(|line| js_len(line).div_ceil(columns))
        .sum()
}

fn clear_output_with_error(output: &str, columns: usize, error: &str) -> String {
    if !error.is_empty() {
        return ansi::cursor_down(count_lines(error, columns))
            + &erase_text(&format!("\n{error}"), columns)
            + &erase_text(output, columns);
    }
    erase_text(output, columns)
}

/// The error lines under a prompt (saved cursor, newline, pointer + italic error, restored cursor), or the
/// plain text the clear step measures.
fn render_error(error: Option<&str>, theme: &Theme, plain: bool) -> String {
    let Some(error) = error else {
        return String::new();
    };
    let lines = split_lines(error);
    if plain {
        return separate_symbol(theme.pointer_small, &lines.join("\n"));
    }
    let prefix = theme.annotate_symbol(theme.pointer_small, &[theme.error_color]);
    let lines: Vec<String> = lines.iter().map(|l| theme.annotate_error_line(l)).collect();
    format!(
        "{}\n{}{}",
        ansi::CURSOR_SAVE_POSITION,
        separate_symbol(&prefix, &lines.join("\n")),
        ansi::CURSOR_RESTORE_POSITION
    )
}

fn reset_line() -> String {
    format!("{}{}", ansi::ERASE_LINE, ansi::CURSOR_LEFT)
}

// ---------------------------------------------------------------------------------------------
// input and the run loop

/// `Terminal.UserInput`: the keypress string (absent for escape sequences) and the key.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UserInput {
    pub input: Option<String>,
    pub name: String,
    pub ctrl: bool,
    pub meta: bool,
    pub shift: bool,
}

impl UserInput {
    pub fn from_key(k: &crate::clack::Key) -> UserInput {
        UserInput {
            input: k.ch.clone(),
            name: k.name.clone().unwrap_or_default(),
            ctrl: k.ctrl,
            meta: k.meta,
            shift: k.shift,
        }
    }

    fn text(&self) -> &str {
        self.input.as_deref().unwrap_or("")
    }
}

/// `NodeTerminal`'s `defaultShouldQuit`: escape, ctrl+c and ctrl+d end the input.
pub fn should_quit(input: &UserInput) -> bool {
    input.name == "escape" || (input.ctrl && (input.name == "c" || input.name == "d"))
}

/// The `Terminal` service as the prompts and the wizard use it.
pub trait Terminal {
    /// `stdout.columns ?? 0`.
    fn columns(&mut self) -> usize;
    /// A new `readInput` queue for one prompt: keys read for an earlier prompt are gone.
    fn begin(&mut self);
    /// The next keypress; `None` once the queue is done (a quit key was read, or the input ended).
    fn read_input(&mut self) -> Option<UserInput>;
    /// `terminal.display` (stdout).
    fn display(&mut self, s: &str);
    /// `Console.log(s)` (stdout).
    fn log(&mut self, s: &str) {
        self.display(&format!("{s}\n"));
    }
}

/// `Terminal.QuitError`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Quit;

pub enum Action<S, O> {
    Beep,
    NextFrame(S),
    Submit(O),
}

/// `Prompt.Handlers` of a `Custom` prompt.
pub trait Handlers {
    type State: Clone;
    type Output: Clone;
    fn initial(&self) -> Self::State;
    fn render(&self, state: &Self::State, action: &Action<Self::State, Self::Output>) -> String;
    fn process(&self, input: &UserInput, state: &Self::State) -> Action<Self::State, Self::Output>;
    /// Clears the frame of `state` before the next one; `action` is what replaces it (a `Date` prompt's
    /// parts are edited in place upstream, so the old frame is measured with the new value).
    fn clear(
        &self,
        state: &Self::State,
        action: &Action<Self::State, Self::Output>,
        columns: usize,
    ) -> String;
}

/// `Prompt.run` (`runLoop`): renders, reads keys and processes them until the prompt submits; the cursor
/// is shown again however it ends.
pub fn run<H: Handlers>(prompt: &H, term: &mut dyn Terminal) -> Result<H::Output, Quit> {
    term.begin();
    let mut state = prompt.initial();
    let mut action = Action::NextFrame(state.clone());
    let mut clear = String::new();
    let result = loop {
        let msg = prompt.render(&state, &action);
        term.display(&format!("{clear}{msg}"));
        clear.clear();
        let Some(input) = term.read_input() else {
            break Err(Quit);
        };
        action = prompt.process(&input, &state);
        match &action {
            Action::Beep => continue,
            Action::NextFrame(next) => {
                let columns = term.columns();
                clear = prompt.clear(&state, &action, columns);
                state = next.clone();
            }
            Action::Submit(value) => {
                let columns = term.columns();
                let clear = prompt.clear(&state, &action, columns);
                let msg = prompt.render(&state, &action);
                term.display(&format!("{clear}{msg}"));
                break Ok(value.clone());
            }
        }
    };
    term.display(ansi::CURSOR_SHOW);
    result
}

// ---------------------------------------------------------------------------------------------
// Confirm

#[cfg(test)]
mod tests;
