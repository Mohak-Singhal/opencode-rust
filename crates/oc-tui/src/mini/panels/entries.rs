//! Panel entries for each panel kind, and the filtered item list.

use super::{Panel, PanelAction, PanelData, PanelEntry, PanelKind, subagent_status_label};
use crate::mini::menu::FooterTone;
use crate::mini::types::{Delivery, ModelSel, SubagentStatus};
use crate::mini::verbosity::{match_mini_verbosity, verbosity_label};
use crate::mini::{fuzzysort, motion};
use crate::util::locale;

impl Panel {
    pub fn entries(&self, d: &PanelData) -> Vec<PanelEntry> {
        match self.kind {
            PanelKind::Command => {
                let active = d
                    .subagents
                    .iter()
                    .filter(|s| s.status == SubagentStatus::Running)
                    .count();
                let mut v = vec![
                    PanelEntry::new("Session", "Open editor", PanelAction::Editor)
                        .footer(Some("/editor".into()))
                        .keywords("editor compose draft external editor"),
                    PanelEntry::new("Session", "Show status", PanelAction::Status)
                        .keywords("status activity model context usage footer"),
                ];
                if !d.subagents.is_empty() {
                    v.push(
                        PanelEntry::new("Session", "View subagents", PanelAction::Subagent)
                            .footer(Some(if active > 0 {
                                format!("{active} active")
                            } else {
                                format!("{} recent", d.subagents.len())
                            }))
                            .keywords(
                                d.subagents
                                    .iter()
                                    .map(|s| {
                                        format!(
                                            "{} {} {}",
                                            s.label,
                                            s.description,
                                            s.title.clone().unwrap_or_default()
                                        )
                                    })
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            ),
                    );
                }
                v.push(
                    PanelEntry::new(
                        "Session",
                        "Compact session",
                        PanelAction::Slash("compact".into()),
                    )
                    .footer(Some("/compact".into()))
                    .keywords("compact session context"),
                );
                v.push(
                    PanelEntry::new("Session", "New session", PanelAction::Slash("new".into()))
                        .footer(Some("/new".into()))
                        .keywords("new session clear"),
                );
                v.push(PanelEntry::new("Agent", "Switch agent", PanelAction::Agent));
                v.push(PanelEntry::new("Agent", "Switch model", PanelAction::Model));
                if !d.queued.is_empty() {
                    v.push(
                        PanelEntry::new("Agent", "View pending prompts", PanelAction::Queued)
                            .footer(Some(format!("{} pending", d.queued.len())))
                            .keywords(
                                d.queued
                                    .iter()
                                    .map(|q| q.prompt.text.clone())
                                    .collect::<Vec<_>>()
                                    .join(" "),
                            ),
                    );
                }
                v.push(
                    PanelEntry::new("Agent", "Variant cycle", PanelAction::VariantCycle)
                        .footer(Some(d.variant_cycle.clone()).filter(|s| !s.is_empty()))
                        .keywords("variant cycle"),
                );
                if !d.variants.is_empty() {
                    v.push(
                        PanelEntry::new("Agent", "Switch model variant", PanelAction::VariantList)
                            .keywords(format!("variant variants {}", d.variants.join(" "))),
                    );
                }
                v.push(
                    PanelEntry::new("System", "Clear screen", PanelAction::Clear)
                        .footer(Some(d.clear_shortcut.clone()).filter(|s| !s.is_empty()))
                        .keywords("clear screen cls redraw"),
                );
                v.push(
                    PanelEntry::new("System", "Settings", PanelAction::Settings)
                        .footer(Some("/settings".into()))
                        .keywords("/settings settings preferences configuration"),
                );
                v.push(
                    PanelEntry::new("System", "Exit", PanelAction::Exit)
                        .footer(Some("/exit".into()))
                        .keywords("/exit exit"),
                );
                v
            }
            PanelKind::Agent => d
                .agents
                .iter()
                .filter(|a| a.mode != "subagent" && !a.hidden)
                .map(|a| {
                    let current = d.current_agent.as_deref() == Some(a.id.as_str());
                    let mut e = PanelEntry::new("", &a.id, PanelAction::PickAgent(a.id.clone()))
                        .footer(current.then(|| "current".into()))
                        .keywords(format!(
                            "{} {} {}",
                            a.id,
                            a.name,
                            a.description.clone().unwrap_or_default()
                        ));
                    e.item.description = a.description.clone();
                    e.item.footer_tone = Some(FooterTone::Selection);
                    e.item.current = current;
                    e.current = current;
                    e
                })
                .collect(),
            PanelKind::Variant => {
                let mut v = Vec::new();
                let current = d.current_variant.is_none();
                let mut e = PanelEntry::new("", "Default", PanelAction::PickVariant(None))
                    .footer(current.then(|| "current".into()))
                    .keywords("default");
                e.item.footer_tone = Some(FooterTone::Selection);
                e.item.current = current;
                e.current = current;
                v.push(e);
                for variant in &d.variants {
                    let current = d.current_variant.as_deref() == Some(variant.as_str());
                    let mut e = PanelEntry::new(
                        "",
                        variant,
                        PanelAction::PickVariant(Some(variant.clone())),
                    )
                    .footer(current.then(|| "current".into()))
                    .keywords(variant.clone());
                    e.item.footer_tone = Some(FooterTone::Selection);
                    e.item.current = current;
                    e.current = current;
                    v.push(e);
                }
                v
            }
            PanelKind::Settings => {
                let s = &d.settings;
                let show = |b: bool| if b { "show" } else { "hide" }.to_string();
                let row = |cat: &str,
                           display: &str,
                           key: &'static str,
                           value: String,
                           keywords: String| {
                    let saving = self.saving == Some(key);
                    let mut e = PanelEntry::new(cat, display, PanelAction::Setting(key))
                        .footer(Some(if saving { "saving".into() } else { value }))
                        .keywords(keywords);
                    e.item.footer_tone = Some(if saving {
                        FooterTone::Running
                    } else {
                        FooterTone::Selection
                    });
                    e
                };
                let level = verbosity_label(match_mini_verbosity(s));
                let mut v = vec![
                    row(
                        "Transcript",
                        "Verbosity",
                        "verbosity",
                        level.into(),
                        format!("verbosity quiet default everything custom noise {level}"),
                    ),
                    row(
                        "Transcript",
                        "Thinking",
                        "thinking",
                        show(s.thinking),
                        format!("thinking reasoning {}", show(s.thinking)),
                    ),
                    row(
                        "Transcript",
                        "Tools",
                        "tools",
                        show(s.tools),
                        format!(
                            "tools files skills activity work steps intermediate {}",
                            show(s.tools)
                        ),
                    ),
                    row(
                        "Transcript",
                        "Shell",
                        "shell_output",
                        show(s.shell_output),
                        format!("shell tool command output {}", show(s.shell_output)),
                    ),
                    row(
                        "Transcript",
                        "Turn summary",
                        "turn_summary",
                        show(s.turn_summary),
                        format!("turn summary agent model duration {}", show(s.turn_summary)),
                    ),
                    row(
                        "Terminal",
                        "Footer details",
                        "footer",
                        show(s.footer),
                        format!(
                            "footer status activity model context usage {}",
                            show(s.footer)
                        ),
                    ),
                    row(
                        "Terminal",
                        "Splash",
                        "splash",
                        show(s.splash),
                        format!("splash entry exit banner {}", show(s.splash)),
                    ),
                    row(
                        "Terminal",
                        "Monochrome UI",
                        "mono",
                        if s.mono { "on" } else { "off" }.into(),
                        format!(
                            "mono monochrome ascii legacy compat terminal {}",
                            if s.mono { "on" } else { "off" }
                        ),
                    ),
                    row(
                        "Terminal",
                        "Work spinner",
                        "work_spinner",
                        s.work_spinner
                            .trim_start_matches("block-")
                            .replace('-', " "),
                        format!("work spinner animation {}", s.work_spinner),
                    ),
                ];
                let spinner = if s.mono {
                    motion::seed_mono()
                } else {
                    motion::work_spinner(&s.work_spinner)
                };
                v[8].item.icon = Some((
                    if s.mono {
                        "*".into()
                    } else {
                        spinner.frames[0].clone()
                    },
                    None,
                ));
                v
            }
            PanelKind::Subagent => d
                .subagents
                .iter()
                .filter(|t| {
                    if self.active {
                        t.status == SubagentStatus::Running
                    } else {
                        t.status != SubagentStatus::Running
                    }
                })
                .map(|t| {
                    let title = if !t.description.is_empty() {
                        t.description.clone()
                    } else {
                        t.title
                            .clone()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(t.label.clone())
                    };
                    let current = d.current_subagent.as_deref() == Some(t.session_id.as_str());
                    let mut e = PanelEntry::new(
                        "",
                        &title,
                        PanelAction::PickSubagent(t.session_id.clone()),
                    )
                    .footer(Some(subagent_status_label(t.status).into()))
                    .keywords(format!(
                        "{} {} {} {}",
                        t.label,
                        t.description,
                        t.title.clone().unwrap_or_default(),
                        match t.status {
                            SubagentStatus::Running => "running",
                            SubagentStatus::Completed => "completed",
                            SubagentStatus::Cancelled => "cancelled",
                            SubagentStatus::Error => "error",
                        }
                    ));
                    e.item.description = (title != t.label).then(|| t.label.clone());
                    e.item.footer_tone = match t.status {
                        SubagentStatus::Running => Some(FooterTone::Running),
                        SubagentStatus::Error => Some(FooterTone::Error),
                        SubagentStatus::Completed => Some(FooterTone::Success),
                        SubagentStatus::Cancelled => None,
                    };
                    e.current = current;
                    e
                })
                .collect(),
            PanelKind::Queued => d
                .queued
                .iter()
                .map(|q| {
                    PanelEntry::new(
                        "",
                        &q.prompt.text.replace('\n', " "),
                        PanelAction::PickQueued(q.clone()),
                    )
                    .footer(Some(
                        if q.delivery == Delivery::Queue {
                            "queued"
                        } else {
                            "steering"
                        }
                        .into(),
                    ))
                    .keywords(q.prompt.text.clone())
                })
                .collect(),
            PanelKind::Model => {
                let mut v: Vec<PanelEntry> = Vec::new();
                for p in d.providers.as_deref().unwrap_or(&[]) {
                    for (model_id, m) in &p.models {
                        if m.status.as_deref() == Some("deprecated") {
                            continue;
                        }
                        let title = m.name.clone().unwrap_or(model_id.clone());
                        let current = d
                            .current_model
                            .as_ref()
                            .is_some_and(|c| c.provider_id == p.id && &c.model_id == model_id);
                        let footer = if current {
                            Some("current".to_string())
                        } else if m.cost_input == Some(0.0) && p.id == "opencode" {
                            Some("Free".into())
                        } else if &title != model_id {
                            Some(model_id.clone())
                        } else {
                            None
                        };
                        let mut e = PanelEntry::new(
                            &p.name,
                            &title,
                            PanelAction::PickModel(ModelSel {
                                provider_id: p.id.clone(),
                                model_id: model_id.clone(),
                            }),
                        )
                        .footer(footer.clone())
                        .keywords(format!(
                            "{} {} {} {} {}",
                            p.id,
                            p.name,
                            model_id,
                            title,
                            footer.unwrap_or_default()
                        ));
                        e.item.footer_tone = current.then_some(FooterTone::Selection);
                        e.item.current = current;
                        e.current = current;
                        e.provider_id = p.id.clone();
                        e.provider_name = p.name.clone();
                        v.push(e);
                    }
                }
                v.sort_by(|a, b| {
                    let pa =
                        (a.provider_id != "opencode") as i32 - (b.provider_id != "opencode") as i32;
                    if pa != 0 {
                        return pa.cmp(&0);
                    }
                    let n = locale::compare(&a.provider_name, &b.provider_name);
                    if n != std::cmp::Ordering::Equal {
                        return n;
                    }
                    locale::compare(&a.item.display, &b.item.display)
                });
                v
            }
        }
    }

    /// `match(query, entries)`.
    pub fn items(&self, d: &PanelData) -> Vec<PanelEntry> {
        let entries = self.entries(d);
        let q = self.query();
        let text = q.trim();
        if text.is_empty() {
            return entries;
        }
        fuzzysort::go(text, &entries, |e| {
            vec![
                Some(e.item.display.clone()),
                e.item.category.clone(),
                e.item.description.clone(),
                Some(e.keywords.clone()).filter(|k| !k.is_empty()),
            ]
        })
        .into_iter()
        .map(|i| entries[i].clone())
        .collect()
    }
}
