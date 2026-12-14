//! The mini footer (`src/mini/footer.ts` `RunFooter` + `footer.view.tsx` `RunFooterView`): the
//! scrollback commit queue, footer state and notices, the height policy, key routing, and the
//! footer frame (startup row, composer or panel or blocker, autocomplete or statusline).

use super::blocker::{FormBody, FormOutcome, PermissionBody};
use super::cell::{Buffer, Color, Glyph, StyledChunk};
use super::footer_width::{Action, GroupId, StatusInput, Tone, footer_statusline_policy};
use super::form_shared::FormReply;
use super::menu::{FOOTER_MENU_ROWS, MenuView};
use super::mono::mono_shortcut;
use super::motion;
use super::panels::{
    self, Panel, PanelAction, PanelData, PanelKind, PanelOutcome, RUN_SUBAGENT_PANEL_ROWS,
    footer_panel_layout,
};
use super::permission_shared::PermissionReply;
use super::prompt::{Composer, Host, PromptLayout, TEXTAREA_MIN_ROWS, footer_prompt_layout};
use super::scrollback::{Commit, ScrollbackStream, Sink};
use super::splash;
use super::split::CursorReq;
use super::subagent_view::{SUBAGENT_INSPECTOR_ROWS, SubagentInspector};
use super::text::{WrapMode, layout};
use super::theme::RunTheme;
use super::types::*;
use super::variant::model_info;
use crate::keymap::{Keybinds, Match, Stroke};
use crate::util::locale::{self, width as sw};
use std::time::{Duration, Instant};

mod events;
mod handlers;
mod height;
mod keys;
mod panel_actions;
mod render;
mod routing;
mod statusline;

const PERMISSION_ROWS: usize = 12;
const FORM_ROWS: usize = 14;
const NOTICE_DURATION: Duration = Duration::from_millis(3000);

/// `FooterEvent`.
#[derive(Clone, Debug)]
pub enum FooterEvent {
    First(bool),
    /// `{ type: "model", model, selection }`.
    Model {
        label: String,
        selection: Option<ModelSel>,
    },
    TurnSend,
    TurnIdle,
    TurnDuration(String),
    Patch(FooterPatch),
    View(FooterView),
    Subagent(SubagentState),
    History(Vec<RunPrompt>),
    Agent(Option<String>),
    Catalog {
        agents: Vec<RunAgent>,
        references: Vec<RunReference>,
        commands: Option<Vec<RunCommand>>,
    },
    Models(Vec<RunProvider>),
    Variants {
        variants: Vec<String>,
        current: Option<String>,
    },
    QueuedPrompts(Vec<QueuedPrompt>),
}

/// Requests from the footer to the runtime.
#[derive(Clone, Debug, PartialEq)]
pub enum FooterAction {
    Prompt(RunPrompt),
    PermissionReply(PermissionReply),
    FormReply(FormReply),
    FormCancel {
        session_id: String,
        form_id: String,
        location: Option<String>,
    },
    CycleVariant,
    AgentSelect(String),
    ModelSelect(ModelSel),
    VariantSelect(Option<String>),
    Interrupt,
    QueuedAction(QueuedPromptAction, String),
    EditorOpen(String),
    SubagentSelect(Option<String>),
    SubagentInterrupt(String),
    MiniSetting(MiniSettingChange),
    FindFiles(String),
    ClearScreen,
    Paste,
    /// The footer closed (exit requested).
    Close,
}

pub struct FooterOptions {
    pub agents: Vec<RunAgent>,
    pub references: Vec<RunReference>,
    pub agent: Option<String>,
    pub model_label: String,
    pub model: Option<ModelSel>,
    pub variant: Option<String>,
    pub first: bool,
    pub history: Vec<RunPrompt>,
    pub theme: RunTheme,
    pub settings: MiniSettings,
    pub keybinds: Keybinds,
    pub animations: bool,
    pub cursor_style: u8,
    pub wrote: bool,
    pub startup: Option<(String, String)>,
    pub directory: String,
    pub image_preview: bool,
    /// `prompt.image_preview`.
    pub prompt_image_preview: bool,
}

pub struct Footer {
    /// Decoded prompt images (`mini-prompt-image-N`).
    images: crate::graphics::store::Store,
    pub closed: bool,
    pub destroyed: bool,
    queue: Vec<StreamCommit>,
    flushed: Vec<StreamCommit>,
    pending_summary: Vec<(String, String, String)>,
    pending_complete: bool,
    pub scrollback: ScrollbackStream,
    splash: Vec<Commit>,
    rows: usize,
    base: usize,
    agents: Vec<RunAgent>,
    references: Vec<RunReference>,
    commands: Option<Vec<RunCommand>>,
    providers: Option<Vec<RunProvider>>,
    selected_agent: Option<String>,
    pub current_model: Option<ModelSel>,
    variants: Vec<String>,
    current_variant: Option<String>,
    pub theme: RunTheme,
    pub state: FooterState,
    pub view: FooterView,
    pub subagent: SubagentState,
    queued: Vec<QueuedPrompt>,
    pub settings: MiniSettings,
    route: PromptRoute,
    subagent_menu_rows: usize,
    interrupt_deadline: Option<Instant>,
    exit_deadline: Option<Instant>,
    notice_deadline: Option<Instant>,
    turn_agent: Option<String>,
    pub startup: Option<(String, String)>,
    startup_at: Instant,
    pub keys: Keybinds,
    pending: Vec<Stroke>,
    pending_at: Option<Instant>,
    animations: bool,
    cursor_style: u8,
    pub directory: String,
    composer: Composer,
    panel: Option<Panel>,
    permission: Option<PermissionBody>,
    form: Option<FormBody>,
    inspector: SubagentInspector,
    busy_since: Option<Instant>,
    pub actions: Vec<FooterAction>,
    pub term_width: usize,
    pub term_height: usize,
    /// Requested renderer footer height.
    pub height: usize,
    now: Instant,
}

/// `resolveRunAgent(agents, current)`.
pub fn resolve_run_agent<'a>(
    agents: &'a [RunAgent],
    current: Option<&str>,
) -> Option<&'a RunAgent> {
    let mut selectable = agents.iter().filter(|a| a.mode != "subagent" && !a.hidden);
    match current {
        None => selectable.next(),
        Some(c) => selectable.find(|a| a.id == c),
    }
}

/// `coalesceProgressCommit(previous, current)`.
pub fn coalesce_progress_commit(
    previous: &StreamCommit,
    current: &StreamCommit,
) -> Option<StreamCommit> {
    if previous.phase != Phase::Progress
        || current.phase != Phase::Progress
        || previous.kind != current.kind
        || previous.source != current.source
        || previous.message_id != current.message_id
        || previous.part_id != current.part_id
        || previous.tool != current.tool
        || previous.tool_state != current.tool_state
    {
        return None;
    }
    Some(StreamCommit {
        text: format!("{}{}", previous.text, current.text),
        ..current.clone()
    })
}

fn tool_transcript(c: &StreamCommit) -> bool {
    c.kind == EntryKind::Tool
        || c.part_id
            .as_deref()
            .is_some_and(|p| p.starts_with("skill:"))
}

/// `formatContextUsage(tokens, percent)`.
fn format_context_usage(tokens: f64, percent: Option<i64>) -> String {
    let value = locale::number(tokens);
    match percent {
        None => value,
        Some(p) => format!("{value} ({p}%)"),
    }
}

impl Footer {
    pub fn new(
        o: FooterOptions,
        term_width: usize,
        term_height: usize,
        footer_height: usize,
        now: Instant,
    ) -> Footer {
        let scrollback = ScrollbackStream::new(
            o.theme.clone(),
            o.wrote,
            o.settings.mono,
            o.settings.shell_output,
            o.image_preview,
        );
        Footer {
            closed: false,
            destroyed: false,
            queue: Vec::new(),
            flushed: Vec::new(),
            pending_summary: Vec::new(),
            pending_complete: false,
            scrollback,
            splash: Vec::new(),
            rows: TEXTAREA_MIN_ROWS,
            base: footer_height.saturating_sub(TEXTAREA_MIN_ROWS).max(1),
            agents: o.agents,
            references: o.references,
            commands: None,
            providers: None,
            selected_agent: o.agent,
            current_model: o.model,
            variants: Vec::new(),
            current_variant: o.variant,
            theme: o.theme,
            state: FooterState {
                phase: FooterPhase::Idle,
                status: String::new(),
                notice: String::new(),
                model: o.model_label,
                usage: None,
                first: o.first,
                interrupt: 0,
                exit: 0,
            },
            view: FooterView::Prompt,
            subagent: SubagentState::default(),
            queued: Vec::new(),
            settings: o.settings,
            route: PromptRoute::Composer,
            subagent_menu_rows: RUN_SUBAGENT_PANEL_ROWS,
            interrupt_deadline: None,
            exit_deadline: None,
            notice_deadline: None,
            turn_agent: None,
            startup: o.startup,
            startup_at: now,
            keys: o.keybinds,
            pending: Vec::new(),
            pending_at: None,
            animations: o.animations,
            cursor_style: o.cursor_style,
            directory: o.directory,
            images: Default::default(),
            composer: {
                let mut c = Composer::new(&o.history);
                c.image_preview = o.prompt_image_preview;
                c
            },
            panel: None,
            permission: None,
            form: None,
            inspector: SubagentInspector::default(),
            busy_since: None,
            actions: Vec::new(),
            term_width,
            term_height,
            height: footer_height,
            now,
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed || self.destroyed
    }

    // --- agents / models -----------------------------------------------------------------------

    pub fn current_agent_id(&self) -> Option<String> {
        resolve_run_agent(&self.agents, self.selected_agent.as_deref())
            .map(|a| a.id.clone())
            .or(self.selected_agent.clone())
    }

    /// `currentAgent()`: the display name.
    pub fn current_agent(&self) -> String {
        if let Some(a) = resolve_run_agent(&self.agents, self.selected_agent.as_deref()) {
            return a.name.clone();
        }
        match &self.selected_agent {
            Some(s) => locale::titlecase(s),
            None => "Default".into(),
        }
    }

    fn agent_color(&self) -> Color {
        let colors = &self.theme.footer.categorical;
        let id = self.current_agent_id();
        let agents: Vec<&RunAgent> = self.agents.iter().filter(|a| !a.hidden).collect();
        let index = agents.iter().position(|a| Some(&a.id) == id.as_ref());
        // 2.2.7: the agent's own color (`RGBA.fromHex`), unless mono.
        if let Some(color) = index
            .and_then(|i| agents[i].color.as_deref())
            .filter(|c| !c.is_empty())
            && !self.settings.mono
        {
            return rgba_from_hex(color);
        }
        colors[index.unwrap_or(0) % colors.len().max(1)]
    }

    // --- startup -------------------------------------------------------------------------------

    /// `finishStartup()`: drop the startup row and write the entry splash.
    pub fn finish_startup(&mut self) {
        let Some((version, detail)) = self.startup.take() else {
            return;
        };
        if self.destroyed {
            return;
        }
        self.apply_height();
        self.splash.push(splash::entry_splash(
            self.term_width,
            &version,
            Some(&detail),
            self.settings.mono,
            &self.theme.splash,
        ));
    }

    /// Startup animation length: `(SEED_LAUNCH.frames.length - 1) * interval`.
    pub fn startup_due(&self, now: Instant) -> bool {
        self.startup.is_some() && now.duration_since(self.startup_at) >= Duration::from_millis(800)
    }

    // --- events --------------------------------------------------------------------------------
}

fn model_status_present(details: bool, prompt: bool, shell: bool, current: &str) -> bool {
    details && prompt && !shell && !current.is_empty()
}

impl Host for Footer {
    fn agents(&self) -> &[RunAgent] {
        &self.agents
    }
    fn references(&self) -> &[RunReference] {
        &self.references
    }
    fn commands(&self) -> Option<&[RunCommand]> {
        self.commands.as_deref()
    }
    fn state(&self) -> &FooterState {
        &self.state
    }
    fn queued_prompts(&self) -> Vec<QueuedPrompt> {
        self.queued.clone()
    }
    fn directory(&self) -> String {
        self.directory.clone()
    }
    fn term_height(&self) -> usize {
        self.term_height
    }
    fn mono(&self) -> bool {
        self.settings.mono
    }
    fn submit(&mut self, prompt: RunPrompt) -> bool {
        self.handle_prompt(prompt)
    }
    fn cycle(&mut self) {
        self.actions.push(FooterAction::CycleVariant);
    }
    fn interrupt(&mut self) -> bool {
        self.handle_interrupt()
    }
    fn editor_open(&mut self, value: String) {
        self.finish_startup();
        self.actions.push(FooterAction::EditorOpen(value));
    }
    fn input_clear(&mut self) {
        self.handle_input_clear();
    }
    fn exit_request(&mut self) -> bool {
        self.handle_exit()
    }
    fn exit(&mut self) {
        self.close();
    }
    fn settings(&mut self) {
        self.open_route(PromptRoute::Settings);
    }
    fn status(&mut self, text: String) {
        self.set_notice(text);
    }
    fn queued_steer(&mut self, inbox_id: String) {
        self.actions.push(FooterAction::QueuedAction(
            QueuedPromptAction::Steer,
            inbox_id,
        ));
    }
    fn find_files(&mut self, query: String) {
        self.actions.push(FooterAction::FindFiles(query));
    }
    fn paste_clipboard(&mut self) {
        self.actions.push(FooterAction::Paste);
    }
}

#[cfg(test)]
#[path = "footer_golden.rs"]
mod golden;

/// OpenTUI's `RGBA.fromHex`: `#` optional, 3/4/6/8 hex digits; anything else is magenta.
pub(crate) fn rgba_from_hex(hex: &str) -> Color {
    let h = hex.strip_prefix('#').unwrap_or(hex);
    let valid = matches!(h.len(), 3 | 4 | 6 | 8) && h.bytes().all(|b| b.is_ascii_hexdigit());
    valid
        .then(|| Color::from_hex(h))
        .flatten()
        .unwrap_or(Color::rgb(255, 0, 255))
}
