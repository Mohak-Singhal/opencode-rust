//! Port of the `@clack/core` / `@clack/prompts` 1.0.0-alpha.1 prompt machinery used by the auth
//! flows: the `Prompt` keypress and render loop (`core/src/prompts/prompt.ts`: frames hard-wrapped
//! with `wrap-ansi` 8.1.0, redrawn from the first changed line, cursor hidden while active), the
//! `select`, `multiselect`, `text`, `password` and `autocomplete` prompts with their renderers and
//! `limitOptions`, upstream's integration picker (`cli/src/ui/integration-picker.ts`),
//! the node `readline` line editing that `text`/`password` sit on, and picocolors 1.1.1.
//!
//! Everything here is pure: prompts take parsed keypresses and return the bytes to write, so the
//! frames can be compared byte for byte with recorded clack output. `ui.rs` drives them on a TTY.

mod autocomplete;
mod confirm;
mod keys;
mod line;
mod select;
mod text;
mod wrap;

pub use autocomplete::{Autocomplete, IntegrationChoice, IntegrationPicker};
pub use confirm::Confirm;
pub use keys::{Key, parse_keys};
use line::Line;
pub use select::{MultiSelect, Opt, Select};
pub use text::{Password, Text};
pub use wrap::wrap;

// ---------------------------------------------------------------------------------------------
// picocolors 1.1.1

/// A picocolors instance (`createColors(enabled)`).
#[derive(Clone, Copy)]
pub struct Pc {
    pub on: bool,
}

impl Pc {
    fn f(&self, open: &str, close: &str, replace: &str, input: &str) -> String {
        if !self.on {
            return input.to_string();
        }
        // `string.indexOf(close, open.length)`, then every later occurrence replaced.
        let start = open.len().min(input.len());
        let Some(first) = input
            .get(start..)
            .and_then(|rest| rest.find(close))
            .map(|i| i + start)
        else {
            return format!("{open}{input}{close}");
        };
        let mut out = String::from(open);
        let mut cursor = 0;
        let mut index = Some(first);
        while let Some(i) = index {
            out.push_str(&input[cursor..i]);
            out.push_str(replace);
            cursor = i + close.len();
            index = input[cursor..].find(close).map(|j| j + cursor);
        }
        out.push_str(&input[cursor..]);
        out.push_str(close);
        out
    }
    pub fn reset(&self, s: &str) -> String {
        self.f("\x1b[0m", "\x1b[0m", "\x1b[0m", s)
    }
    pub fn bold(&self, s: &str) -> String {
        self.f("\x1b[1m", "\x1b[22m", "\x1b[22m\x1b[1m", s)
    }
    pub fn dim(&self, s: &str) -> String {
        self.f("\x1b[2m", "\x1b[22m", "\x1b[22m\x1b[2m", s)
    }
    pub fn inverse(&self, s: &str) -> String {
        self.f("\x1b[7m", "\x1b[27m", "\x1b[7m", s)
    }
    pub fn hidden(&self, s: &str) -> String {
        self.f("\x1b[8m", "\x1b[28m", "\x1b[8m", s)
    }
    pub fn strikethrough(&self, s: &str) -> String {
        self.f("\x1b[9m", "\x1b[29m", "\x1b[9m", s)
    }
    pub fn red(&self, s: &str) -> String {
        self.f("\x1b[31m", "\x1b[39m", "\x1b[31m", s)
    }
    pub fn green(&self, s: &str) -> String {
        self.f("\x1b[32m", "\x1b[39m", "\x1b[32m", s)
    }
    pub fn yellow(&self, s: &str) -> String {
        self.f("\x1b[33m", "\x1b[39m", "\x1b[33m", s)
    }
    pub fn cyan(&self, s: &str) -> String {
        self.f("\x1b[36m", "\x1b[39m", "\x1b[36m", s)
    }
    pub fn gray(&self, s: &str) -> String {
        self.f("\x1b[90m", "\x1b[39m", "\x1b[90m", s)
    }
    pub fn bg_white(&self, s: &str) -> String {
        self.f("\x1b[47m", "\x1b[49m", "\x1b[47m", s)
    }
}

// ---------------------------------------------------------------------------------------------
// glyphs (`prompts/src/common.ts`, unicode terminal)

pub const S_BAR: &str = "│";
pub const S_BAR_END: &str = "└";
const S_STEP_ACTIVE: &str = "◆";
const S_STEP_CANCEL: &str = "■";
const S_STEP_ERROR: &str = "▲";
const S_STEP_SUBMIT: &str = "◇";
const S_RADIO_ACTIVE: &str = "●";
const S_RADIO_INACTIVE: &str = "○";
const S_CHECKBOX_ACTIVE: &str = "◻";
const S_CHECKBOX_SELECTED: &str = "◼";
const S_CHECKBOX_INACTIVE: &str = "◻";
const S_PASSWORD_MASK: &str = "▪";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Initial,
    Active,
    Error,
    Submit,
    Cancel,
}

fn symbol(pc: Pc, state: State) -> String {
    match state {
        State::Initial | State::Active => pc.cyan(S_STEP_ACTIVE),
        State::Cancel => pc.red(S_STEP_CANCEL),
        State::Error => pc.yellow(S_STEP_ERROR),
        State::Submit => pc.green(S_STEP_SUBMIT),
    }
}

// ---------------------------------------------------------------------------------------------
// Prompt (`core/src/prompts/prompt.ts`)

/// What each prompt kind adds to `Prompt`.
pub trait Kind {
    /// `trackValue`: whether readline's line is the prompt's user input.
    fn track(&self) -> bool {
        false
    }
    fn on_cursor(&mut self, _action: &str) {}
    /// The `key` event: the lower-cased string and the key.
    fn on_key(&mut self, _ch: Option<&str>, _key: &Key) {}
    fn on_user_input(&mut self, _input: &str) {}
    /// The `confirm` event (`y`/`n` typed); true when the prompt handles it by submitting.
    fn on_confirm(&mut self, _yes: bool) -> bool {
        false
    }
    fn validate(&self) -> Option<String> {
        None
    }
    fn finalize(&mut self) {}
    fn render(&self, p: &Ctx) -> String;
}

/// The `Prompt` fields a renderer reads.
pub struct Ctx {
    pub pc: Pc,
    pub state: State,
    pub error: String,
    pub user_input: String,
    pub cursor: usize,
    /// `output.rows` when the output is a terminal (`limitOptions` uses 10 otherwise).
    pub rows: Option<usize>,
    /// `process.stdout.columns`.
    pub columns: Option<usize>,
}

pub struct Prompt<K: Kind> {
    pub kind: K,
    pub ctx: Ctx,
    line: Line,
    /// readline closed (ctrl+d on an empty line): it paused the input and left raw mode, so no
    /// further keypress reaches the prompt.
    closed: bool,
    prev_frame: String,
}

const CURSOR_HIDE: &str = "\x1b[?25l";
const CURSOR_SHOW: &str = "\x1b[?25h";

/// sisteransi `cursor.move(x, y)`.
fn move_cursor(x: i64, y: i64) -> String {
    let mut s = String::new();
    if x < 0 {
        s.push_str(&format!("\x1b[{}D", -x));
    } else if x > 0 {
        s.push_str(&format!("\x1b[{x}C"));
    }
    if y < 0 {
        s.push_str(&format!("\x1b[{}A", -y));
    } else if y > 0 {
        s.push_str(&format!("\x1b[{y}B"));
    }
    s
}

impl<K: Kind> Prompt<K> {
    pub fn new(kind: K, pc: Pc, columns: Option<usize>, rows: Option<usize>) -> Self {
        Prompt {
            kind,
            ctx: Ctx {
                pc,
                state: State::Initial,
                error: String::new(),
                user_input: String::new(),
                cursor: 0,
                rows,
                columns,
            },
            line: Line::default(),
            closed: false,
            prev_frame: String::new(),
        }
    }

    pub fn closed(&self) -> bool {
        self.closed
    }

    /// The output's `resize` event: render again at the new size.
    pub fn resize(&mut self, columns: Option<usize>, rows: Option<usize>) -> String {
        self.ctx.columns = columns;
        self.ctx.rows = rows;
        self.render()
    }

    pub fn done(&self) -> bool {
        matches!(self.ctx.state, State::Submit | State::Cancel)
    }

    fn set_user_input(&mut self, value: &str, write: bool) {
        self.ctx.user_input = value.to_string();
        self.kind.on_user_input(value);
        if write && self.kind.track() {
            self.line.insert(value);
            self.ctx.cursor = self.line.cursor;
        }
    }

    /// `prompt()` up to the first frame; `initial_user_input` is `initialUserInput`.
    pub fn start(&mut self, initial_user_input: Option<&str>) -> String {
        if let Some(v) = initial_user_input {
            self.set_user_input(v, true);
        }
        self.render()
    }

    /// `onKeypress(char, key)`: the bytes to write (the closing newline and cursor-show included).
    pub fn press(&mut self, key: &Key) -> String {
        let name = key.name.as_deref();
        // readline's own keypress listener runs first, for every prompt.
        if self.line.key(key) {
            self.closed = true;
        }
        if self.kind.track() && name != Some("return") {
            if name.is_some() && key.ch.as_deref() == Some("\t") {
                self.line.delete_left();
            }
            self.ctx.cursor = self.line.cursor;
            let text = self.line.text();
            self.set_user_input(&text, false);
        }
        if self.ctx.state == State::Error {
            self.ctx.state = State::Active;
        }
        if let Some(n) = name {
            if !self.kind.track() {
                let alias = match n {
                    "k" => Some("up"),
                    "j" => Some("down"),
                    "h" => Some("left"),
                    "l" => Some("right"),
                    "\x03" | "escape" => Some("cancel"),
                    _ => None,
                };
                if let Some(a) = alias {
                    self.kind.on_cursor(a);
                }
            }
            if matches!(
                n,
                "up" | "down" | "left" | "right" | "space" | "enter" | "cancel"
            ) {
                self.kind.on_cursor(n);
            }
        }
        let lower = key.ch.as_deref().map(str::to_lowercase);
        let mut out = String::new();
        // `confirm` submits from its listener: it moves up a line, closes (newline, cursor shown) and
        // unsubscribes everything, so the rest of this keypress only renders and closes again.
        let mut unsubscribed = false;
        if let Some(c @ ("y" | "n")) = lower.as_deref()
            && self.kind.on_confirm(c == "y")
        {
            out.push_str(&move_cursor(0, -1));
            self.ctx.state = State::Submit;
            out.push('\n');
            out.push_str(CURSOR_SHOW);
            unsubscribed = true;
        }
        if !unsubscribed {
            self.kind.on_key(lower.as_deref(), key);
        }
        if name == Some("return") {
            if let Some(problem) = self.kind.validate() {
                self.ctx.error = problem;
                self.ctx.state = State::Error;
                let input = self.ctx.user_input.clone();
                self.line.insert(&input);
            }
            if self.ctx.state != State::Error {
                self.ctx.state = State::Submit;
            }
        }
        let cancel = |v: &str| v == "\x03" || v == "escape";
        if key.ch.as_deref().is_some_and(cancel)
            || name.is_some_and(cancel)
            || cancel(&key.sequence)
        {
            self.ctx.state = State::Cancel;
        }
        if self.done() && !unsubscribed {
            self.kind.finalize();
        }
        out.push_str(&self.render());
        if self.done() {
            out.push('\n');
            if !unsubscribed {
                out.push_str(CURSOR_SHOW);
            }
        }
        out
    }

    fn render(&mut self) -> String {
        let frame = wrap(&self.kind.render(&self.ctx), self.ctx.columns);
        if frame == self.prev_frame {
            return String::new();
        }
        let mut out = String::new();
        if self.ctx.state == State::Initial {
            out.push_str(CURSOR_HIDE);
        } else {
            let prev: Vec<&str> = self.prev_frame.split('\n').collect();
            let next: Vec<&str> = frame.split('\n').collect();
            let diff: Vec<usize> = (0..prev.len().max(next.len()))
                .filter(|&i| prev.get(i) != next.get(i))
                .collect();
            // `restoreCursor`: the previous frame's height at the current width.
            let height = wrap(&self.prev_frame, self.ctx.columns).split('\n').count();
            out.push_str(&move_cursor(-999, -(height as i64 - 1)));
            if diff.len() == 1 {
                let line = diff[0];
                out.push_str(&move_cursor(0, line as i64));
                out.push_str("\x1b[2K\x1b[G");
                out.push_str(next.get(line).copied().unwrap_or(""));
                out.push_str(&move_cursor(0, next.len() as i64 - line as i64 - 1));
                self.prev_frame = frame;
                return out;
            }
            if diff.len() > 1 {
                let line = diff[0];
                out.push_str(&move_cursor(0, line as i64));
                out.push_str("\x1b[J");
                out.push_str(&next[line.min(next.len())..].join("\n"));
                self.prev_frame = frame;
                return out;
            }
            out.push_str("\x1b[J");
        }
        out.push_str(&frame);
        if self.ctx.state == State::Initial {
            self.ctx.state = State::Active;
        }
        self.prev_frame = frame;
        out
    }
}

#[cfg(all(test, feature = "upstream-fixtures"))]
mod tests;
