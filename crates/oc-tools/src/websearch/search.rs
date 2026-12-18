//! `WebSearch` service operations (split from `mod` for size): provider
//! registration, selection, affinity, and search execution.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use super::{
    Affinity, Cooldown, DEFAULT_USER_AGENT, Data, DenyFn, ExaProvider, FirecrawlProvider,
    PROVIDER_KEY, ParallelProvider, PerplexityProvider, ProviderInfo, Response, SearchProvider,
    Selection, TavilyProvider, TinyFishProvider, WebSearch, WebSearchError, WebSearchStore,
    cooldown_millis, locale_compare, system_now,
};

impl WebSearch {
    /// Service with the five built-in providers registered in upstream plugin order
    /// (exa, firecrawl, parallel, tavily, tinyfish).
    pub fn new(store: Arc<dyn WebSearchStore>, client: reqwest::Client) -> Self {
        let service = Self::empty(store.clone());
        let ua = service.user_agent.clone();
        service.add_provider(Arc::new(ExaProvider::new(client.clone(), store.clone())));
        service.add_provider(Arc::new(FirecrawlProvider::new(
            client.clone(),
            store.clone(),
            ua.clone(),
        )));
        service.add_provider(Arc::new(ParallelProvider::new(
            client.clone(),
            store.clone(),
            ua.clone(),
        )));
        service.add_provider(Arc::new(PerplexityProvider::new(
            client.clone(),
            store.clone(),
            ua.clone(),
        )));
        service.add_provider(Arc::new(TavilyProvider::new(
            client.clone(),
            store.clone(),
            ua.clone(),
        )));
        service.add_provider(Arc::new(TinyFishProvider::new(client, store, ua)));
        service
    }

    /// Service without any providers.
    pub fn empty(store: Arc<dyn WebSearchStore>) -> Self {
        WebSearch {
            store,
            data: RwLock::new(Data {
                providers: Vec::new(),
                selection: None,
                deny: None,
            }),
            cooldowns: Mutex::new(HashMap::new()),
            preferred: Mutex::new(HashMap::new()),
            user_agent: Arc::new(RwLock::new(DEFAULT_USER_AGENT.to_string())),
            clock: RwLock::new(Arc::new(system_now)),
        }
    }

    /// `App.useragent(app)` sent by Firecrawl, Parallel, Tavily and TinyFish.
    pub fn set_user_agent(&self, user_agent: impl Into<String>) {
        *self.user_agent.write() = user_agent.into();
    }

    pub fn user_agent_handle(&self) -> Arc<RwLock<String>> {
        self.user_agent.clone()
    }

    /// Replace the millisecond clock (tests).
    pub fn set_clock(&self, clock: impl Fn() -> f64 + Send + Sync + 'static) {
        *self.clock.write() = Arc::new(clock);
    }

    fn now(&self) -> f64 {
        let clock = self.clock.read().clone();
        clock()
    }

    /// `editor.add`: a provider with an existing id replaces it in place.
    pub fn add_provider(&self, provider: Arc<dyn SearchProvider>) {
        let id = provider.info().id;
        let mut data = self.data.write();
        if let Some(slot) = data.providers.iter_mut().find(|p| p.info().id == id) {
            *slot = provider;
        } else {
            data.providers.push(provider);
        }
    }

    /// The registered providers in registration order (without the ones [`WebSearch::set_deny`] withholds).
    pub fn provider_list(&self) -> Vec<Arc<dyn SearchProvider>> {
        self.data.read().visible().cloned().collect()
    }

    /// Withhold the providers `deny` returns true for from every read (`None` withholds nothing). The decision is
    /// made at each read, so a changed policy or account applies without rebuilding the registry.
    pub fn set_deny(&self, deny: Option<DenyFn>) {
        self.data.write().deny = deny;
    }

    /// Replace every provider (a rebuilt registry: built-ins → plugin transforms).
    pub fn set_providers(&self, providers: Vec<Arc<dyn SearchProvider>>) {
        self.data.write().providers = providers;
    }

    /// A new service over the same store, user agent and clock with this one's providers: one
    /// location's registry (upstream `WebSearch` is a location node; its own providers, selection,
    /// cooldowns and random-provider affinity).
    pub fn fork(&self) -> WebSearch {
        WebSearch {
            store: self.store.clone(),
            data: RwLock::new(Data {
                providers: self.data.read().providers.clone(),
                selection: None,
                deny: None,
            }),
            cooldowns: Mutex::new(HashMap::new()),
            preferred: Mutex::new(HashMap::new()),
            user_agent: self.user_agent.clone(),
            clock: RwLock::new(self.clock.read().clone()),
        }
    }

    pub fn remove_provider(&self, id: &str) {
        self.data.write().providers.retain(|p| p.info().id != id);
    }

    /// `editor.default.set` from config (`websearch`) or the Console plugin. Overrides KV.
    pub fn set_config_selection(&self, selection: Option<Selection>) {
        self.data.write().selection = selection;
    }

    /// Providers sorted by display name (`localeCompare`).
    pub async fn providers(&self) -> Vec<ProviderInfo> {
        let candidates: Vec<(ProviderInfo, bool)> = self
            .data
            .read()
            .visible()
            .map(|p| (p.info(), p.requires_key()))
            .collect();
        let mut list = Vec::with_capacity(candidates.len());
        for (info, requires_key) in candidates {
            if !requires_key
                || self
                    .store
                    .api_key(&info.id)
                    .await
                    .is_some_and(|key| !key.trim().is_empty())
            {
                list.push(info);
            }
        }
        list.sort_by(|a, b| locale_compare(&a.name, &b.name));
        list
    }

    async fn selection(&self) -> Option<Selection> {
        {
            let data = self.data.read();
            match &data.selection {
                Some(Selection::Disabled) => return Some(Selection::Disabled),
                Some(Selection::Random) => return Some(Selection::Random),
                Some(Selection::Provider(id)) if data.get(id).is_some() => {
                    return Some(Selection::Provider(id.clone()));
                }
                _ => {}
            }
        }
        let stored = self.store.kv_get(PROVIDER_KEY).await;
        let decoded = stored.as_ref().and_then(Selection::from_json);
        if stored.is_some() && decoded.is_none() {
            self.store.kv_remove(PROVIDER_KEY).await;
        }
        decoded
    }

    fn default_for(
        &self,
        choice: Option<&Selection>,
    ) -> Result<Option<Arc<dyn SearchProvider>>, WebSearchError> {
        match choice {
            Some(Selection::Disabled) => Err(WebSearchError::Disabled),
            Some(Selection::Random) => {
                // Inspection must not select a provider or reopen consent when every provider is cooling down.
                let active = self
                    .preferred
                    .lock()
                    .get(&None)
                    .and_then(|a| a.lock().clone());
                let data = self.data.read();
                Ok(active
                    .and_then(|id| data.get(&id))
                    .or_else(|| data.visible().next().cloned()))
            }
            Some(Selection::Provider(id)) => Ok(self.data.read().get(id)),
            None => Ok(None),
        }
    }

    /// `WebSearch.default()`.
    pub async fn default_provider(&self) -> Result<Option<ProviderInfo>, WebSearchError> {
        let choice = self.selection().await;
        Ok(self.default_for(choice.as_ref())?.map(|p| p.info()))
    }

    /// Persist the selection in KV.
    pub async fn select(&self, selection: Selection) {
        self.store.kv_set(PROVIDER_KEY, selection.to_json()).await;
    }

    /// Drop the session's random affinity (session deleted or moved).
    pub fn forget_session(&self, session_id: &str) {
        self.preferred.lock().remove(&Some(session_id.to_string()));
    }

    fn random_provider(
        &self,
        now: f64,
        affinity: &Affinity,
        attempted: Option<&HashSet<String>>,
    ) -> Option<Arc<dyn SearchProvider>> {
        let data = self.data.read();
        let mut cooldowns = self.cooldowns.lock();
        cooldowns.retain(|id, cooldown| !(cooldown.until <= now || data.get(id).is_none()));
        let tried = |id: &str| attempted.is_some_and(|set| set.contains(id));
        let mut cell = affinity.lock();
        if let Some(current) = cell.as_ref().and_then(|id| data.get(id)) {
            let id = current.info().id;
            if !cooldowns.contains_key(&id) && !tried(&id) {
                return Some(current);
            }
        }
        let available: Vec<_> = data
            .visible()
            .filter(|p| {
                let id = p.info().id;
                !cooldowns.contains_key(&id) && !tried(&id)
            })
            .cloned()
            .collect();
        if available.is_empty() {
            return None;
        }
        let provider = available[rand::random_range(0..available.len())].clone();
        *cell = Some(provider.info().id);
        Some(provider)
    }

    /// `WebSearch.query`. `on_provider` is called before each provider attempt.
    pub async fn query(
        &self,
        query: &str,
        provider_id: Option<&str>,
        session_id: Option<&str>,
        on_provider: &(dyn Fn(&ProviderInfo) + Send + Sync),
    ) -> Result<Response, WebSearchError> {
        let choice = match provider_id {
            Some(_) => None,
            None => self.selection().await,
        };
        let provider = match provider_id {
            Some(id) => Some(
                self.data
                    .read()
                    .get(id)
                    .ok_or_else(|| WebSearchError::ProviderNotFound(id.to_string()))?,
            ),
            None => self.default_for(choice.as_ref())?,
        };
        let Some(mut provider) = provider else {
            return Err(WebSearchError::ProviderRequired);
        };
        let random = choice == Some(Selection::Random);
        let key = session_id.map(str::to_string);
        // Keep the cell for this query so deletion/movement cannot reinsert an in-flight session's entry.
        let affinity: Affinity = self.preferred.lock().get(&key).cloned().unwrap_or_default();
        if random {
            self.preferred.lock().insert(key.clone(), affinity.clone());
            if let Some(p) = self.random_provider(self.now(), &affinity, None) {
                provider = p;
            }
        }
        let mut attempted = HashSet::new();
        loop {
            let info = provider.info();
            on_provider(&info);
            let mut cooldown = if random {
                self.cooldowns.lock().get(&info.id).cloned()
            } else {
                None
            };
            if cooldown.as_ref().is_none_or(|c| c.until <= self.now()) {
                attempted.insert(info.id.clone());
                match provider.execute(query).await {
                    Ok(results) => {
                        return Ok(Response {
                            provider_id: info.id,
                            results,
                        });
                    }
                    Err(cause) => {
                        let status = cause.status;
                        let retry_after = cause.retry_after.clone();
                        let error = WebSearchError::Request {
                            provider_id: info.id.clone(),
                            error: cause,
                        };
                        if !random || status != Some(429) {
                            return Err(error);
                        }
                        let now = self.now();
                        let next = Cooldown {
                            until: now + cooldown_millis(retry_after.as_deref(), now),
                            error,
                        };
                        self.cooldowns.lock().insert(info.id.clone(), next.clone());
                        cooldown = Some(next);
                    }
                }
            }
            match self.random_provider(self.now(), &affinity, Some(&attempted)) {
                Some(next) => provider = next,
                None => {
                    return Err(cooldown
                        .map(|c| c.error)
                        .unwrap_or(WebSearchError::ProviderRequired));
                }
            }
        }
    }
}
