//! The prompt composer (`src/mini/footer.prompt.tsx`): `createPromptState` (draft, mention parts
//! tracked by virtual extmarks, history, `@`/`/` autocomplete, shell mode, submit rules) and
//! `RunPromptBody` (the `┃` rail and the textarea).

use super::cell::{Buffer, Color, StyledChunk};
use super::fuzzysort;
use super::menu::{FOOTER_COMPACT_WIDTH, FOOTER_MENU_ROWS, MenuItem, MenuState};
use super::prompt_shared::*;
use super::text::{WrapMode, layout};
use super::textarea::TextArea;
use super::types::*;
use super::util::{
    mention_trigger_index, parse_file_line_range, parse_slash_head, slash_trigger_index,
    strip_file_line_range,
};
use crate::util::locale;

mod actions;
mod draft;
mod options;

pub const TEXTAREA_MIN_ROWS: usize = 1;
pub const TEXTAREA_MAX_ROWS: usize = 6;
pub const PROMPT_MAX_ROWS: usize = TEXTAREA_MAX_ROWS + FOOTER_MENU_ROWS;
const MARK_TYPE: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct PromptLayout {
    pub padding: usize,
    pub textarea: usize,
    pub menu: usize,
    pub images: usize,
    pub rows: usize,
}

/// `footerPromptLayout(height, lines, options, statusRows, images)`.
pub fn footer_prompt_layout(
    height: usize,
    lines: usize,
    options: usize,
    status_rows: usize,
    images: bool,
) -> PromptLayout {
    let padding = if height >= PROMPT_MAX_ROWS + 4 { 1 } else { 0 };
    let available = (height as i64 - 1 - status_rows as i64 - padding as i64 * 2).max(1) as usize;
    let preview = if images && options == 0 {
        4.min(available as i64 - TEXTAREA_MAX_ROWS.min(lines.max(1)) as i64)
    } else {
        0
    };
    let image_rows = if preview >= 3 { preview as usize } else { 0 };
    let textarea = 1.max(TEXTAREA_MAX_ROWS.min(
        (available as i64 - image_rows as i64 - if options > 0 { 1 } else { 0 }).max(1) as usize,
    ));
    let rows = textarea.min(lines.max(1));
    let menu = if options > 0 {
        1.max(
            FOOTER_MENU_ROWS
                .min(options)
                .min(available.saturating_sub(rows)),
        )
    } else {
        0
    };
    PromptLayout {
        padding,
        textarea,
        menu,
        images: image_rows,
        rows: rows + menu + image_rows,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum OptionKind {
    Mention {
        value: String,
        part: PromptPart,
        directory: bool,
    },
    Slash {
        name: String,
        action: Option<&'static str>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct PromptOption {
    pub item: MenuItem,
    pub kind: OptionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuMode {
    Off,
    Mention,
    Slash,
}

/// What the composer asks of its host (the footer).
pub trait Host {
    fn agents(&self) -> &[RunAgent];
    fn references(&self) -> &[RunReference];
    fn commands(&self) -> Option<&[RunCommand]>;
    fn state(&self) -> &FooterState;
    fn queued_prompts(&self) -> Vec<QueuedPrompt>;
    fn directory(&self) -> String;
    fn term_height(&self) -> usize;
    fn mono(&self) -> bool;
    /// `onSubmit`: true when the prompt was accepted.
    fn submit(&mut self, prompt: RunPrompt) -> bool;
    fn cycle(&mut self);
    fn interrupt(&mut self) -> bool;
    fn editor_open(&mut self, value: String);
    fn input_clear(&mut self);
    fn exit_request(&mut self) -> bool;
    fn exit(&mut self);
    fn settings(&mut self);
    fn status(&mut self, text: String);
    fn queued_steer(&mut self, inbox_id: String);
    /// Search files for a mention query; the result comes back for `query` (`set_files`), the search uses
    /// `parseFileLineRange(query).base`.
    fn find_files(&mut self, query: String);
    fn paste_clipboard(&mut self);
}

pub struct Composer {
    pub area: TextArea,
    pub shell: bool,
    /// `prompt.image_preview`.
    pub image_preview: bool,
    /// The image boxes the last render drew: `(source, x, y, width, height)` in footer cells.
    pub placed: Vec<(String, u16, u16, u16, u16)>,
    history: PromptHistory,
    draft: RunPrompt,
    /// The draft's caret while the prompt is not shown (`draftCursor`, 2.3.0 #63260).
    draft_cursor: usize,
    stash: RunPrompt,
    parts: Vec<PromptPart>,
    marks: Vec<(u32, usize)>,
    pub mode: MenuMode,
    at: usize,
    pub query: String,
    pub menu: MenuState,
    files: Vec<String>,
    files_query: Option<String>,
    submitting: bool,
    lines: usize,
    pub status_rows: usize,
    /// The textarea width of the last render.
    pub width: usize,
    prev_view: String,
    /// A draft for the editor round trip.
    editing: Option<RunPrompt>,
    /// The placeholder shown while empty (its wrapped rows count as textarea lines).
    pub placeholder: String,
}

fn empty_prompt(shell: bool) -> RunPrompt {
    RunPrompt {
        shell,
        ..Default::default()
    }
}

/// `parseSlashCommand(text, commands)`.
enum Parsed {
    None,
    Pending,
    Command(PromptCommand),
}

fn parse_slash_command(text: &str, commands: Option<&[RunCommand]>) -> Parsed {
    let Some(head) = parse_slash_head(text) else {
        return Parsed::None;
    };
    if head.name.is_empty() {
        return Parsed::None;
    }
    let Some(commands) = commands else {
        return Parsed::Pending;
    };
    let Some(item) = commands.iter().find(|c| c.name == head.name) else {
        return Parsed::None;
    };
    Parsed::Command(PromptCommand {
        name: head.name,
        arguments: head.arguments,
        source: item.source.clone(),
    })
}

/// `selectedCommand(text, command)`.
pub fn selected_command(text: &str, command: Option<&PromptCommand>) -> Option<PromptCommand> {
    let command = command?;
    let head = parse_slash_head(text)?;
    if head.name != command.name {
        return None;
    }
    Some(PromptCommand {
        name: command.name.clone(),
        arguments: head.arguments,
        source: command.source.clone(),
    })
}

fn file_url(path: &str) -> String {
    let mut out = String::from("file://");
    for b in path.bytes() {
        match b {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'/'
            | b'-'
            | b'_'
            | b'.'
            | b'~'
            | b'!'
            | b'$'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b':'
            | b'@' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

impl Default for Composer {
    fn default() -> Self {
        Composer::new(&[])
    }
}

impl Composer {
    pub fn new(history: &[RunPrompt]) -> Composer {
        Composer {
            area: TextArea::new(),
            shell: false,
            image_preview: false,
            placed: Vec::new(),
            history: create_prompt_history(history),
            draft: RunPrompt::default(),
            stash: RunPrompt::default(),
            parts: Vec::new(),
            marks: Vec::new(),
            mode: MenuMode::Off,
            at: 0,
            query: String::new(),
            menu: MenuState::default(),
            files: Vec::new(),
            files_query: None,
            submitting: false,
            lines: 1,
            status_rows: 1,
            width: 1,
            prev_view: "prompt".into(),
            draft_cursor: 0,
            editing: None,
            placeholder: String::new(),
        }
    }

    pub fn set_history(&mut self, history: &[RunPrompt]) {
        self.history = create_prompt_history(history);
    }

    pub fn visible(&self) -> bool {
        self.mode != MenuMode::Off
    }

    /// `placeholder()`: text (muted) or empty.
    pub fn placeholder(&self, first: bool, mono: bool) -> String {
        if self.shell {
            return "Run a command… \"git status\"".into();
        }
        if !first {
            return String::new();
        }
        format!(
            "Ask anything, / for commands, @ for context{}",
            if mono { "..." } else { "…" }
        )
    }

    /// Render `RunPromptBody` at (0, y) of `buf`: padding, the rail and the textarea. Returns the
    /// cursor position when the composer is focused.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        y: usize,
        width: usize,
        l: &PromptLayout,
        rail: Color,
        text: Color,
        muted: Color,
        mono: bool,
        placeholder: &str,
    ) -> (usize, usize) {
        let inner = width.saturating_sub(4).max(1);
        self.width = inner;
        let rows = self.area.rows(inner, text);
        let visible = l
            .textarea
            .min(self.visual_rows().max(1))
            .max(TEXTAREA_MIN_ROWS);
        let (crow, ccol) = self.area.visual_cursor(inner);
        let scroll = if crow >= visible {
            crow + 1 - visible
        } else {
            0
        };
        let top = y + l.padding;
        self.placed.clear();
        if l.images > 0 {
            // The previews' row above the textarea: up to three boxes `images * 2` wide, then `+N more`.
            let images = self.images();
            let more = (images.len() > 3).then(|| format!("+{} more", images.len() - 3));
            let mut basis: Vec<f64> = vec![l.images as f64 * 2.0; images.len().min(3)];
            if let Some(m) = &more {
                basis.push(super::cell::str_width(m) as f64);
            }
            let boxes = crate::ui::images::row_layout(&basis, 1.0, inner as f64);
            for r in 0..l.images {
                buf.draw_chunks(
                    0,
                    (top + r) as i32,
                    &[StyledChunk::plain(if mono { "|" } else { "┃" }, rail)],
                    1,
                );
            }
            for (i, uri) in images.iter().take(3).enumerate() {
                let (bx, bw) = boxes[i];
                self.placed
                    .push((uri.clone(), 2 + bx, top as u16, bw, l.images as u16));
            }
            if let Some(m) = more {
                let (bx, bw) = boxes[boxes.len() - 1];
                buf.draw_chunks(
                    2 + bx as i32,
                    top as i32,
                    &[StyledChunk::plain(&m, muted)],
                    bw as usize,
                );
            }
        }
        let top = top + l.images;
        for r in 0..visible {
            buf.draw_chunks(
                0,
                (top + r) as i32,
                &[StyledChunk::plain(if mono { "|" } else { "┃" }, rail)],
                1,
            );
        }
        if self.area.plain_text().is_empty() && !placeholder.is_empty() {
            let lines = layout(
                &[StyledChunk::plain(placeholder, muted)],
                inner,
                WrapMode::Word,
                false,
            );
            for (i, l) in lines.iter().take(visible).enumerate() {
                buf.draw_chunks(2, (top + i) as i32, &l.chunks, inner);
            }
        } else {
            for (i, r) in rows.iter().skip(scroll).take(visible).enumerate() {
                buf.draw_chunks(2, (top + i) as i32, &r.chunks, inner);
            }
        }
        (2 + ccol.min(inner), top + crow - scroll)
    }

    /// Lines used for footer height (`lines()`).
    pub fn lines(&self) -> usize {
        self.lines
    }

    /// Rows the textarea shows at layout `l`.
    pub fn shown_rows(&self, l: &PromptLayout) -> usize {
        l.textarea
            .min(self.visual_rows().max(1))
            .max(TEXTAREA_MIN_ROWS)
    }
}
