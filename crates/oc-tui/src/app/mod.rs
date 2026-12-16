//! Application state, event loop and data synchronization (`src/app.tsx`).

pub mod automations;
pub mod busy;
pub mod commands;
pub mod composer;
pub mod config_watch;
pub mod diffview;
pub mod escape;
pub mod event_loop;
pub mod execute;
pub mod go_upsell;
pub mod goal;
pub mod highlights;
pub mod images;
pub mod input;
pub mod integration;
pub mod location;
pub mod media;
pub mod migration;
pub mod panel;
pub mod plugins;
pub mod program_status;
pub mod restore;
pub mod selection;
pub mod session_list;
pub mod sidebar_todo;
pub mod stats;
pub mod tab_fx;
pub mod tabs;
pub mod tcache;
pub mod terminal;
pub mod update;
pub mod usage;
pub mod view;
pub mod workspace;

mod derived;
mod events;
mod navigation;
mod sync;

use crate::api::sse::ConnStatus;
use crate::api::types::*;
use crate::api::{Client, error_message};
use crate::config::Config;
use crate::keymap::{Keybinds, Stroke};
use crate::state::{History, KeyedStore, ModelPrefs, SessionPins, Stash};
use crate::store::Store;
use crate::theme::{Mode, SyntaxStyle, ThemeManager};
use crate::ui::dialog::Dialog;
use crate::ui::prompt::Editor;
use crate::ui::text::Click;
use ratatui::layout::Rect;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Instant;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

mod types;

pub use types::{
    AcItem, AppMsg, Autocomplete, CURSOR_RESET, CursorSent, EndpointHook, FormUi, PermissionUi,
    Route, ServiceHooks, SessionView, Toast, TuiOptions,
};

/// One recorded image-box hit: the strip's URIs, per-item mentions, item index, and video flag.
pub type ImageHitEntry = (Vec<String>, Vec<Option<String>>, usize, bool);

pub struct App {
    pub opts: TuiOptions,
    pub client: Client,
    pub store: Store,
    pub config: Config,
    pub keybinds: Keybinds,
    pub themes: ThemeManager,
    pub syntax: SyntaxStyle,
    pub thinking_syntax: SyntaxStyle,
    pub route: Route,
    pub editor: Editor,
    pub dialogs: Vec<Dialog>,
    pub toast: Option<Toast>,
    pub toast_queue: Vec<Toast>,
    pub views: HashMap<String, SessionView>,
    pub connection: ConnStatus,
    pub connection_since: Instant,
    pub ever_connected: bool,
    pub pending_keys: Vec<Stroke>,
    pub pending_deadline: Option<Instant>,
    pub hits: Vec<(Rect, Click)>,
    pub dialog_hits: Vec<(Rect, crate::ui::dialog::DialogHit)>,
    pub size: (u16, u16),
    pub tx: UnboundedSender<AppMsg>,
    pub quit: bool,
    pub start: Instant,
    pub history: History,
    pub stash: Stash,
    pub models: ModelPrefs,
    pub pins: SessionPins,
    pub keyed: KeyedStore,
    pub agent_current: Option<String>,
    pub agent_drafts: HashMap<String, String>,
    pub model_selection: HashMap<String, ModelRef>,
    pub autoaccept: bool,
    pub autocomplete: Option<Autocomplete>,
    pub dismissed_text: Option<String>,
    pub interrupt: u8,
    pub interrupt_at: Option<Instant>,
    /// Transcript wheel scrolling: acceleration and the fractional remainder.
    pub wheel: input::Wheel,
    pub placeholder: usize,
    pub permission_ui: Option<PermissionUi>,
    pub form_ui: Option<FormUi>,
    pub tabs: Vec<String>,
    pub closed_tabs: Vec<String>,
    pub shell_output: HashMap<String, String>,
    pub drafts: HashMap<String, crate::state::PromptInfo>,
    /// The cursor the last frame showed: its DECSCUSR style and color (`None`: no text input owns it).
    pub cursor_look: Option<(u8, crate::theme::Rgba)>,
    /// Tab motion (`session-tabs.tsx`): per-tab pulses and tweens of the rail and the strip, and the last step.
    pub rail_fx: HashMap<String, tab_fx::RailFx>,
    pub strip_fx: HashMap<String, tab_fx::StripFx>,
    pub rail_shimmer: HashMap<String, tab_fx::TitleShimmer>,
    pub strip_shimmer: HashMap<String, tab_fx::TitleShimmer>,
    pub fx_last: Option<Instant>,
    /// `promptPulses`: prompts enqueued into a tabbed session that was not routed, per root session.
    pub prompt_pulses: HashMap<String, u64>,
    /// The session-tabs context's `focused` (focus events and any key) and the viewed-state acknowledgements
    /// (`session.view`): the idle watermark acknowledged per root session, and the retry timer and attempt.
    pub view_focus: Option<bool>,
    pub view_acked: HashMap<String, i64>,
    pub view_retry: (Option<Instant>, u32),
    /// Sessions whose title is being generated (`data.session.title.pending`).
    pub title_generating: std::collections::HashSet<String>,
    /// `runPendingAction`: inbox items with an undo in flight.
    pub pending_actions: std::collections::HashSet<String>,
    /// Bytes of `media:` refs read so far (`createMediaCache`).
    pub media: std::sync::Arc<media::MediaCache>,
    /// A viewer detached into the picture-in-picture surface.
    pub pip_media: Option<media::MediaViewer>,
    pub pip_rect: Option<Rect>,
    pub pip_drag_origin: Option<(u16, u16, i16, i16)>,
    /// Expand/close control cells from the last PiP title-row render.
    pub pip_expand_rect: Option<Rect>,
    pub pip_close_rect: Option<Rect>,
    /// PiP control pressed on mouse-down, fired on release over the same control.
    pub pip_control_press: Option<&'static str>,
    /// Optional ffplay audio process synchronized with the visible video playhead.
    pub media_audio: media::MediaAudio,
    pub video_last_frame: Option<Instant>,
    pub video_requested: HashSet<String>,
    pub inline_video_frames: HashMap<String, u64>,
    pub inline_video_last_frame: HashMap<String, Instant>,
    pub inline_video_finished: HashSet<String>,
    pub inline_video_active: bool,
    pub video_unavailable: HashSet<String>,
    /// Reply-mentioned video existence checks (upstream media `checks`): resolved server
    /// path → found; `reply_running` is the in-flight set; `reply_epoch` bumps on each
    /// completion so cached transcript rows re-render with newly found tiles.
    pub reply_checks: HashMap<String, bool>,
    pub reply_running: HashSet<String>,
    /// Unanswered reply checks: file → (consecutive failures, next retry at).
    /// Errors back off (5s doubling to 60s, stopping after 12) instead of
    /// retrying every render pass (upstream `checks.rs`).
    pub reply_failures: HashMap<String, (u32, std::time::Instant)>,
    pub reply_epoch: u64,
    /// Cached reply-mentioned items per session, keyed by content fingerprint — recomputing
    /// the mention parse per render would tax every frame on long transcripts.
    pub reply_cache: HashMap<String, (u64, Vec<media::MediaItem>)>,
    /// Whole-session media scans, kept for the last few sessions.
    pub media_scans: std::collections::VecDeque<media::Scan>,
    /// Sessions viewed most recently first, for transcript retention.
    pub recent_sessions: Vec<String>,
    /// Decoded video-tile stills (poster frames), one decode at a time.
    pub stills: media::stills::Stills,
    /// Geometry of the media viewer's seek bar row from the last render, for mouse scrubbing.
    pub seek_bar_rect: Option<ratatui::layout::Rect>,
    /// Whether a seek timer spawn is outstanding for the active throttle.
    pub seek_timer_scheduled: bool,
    /// Playback state to restore when a seek-bar scrub ends.
    pub seek_resume_playing: bool,
    /// Terminal images: capabilities, this frame's placements and what the terminal shows.
    pub gfx: crate::graphics::Graphics,
    /// Decoded images by source URI.
    pub images: crate::graphics::store::Store,
    /// The image boxes of this frame: their strip's images and the box's index (`image.preview:<n>` clicks).
    pub image_hits: Vec<ImageHitEntry>,
    /// The video tile under the mouse: the one tile that plays live.
    pub hover_video: Option<String>,
    /// Where the last frame put the terminal cursor (`None`: hidden).
    pub frame_cursor: Option<(u16, u16)>,
    pub epilogue: Option<String>,
    pub default_model: Option<ModelRef>,
    pub prompt_sent: bool,
    pub theme_preview_initial: Option<String>,
    pub notified: HashSet<String>,
    pub focused: Option<bool>,
    pub prompt_rect: Rect,
    pub transcript_rect: Rect,
    pub transcript_lines: usize,
    pub frame: u64,
    pub dirty: bool,
    pub suspend_requested: bool,
    pub editor_requested: bool,
    pub dialog_rect: Option<Rect>,
    pub render_rev: u64,
    pub update: update::UpdateUi,
    pub tab_menu: Option<tabs::TabMenu>,
    pub rail_pref: u16,
    /// The stored sidebar width (`layout.sidebarWidth`), clamped on use.
    pub sidebar_pref: u16,
    /// The sidebar rect from the last frame, for scrim-click hit-testing.
    pub sidebar_rect: Option<ratatui::layout::Rect>,
    /// `session.sidebar` as last seen by the follow logic.
    pub sidebar_config_seen: Option<String>,
    /// A sidebar collapse-drag past the hide threshold is in flight.
    pub sidebar_drag_hide: bool,
    /// Vertical tabs hidden by the user (`layout.tabsHidden`).
    pub tabs_hidden: bool,
    /// Whether the first-hide hint toast was already shown (`layout.tabsHiddenHinted`).
    pub tabs_hinted: bool,
    pub rail_scroll: u16,
    pub resizing: Option<tabs::Resizing>,
    pub last_handle_click: Option<Instant>,
    pub tab_hits: Vec<(Rect, Option<String>)>,
    pub previous_route: Option<Route>,
    pub diff: Option<diffview::DiffViewer>,
    /// The session side panel (`/diff` inside a session) and its requested presentation.
    pub panel: Option<panel::PanelTarget>,
    pub panel_requested: panel::Presentation,
    pub diff_memory: Option<String>,
    pub stats: Option<stats::StatsState>,
    pub terminal_lists: HashMap<String, Vec<Value>>,
    pub terminal_states: HashMap<String, terminal::TermState>,
    pub terminal_open: bool,
    pub terminals_available: bool,
    pub right_focus: bool,
    pub pane_pref: Option<u16>,
    pub terminal_rect: Rect,
    pub composer: Option<composer::Composer>,
    pub subagents_active: bool,
    /// Incremental transcript render cache (see `tcache`).
    pub tcache: tcache::TranscriptCache,
    /// Sessions looked up because a message links them (each once).
    pub link_lookups: HashSet<String>,
    /// Bumped whenever the syntax styles are rebuilt (render caches key on it).
    pub style_epoch: u64,
    /// Fixed clock for tests (`now()` returns it when set).
    pub clock: Option<i64>,
    /// Rendered file diffs of the diff viewer, by content/width/theme hash.
    #[allow(clippy::type_complexity)]
    pub diff_cache: std::cell::RefCell<HashMap<u64, (Vec<crate::ui::text::SLine>, Vec<usize>)>>,
    /// Native-style mouse text selection over the rendered screen.
    pub selection: Option<selection::Selection>,
    /// Last rendered frame (selection text source).
    pub last_frame: Option<ratatui::buffer::Buffer>,
    /// V1 history import badge: current progress and when the badge appeared (spinner phase).
    pub migration: Option<(migration::MigrationProgress, Instant)>,
    /// Busy turns per session (status line above the prompt; an opencode-rs addition).
    pub busy: HashMap<String, busy::Turn>,
    /// Failed assistant messages whose free-limit notice was already handled.
    pub free_limits_handled: HashSet<String>,
    /// In-memory copy of the `go-upsell` storage: last time the offer opened, and "don't show again".
    pub go_upsell_memory: (Option<i64>, bool),
    /// OSC 7501 records last sent to the terminal.
    pub program_status: program_status::ProgramStatus,
    /// The location last synced and whether the server reported it missing.
    pub location: location::LocationState,
    /// The session list dialog's server search.
    pub session_search: session_list::SessionSearch,
    /// The Open dialog's own session list (`session.list` on open) and the session its filter names by exact ID.
    pub open_sessions: workspace::OpenSessions,
    /// Project names by ID (`data.project`), from project listings.
    pub project_names: HashMap<String, String>,
    /// The plugin manager dialog's state.
    pub plugins: plugins::PluginsState,
    /// Built-in features disabled from `/plugins` for this run.
    pub disabled_builtins: HashSet<String>,
    /// Live reload of `cli.json`.
    pub config_watch: config_watch::ConfigWatch,
    /// The open `/connect` dialogs and their sign-in attempts.
    pub integration: integration::Flows,
    /// The routed session's `/goal` (goal plugin RPC).
    pub goal: goal::GoalTracker,
    /// Usage-limit warnings already shown (`<provider>/<model>:low|reached`): each shows once per
    /// process, however many sessions use the model (one `App` per process).
    pub usage_warned: HashSet<String>,
}

impl App {
    pub fn new(opts: TuiOptions, config: Config, tx: UnboundedSender<AppMsg>) -> App {
        let client = Client::new(&opts.url, opts.password.as_deref(), &opts.directory);
        let mode = match config.theme_mode() {
            "light" => Mode::Light,
            _ => Mode::Dark,
        };
        let lock = Mode::parse(config.theme_mode());
        let mut themes = ThemeManager::new(config.theme_name(), mode, lock);
        themes.set_new_designs(config.new_designs());
        let syntax = SyntaxStyle::from_theme(&themes.current);
        let thinking_syntax = SyntaxStyle::muted(&themes.current);
        let state = crate::util::paths::state_dir();
        let keybinds = config.keybinds();
        let channel = if opts.channel.is_empty() {
            "latest".to_string()
        } else {
            opts.channel.clone()
        };
        let autoaccept = opts.auto || config.permissions_mode() == "autoaccept";
        let route = match &opts.session {
            Some(id) if !opts.fork => Route::Session(id.clone()),
            _ => Route::Home,
        };
        let mut app = App {
            client,
            store: Store::new(&opts.directory),
            keybinds,
            themes,
            syntax,
            thinking_syntax,
            route,
            editor: Editor::new(),
            dialogs: Vec::new(),
            toast: None,
            toast_queue: Vec::new(),
            views: HashMap::new(),
            connection: ConnStatus::Connecting,
            connection_since: Instant::now(),
            ever_connected: false,
            pending_keys: Vec::new(),
            pending_deadline: None,
            hits: Vec::new(),
            dialog_hits: Vec::new(),
            size: (80, 24),
            tx,
            quit: false,
            start: Instant::now(),
            history: History::load(state.join("prompt-history.jsonl")),
            stash: Stash::load(state.join("prompt-stash.jsonl")),
            models: ModelPrefs::load(state.join("model.json")),
            pins: SessionPins::load(state.join("session.json")),
            keyed: KeyedStore::new(&state, &channel),
            agent_current: opts.agent.clone(),
            agent_drafts: HashMap::new(),
            model_selection: HashMap::new(),
            autoaccept,
            autocomplete: None,
            dismissed_text: None,
            interrupt: 0,
            interrupt_at: None,
            wheel: Default::default(),
            placeholder: rand::random_range(0..3),
            permission_ui: None,
            form_ui: None,
            tabs: Vec::new(),
            closed_tabs: Vec::new(),
            shell_output: HashMap::new(),
            drafts: HashMap::new(),
            pending_actions: Default::default(),
            media: Default::default(),
            pip_media: None,
            pip_rect: None,
            pip_drag_origin: None,
            pip_expand_rect: None,
            pip_close_rect: None,
            pip_control_press: None,
            media_audio: Default::default(),
            video_last_frame: None,
            video_requested: HashSet::new(),
            inline_video_frames: HashMap::new(),
            inline_video_last_frame: HashMap::new(),
            inline_video_finished: HashSet::new(),
            inline_video_active: false,
            video_unavailable: HashSet::new(),
            reply_checks: HashMap::new(),
            reply_running: HashSet::new(),
            reply_failures: HashMap::new(),
            reply_epoch: 0,
            reply_cache: HashMap::new(),
            media_scans: std::collections::VecDeque::new(),
            recent_sessions: Vec::new(),
            stills: media::stills::Stills::default(),
            seek_bar_rect: None,
            seek_timer_scheduled: false,
            seek_resume_playing: false,
            gfx: crate::graphics::Graphics::new(crate::graphics::Caps::from_env(&|k| {
                std::env::var(k).ok()
            })),
            images: Default::default(),
            image_hits: Vec::new(),
            hover_video: None,
            frame_cursor: None,
            cursor_look: None,
            rail_fx: HashMap::new(),
            strip_fx: HashMap::new(),
            rail_shimmer: HashMap::new(),
            strip_shimmer: HashMap::new(),
            fx_last: None,
            prompt_pulses: HashMap::new(),
            view_focus: None,
            title_generating: Default::default(),
            view_acked: HashMap::new(),
            view_retry: (None, 0),
            epilogue: None,
            default_model: None,
            prompt_sent: false,
            theme_preview_initial: None,
            notified: HashSet::new(),
            focused: None,
            prompt_rect: Rect::default(),
            transcript_rect: Rect::default(),
            transcript_lines: 0,
            frame: 0,
            dirty: true,
            update: Default::default(),
            suspend_requested: false,
            editor_requested: false,
            dialog_rect: None,
            render_rev: 0,
            tab_menu: None,
            rail_pref: tabs::SESSION_SIDEBAR_WIDTH,
            sidebar_pref: tabs::SESSION_SIDEBAR_WIDTH,
            sidebar_rect: None,
            sidebar_config_seen: None,
            sidebar_drag_hide: false,
            tabs_hidden: false,
            tabs_hinted: false,
            rail_scroll: 0,
            resizing: None,
            last_handle_click: None,
            tab_hits: Vec::new(),
            previous_route: None,
            diff: None,
            panel: None,
            panel_requested: panel::Presentation::Panel,
            diff_memory: None,
            stats: None,
            terminal_lists: HashMap::new(),
            terminal_states: HashMap::new(),
            terminal_open: true,
            terminals_available: false,
            right_focus: false,
            pane_pref: None,
            terminal_rect: Rect::default(),
            composer: None,
            subagents_active: true,
            tcache: tcache::TranscriptCache::default(),
            link_lookups: HashSet::new(),
            style_epoch: 0,
            clock: None,
            diff_cache: Default::default(),
            selection: None,
            last_frame: None,
            migration: None,
            busy: HashMap::new(),
            free_limits_handled: HashSet::new(),
            go_upsell_memory: (None, false),
            program_status: Default::default(),
            location: Default::default(),
            session_search: Default::default(),
            open_sessions: Default::default(),
            project_names: HashMap::new(),
            plugins: Default::default(),
            disabled_builtins: HashSet::new(),
            config_watch: Default::default(),
            integration: Default::default(),
            goal: Default::default(),
            usage_warned: HashSet::new(),
            config,
            opts,
        };
        if let Some(p) = app.opts.prompt.clone() {
            app.editor.insert(&p);
        }
        app.load_tabs();
        let layout = app.keyed.get("layout");
        if let Some(w) = layout
            .as_ref()
            .and_then(|v| v.get("verticalTabsWidth").and_then(|w| w.as_u64()))
        {
            app.rail_pref = w as u16;
        }
        if let Some(w) = layout
            .as_ref()
            .and_then(|v| v.get("sidebarWidth").and_then(|w| w.as_u64()))
        {
            app.sidebar_pref = w as u16;
        }
        if let Some(h) = layout
            .as_ref()
            .and_then(|v| v.get("tabsHidden").and_then(|h| h.as_bool()))
        {
            app.tabs_hidden = h;
        }
        if let Some(h) = layout
            .as_ref()
            .and_then(|v| v.get("tabsHiddenHinted").and_then(|h| h.as_bool()))
        {
            app.tabs_hinted = h;
        }
        app.pane_pref = layout
            .as_ref()
            .and_then(|v| {
                v.get("paneWidth")
                    .or_else(|| v.get("terminalWidth"))
                    .and_then(|w| w.as_u64())
            })
            .map(|w| w as u16);
        app
    }

    /// Test/headless constructor.
    pub fn headless(opts: TuiOptions, config: Config) -> App {
        let (tx, _rx) = unbounded_channel();
        App::new(opts, config, tx)
    }

    // ---- async plumbing ----------------------------------------------------

    pub fn spawn<T: Send + 'static>(
        &self,
        fut: impl std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
        then: impl FnOnce(&mut App, anyhow::Result<T>) + Send + 'static,
    ) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let tx = self.tx.clone();
        handle.spawn(async move {
            let r = fut.await;
            let _ = tx.send(AppMsg::Apply(Box::new(move |app| then(app, r))));
        });
    }

    /// Spawn a request whose errors become error toasts.
    pub fn call<T: Send + 'static>(
        &self,
        fut: impl std::future::Future<Output = anyhow::Result<T>> + Send + 'static,
        ok: impl FnOnce(&mut App, T) + Send + 'static,
    ) {
        self.spawn(fut, move |app, r| match r {
            Ok(v) => ok(app, v),
            Err(e) => app.toast_error(&e),
        });
    }

    pub fn toast(&mut self, t: Toast) {
        if self.toast.is_some() && !self.toast_queue.is_empty() {
            self.toast_queue.push(t);
            return;
        }
        let mut t = t;
        t.shown = Some(Instant::now());
        self.toast = Some(t);
        self.dirty = true;
    }

    pub fn toast_error(&mut self, e: &anyhow::Error) {
        self.toast(Toast::new("error", error_message(e)));
    }

    pub fn info(&mut self, msg: &str) {
        self.toast(Toast::new("info", msg));
    }

    // ---- derived state -----------------------------------------------------
}

#[cfg(test)]
mod catchup225_tests;
#[cfg(test)]
mod catchup227_tests;
#[cfg(test)]
mod catchup230_tests;
#[cfg(test)]
mod catchup231_tests;
#[cfg(test)]
mod catchup241_tests;
#[cfg(test)]
mod catchup246_tests;
#[cfg(test)]
mod data_tests;
#[cfg(test)]
mod dialog_tests;
#[cfg(test)]
mod free_limit_tests;
#[cfg(test)]
mod fuzz_tests;
#[cfg(test)]
mod images_tests;
#[cfg(test)]
mod integration_tests;
#[cfg(test)]
mod location_tests;
#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod paging_golden_tests;
#[cfg(test)]
mod panel_tests;
#[cfg(test)]
mod perf;
#[cfg(test)]
mod session_list_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod todo_tests;
#[cfg(test)]
mod update_tests;
#[cfg(test)]
mod usage_tests;
