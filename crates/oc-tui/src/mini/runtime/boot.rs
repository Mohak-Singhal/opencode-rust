//! Boot helpers: terminal palette probing, theme and cursor resolution, and resolving the session target.

use super::Resolved;
use crate::api::Client;
use crate::api::types::SessionInfo;
use crate::mini::theme::{self as mtheme, RunTheme};
use crate::mini::types::ModelSel;
use serde_json::{Value, json};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::time::{Duration, Instant};

/// Query the terminal palette (OSC 10/11 and 256 OSC 4 entries, terminated by DA1), after `extra` queries (the
/// graphics capabilities, applied to `caps`).
#[cfg(unix)]
pub(super) fn probe_palette(
    timeout_ms: u64,
    caps: &mut crate::graphics::Caps,
) -> Option<crate::theme::TerminalColors> {
    use std::os::fd::AsRawFd;
    let mut out = std::io::stdout();
    let mut q = caps.queries();
    q.push_str("\x1b]10;?\x07\x1b]11;?\x07");
    for i in 0..256 {
        q.push_str(&format!("\x1b]4;{i};?\x07"));
    }
    q.push_str("\x1b[c");
    out.write_all(q.as_bytes()).ok()?;
    out.flush().ok()?;
    let tty = std::fs::OpenOptions::new().read(true).open("/dev/tty").ok();
    let stdin = std::io::stdin();
    let fd = tty
        .as_ref()
        .map(|t| t.as_raw_fd())
        .unwrap_or(stdin.as_raw_fd());
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut data: Vec<u8> = Vec::new();
    let da1 =
        regex::bytes::Regex::new(r"\x1b\[\?[0-9;]*c").expect("constant regex pattern is valid");
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a live local pollfd and nfds is 1, so poll reads and writes one valid struct.
        let r = unsafe { libc::poll(&mut pfd, 1, remaining.as_millis() as i32) };
        if r <= 0 {
            break;
        }
        let mut buf = [0u8; 8192];
        // SAFETY: `buf` is a live 8192-byte local and the length passed is `buf.len()`; `fd` is open for the whole function (stdin or `tty`, which outlives the loop).
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n <= 0 {
            break;
        }
        data.extend_from_slice(&buf[..n as usize]);
        if da1.is_match(&data) {
            break;
        }
    }
    caps.apply_replies(&data);
    let text = String::from_utf8_lossy(&data);
    let mut colors = crate::theme::TerminalColors {
        palette: vec![None; 256],
        ..Default::default()
    };
    let re = regex::Regex::new(r"\x1b\](4;(\d+)|10|11);([^\x07\x1b]+)(?:\x07|\x1b\\)")
        .expect("constant regex pattern is valid");
    for c in re.captures_iter(&text) {
        let Some(hex) = crate::terminal::parse_rgb(&c[3]) else {
            continue;
        };
        match &c[1] {
            "10" => colors.default_foreground = Some(hex),
            "11" => colors.default_background = Some(hex),
            _ => {
                if let Some(i) = c.get(2).and_then(|m| m.as_str().parse::<usize>().ok())
                    && i < 256
                {
                    colors.palette[i] = Some(hex);
                }
            }
        }
    }
    if colors.default_background.is_none() && colors.palette.iter().all(|p| p.is_none()) {
        return None;
    }
    Some(colors)
}

#[cfg(not(unix))]
pub(super) fn probe_palette(
    _timeout_ms: u64,
    _caps: &mut crate::graphics::Caps,
) -> Option<crate::theme::TerminalColors> {
    None
}

/// Resolve the run theme (`resolveRunTheme(renderer, config.theme, mono)`).
pub(super) fn resolve_theme(
    config: &crate::config::Config,
    directory: &str,
    colors: Option<&crate::theme::TerminalColors>,
    mono: bool,
) -> (RunTheme, crate::theme::Mode, String) {
    let detected = colors.and_then(crate::theme::terminal_mode);
    let mode = detected.unwrap_or(if config.theme_mode() == "light" {
        crate::theme::Mode::Light
    } else {
        crate::theme::Mode::Dark
    });
    let name = config.theme_name().unwrap_or("opencode").to_string();
    if mono {
        return (mtheme::mono_theme(mode), mode, name);
    }
    if name == "system" && colors.is_none_or(|c| !c.usable()) {
        return (mtheme::fallback(mode), mode, name);
    }
    let mut themes = crate::theme::ThemeManager::new(Some(&name), mode, Some(mode));
    if let Ok(custom) = crate::theme::discover(std::path::Path::new(directory)) {
        themes.set_custom(custom);
    }
    themes.set_system_palette(colors.cloned());
    let theme = mtheme::resolve(&themes.current, colors, name == "system");
    (theme, mode, name)
}

/// The prompt textarea's DECSCUSR style: the configured `cursor` (2.2.5 resolves a missing key to a blinking
/// block, as the 2.2.5 binary sends `CSI 1 SP q`).
pub(super) fn cursor_style(config: &crate::config::Config) -> u8 {
    config.cursor_decscusr()
}

fn model_ref(m: &ModelSel, variant: Option<&str>) -> Value {
    let mut v = json!({ "providerID": m.provider_id, "id": m.model_id });
    if let Some(x) = variant {
        v["variant"] = json!(x);
    }
    v
}

pub(super) fn err_text(e: &anyhow::Error) -> String {
    if let Some(api) = e.downcast_ref::<crate::api::ApiError>() {
        if !api.message.is_empty() {
            return api.message.clone();
        }
        if !api.tag.is_empty() {
            return api.tag.clone();
        }
    }
    let s = e.to_string();
    if s.is_empty() {
        "unknown error".into()
    } else {
        s
    }
}

/// `resolveSessionTarget(...)` for the launch (`-s`, `--continue`, `--fork`) or a new session.
#[allow(clippy::too_many_arguments)]
pub(super) async fn resolve_target(
    client: Client,
    directory: String,
    session: Option<String>,
    continue_last: bool,
    fork: bool,
    model: Option<(ModelSel, Option<String>)>,
    agent: Option<String>,
    environment: Option<Value>,
) -> Result<Resolved, String> {
    let e = |e: anyhow::Error| err_text(&e);
    let mut selected: Option<SessionInfo> = None;
    let mut location: Option<String> = None;
    if let Some(id) = &session {
        match client.session_get(id).await {
            Ok(s) => {
                selected = Some(if fork {
                    client.session_fork(&s.id, None).await.map_err(e)?
                } else {
                    s
                });
            }
            Err(err) => {
                let tag = err
                    .downcast_ref::<crate::api::ApiError>()
                    .map(|a| a.tag.clone())
                    .unwrap_or_default();
                if tag != "SessionNotFoundError" && !err.to_string().contains("not found") {
                    return Err(err_text(&err));
                }
                if fork {
                    return Err("Session not found".into());
                }
            }
        }
    } else if continue_last {
        let loc = client
            .location_get(Some(&directory))
            .await
            .map_err(e)?
            .directory;
        let mut cursor: Option<String> = None;
        loop {
            let mut q: Vec<(&str, String)> = vec![
                ("directory", loc.clone()),
                ("parentID", "null".into()),
                ("archived", "false".into()),
                ("limit", "50".into()),
                ("order", "desc".into()),
            ];
            if let Some(c) = &cursor {
                q.push(("cursor", c.clone()));
            }
            let page = client.session_list(&q).await.map_err(e)?;
            if let Some(s) = page
                .data
                .iter()
                .find(|s| s.location.directory == loc && s.parent_id.is_none())
            {
                selected = Some(if fork {
                    client.session_fork(&s.id, None).await.map_err(e)?
                } else {
                    s.clone()
                });
                break;
            }
            match page.cursor.next {
                Some(n) if !page.data.is_empty() => cursor = Some(n),
                _ => break,
            }
        }
        location = Some(loc);
    }
    let location = match location {
        Some(l) if selected.is_none() => l,
        _ => {
            let dir = selected
                .as_ref()
                .map(|s| s.location.directory.clone())
                .unwrap_or(directory.clone());
            client.location_get(Some(&dir)).await.map_err(e)?.directory
        }
    };
    let prepared_model = model.clone().or_else(|| {
        selected.as_ref().and_then(|s| s.model.as_ref()).map(|m| {
            (
                ModelSel {
                    provider_id: m.provider_id.clone(),
                    model_id: m.id.clone(),
                },
                m.variant.clone(),
            )
        })
    });
    let prepared_agent = agent
        .clone()
        .or_else(|| selected.as_ref().and_then(|s| s.agent.clone()));
    let resume = selected.is_some();
    let session = match selected {
        Some(s) => s,
        None => {
            let mut body = json!({ "location": { "directory": location } });
            if let Some(id) = &session {
                body["id"] = json!(id);
            }
            if let Some(a) = &prepared_agent {
                body["agent"] = json!(a);
            }
            if let Some((m, v)) = &prepared_model {
                body["model"] = model_ref(m, v.as_deref());
            }
            client.session_create(body).await.map_err(e)?
        }
    };
    if let Some(env) = environment {
        client.environment(&session.id, env).await.map_err(e)?;
    }
    Ok(Resolved {
        agent: prepared_agent.or(session.agent.clone()),
        model: prepared_model.as_ref().map(|m| m.0.clone()),
        variant: prepared_model.and_then(|m| m.1),
        location,
        session,
        resume,
    })
}
