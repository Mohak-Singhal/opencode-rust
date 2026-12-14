//! Terminal backends for [`run`]: the real TTY and a scripted one for tests.

use super::{Terminal, UserInput, should_quit};

use std::collections::VecDeque;

/// `NodeTerminal` on the process's stdin/stdout: keypresses as node's `readline` parses them (50 ms
/// escape timeout), raw mode while the wizard reads keys, the end of input ending every later prompt.
pub struct TtyTerminal {
    buf: Vec<u8>,
    queue: VecDeque<UserInput>,
    /// The current prompt's queue was ended by a quit key.
    done: bool,
    /// stdin reached its end (`inputEnded`).
    eof: bool,
    #[cfg(unix)]
    raw: Option<crate::ui::RawMode>,
}

impl Default for TtyTerminal {
    fn default() -> Self {
        TtyTerminal::new()
    }
}

impl TtyTerminal {
    pub fn new() -> TtyTerminal {
        TtyTerminal {
            buf: vec![],
            queue: VecDeque::new(),
            done: false,
            eof: false,
            #[cfg(unix)]
            raw: None,
        }
    }

    /// Leaves raw mode (the `RcRef` idle release once no prompt reads keys).
    pub fn release(&mut self) {
        #[cfg(unix)]
        {
            self.raw = None;
        }
    }

    fn fill(&mut self) {
        use std::io::Read;
        loop {
            if !crate::ui::wait_input() {
                continue;
            }
            let mut chunk = [0u8; 256];
            match std::io::stdin().read(&mut chunk) {
                Ok(0) | Err(_) => {
                    self.eof = true;
                    return;
                }
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                    let mut keys = crate::clack::parse_keys(&mut self.buf, false);
                    if !self.buf.is_empty() && !crate::ui::input_within(50) {
                        keys.extend(crate::clack::parse_keys(&mut self.buf, true));
                    }
                    for key in keys {
                        let input = UserInput::from_key(&key);
                        let quit = should_quit(&input);
                        self.queue.push_back(input);
                        if quit {
                            // `Queue.endUnsafe`: later keys of the chunk are dropped.
                            self.done = true;
                            break;
                        }
                    }
                    if self.done || !self.queue.is_empty() {
                        return;
                    }
                }
            }
        }
    }
}

impl Terminal for TtyTerminal {
    fn columns(&mut self) -> usize {
        crate::term::columns().unwrap_or(0)
    }

    fn begin(&mut self) {
        self.queue.clear();
        self.done = false;
        #[cfg(unix)]
        if !self.eof && self.raw.is_none() && crate::term::stdin_is_tty() {
            self.raw = crate::ui::RawMode::enter();
        }
    }

    fn read_input(&mut self) -> Option<UserInput> {
        loop {
            if let Some(input) = self.queue.pop_front() {
                return Some(input);
            }
            if self.done || self.eof {
                return None;
            }
            self.fill();
        }
    }

    fn display(&mut self, s: &str) {
        crate::term::write_stdout(s);
    }
}

/// A scripted terminal for tests: each chunk is what one read of the terminal returns, parsed into
/// keypresses like the TTY's; keys of a chunk left when a prompt ends are gone, like [`TtyTerminal`]'s.
#[cfg(test)]
pub struct ScriptTerminal {
    chunks: VecDeque<Vec<UserInput>>,
    queue: VecDeque<UserInput>,
    done: bool,
    pub columns: usize,
    pub out: String,
}

#[cfg(test)]
impl ScriptTerminal {
    /// Chunks as the bytes a terminal sends (`"\r"`, `"\x1b[B"`, `"\x03"`, ...).
    pub fn new<S: AsRef<str>>(chunks: &[S], columns: usize) -> ScriptTerminal {
        let chunks = chunks
            .iter()
            .map(|chunk| {
                let mut buf = chunk.as_ref().as_bytes().to_vec();
                crate::clack::parse_keys(&mut buf, true)
                    .iter()
                    .map(UserInput::from_key)
                    .collect()
            })
            .collect();
        ScriptTerminal {
            chunks,
            queue: VecDeque::new(),
            done: false,
            columns,
            out: String::new(),
        }
    }
}

/// Expected prompt text, written with `defaultTheme`'s figures, as this platform's theme draws it: `windowsTheme`'s
/// figures on Windows.
#[cfg(test)]
pub fn platform_figures(text: &str) -> String {
    if !cfg!(windows) {
        return text.to_string();
    }
    text.replace('❯', ">")
        .replace('›', "»")
        .replace('…', "...")
        .replace('✔', "√")
}

#[cfg(test)]
impl Terminal for ScriptTerminal {
    fn columns(&mut self) -> usize {
        self.columns
    }
    fn begin(&mut self) {
        self.queue.clear();
        self.done = false;
    }
    fn read_input(&mut self) -> Option<UserInput> {
        loop {
            if let Some(input) = self.queue.pop_front() {
                return Some(input);
            }
            if self.done {
                return None;
            }
            for input in self.chunks.pop_front()? {
                let quit = should_quit(&input);
                self.queue.push_back(input);
                if quit {
                    self.done = true;
                    break;
                }
            }
        }
    }
    fn display(&mut self, s: &str) {
        self.out.push_str(s);
    }
}
