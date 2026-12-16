//! The exit sequence and the `run_mini` entry point that drives the event loop.

use super::boot::{cursor_style, probe_palette, resolve_theme};
use super::{FOOTER_HEIGHT, MiniOptions, Msg, Runtime, Sink2, Trace, fail, merge_input};
use crate::api::Client;
use crate::app::TuiOptions;
use crate::keymap::Keybinds;
use crate::mini::footer::{Footer, FooterOptions};
use crate::mini::splash;
use crate::mini::split::Split;
use crate::mini::types::{MiniSettings, ModelSel, RunPrompt};
use crate::mini::variant::format_model_label;
use crate::mini::verbosity::resolve_mini_settings;
use crossterm::event::{
    EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use futures::StreamExt;
use std::collections::VecDeque;
use std::io::{IsTerminal, Read, Write};
use std::time::Instant;
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};

impl Runtime {
    /// The exit sequence (`close()` in the lifecycle).
    fn close(&mut self) {
        self.footer.finish_startup();
        let mut sink = Sink2 {
            split: &mut self.split,
        };
        self.footer.idle(&mut sink);
        let now = Instant::now();
        let (buf, cursor) = self.footer.render(now);
        self.split.footer_images.next = self.footer.placed_images();
        self.split.render(&buf, cursor);
        let show = self.shown && !self.session_id.is_empty();
        if show && self.footer.settings.splash {
            let title = match &self.session_title {
                Some(t) if !crate::util::locale::is_default_title(t) => Some(t.clone()),
                t => self
                    .history
                    .iter()
                    .find(|h| !h.text.trim().is_empty())
                    .map(|h| h.text.clone())
                    .or(t.clone()),
            };
            let c = splash::exit_splash(
                self.split.width(),
                title.as_deref(),
                &self.session_id,
                self.footer.settings.mono,
                true,
                &self.footer.theme.splash,
            );
            self.split.enqueue(c);
            let (buf, _) = self.footer.render(now);
            self.split.footer_images.next = vec![];
            self.split.render(&buf, None);
            self.wrote_exit = true;
        }
        self.footer.destroy();
        if self.title_set {
            let _ = write!(std::io::stdout(), "\x1b]0;\x07");
        }
        self.split.leave();
        self.write_out();
    }
}

/// Run `opencode-rs mini` until exit. Returns the process exit code.
pub async fn run_mini(opts: TuiOptions, mini: MiniOptions) -> anyhow::Result<i32> {
    let initial_input = match preflight(&opts, &mini) {
        Ok(input) => input,
        Err(msg) => return Ok(fail(msg)),
    };
    let config = crate::config::Config::load();
    let settings = resolve_mini_settings(config.get("mini"));
    let directory = opts.directory.clone();
    let client = Client::new(&opts.url, opts.password.as_deref(), &directory);

    // Terminal: raw mode, the startup cursor seed, the palette, paste and keyboard flags.
    // Fail fast on a broken crossterm reader (see `ensure_event_reader_healthy`):
    // the cursor query and the event loop would otherwise spin on its errors.
    if crate::ensure_event_reader_healthy(crossterm::event::poll(std::time::Duration::ZERO))
        .is_err()
    {
        return Ok(fail(
            "opencode-rs mini requires a controlling terminal for input",
        ));
    }
    let TerminalSetup {
        cursor_row,
        mut caps,
        colors,
        kitty,
    } = setup_terminal(&settings)?;
    let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
    let (theme, _, _) = resolve_theme(&config, &directory, colors.as_ref(), settings.mono);
    let mut split = Split::new(w as u32, h as u32, FOOTER_HEIGHT as u32, cursor_row);
    caps.measured = (w, h);
    split.caps = caps;
    let animations = config.animations();
    let label = home_relative(&directory);
    let startup = (settings.splash && !settings.mono && animations)
        .then(|| (opts.version.clone(), label.clone()));
    if settings.splash && startup.is_none() {
        split.enqueue(splash::entry_splash(
            w as usize,
            &opts.version,
            Some(&label),
            settings.mono,
            &theme.splash,
        ));
    }
    let (model, variant) = model_arg(opts.model.as_deref());
    let keybinds = Keybinds::new(
        config.get("keybinds"),
        config.leader_timeout(),
        !cfg!(windows),
    );
    let now = Instant::now();
    let footer = Footer::new(
        FooterOptions {
            agents: vec![],
            references: vec![],
            agent: opts.agent.clone(),
            model_label: match &model {
                Some(m) => format_model_label(m, variant.as_deref(), None),
                None => "Default model".into(),
            },
            model: model.clone(),
            variant: variant.clone(),
            first: true,
            history: vec![],
            theme,
            settings: settings.clone(),
            keybinds,
            animations,
            cursor_style: cursor_style(&config),
            wrote: true,
            startup,
            directory: directory.clone(),
            image_preview: config.bool("session.image_preview").unwrap_or(false),
            prompt_image_preview: config.bool("prompt.image_preview").unwrap_or(false),
        },
        w as usize,
        h as usize,
        FOOTER_HEIGHT,
        now,
    );
    let (tx, mut rx) = unbounded_channel::<Msg>();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut rt = Runtime {
        trace: Trace::open(&argv, &directory),
        client,
        tx,
        replay: mini.replay.unwrap_or(true),
        replay_limit: mini.replay_limit.unwrap_or(200).clamp(1, u32::MAX as i64) as u32,
        directory: directory.clone(),
        split,
        footer,
        settings,
        colors,
        session_id: String::new(),
        session_title: None,
        location: directory,
        agent: opts.agent.clone(),
        model,
        default_model: None,
        variant,
        session_variant: None,
        providers: vec![],
        variants: vec![],
        shown: false,
        history: vec![],
        local_rows: vec![],
        resolving: false,
        transport: None,
        generation: 0,
        booting: false,
        hydrating: false,
        buffered: vec![],
        connect_task: None,
        replaying: false,
        replay_buffer: vec![],
        queue: VecDeque::new(),
        active: None,
        token: 0,
        admission_version: 0,
        admissions_inflight: 0,
        settling: false,
        initial_input,
        queue_started: false,
        resize_at: None,
        title_set: false,
        wrote_exit: false,
        done: false,
        kitty,
        pending_editor: None,
        fatal: None,
        opts,
        config,
    };
    rt.footer.apply_height();
    rt.set_title(None);
    rt.frame();
    rt.start_session();
    rt.event_loop(&mut rx).await;
    if let Some(h) = rt.connect_task.take() {
        h.abort();
    }
    rt.close();
    restore_terminal(kitty, rt.wrote_exit);
    if let Some(e) = rt.fatal.take() {
        eprintln!("\x1b[91m\x1b[1mError: \x1b[0m{e}");
        return Ok(1);
    }
    Ok(0)
}

/// Argument and terminal checks; reads piped stdin. Returns the initial prompt input, or the error to report.
fn preflight(opts: &TuiOptions, mini: &MiniOptions) -> Result<Option<String>, &'static str> {
    if !std::io::stdout().is_terminal() {
        return Err("opencode-rs mini requires a TTY stdout");
    }
    if mini.replay_limit.is_some_and(|n| n <= 0) {
        return Err("--replay-limit must be a positive integer");
    }
    if opts.fork && opts.session.is_none() && !opts.continue_last {
        return Err("--fork requires --continue or --session");
    }
    let mut initial_input = opts.prompt.clone().filter(|p| !p.is_empty());
    if !std::io::stdin().is_terminal() {
        let mut piped = String::new();
        let _ = std::io::stdin().read_to_string(&mut piped);
        initial_input = merge_input(Some(&piped), opts.prompt.as_deref());
        #[cfg(unix)]
        if std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/tty")
            .is_err()
        {
            return Err("opencode-rs mini requires a controlling terminal for input");
        }
    }
    Ok(initial_input)
}

/// What [`setup_terminal`] found out about the terminal.
struct TerminalSetup {
    cursor_row: u32,
    caps: crate::graphics::Caps,
    colors: Option<crate::theme::TerminalColors>,
    kitty: bool,
}

/// Raw mode, the startup cursor row, the palette probe, bracketed paste and the kitty keyboard flags.
fn setup_terminal(settings: &MiniSettings) -> anyhow::Result<TerminalSetup> {
    crate::restore::arm(crate::restore::PASTE);
    enable_raw_mode()?;
    let cursor_row = crossterm::cursor::position()
        .map(|(_, r)| r as u32 + 1)
        .unwrap_or(0);
    let mut caps = crate::graphics::Caps::from_env(&|k| std::env::var(k).ok());
    let colors = if settings.mono {
        None
    } else {
        probe_palette(1000, &mut caps)
    };
    let kitty = !settings.mono && crate::keyboard_enhancement_supported();
    let mut out = std::io::stdout();
    out.write_all(b"\x1b[?2004h")?;
    if kitty {
        crate::restore::arm(crate::restore::PASTE | crate::restore::KITTY);
        execute!(
            out,
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
            )
        )?;
    }
    out.flush()?;
    Ok(TerminalSetup {
        cursor_row,
        caps,
        colors,
        kitty,
    })
}

/// Undo [`setup_terminal`]: keyboard flags, bracketed paste, the final newline and raw mode.
fn restore_terminal(kitty: bool, wrote_exit: bool) {
    let mut out = std::io::stdout();
    if kitty {
        let _ = execute!(out, PopKeyboardEnhancementFlags);
    }
    let _ = out.write_all(b"\x1b[?2004l");
    if !wrote_exit {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
    let _ = disable_raw_mode();
    crate::restore::disarm();
}

/// `directory` with the home directory shown as `~`.
fn home_relative(directory: &str) -> String {
    let home = super::super::util::home_dir();
    if directory == home {
        "~".to_string()
    } else if !home.is_empty() && directory.starts_with(&format!("{home}/")) {
        format!("~{}", &directory[home.len()..])
    } else {
        directory.to_string()
    }
}

/// `--model provider/id#variant` split into the model and the variant.
fn model_arg(arg: Option<&str>) -> (Option<ModelSel>, Option<String>) {
    let model = arg.and_then(|m| {
        let base = m.split('#').next().unwrap_or(m);
        base.split_once('/').map(|(p, id)| ModelSel {
            provider_id: p.into(),
            model_id: id.into(),
        })
    });
    let variant = arg.and_then(|m| m.split_once('#').map(|x| x.1.to_string()));
    (model, variant)
}

impl Runtime {
    /// Frames, timers, terminal input and runtime messages until the runtime is done.
    async fn event_loop(&mut self, rx: &mut UnboundedReceiver<Msg>) {
        let rt = self;
        let mut events = EventStream::new();
        loop {
            rt.frame();
            if rt.done {
                break;
            }
            if let Some(value) = rt.pending_editor.take() {
                rt.open_editor(value);
                continue;
            }
            if !rt.queue_started && !rt.session_id.is_empty() {
                rt.queue_started = true;
                let input = rt.initial_input.take().unwrap_or_default();
                rt.submit(RunPrompt::text(input));
            }
            if let Some(a) = rt.active.as_ref()
                && a.prompt.shell
                && a.done
                && a.shell_deadline.is_some_and(|d| Instant::now() >= d)
            {
                if let Some(t) = rt.transport.as_mut() {
                    t.shell_wait = None;
                }
                rt.finish_turn();
                continue;
            }
            let wake = [
                rt.footer.next_wake(),
                rt.resize_at,
                rt.active.as_ref().and_then(|a| a.shell_deadline),
            ]
            .into_iter()
            .flatten()
            .min();
            let sleep = async {
                match wake {
                    Some(t) => tokio::time::sleep_until(tokio::time::Instant::from_std(t)).await,
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                ev = events.next() => match ev {
                    Some(Ok(ev)) => rt.on_terminal(ev),
                    Some(Err(_)) | None => {
                        rt.footer.close();
                    }
                },
                m = rx.recv() => {
                    if let Some(m) = m {
                        rt.on_msg(m);
                        while let Ok(m) = rx.try_recv() {
                            rt.on_msg(m);
                        }
                    }
                },
                _ = sleep => {
                    if rt.resize_at.is_some_and(|t| Instant::now() >= t) {
                        rt.resize_at = None;
                        rt.resize_replay();
                    }
                }
            }
        }
    }
}
