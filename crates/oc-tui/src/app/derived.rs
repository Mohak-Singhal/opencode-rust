//! Derived state: theme, current session and location, agents and colors, models and variants, and connection status.

use super::{App, Route, SessionView, Toast};
use crate::api::sse::ConnStatus;
use crate::api::types::{AgentInfo, ModelInfo, ModelRef, ProviderInfo, SessionInfo};
use crate::theme::Rgba;
use std::collections::HashMap;

impl App {
    pub fn theme(&self) -> &crate::theme::Theme {
        &self.themes.current
    }

    pub fn session_id(&self) -> Option<&str> {
        match &self.route {
            Route::Session(id) => Some(id),
            _ => None,
        }
    }

    pub fn session(&self) -> Option<&SessionInfo> {
        self.session_id().and_then(|id| self.store.session(id))
    }

    /// Directory of the current location (session location or launch directory).
    pub fn location_dir(&self) -> String {
        self.session()
            .map(|s| s.location.directory.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| self.opts.directory.clone())
    }

    pub fn loc(&self) -> Option<&crate::store::LocationData> {
        let d = self.location_dir();
        self.store
            .locations
            .get(&d)
            .or_else(|| self.store.locations.get(&self.opts.directory))
    }

    pub fn all_agents(&self) -> Vec<AgentInfo> {
        self.loc()
            .and_then(|l| l.agents.clone())
            .unwrap_or_default()
    }

    /// Selectable agents: `mode !== "subagent" && !hidden`.
    pub fn agents(&self) -> Vec<AgentInfo> {
        self.all_agents()
            .into_iter()
            .filter(|a| a.mode != "subagent" && !a.hidden)
            .collect()
    }

    pub fn current_agent(&self) -> Option<AgentInfo> {
        let agents = self.agents();
        let selected = match self.session_id() {
            Some(sid) => self
                .agent_drafts
                .get(sid)
                .cloned()
                .or_else(|| self.opts.agent.clone())
                .or_else(|| self.store.session(sid).and_then(|s| s.agent.clone()))
                .or_else(|| self.agent_current.clone()),
            None => self.agent_current.clone(),
        };
        agents
            .iter()
            .find(|a| Some(&a.id) == selected.as_ref())
            .cloned()
            .or_else(|| agents.first().cloned())
    }

    pub fn agent_colors(&self) -> HashMap<String, Rgba> {
        let t = self.theme();
        // Upstream `colors()`: the new-designs palette keeps its vivid accent at 400;
        // at 200 it is a muted tint (prompt border captures show the difference).
        let step = if self.config.new_designs() { 400 } else { 200 };
        let mut colors: Vec<Rgba> = Vec::new();
        for i in 0..t.categorical.len() {
            let c = t.categorical(i, step);
            if !colors.iter().any(|x| x.same_value(&c)) {
                colors.push(c);
            }
        }
        if colors.is_empty() {
            colors.push(t.text.base);
        }
        let visible: Vec<AgentInfo> = self
            .all_agents()
            .into_iter()
            .filter(|a| !a.hidden)
            .collect();
        visible
            .iter()
            .enumerate()
            .map(|(i, a)| {
                let c = a
                    .color
                    .as_deref()
                    .and_then(Rgba::from_hex)
                    .unwrap_or(colors[i % colors.len()]);
                (a.id.clone(), c)
            })
            .collect()
    }

    pub fn default_agent_color(&self) -> Rgba {
        let t = self.theme();
        if t.categorical.is_empty() {
            t.text.base
        } else {
            t.categorical(0, if self.config.new_designs() { 400 } else { 200 })
        }
    }

    pub fn agent_color(&self, id: &str) -> Rgba {
        self.agent_colors()
            .get(id)
            .copied()
            .unwrap_or_else(|| self.default_agent_color())
    }

    pub fn model_list(&self) -> Vec<ModelInfo> {
        self.loc()
            .and_then(|l| l.models.clone())
            .unwrap_or_default()
    }

    pub fn providers(&self) -> Vec<ProviderInfo> {
        self.loc()
            .and_then(|l| l.providers.clone())
            .unwrap_or_default()
    }

    fn selection_key(&self) -> String {
        let agent = self.current_agent().map(|a| a.id).unwrap_or_default();
        match self.session_id() {
            Some(s) => format!("{s}:{agent}"),
            None => format!("{}:{agent}", self.location_dir()),
        }
    }

    pub fn model_valid(&self, m: &ModelRef) -> bool {
        let list = self.models_ref();
        list.is_empty()
            || list
                .iter()
                .any(|x| x.provider_id == m.provider_id && x.id == m.id)
    }

    /// Current model: selection → CLI → session → agent → recent → server default.
    pub fn current_model(&self) -> Option<ModelRef> {
        if let Some(m) = self.model_selection.get(&self.selection_key()) {
            return Some(m.clone());
        }
        if let Some(cli) = &self.opts.model
            && let Some((p, m)) = cli.split_once('/')
        {
            return Some(ModelRef {
                provider_id: p.into(),
                id: m.into(),
                variant: None,
            });
        }
        if let Some(m) = self.session().and_then(|s| s.model.clone()) {
            return Some(m);
        }
        if let Some(m) = self.current_agent().and_then(|a| a.model) {
            return Some(m);
        }
        let list = self.models_ref();
        for r in &self.models.recent {
            if list
                .iter()
                .any(|x| x.provider_id == r.provider_id && x.id == r.model_id)
            {
                return Some(ModelRef {
                    provider_id: r.provider_id.clone(),
                    id: r.model_id.clone(),
                    variant: None,
                });
            }
        }
        self.default_model.clone()
    }

    pub fn current_variant(&self) -> Option<String> {
        let m = self.current_model()?;
        if let Some(v) = m.variant.clone().filter(|v| v != "default") {
            return Some(v);
        }
        let base = self.standard_model_id(&m.provider_id, &m.id);
        self.models
            .variant(&format!("{}/{}", m.provider_id, base))
            .filter(|v| v != "default")
    }

    pub fn set_model(&mut self, m: ModelRef, recent: bool) {
        let mut m = m;
        // When a user re-selects a standard model, restore the last speed chosen for that base model.
        let key = format!("{}/{}", m.provider_id, m.id);
        let saved_speed = self.models.speed(&key);
        let selected_is_speed = self
            .model_list()
            .iter()
            .find(|info| info.provider_id == m.provider_id && info.id == m.id)
            .and_then(|info| info.experimental.as_ref())
            .and_then(|experimental| experimental.speed.as_ref())
            .is_some_and(|speed| !speed.base.is_empty());
        if !selected_is_speed
            && let Some(saved_speed) = saved_speed
            && let Some(speed_model) = self.model_list().into_iter().find(|info| {
                info.provider_id == m.provider_id
                    && info
                        .experimental
                        .as_ref()
                        .and_then(|e| e.speed.as_ref())
                        .is_some_and(|speed| speed.base == m.id && speed.id == saved_speed)
            })
        {
            m.id = speed_model.id;
        }
        if recent {
            let standard = self
                .model_list()
                .into_iter()
                .find(|info| info.provider_id == m.provider_id && info.id == m.id)
                .and_then(|info| info.experimental.and_then(|e| e.speed))
                .map(|speed| speed.base)
                .unwrap_or_else(|| m.id.clone());
            self.models.add_recent(&m.provider_id, &standard);
        }
        let key = self.selection_key();
        self.model_selection.insert(key, m);
        self.dirty = true;
    }

    pub fn set_agent(&mut self, id: &str) {
        if !self.agents().iter().any(|a| a.id == id) {
            self.toast(Toast::new("warning", format!("Agent not found: {id}")).duration(3000));
            return;
        }
        let model = self.current_model();
        self.agent_current = Some(id.to_string());
        if let Some(sid) = self.session_id().map(|s| s.to_string()) {
            self.agent_drafts.insert(sid, id.to_string());
        }
        if let Some(m) = model
            && self.session_id().is_some()
        {
            let key = self.selection_key();
            self.model_selection.entry(key).or_insert(m);
        }
        self.dirty = true;
    }

    pub fn running(&self) -> bool {
        self.session_id().is_some_and(|s| self.store.is_running(s))
    }

    pub fn connected(&self) -> bool {
        self.connection == ConnStatus::Connected
    }

    pub fn view(&mut self, sid: &str) -> &mut SessionView {
        self.views.entry(sid.to_string()).or_default()
    }
}
