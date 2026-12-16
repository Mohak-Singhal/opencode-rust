//! The command palette and the model picker dialog.

use super::{Cmd, settings};
use crate::api::types::{ModelInfo, ProviderInfo};
use crate::app::App;
use crate::ui::dialog::{Action, Dialog, Opt, Select, Size};
use crate::util::locale;
use serde_json::json;

impl App {
    pub fn open_palette(&mut self) {
        let kb = &self.keybinds;
        let cmds: Vec<Cmd> = self
            .commands()
            .into_iter()
            .filter(|c| c.palette && c.id != "command.palette.show")
            .collect();
        let mut opts: Vec<Opt> = Vec::new();
        for c in cmds.iter().filter(|c| c.suggested) {
            let mut o = Opt::new(c.title.clone(), format!("suggested:{}", c.id)).cat("Suggested");
            o.footer = Some(kb.shortcut_all(&c.id)).filter(|f| !f.is_empty());
            o.description = c.description.clone();
            opts.push(o);
        }
        for c in &cmds {
            let mut o = Opt::new(c.title.clone(), c.id.clone()).cat(c.group);
            let footer = kb.shortcut_all(&c.id);
            o.footer = Some(footer.clone()).filter(|f| !f.is_empty());
            o.description = c.description.clone();
            o.search_text = Some(format!(
                "{} {}",
                c.id,
                c.description.clone().unwrap_or_default()
            ));
            o.search_footer = Some(if footer.is_empty() {
                c.group.to_string()
            } else {
                format!("{} · {footer}", c.group)
            });
            opts.push(o);
        }
        for (cat, title, path, _, _, _) in settings() {
            let mut o = Opt::new(title, format!("setting:{path}")).cat("__settings");
            o.search_footer = Some(format!("Settings · {cat}"));
            o.search_text = Some(format!("{cat} {path}"));
            o.disabled = true;
            opts.push(o);
        }
        let mut s = Select::new("Commands", opts);
        s.search_in_title = true;
        s.flat = true;
        s.threshold = 0.7;
        self.open_dialog(Dialog::select("palette", s, Size::Medium));
    }

    /// `useConnected`: `hasConnectedProvider` over the location's integrations, providers and models (each empty
    /// until loaded).
    pub fn has_connected_provider(&self) -> bool {
        let Some(l) = self.loc() else { return false };
        super::super::integration::has_connected_provider(
            l.integrations.as_deref().unwrap_or_default(),
            l.providers.as_deref().unwrap_or_default(),
            l.models.as_deref().unwrap_or_default(),
        )
    }

    /// Open the model picker (`DialogModel`). Since 2.2.7 it has no usage action and does not reload the limits.
    pub fn open_model_dialog(&mut self, provider: Option<String>) {
        let priority: Vec<String> = self
            .models
            .favorite
            .iter()
            .map(|f| {
                format!(
                    "{}/{}",
                    f.provider_id,
                    self.standard_model_id(&f.provider_id, &f.model_id)
                )
            })
            .collect();
        self.model_dialog_filtered(provider, None, priority);
    }

    /// Open the model picker scoped to every provider belonging to an integration.
    pub fn open_model_dialog_for_integration(&mut self, integration: String) {
        let priority: Vec<String> = self
            .models
            .favorite
            .iter()
            .map(|f| {
                format!(
                    "{}/{}",
                    f.provider_id,
                    self.standard_model_id(&f.provider_id, &f.model_id)
                )
            })
            .collect();
        self.model_dialog_filtered(None, Some(integration), priority);
    }

    /// `DialogModel` (legacy layout): Favorites and Recent sections while not searching, then every
    /// model in the server's order (grouped by provider when connected, free first). Without a connection the flat
    /// list puts the favorites of `priority` (the snapshot taken when the picker opened) first.
    pub(in crate::app) fn model_dialog(&mut self, provider: Option<String>, priority: Vec<String>) {
        let providers = self.providers();
        self.model_dialog_filtered_with_providers(provider, None, priority, providers);
    }

    fn model_dialog_filtered(
        &mut self,
        provider: Option<String>,
        integration: Option<String>,
        priority: Vec<String>,
    ) {
        let providers = self.providers();
        self.model_dialog_filtered_with_providers(provider, integration, priority, providers);
    }

    fn model_dialog_filtered_with_providers(
        &mut self,
        provider: Option<String>,
        integration: Option<String>,
        priority: Vec<String>,
        providers: Vec<ProviderInfo>,
    ) {
        let integration_providers: Vec<String> =
            integration.as_ref().map_or_else(Vec::new, |integration| {
                providers
                    .iter()
                    .filter(|p| {
                        p.integration_id.as_deref() == Some(integration) || p.id == *integration
                    })
                    .map(|p| p.id.clone())
                    .collect()
            });
        let all_models = self.model_list();
        let available_model_ids: std::collections::HashSet<String> = all_models
            .iter()
            .map(|model| format!("{}/{}", model.provider_id, model.id))
            .collect();
        let models: Vec<ModelInfo> = all_models
            .iter()
            .filter(|&m| {
                m.status != "deprecated"
                    && !m
                        .experimental
                        .as_ref()
                        .and_then(|e| e.speed.as_ref())
                        .is_some_and(|speed| {
                            available_model_ids
                                .contains(&format!("{}/{}", m.provider_id, speed.base))
                        })
                    && provider.as_ref().is_none_or(|p| &m.provider_id == p)
                    && integration
                        .as_ref()
                        .is_none_or(|_| integration_providers.contains(&m.provider_id))
            })
            .cloned()
            .collect();
        let pname = |id: &str| {
            providers
                .iter()
                .find(|p| p.id == id)
                .map(|p| p.name.clone())
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| id.to_string())
        };
        let connected = self.has_connected_provider();
        let show_extra = connected && provider.is_none();
        let key = |m: &ModelInfo| format!("{}/{}", m.provider_id, m.id);
        let mut opts: Vec<Opt> = Vec::new();
        let mut sectioned: Vec<String> = Vec::new();
        if show_extra {
            let favorites = self.models.favorite.clone();
            for f in &favorites {
                let model_id = self.standard_model_id(&f.provider_id, &f.model_id);
                if let Some(m) = models
                    .iter()
                    .find(|m| m.provider_id == f.provider_id && m.id == model_id)
                {
                    let mut o = Opt::new(m.name.clone(), format!("section:{}", key(m)))
                        .cat("Favorites")
                        .desc(pname(&m.provider_id));
                    if m.free() {
                        o.footer = Some("Free".into());
                    }
                    opts.push(o);
                    sectioned.push(key(m));
                }
            }
            for r in &self.models.recent {
                if favorites.iter().any(|f| {
                    f.provider_id == r.provider_id
                        && self.standard_model_id(&f.provider_id, &f.model_id)
                            == self.standard_model_id(&r.provider_id, &r.model_id)
                }) {
                    continue;
                }
                let model_id = self.standard_model_id(&r.provider_id, &r.model_id);
                if let Some(m) = models
                    .iter()
                    .find(|m| m.provider_id == r.provider_id && m.id == model_id)
                {
                    let mut o = Opt::new(m.name.clone(), format!("section:{}", key(m)))
                        .cat("Recent")
                        .desc(pname(&m.provider_id));
                    if m.free() {
                        o.footer = Some("Free".into());
                    }
                    opts.push(o);
                    sectioned.push(key(m));
                }
            }
        }
        // `sortModelOptions`: a stable sort keeping the server's order within each group.
        // Connected order follows the desktop `popularProviders` list (2.5.1
        // cli-rs `POPULAR_PROVIDERS`), then provider name; free models keep
        // their in-provider lead as the final tiebreak.
        const POPULAR_PROVIDERS: &[&str] = &[
            "opencode-go",
            "opencode",
            "google-ai-plan",
            "openai",
            "anthropic",
            "claude-agent",
            "github-copilot",
            "google",
            "openrouter",
            "vercel",
        ];
        let popular_rank = |id: &str| {
            POPULAR_PROVIDERS
                .iter()
                .position(|p| *p == id)
                .unwrap_or(POPULAR_PROVIDERS.len())
        };
        let mut rest: Vec<&ModelInfo> = models.iter().collect();
        rest.sort_by(|a, b| {
            let grouped = if connected {
                popular_rank(&a.provider_id)
                    .cmp(&popular_rank(&b.provider_id))
                    .then(locale::compare(
                        &pname(&a.provider_id),
                        &pname(&b.provider_id),
                    ))
            } else {
                std::cmp::Ordering::Equal
            };
            grouped.then(b.free().cmp(&a.free()))
        });
        if !connected {
            // `prioritizeFavorites`: a stable sort, favorites (as of opening) first.
            rest.sort_by_key(|m| !priority.contains(&key(m)));
        }
        let sections_len = opts.len();
        let current_value = self.current_model().map(|m| {
            let base = self
                .model_list()
                .into_iter()
                .find(|item| item.provider_id == m.provider_id && item.id == m.id)
                .and_then(|item| {
                    item.experimental
                        .as_ref()
                        .and_then(|e| e.speed.as_ref())
                        .map(|speed| speed.base.clone())
                })
                .unwrap_or_else(|| m.id.clone());
            format!("{}/{}", m.provider_id, base)
        });
        let mut rest_base: Vec<serde_json::Value> = Vec::new();
        for m in &rest {
            let mut o = Opt::new(m.name.clone(), key(m));
            if connected {
                o.category = Some(pname(&m.provider_id));
            }
            let favorite = self.model_is_favorite(&m.provider_id, &m.id);
            if favorite {
                o.description = Some("(Favorite)".into());
            }
            if m.free() {
                o.footer = Some("Free".into());
            }
            let facts = model_facts(m);
            if !facts.is_empty() {
                o.details = vec![facts.clone()];
            }
            // Shown in a section above; the full list holds it again only while searching.
            o.disabled = sectioned.contains(&key(m));
            let recent = self
                .models
                .recent
                .iter()
                .position(|r| {
                    r.provider_id == m.provider_id
                        && self.standard_model_id(&r.provider_id, &r.model_id) == m.id
                })
                .unwrap_or(usize::MAX);
            rest_base.push(json!({
                "title": o.title, "value": o.value, "description": o.description,
                "category": o.category, "footer": o.footer, "disabled": o.disabled,
                "details": o.details,
                "provider_id": m.provider_id,
                "version": m.family.as_ref().map(|f| format!("{f}\n{}", unversioned(&m.name))),
                "favorite": favorite,
                "recent": recent,
                "current": current_value.as_deref() == Some(key(m).as_str()),
                "facts": facts,
            }));
            opts.push(o);
        }
        let sections: Vec<serde_json::Value> = opts[..sections_len]
            .iter()
            .map(|o| {
                json!({
                    "title": o.title, "value": o.value, "description": o.description,
                    "category": o.category, "footer": o.footer, "disabled": o.disabled,
                    "details": o.details,
                })
            })
            .collect();
        opts.truncate(sections_len);
        opts.extend(collapse_rest(&rest_base, &[]));
        let title = provider
            .as_ref()
            .map(|p| pname(p))
            .unwrap_or_else(|| "Select model".into());
        let rows: Vec<serde_json::Value> = models
            .iter()
            .map(|m| {
                let recent = self
                    .models
                    .recent
                    .iter()
                    .position(|r| {
                        r.provider_id == m.provider_id
                            && self.standard_model_id(&r.provider_id, &r.model_id) == m.id
                    })
                    .unwrap_or(usize::MAX);
                json!({
                    "value": key(m),
                    "title": m.name,
                    "provider_name": pname(&m.provider_id),
                    "provider_id": m.provider_id,
                    "model_id": m.id,
                    "category": if connected { pname(&m.provider_id) } else { String::new() },
                    "favorite": self.model_is_favorite(&m.provider_id, &m.id),
                    "priority": priority.contains(&key(m)),
                    "recent": recent,
                    "free": m.free(),
                    "facts": model_facts(m),
                    "variants": m.variants.iter().map(|v| v.id.clone()).collect::<Vec<_>>(),
                })
            })
            .collect();
        let mut s = Select::new(title, opts);
        s.search_in_title = true;
        s.placeholder = "Search models".into();
        // Tiered search ranking (upstream Catalog::options) recomputes the
        // rows on each filter change instead of the generic fuzzy filter.
        s.skip_filter = true;
        s.flat = true;
        s.current = self.current_model().map(|m| {
            let base = self
                .model_list()
                .into_iter()
                .find(|item| item.provider_id == m.provider_id && item.id == m.id)
                .and_then(|item| {
                    item.experimental
                        .and_then(|e| e.speed)
                        .map(|speed| speed.base)
                })
                .unwrap_or(m.id);
            format!("{}/{}", m.provider_id, base)
        });
        s.actions = vec![
            Action::new(
                "model.dialog.provider",
                if connected {
                    "Connect an integration"
                } else {
                    "View all integrations"
                },
            )
            .dialog_level(),
            Action::new("model.dialog.favorite", "Favorite"),
        ];
        let mut d = Dialog::select("model", s, Size::Medium);
        d.data = json!({
            "provider": provider, "priority": priority, "rows": rows,
            "sections": sections, "restBase": rest_base, "expanded": [],
            "current": current_value,
        });
        self.open_dialog(d);
    }
}

impl App {
    /// Tiered model search (upstream `Catalog::options`): on each filter
    /// change, matches are re-ranked by (tier, favorites-at-open, recents,
    /// list order), with provider/model slash reading and variant search.
    pub(crate) fn model_filter_changed(&mut self, filter: &str) {
        let needle = filter.trim();
        let data = match self
            .dialogs
            .last()
            .filter(|d| d.purpose == "model")
            .map(|d| d.data.clone())
        {
            Some(data) => data,
            None => return,
        };
        let rows = data
            .get("rows")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let Some(dialog) = self.dialogs.last_mut().filter(|d| d.purpose == "model") else {
            return;
        };
        let Some(sel) = dialog.sel() else { return };
        if needle.is_empty() {
            sel.options = data
                .get("base")
                .and_then(|v| v.as_array())
                .map(|base| {
                    base.iter()
                        .map(|o| {
                            let mut opt = Opt::new(
                                o.get("title").and_then(|v| v.as_str()).unwrap_or_default(),
                                o.get("value").and_then(|v| v.as_str()).unwrap_or_default(),
                            );
                            opt.description = o
                                .get("description")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            opt.category = o
                                .get("category")
                                .and_then(|v| v.as_str())
                                .map(str::to_string);
                            opt.footer =
                                o.get("footer").and_then(|v| v.as_str()).map(str::to_string);
                            opt.disabled =
                                o.get("disabled").and_then(|v| v.as_bool()).unwrap_or(false);
                            opt
                        })
                        .collect()
                })
                .unwrap_or_default();
            sel.selected = 0;
            sel.scroll = 0;
            if let Some(obj) = dialog.data.as_object_mut() {
                obj.remove("picked");
            }
            return;
        }
        let (mut matches, variant_word, effective) = match variant_search(&rows, needle) {
            Some((found, word, rest)) => (found, Some(word), rest),
            None => (search_rows(&rows, needle), None, needle.to_string()),
        };
        let search = effective
            .split_once('/')
            .map_or(effective.as_str(), |(_, model)| model.trim())
            .to_lowercase();
        matches.sort_by_cached_key(|&index| {
            let row = &rows[index];
            (
                model_tier(row, &search),
                !row.get("priority")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                row.get("recent")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(usize::MAX as u64),
                index,
            )
        });
        let mut picked = serde_json::Map::new();
        sel.options = matches
            .iter()
            .map(|&index| {
                let row = &rows[index];
                let value = row
                    .get("value")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let mut opt = Opt::new(
                    row.get("title")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default(),
                    value,
                );
                opt.description = row
                    .get("provider_name")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                if row.get("free").and_then(|v| v.as_bool()).unwrap_or(false) {
                    opt.footer = Some("Free".into());
                }
                if let Some(word) = &variant_word
                    && let Some(variant) =
                        row.get("variants")
                            .and_then(|v| v.as_array())
                            .and_then(|vs| {
                                vs.iter()
                                    .filter_map(|v| v.as_str())
                                    .find(|id| id.eq_ignore_ascii_case(word))
                            })
                {
                    picked.insert(value.to_string(), json!(variant));
                }
                opt
            })
            .collect();
        sel.selected = 0;
        sel.scroll = 0;
        if let Some(obj) = dialog.data.as_object_mut() {
            obj.insert("picked".into(), serde_json::Value::Object(picked));
        }
    }
}

fn row_str<'a>(row: &'a serde_json::Value, key: &str) -> &'a str {
    row.get(key).and_then(|v| v.as_str()).unwrap_or_default()
}

/// The tier of a search match (upstream `tier`): provider-prefix, then
/// title/word-prefix, then squashed-contains, then any other match.
fn model_tier(row: &serde_json::Value, search: &str) -> u8 {
    if [row_str(row, "provider_name"), row_str(row, "provider_id")]
        .iter()
        .any(|name| name.to_lowercase().starts_with(search))
    {
        return 0;
    }
    let title = row_str(row, "title").to_lowercase();
    let words: Vec<&str> = title
        .split(|c: char| !c.is_alphanumeric() && c != '.')
        .filter(|word| !word.is_empty())
        .collect();
    if title.starts_with(search)
        || search
            .split_whitespace()
            .all(|part| words.iter().any(|word| word.starts_with(part)))
    {
        return 1;
    }
    let squash = |text: &str| {
        text.chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    if squash(&title).contains(&squash(search)) {
        return 2;
    }
    3
}

fn fuzzy_hit(needle: &str, hay: &str) -> bool {
    crate::ui::dialog::fuzzy(needle, hay).is_some()
}

/// Row indexes matching `needle` (upstream `Catalog::search`): a `/` search
/// matches by whole-ID fuzzy or provider-then-model fuzzy.
fn search_rows(rows: &[serde_json::Value], needle: &str) -> Vec<usize> {
    match needle.split_once('/') {
        None => rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                fuzzy_hit(needle, row_str(row, "title"))
                    || fuzzy_hit(needle, row_str(row, "category"))
                    || fuzzy_hit(needle, row_str(row, "model_id"))
                    || fuzzy_hit(needle, row_str(row, "provider_id"))
            })
            .map(|(index, _)| index)
            .collect(),
        Some((provider, model)) => {
            let provider = provider.trim();
            let model = model.trim();
            let of_provider: std::collections::HashSet<usize> = if provider.is_empty() {
                (0..rows.len()).collect()
            } else {
                rows.iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        fuzzy_hit(provider, row_str(row, "provider_name"))
                            || fuzzy_hit(provider, row_str(row, "provider_id"))
                    })
                    .map(|(index, _)| index)
                    .collect()
            };
            let mut found: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, row)| fuzzy_hit(needle, row_str(row, "model_id")))
                .map(|(index, _)| index)
                .collect();
            if model.is_empty() {
                found.extend(of_provider);
            } else {
                found.extend(rows.iter().enumerate().filter_map(|(index, row)| {
                    (of_provider.contains(&index)
                        && (fuzzy_hit(model, row_str(row, "title"))
                            || fuzzy_hit(model, row_str(row, "model_id"))))
                    .then_some(index)
                }));
            }
            found.sort_unstable();
            found.dedup();
            found
        }
    }
}

/// A multi-word search where one word names a variant of the models the
/// others find (upstream `variant_search`).
fn variant_search(
    rows: &[serde_json::Value],
    needle: &str,
) -> Option<(Vec<usize>, String, String)> {
    let words: Vec<&str> = needle.split_whitespace().collect();
    if words.len() < 2 {
        return None;
    }
    words.iter().enumerate().find_map(|(at, word)| {
        let rest = words
            .iter()
            .enumerate()
            .filter(|(other, _)| *other != at)
            .map(|(_, word)| *word)
            .collect::<Vec<_>>()
            .join(" ");
        let found: Vec<usize> = search_rows(rows, &rest)
            .into_iter()
            .filter(|&index| {
                rows[index]
                    .get("variants")
                    .and_then(|v| v.as_array())
                    .is_some_and(|vs| {
                        vs.iter()
                            .filter_map(|v| v.as_str())
                            .any(|id| id.eq_ignore_ascii_case(word))
                    })
            })
            .collect();
        (!found.is_empty()).then(|| (found, word.to_lowercase(), rest))
    })
}

/// One serialized option back to an `Opt` (sections and collapsed rest rows).
fn opt_from_entry(entry: &serde_json::Value) -> Opt {
    let mut opt = Opt::new(
        entry
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
        entry
            .get("value")
            .and_then(|v| v.as_str())
            .unwrap_or_default(),
    );
    opt.description = entry
        .get("description")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    opt.category = entry
        .get("category")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    opt.footer = entry
        .get("footer")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    opt.disabled = entry
        .get("disabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    opt.details = entry
        .get("details")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    opt
}

/// Each version group shows its newest model and one muted `+N more` row
/// for the rest until Enter expands the group (upstream `collapsed`); the
/// current, favorite and recent models always show.
fn collapse_rest(rest_base: &[serde_json::Value], expanded: &[String]) -> Vec<Opt> {
    let mut newest = std::collections::HashSet::new();
    let mut hidden = 0usize;
    let mut out: Vec<Opt> = Vec::new();
    for (at, entry) in rest_base.iter().enumerate() {
        let category = entry
            .get("category")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        let kept = entry
            .get("disabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
            || entry
                .get("favorite")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            || entry
                .get("recent")
                .and_then(|v| v.as_u64())
                .is_some_and(|r| r != usize::MAX as u64)
            || entry
                .get("current")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
            || expanded.iter().any(|c| c == &category);
        let first = match entry.get("version").and_then(|v| v.as_str()) {
            None => true,
            Some(version) => newest.insert((
                entry
                    .get("provider_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string(),
                version.to_string(),
            )),
        };
        if kept || first {
            out.push(opt_from_entry(entry));
        } else {
            hidden += 1;
        }
        let next_category = rest_base.get(at + 1).map(|next| {
            next.get("category")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string()
        });
        if hidden > 0 && next_category.as_deref() != Some(category.as_str()) {
            let mut older = Opt::new(format!("+{hidden} more"), format!("expand:{category}"));
            if !category.is_empty() {
                older.category = Some(category.clone());
            }
            out.push(older);
            hidden = 0;
        }
    }
    out
}

/// The dialog's unfiltered options: Favorites/Recent sections plus the
/// collapsed rest (upstream `Catalog::options` with an empty query).
fn base_options(data: &serde_json::Value, expanded: &[String]) -> Vec<Opt> {
    let mut out: Vec<Opt> = data
        .get("sections")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().map(opt_from_entry).collect())
        .unwrap_or_default();
    let rest_base: Vec<serde_json::Value> = data
        .get("restBase")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    out.extend(collapse_rest(&rest_base, expanded));
    out
}

/// `title` without its version numbers (upstream `unversioned`): a number
/// goes unless a letter or digit follows it, so `gpt-oss-20b` keeps its size.
fn unversioned(title: &str) -> String {
    let chars: Vec<char> = title.to_lowercase().chars().collect();
    let mut kept = String::new();
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            kept.push(chars[at]);
            at += 1;
            continue;
        }
        let start = at;
        while chars.get(at).is_some_and(|c| {
            c.is_ascii_digit() || (*c == '.' && chars.get(at + 1).is_some_and(char::is_ascii_digit))
        }) {
            at += 1;
        }
        if chars.get(at).is_some_and(|c| c.is_alphanumeric()) {
            kept.extend(&chars[start..at]);
        }
    }
    kept.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn dollars(value: f64) -> String {
    format!("{}", (value * 100.0).round() / 100.0)
}

fn token_count(value: f64) -> String {
    if value >= 1_000_000.0 {
        format!("{}M", (value / 100_000.0).round() / 10.0)
    } else if value >= 1_000.0 {
        format!("{}K", (value / 1_000.0).round())
    } else {
        format!("{value:.0}")
    }
}

/// The highlighted model's facts line (upstream `facts`): context window,
/// price or Free, release month, beta/alpha tag — each only when present.
fn model_facts(model: &ModelInfo) -> String {
    let context = (model.limit.context > 0.0)
        .then(|| format!("{} context", token_count(model.limit.context)));
    let price = if model.free() {
        Some("Free".to_string())
    } else {
        model.cost.first().map(|cost| {
            format!(
                "${}/${} per 1M tokens",
                dollars(cost.input),
                dollars(cost.output)
            )
        })
    };
    let released = model.time.released as i64;
    let month = (released > 0).then(|| {
        chrono::DateTime::from_timestamp_millis(released)
            .map(|d| d.format("%b %Y").to_string())
            .unwrap_or_default()
    });
    let tag = match model.status.as_str() {
        "beta" => Some("beta".to_string()),
        "alpha" => Some("alpha".to_string()),
        _ => None,
    };
    [context, price, month, tag]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

impl App {
    /// Rebuilds the model dialog's unfiltered options from its stored
    /// sections/rest rows (used when a `+N more` row expands its group).
    pub(crate) fn model_rebuild_base(&mut self) {
        let Some(dialog) = self.dialogs.last_mut().filter(|d| d.purpose == "model") else {
            return;
        };
        let data = dialog.data.clone();
        let expanded: Vec<String> = data
            .get("expanded")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(sel) = dialog.sel() {
            sel.options = base_options(&data, &expanded);
            sel.selected = 0;
            sel.scroll = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn row(
        value: &str,
        title: &str,
        provider_name: &str,
        provider_id: &str,
        variants: &[&str],
    ) -> serde_json::Value {
        json!({
            "value": value, "title": title, "provider_name": provider_name,
            "provider_id": provider_id, "model_id": value.rsplit('/').next().unwrap_or(value),
            "category": provider_name, "favorite": false, "priority": false, "recent": 9999,
            "free": false, "variants": variants,
        })
    }

    #[test]
    fn collapse_hides_older_versions_until_expanded() {
        let entry = |value: &str, version: Option<&str>| {
            json!({
                "title": value, "value": value, "description": null, "category": "OpenAI",
                "footer": null, "disabled": false, "details": ["facts"],
                "provider_id": "openai", "version": version, "favorite": false,
                "recent": serde_json::Number::from(u64::MAX), "current": false, "facts": "facts",
            })
        };
        let rest = vec![
            entry("openai/gpt-6.2", Some("gpt\nGPT Sol")),
            entry("openai/gpt-6.1", Some("gpt\nGPT Sol")),
            entry("openai/gpt-6.0", Some("gpt\nGPT Sol")),
            {
                let mut o3 = entry("openai/o3", None);
                o3["category"] = json!("Anthropic");
                o3["provider_id"] = json!("anthropic");
                o3
            },
        ];
        let collapsed = collapse_rest(&rest, &[]);
        let titles: Vec<&str> = collapsed.iter().map(|o| o.title.as_str()).collect();
        assert_eq!(titles, vec!["openai/gpt-6.2", "+2 more", "openai/o3"]);
        assert_eq!(collapsed[1].value, "expand:OpenAI");
        let expanded = collapse_rest(&rest, &["OpenAI".to_string()]);
        assert_eq!(expanded.len(), 4);
        assert_eq!(unversioned("GPT-6.2 Sol"), "gpt sol");
        assert_eq!(unversioned("gpt-oss-120b"), "gpt oss 120b");
    }

    #[test]
    fn facts_line_formats_context_price_month_tag() {
        let mut m = serde_json::from_value::<ModelInfo>(json!({
            "id": "gpt-5", "modelID": "gpt-5", "providerID": "openai", "name": "GPT-5",
            "status": "beta",
            "limit": {"context": 400000, "output": 128000},
            "cost": [{"input": 1.25, "output": 10.0}],
            "time": {"released": 1754006400000.0}
        }))
        .unwrap();
        let facts = model_facts(&m);
        assert!(facts.contains("400K context"), "{facts}");
        assert!(facts.contains("$1.25/$10 per 1M tokens"), "{facts}");
        assert!(facts.contains("Aug 2025"), "{facts}");
        assert!(facts.ends_with("beta"), "{facts}");
        m.cost = vec![];
        assert!(!model_facts(&m).contains("Free"));
    }

    #[test]
    fn tier_order_provider_prefix_first() {
        let rows = vec![
            row("openai/gpt-5", "GPT-5", "OpenAI", "openai", &[]),
            row(
                "anthropic/claude-sonnet",
                "Claude Sonnet",
                "Anthropic",
                "anthropic",
                &["high", "low"],
            ),
            row(
                "google/gemini-flash",
                "Gemini Flash",
                "Google",
                "google",
                &[],
            ),
        ];
        assert_eq!(model_tier(&rows[1], "anthropic"), 0);
        assert_eq!(model_tier(&rows[0], "gpt"), 1);
        assert_eq!(model_tier(&rows[0], "gpt5"), 2);
        assert_eq!(model_tier(&rows[2], "gpt"), 3);
        // Provider/model slash reading.
        let found = search_rows(&rows, "anthropic/claude");
        assert_eq!(found, vec![1]);
        let found = search_rows(&rows, "gpt-5");
        assert_eq!(found, vec![0]);
        // Variant search: "claude high" finds the claude row with variant high.
        let found = variant_search(&rows, "claude high").expect("variant search");
        assert_eq!(found.0, vec![1]);
        assert_eq!(found.1, "high");
    }
}
