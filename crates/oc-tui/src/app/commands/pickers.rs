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
        for m in rest {
            let mut o = Opt::new(m.name.clone(), key(m));
            if connected {
                o.category = Some(pname(&m.provider_id));
            }
            if self.model_is_favorite(&m.provider_id, &m.id) {
                o.description = Some("(Favorite)".into());
            }
            if m.free() {
                o.footer = Some("Free".into());
            }
            // Shown in a section above; the full list holds it again only while searching.
            o.disabled = sectioned.contains(&key(m));
            opts.push(o);
        }
        let title = provider
            .as_ref()
            .map(|p| pname(p))
            .unwrap_or_else(|| "Select model".into());
        let mut s = Select::new(title, opts);
        s.search_in_title = true;
        s.placeholder = "Search models".into();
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
        d.data = json!({ "provider": provider, "priority": priority });
        self.open_dialog(d);
    }
}
