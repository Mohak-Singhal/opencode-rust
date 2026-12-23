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
        s.placeholder = "Search commands".into();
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
fn dollars(value: f64) -> String {
    format!("{}", (value * 100.0).round() / 100.0)
}
mod part1;
use part1::*;
