use super::*;

impl Integrations {
    pub fn new(store: Arc<dyn CredentialStore>) -> Arc<Self> {
        Self::with(
            store,
            super::super::process_env(),
            super::super::system_clock(),
        )
    }

    pub fn with(store: Arc<dyn CredentialStore>, env: EnvSource, clock: Clock) -> Arc<Self> {
        Arc::new(Self {
            store,
            env,
            clock,
            registry: RwLock::new(IndexMap::new()),
            revision: Mutex::new(0),
            attempts: Mutex::new(HashMap::new()),
            command_attempts: Mutex::new(HashMap::new()),
            statuses: Mutex::new(HashMap::new()),
            events: broadcast::channel(64).0,
            lock_root: Mutex::new(None),
            refresh_timeout: Mutex::new(REFRESH_TIMEOUT),
        })
    }

    /// Change the refresh time limit (tests).
    pub fn set_refresh_timeout(&self, timeout: std::time::Duration) {
        *self.refresh_timeout.lock() = timeout;
    }

    /// Coordinate OAuth refreshes with other processes sharing the database through file locks under `root`
    /// (`credential-refresh:<id>`, interoperable with upstream's `EffectFlock`).
    pub fn set_lock_root(&self, root: Option<std::path::PathBuf>) {
        *self.lock_root.lock() = root;
    }

    pub fn store(&self) -> &Arc<dyn CredentialStore> {
        &self.store
    }

    pub fn subscribe(&self) -> broadcast::Receiver<IntegrationEvent> {
        self.events.subscribe()
    }

    pub(crate) fn now(&self) -> u64 {
        (self.clock)()
    }

    pub(crate) fn changed(&self) {
        *self.revision.lock() += 1;
        let _ = self.events.send(IntegrationEvent::Updated);
    }

    /// Revision of integration definitions.
    pub fn revision(&self) -> u64 {
        *self.revision.lock()
    }

    // ---- registry editing (`Editor`) --------------------------------------------------------

    /// Creates (if needed) and edits an integration's ref; the id is kept.
    pub fn update(&self, id: &str, edit: impl FnOnce(&mut IntegrationRef)) {
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(id.to_string())
                .or_insert_with(|| Entry::new(id));
            edit(&mut entry.reference);
            entry.reference.id = id.to_string();
        }
        self.changed();
    }

    pub fn remove(&self, id: &str) {
        self.registry.write().shift_remove(id);
        self.changed();
    }

    pub fn refs(&self) -> Vec<IntegrationRef> {
        self.registry
            .read()
            .values()
            .map(|e| e.reference.clone())
            .collect()
    }

    pub fn methods(&self, integration_id: &str) -> Vec<Method> {
        self.registry
            .read()
            .get(integration_id)
            .map(|e| e.methods.clone())
            .unwrap_or_default()
    }

    /// Registers (or replaces) a non-OAuth method.
    pub fn register_method(&self, integration_id: &str, method: Method) {
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(integration_id.to_string())
                .or_insert_with(|| Entry::new(integration_id));
            match entry.methods.iter().position(|m| m.same_slot(&method)) {
                Some(index) => entry.methods[index] = method,
                None => entry.methods.push(method),
            }
        }
        self.changed();
    }

    /// Registers (or replaces) an OAuth method with its implementation.
    pub fn register_oauth(&self, implementation: Arc<dyn OAuthMethod>) {
        let integration_id = implementation.integration_id();
        let info = implementation.info();
        let method = info.method();
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(integration_id.clone())
                .or_insert_with(|| Entry::new(&integration_id));
            match entry.methods.iter().position(|m| m.same_slot(&method)) {
                Some(index) => entry.methods[index] = method,
                None => entry.methods.push(method),
            }
            entry.oauth.insert(info.id, implementation);
        }
        self.changed();
    }

    /// Like [`Integrations::register_oauth`], but a new method goes first
    /// (upstream's `method.update(..., { first: true })` for identity sign-ins).
    pub fn register_oauth_first(&self, implementation: Arc<dyn OAuthMethod>) {
        let integration_id = implementation.integration_id();
        let info = implementation.info();
        let method = info.method();
        {
            let mut registry = self.registry.write();
            let entry = registry
                .entry(integration_id.clone())
                .or_insert_with(|| Entry::new(&integration_id));
            match entry.methods.iter().position(|m| m.same_slot(&method)) {
                Some(index) => entry.methods[index] = method,
                None => entry.methods.insert(0, method),
            }
            entry.oauth.insert(info.id, implementation);
        }
        self.changed();
    }

    pub fn remove_method(&self, integration_id: &str, method: &Method) {
        {
            let mut registry = self.registry.write();
            let Some(entry) = registry.get_mut(integration_id) else {
                return;
            };
            if let Some(index) = entry.methods.iter().position(|m| m.same_slot(method)) {
                entry.methods.remove(index);
            }
            if let Method::Oauth { id, .. } = method {
                entry.oauth.remove(id);
            }
        }
        self.changed();
    }

    pub(crate) fn implementation(
        &self,
        integration_id: &str,
        method_id: &str,
    ) -> Option<Arc<dyn OAuthMethod>> {
        let registry = self.registry.read();
        if let Some(found) = registry
            .get(integration_id)
            .and_then(|e| e.oauth.get(method_id).cloned())
        {
            return Some(found);
        }
        // `implementationFor`: the shared sign-in whose credentials live under
        // `integration_id`, offered by some other integration.
        registry
            .values()
            .find_map(|entry| {
                entry.oauth.values().find(|implementation| {
                    implementation
                        .shared_identity()
                        .is_some_and(|shared| shared.integration_id == integration_id)
                })
            })
            .cloned()
    }

    /// The shared sign-ins an integration's methods offer (`sharedSignIns`),
    /// with their saved credentials from `all` (or a fresh store listing).
    pub(crate) fn shared_groups(
        &self,
        integration_id: &str,
        saved_all: Option<&[Credential]>,
    ) -> Vec<super::super::integration::connections::SharedGroup> {
        let implementations: Vec<Arc<dyn OAuthMethod>> = self
            .registry
            .read()
            .get(integration_id)
            .map(|e| e.oauth.values().cloned().collect())
            .unwrap_or_default();
        let mut groups = Vec::new();
        for implementation in implementations {
            let Some(shared) = implementation.shared_identity() else {
                continue;
            };
            let saved: Vec<Credential> = match saved_all {
                Some(all) => all
                    .iter()
                    .filter(|c| c.integration_id == shared.integration_id)
                    .cloned()
                    .collect(),
                None => Vec::new(),
            };
            let statuses = saved
                .iter()
                .map(|c| implementation.shared_status(&c.value))
                .collect();
            groups.push(super::super::integration::connections::SharedGroup {
                name: shared.name,
                saved,
                statuses,
            });
        }
        groups
    }

    // ---- projection ------------------------------------------------------------------------

    /// Shared sign-ins first (newest first within each group), then stored
    /// credentials, then env connections whose variable is set.
    pub(crate) fn resolve_connections(
        &self,
        methods: &[Method],
        saved: &[Credential],
        shared: &[super::super::integration::connections::SharedGroup],
    ) -> Vec<ConnectionInfo> {
        let mut out: Vec<ConnectionInfo> = Vec::new();
        for group in shared {
            for (index, credential) in group.saved.iter().enumerate().rev() {
                out.push(ConnectionInfo::Credential {
                    id: credential.id.clone(),
                    label: credential.label.clone(),
                    method: credential.value.kind().into(),
                    status: group.statuses.get(index).cloned().flatten(),
                    experimental: Some(
                        super::super::integration::connections::ConnectionExperimental {
                            identity: Some(group.name.clone()),
                        },
                    ),
                });
            }
        }
        out.extend(saved.iter().rev().map(|c| ConnectionInfo::Credential {
            id: c.id.clone(),
            label: c.label.clone(),
            method: c.value.kind().into(),
            status: None,
            experimental: None,
        }));
        for method in methods {
            if let Method::Env { names } = method {
                for name in names {
                    if (self.env)(name).is_some_and(|v| !v.is_empty()) {
                        out.push(ConnectionInfo::Env {
                            name: name.clone(),
                            status: None,
                        });
                    }
                }
            }
        }
        out
    }

    pub(crate) fn status_key(integration_id: &str, connection: &ConnectionInfo) -> String {
        format!("{integration_id}:{}", connection.key())
    }

    pub(crate) fn project(
        &self,
        reference: &IntegrationRef,
        methods: Vec<Method>,
        connections: Vec<ConnectionInfo>,
    ) -> IntegrationInfo {
        let statuses = self.statuses.lock();
        IntegrationInfo {
            id: reference.id.clone(),
            name: reference.name.clone(),
            metadata: reference.metadata.clone(),
            methods,
            connections: connections
                .into_iter()
                .map(|connection| {
                    match statuses
                        .get(&Self::status_key(&reference.id, &connection))
                        .cloned()
                    {
                        None => connection,
                        Some(status) => match connection {
                            ConnectionInfo::Credential {
                                id,
                                label,
                                method,
                                experimental,
                                ..
                            } => ConnectionInfo::Credential {
                                id,
                                label,
                                method,
                                status: Some(status),
                                experimental,
                            },
                            ConnectionInfo::Env { name, .. } => ConnectionInfo::Env {
                                name,
                                status: Some(status),
                            },
                        },
                    }
                })
                .collect(),
        }
    }
}
