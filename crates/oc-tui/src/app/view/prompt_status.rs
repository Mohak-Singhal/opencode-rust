//! The prompt's metadata row, usage status, and footer line.

use super::{LIVE_CLICK, knight_rider, pad, s};
use crate::app::App;
use crate::theme::{Rgba, Theme};
use crate::ui::text::{Click, SLine, Seg, bold, clip, fg};
use crate::util::locale::{self, width as sw};
use serde_json::Value;

impl App {
    pub(super) fn metadata_segs(&self, t: &Theme, hl: Rgba, muted: bool) -> Vec<Seg> {
        let term_w = self.size.0 as usize;
        if self.editor.shell {
            return vec![s("Shell", hl)];
        }
        let Some(agent) = self.current_agent() else {
            return vec![];
        };
        let agent_label = if term_w < 44 {
            None
        } else {
            Some(locale::titlecase(&agent.id))
        };
        let model = self.current_model();
        let info = self.current_model_info();
        let (model_name, provider) = match &model {
            None => (
                "No provider selected".to_string(),
                "Connect a provider".to_string(),
            ),
            Some(m) => {
                let base = self.standard_model_id(&m.provider_id, &m.id);
                let name = self
                    .model_list()
                    .into_iter()
                    .find(|item| item.provider_id == m.provider_id && item.id == base)
                    .map(|item| item.name)
                    .or_else(|| info.as_ref().map(|i| i.name.clone()))
                    .unwrap_or_else(|| format!("{} (unavailable)", m.id));
                let p = self
                    .providers()
                    .iter()
                    .find(|p| p.id == m.provider_id)
                    .map(|p| p.name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or(m.provider_id.clone());
                (name, p)
            }
        };
        let provider = if term_w < 44 { String::new() } else { provider };
        let variant = self.current_variant();
        let speed = self
            .current_model_speed()
            .map(|value| locale::titlecase(&value));
        // What the workspace's limits leave for the model, once it is running low.
        let limit = self.prompt_limit();
        let limit_text = limit.as_ref().map(|(t, _)| t.clone());
        let auto = self.autoaccept;
        let width = term_w.saturating_sub(if term_w < 44 { 9 } else { 13 });
        let text = |a: &Option<String>,
                    au: bool,
                    m: &str,
                    p: &str,
                    v: &Option<String>,
                    speed: &Option<String>|
         -> String {
            let mut parts: Vec<String> = Vec::new();
            if let Some(a) = a {
                parts.push(a.clone());
            }
            if au {
                parts.push("auto".into());
            }
            if a.is_some() {
                parts.push("·".into());
            }
            parts.push(m.to_string());
            if !p.is_empty() {
                parts.push(p.to_string());
            }
            if let Some(v) = v {
                parts.push("·".into());
                parts.push(v.clone());
            }
            if let Some(speed) = speed {
                parts.push("·".into());
                parts.push(speed.clone());
            }
            if let Some(l) = &limit_text {
                parts.push(format!(" {l}"));
            }
            parts.join(" ")
        };
        let short_provider = provider
            .rsplit(" / ")
            .next()
            .unwrap_or(&provider)
            .to_string();
        let candidates = [
            (auto, model_name.clone(), provider.clone()),
            (false, model_name.clone(), provider.clone()),
            (false, model_name.clone(), short_provider),
            (false, model_name.clone(), String::new()),
        ];
        let fit = candidates
            .iter()
            .find(|(au, m, p)| sw(&text(&agent_label, *au, m, p, &variant, &speed)) <= width)
            .cloned();
        let (au, m, p) = fit.unwrap_or_else(|| {
            let prefix = agent_label
                .as_ref()
                .map(|a| sw(&format!("{a} · ")))
                .unwrap_or(0);
            let suffix = variant
                .as_ref()
                .map(|v| sw(&format!(" · {v}")))
                .unwrap_or(0)
                + speed.as_ref().map(|v| sw(&format!(" · {v}"))).unwrap_or(0)
                + limit_text
                    .as_ref()
                    .map(|l| sw(&format!("  {l}")))
                    .unwrap_or(0);
            let m =
                locale::truncate_width(&model_name, 9.max(width.saturating_sub(prefix + suffix)))
                    .replace(" …", "…");
            (false, m, String::new())
        });
        let mut segs = Vec::new();
        if let Some(a) = &agent_label {
            segs.push(s(a.clone(), hl));
        }
        if au {
            segs.push(pad(1));
            segs.push(s("auto", t.text.muted));
        }
        if agent_label.is_some() {
            segs.push(pad(1));
            segs.push(s("·", t.text.muted));
            segs.push(pad(1));
        }
        segs.push(s(m, if muted { t.text.muted } else { t.text.base }));
        if !p.is_empty() {
            segs.push(pad(1));
            segs.push(s(p, t.text.muted));
        }
        if let Some(v) = variant {
            segs.push(pad(1));
            segs.push(s("·", t.text.muted));
            segs.push(pad(1));
            segs.push(Seg::new(v, bold(fg(t.text.feedback.warning.base))));
        }
        if let Some(speed) = speed {
            segs.push(pad(1));
            segs.push(s("·", t.text.muted));
            segs.push(pad(1));
            segs.push(Seg::new(speed, bold(fg(t.text.feedback.warning.base))));
        }
        if let Some((l, danger)) = limit {
            segs.push(pad(2));
            segs.push(s(
                l,
                if danger {
                    t.text.feedback.error.base
                } else {
                    t.text.muted
                },
            ));
        }
        segs
    }

    /// (tokens, percent, cost) for the footer indicator (`Usage` in
    /// cli-rs prompt_footer): the last assistant message's tokens against
    /// its model window, and the session family's cost.
    pub(super) fn usage_data(&self) -> Option<(f64, Option<i64>, f64)> {
        let sid = self.session_id()?;
        let session = self.store.session(sid)?;
        let boundary = session.revert.as_ref().map(|r| r.message_id.clone());
        let last = self
            .store
            .messages(sid)
            .iter()
            .rev()
            .filter(|m| boundary.as_ref().is_none_or(|b| m.id < *b))
            .find(|m| m.kind == "assistant" && m.tokens.as_ref().is_some_and(|t| t.total() > 0.0));
        let (tokens, percent) = match last {
            Some(m) => {
                let tokens = m
                    .tokens
                    .as_ref()
                    .expect("find() required tokens to be Some")
                    .total();
                let mr = m.model.clone().unwrap_or_default();
                let percent = self
                    .models_ref()
                    .iter()
                    .find(|x| x.provider_id == mr.provider_id && x.id == mr.id)
                    .map(|x| x.limit.context)
                    .filter(|c| *c > 0.0)
                    .map(|c| (tokens / c * 100.0).round() as i64);
                (tokens, percent)
            }
            None => (0.0, None),
        };
        let cost = if session.parent_id.is_some() {
            session.cost
        } else {
            let fam = self
                .store
                .family
                .get(sid)
                .cloned()
                .unwrap_or_else(|| vec![sid.to_string()]);
            fam.iter()
                .map(|id| self.store.session(id).map(|s| s.cost).unwrap_or(0.0))
                .sum()
        };
        (tokens > 0.0 || percent.is_some()).then_some((tokens, percent, cost))
    }

    pub(super) fn prompt_footer(&self, t: &Theme, width: usize) -> SLine {
        let term_w = self.size.0 as usize;
        let kb = &self.keybinds;
        // Left: status, or the location cut to the room the right side leaves (gap 2).
        let mut left: Vec<Seg> = Vec::new();
        let mut location: Option<String> = None;
        if self.running() {
            left.push(pad(1));
            if self.config.animations() {
                left.extend(knight_rider(self.frame_index(), self.highlight(t), t));
            } else {
                left.push(s("[⋯]", t.text.muted));
            }
            left.push(pad(1));
            if self.interrupt > 0 {
                left.push(s("esc again to interrupt", t.text.feedback.warning.base));
            } else {
                left.push(s("esc", t.text.base));
                left.push(s(" interrupt", t.text.muted));
            }
        } else {
            let dir = self.location_dir();
            let branch = self
                .loc()
                .and_then(|l| l.vcs.as_ref())
                .and_then(|v| v.pointer("/branch/current"))
                .and_then(|b| b.as_str())
                .map(|b| b.to_string());
            let label = format!(
                "{}{}",
                locale::abbreviate_home(&dir),
                branch.map(|b| format!(":{b}")).unwrap_or_default()
            );
            location = Some(label);
        }
        // Right: PromptFooter. Its hints read as disabled while a side pane has the focus.
        let interactive = !self.right_focus || self.session_id().is_none();
        let dim = |c: crate::theme::Rgba| fg(c).add_modifier(ratatui::style::Modifier::DIM);
        let hint_key = if interactive {
            fg(t.text.base)
        } else {
            dim(t.text.action.primary.disabled)
        };
        let hint_label = if interactive {
            fg(t.text.muted)
        } else {
            dim(t.text.action.primary.disabled)
        };
        let show_details = self.interrupt == 0 || term_w >= 80;
        let mut right: Vec<Seg> = Vec::new();
        if self.editor.shell {
            right.push(s("esc", t.text.base));
            right.push(s(
                if term_w < 44 {
                    " shell"
                } else {
                    " exit shell mode"
                },
                t.text.muted,
            ));
        } else if self.builtin_active("opencode.prompt.footer") {
            let sid = self.session_id().map(|x| x.to_string());
            let home = sid.is_none();
            // `busyCounts` (2.4.1): a subagent that owns a running job counts too.
            let counts = sid
                .as_ref()
                .map(|s| self.busy_counts(s))
                .unwrap_or_default();
            let label = |n: usize, what: &str| {
                (n > 0).then(|| format!("{n} {what}{}", if n == 1 { "" } else { "s" }))
            };
            let items: Vec<String> = [
                label(counts.scripts, "script"),
                label(counts.subagents, "subagent"),
                label(counts.shells, "shell"),
            ]
            .into_iter()
            .flatten()
            .collect();
            let live = !items.is_empty();
            let goal = if sid.is_some() {
                self.goal_item(t)
            } else {
                None
            };
            // `prompt.hints` controls the agent and command shortcuts below the prompt.
            // The live-work key remains visible because it is an actionable status item.
            let hints = self.config.get("prompt.hints").and_then(Value::as_bool) != Some(false);
            let command = if hints {
                kb.shortcut("command.palette.show")
            } else {
                String::new()
            };
            let child_key = if live {
                kb.shortcut("session.child.first")
            } else {
                String::new()
            };
            // cli-rs prompt_footer view: the palette hint keeps its place before
            // the indicator; the indicator gets the room the live items and the
            // hint leave. Items are separated by two spaces.
            let separator = "  ";
            let live_width = (if child_key.is_empty() {
                0
            } else {
                sw(&child_key) + 1
            }) + sw(&items.join(separator));
            let full_room = {
                let w = term_w.saturating_sub(8);
                w.saturating_sub(28.min(w / 2))
            };
            let budget = full_room.saturating_sub(if live_width > 0 { live_width + 2 } else { 0 });
            let hint_text = if command.is_empty() {
                String::new()
            } else {
                format!("{command} commands")
            };
            let hint_fits = !hint_text.is_empty() && sw(&hint_text) <= budget;
            let usage_room = if hint_fits {
                budget.saturating_sub(sw(&hint_text) + 2)
            } else {
                budget
            };
            let indicator = if show_details {
                self.usage_data().map_or_else(Vec::new, |data| {
                    fitted_indicator(
                        t,
                        data,
                        term_w,
                        usage_room,
                        self.sidebar_visible(),
                        self.config.footer_cost(),
                    )
                })
            } else {
                Vec::new()
            };
            let usage = !indicator.is_empty();
            let shortcuts = if home {
                hints && term_w >= 44
            } else {
                hint_fits
            };
            let busy = goal.is_some() || live || usage;
            // The agents hint shows while nothing else does, and goes before the palette hint.
            let agents_text = format!("{} agents", kb.shortcut("agent.cycle"));
            let agents_fit = hint_fits && sw(&agents_text) + 2 + sw(&hint_text) <= budget;
            if busy {
                if live {
                    // A click opens the composer on the first busy tab (`busyTab`).
                    let click = Click::Custom(format!(
                        "{LIVE_CLICK}{}",
                        super::super::composer::busy_tab(counts)
                    ));
                    if !child_key.is_empty() {
                        right.push(s(format!("{child_key} "), t.text.base).on_click(click.clone()));
                    }
                    right.push(s(items.join(separator), t.text.muted).on_click(click));
                }
                if let Some(g) = goal.clone() {
                    if live {
                        right.push(s(separator, t.text.muted));
                    }
                    right.push(g);
                }
                if usage {
                    if live || goal.is_some() {
                        right.push(s(separator, t.text.muted));
                    }
                    // A click floats the sidebar over the transcript.
                    let float_click = Click::Custom("sidebar.float".into());
                    right.extend(
                        indicator
                            .into_iter()
                            .map(|seg| seg.on_click(float_click.clone())),
                    );
                }
            } else if show_details && shortcuts && (home || agents_fit) {
                right.push(Seg::new(kb.shortcut("agent.cycle"), hint_key));
                right.push(Seg::new(" agents", hint_label));
            }
            if show_details && shortcuts && (hints && !command.is_empty() || home) {
                if !right.is_empty() {
                    right.push(pad(2));
                }
                right.push(Seg::new(command, hint_key));
                right.push(Seg::new(" commands", hint_label));
            }
        }
        let rw: usize = right.iter().map(|x| x.width()).sum();
        if let Some(label) = location {
            // Upstream's measured location slot varies by mode/run (managed capture:
            // elided at ~40 cols with gap 2; standalone capture: full label with gap 4 —
            // its onSizeChange width signal races first layout). Reserve the deterministic
            // flex remainder (gap 2), matching the managed-mode capture.
            let room = width.saturating_sub(rw + if rw > 0 { 2 } else { 0 });
            left.push(
                s(locale::truncate_file_path(&label, room), t.text.muted)
                    .on_click(Click::Custom("workspace.directory".into())),
            );
        }
        let lw: usize = left.iter().map(|x| x.width()).sum();
        let mut segs = left;
        segs.push(pad(width.saturating_sub(lw + rw)));
        segs.extend(right);
        SLine::new(clip(&segs, width))
    }
}

/// How much of the indicator shows, each level adding to the ones before it
/// (cli-rs `Detail`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Detail {
    Ring,
    Percent,
    Tokens,
    Cost,
}

/// The ring filled to the nearest quarter of `percent`.
fn ring_glyph(percent: i64) -> char {
    const RING: [char; 5] = ['\u{25cb}', '\u{25d4}', '\u{25d1}', '\u{25d5}', '\u{25cf}'];
    RING[((percent.clamp(0, 100) + 12) / 25) as usize]
}

/// The context percent's role at/above the near-full thresholds (80/95).
fn percent_color(percent: i64, t: &Theme) -> Option<Rgba> {
    if percent >= 95 {
        Some(t.text.feedback.error.base)
    } else if percent >= 80 {
        Some(t.text.feedback.warning.base)
    } else {
        None
    }
}

/// A token count in at most four digits and a unit: `800`, `4.5k`, `429k`, `1.2M`.
fn compact_tokens(tokens: f64) -> String {
    if tokens >= 999_500.0 {
        format!("{:.1}M", tokens / 1_000_000.0)
    } else if tokens >= 9_950.0 {
        format!("{:.0}k", tokens / 1000.0)
    } else if tokens >= 1000.0 {
        format!("{:.1}k", tokens / 1000.0)
    } else {
        format!("{tokens:.0}")
    }
}

/// A cost in at most six characters, rounded to the unit it shows.
fn short_money(cost: f64) -> String {
    if (cost * 100.0).round() < 10_000.0 {
        format!("${:.2}", (cost * 100.0).round() / 100.0)
    } else if cost.round() < 1000.0 {
        format!("${:.0}", cost.round())
    } else if (cost / 100.0).round() < 1000.0 {
        format!("${:.1}k", (cost / 100.0).round() / 10.0)
    } else {
        format!("${:.0}k", (cost / 1000.0).round())
    }
}

/// The indicator at one detail level: ring, near-full percent, tokens, cost.
fn indicator_segs(t: &Theme, data: (f64, Option<i64>, f64), detail: Detail) -> Vec<Seg> {
    let (tokens, percent, cost) = data;
    let mut parts: Vec<Seg> = Vec::new();
    if detail >= Detail::Ring
        && let Some(p) = percent
    {
        parts.push(s(ring_glyph(p).to_string(), t.text.muted));
    }
    if detail >= Detail::Percent
        && let Some(p) = percent
        && let Some(color) = percent_color(p, t)
    {
        parts.push(s(format!("{p}%"), color));
    }
    let mut figures: Vec<String> = Vec::new();
    if detail >= Detail::Tokens {
        figures.push(compact_tokens(tokens));
    }
    if detail >= Detail::Cost && cost > 0.0 {
        figures.push(short_money(cost));
    }
    if !figures.is_empty() {
        parts.push(s(figures.join(" "), t.text.muted));
    }
    let mut out: Vec<Seg> = Vec::new();
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            out.push(pad(1));
        }
        out.push(part);
    }
    out
}

/// The indicator in `room` cells: cost goes first (and below 60 columns),
/// then tokens, then ring and percent (cli-rs `fitted_in`).
fn fitted_indicator(
    t: &Theme,
    data: (f64, Option<i64>, f64),
    width: usize,
    room: usize,
    sidebar: bool,
    show_cost: bool,
) -> Vec<Seg> {
    let first = if sidebar {
        Detail::Ring
    } else if show_cost && width >= 60 {
        Detail::Cost
    } else {
        Detail::Tokens
    };
    for detail in [Detail::Cost, Detail::Tokens, Detail::Percent, Detail::Ring] {
        if detail > first || (sidebar && detail != Detail::Ring) {
            continue;
        }
        let segs = indicator_segs(t, data, detail);
        let w: usize = segs.iter().map(|x| x.width()).sum();
        if w <= room {
            return segs;
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_and_compact_formats() {
        assert_eq!(ring_glyph(0), '\u{25cb}');
        assert_eq!(ring_glyph(12), '\u{25cb}');
        assert_eq!(ring_glyph(13), '\u{25d4}');
        assert_eq!(ring_glyph(50), '\u{25d1}');
        assert_eq!(ring_glyph(87), '\u{25d5}');
        assert_eq!(ring_glyph(100), '\u{25cf}');
        assert_eq!(compact_tokens(800.0), "800");
        assert_eq!(compact_tokens(4_500.0), "4.5k");
        assert_eq!(compact_tokens(429_000.0), "429k");
        assert_eq!(compact_tokens(1_200_000.0), "1.2M");
        assert_eq!(short_money(4.31), "$4.31");
        assert_eq!(short_money(312.0), "$312");
        assert_eq!(short_money(3_100.0), "$3.1k");
        assert_eq!(short_money(120_000.0), "$120k");
    }
}
