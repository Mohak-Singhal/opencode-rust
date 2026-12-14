//! A Location's pooled connection: selecting, joining and recovering.

use std::sync::{Arc, Weak};

use futures::future::BoxFuture;
use parking_lot::Mutex;

use crate::config::{Protocol, ServerConfig};
use crate::connection::Connection;
use crate::error::McpError;
use crate::link::{AuthProvider, Kind, Link, LinkEvents, LinkInput, Listed};
use crate::protocol::ElicitationHandler;

use super::{Cancel, Claim, Holder, McpPool, Named, Opening, Outcome, Select, Selection};

/// `McpPool.Input`: a Location's connection input plus `select`.
#[derive(Clone)]
pub struct PoolInput {
    pub link: LinkInput,
    pub select: Select,
}

#[derive(Default)]
struct PooledState {
    claim: Option<Claim>,
    holder: Option<Arc<Holder>>,
    shared: Option<Arc<Link>>,
    own: Option<Arc<Link>>,
    /// This start's credential selection, which a private connection opens with as well.
    selected: Option<Selection>,
}

/// A Location's connection to a pooled server: the shared connection while it holds one, else its own.
pub struct Pooled {
    pool: McpPool,
    input: LinkInput,
    select: Select,
    /// A private connection, used when the key can't be shared, with the configured protocol or plain legacy.
    configured: Arc<Link>,
    older: Arc<Link>,
    elicit: Option<Arc<dyn ElicitationHandler>>,
    state: Mutex<PooledState>,
    this: Weak<Pooled>,
}

impl Pooled {
    pub(super) fn new(pool: McpPool, input: PoolInput) -> Arc<Pooled> {
        Arc::new_cyclic(|this: &Weak<Pooled>| {
            let private = |config: ServerConfig| {
                let weak = this.clone();
                let fallback = input.link.auth_provider.clone();
                let auth: AuthProvider = Arc::new(move || {
                    let selected = weak.upgrade().and_then(|p| {
                        p.state
                            .lock()
                            .selected
                            .as_ref()
                            .map(|s| s.auth_provider.clone())
                    });
                    selected.unwrap_or_else(|| fallback.clone())()
                });
                Link::new(LinkInput {
                    config,
                    auth_provider: auth,
                    ..input.link.clone()
                })
            };
            let mut older = input.link.config.clone();
            older.set_protocol(Some(Protocol::Legacy));
            Pooled {
                configured: private(input.link.config.clone()),
                older: private(older),
                elicit: input.link.elicitation.clone().map(|elicitation| {
                    Arc::new(Named {
                        name: input.link.name.clone(),
                        elicitation,
                    }) as Arc<dyn ElicitationHandler>
                }),
                pool,
                select: input.select,
                input: input.link,
                state: Mutex::new(PooledState::default()),
                this: this.clone(),
            }
        })
    }

    fn live(&self) -> Arc<Link> {
        let state = self.state.lock();
        state
            .shared
            .clone()
            .or_else(|| state.own.clone())
            .unwrap_or_else(|| self.configured.clone())
    }

    fn private(&self) -> Arc<Link> {
        self.state
            .lock()
            .own
            .clone()
            .unwrap_or_else(|| self.configured.clone())
    }

    pub fn client(&self) -> Option<Arc<Connection>> {
        self.live().client()
    }

    pub fn tools(&self) -> Option<Listed> {
        self.live().tools()
    }

    pub fn prompts(&self) -> Option<Listed> {
        self.live().prompts()
    }

    /// Holder callbacks run in the Location's own callback runtime, under its lock, and only while the claim they
    /// belong to is the current one.
    fn current(
        &self,
        holder: &Weak<Holder>,
        work: impl FnOnce(Arc<dyn LinkEvents>) -> BoxFuture<'static, ()> + Send + 'static,
    ) {
        let (Some(this), holder) = (self.this.upgrade(), holder.clone()) else {
            return;
        };
        let lock = self.input.lock.clone();
        self.input.callbacks.run(Box::pin(async move {
            let _guard = lock.lock().await;
            let current = this
                .state
                .lock()
                .holder
                .as_ref()
                .is_some_and(|h| holder.upgrade().is_some_and(|w| Arc::ptr_eq(h, &w)));
            if current {
                work(this.input.events.clone()).await;
            }
        }));
    }

    async fn clear(&self) {
        let claim = {
            let mut state = self.state.lock();
            state.holder = None;
            state.shared = None;
            state.claim.take()
        };
        if let Some(claim) = claim {
            self.pool.release(claim).await;
        }
    }

    /// Resolves false when the key can't be shared, leaving the start to the Location's own connection.
    async fn join(&self, selected: &Selection) -> bool {
        let events = self.input.events.clone();
        events.connecting().await;
        let holder = Arc::new_cyclic(|weak: &Weak<Holder>| {
            let (closer, changer) = (self.this.clone(), self.this.clone());
            let (closed_holder, changed_holder) = (weak.clone(), weak.clone());
            Holder {
                auth_provider: selected.auth_provider.clone(),
                elicitation: self.elicit.clone().unwrap_or_else(|| Arc::new(Cancel)),
                closed: Box::new(move |reason| {
                    if let Some(this) = closer.upgrade() {
                        this.current(&closed_holder, move |events| {
                            Box::pin(async move { events.closed(reason).await })
                        });
                    }
                }),
                changed: Box::new(move |kind| {
                    if let Some(this) = changer.upgrade() {
                        this.current(&changed_holder, move |events| {
                            Box::pin(async move { events.changed(kind).await })
                        });
                    }
                }),
            }
        });
        let opening = Opening {
            name: self.input.name.clone(),
            config: self.input.config.clone(),
            directory: self.input.directory.clone(),
            client_info: self.input.client_info.clone(),
            mcp_events: self.input.mcp_events,
            mcp_skills: self.input.mcp_skills,
        };
        let Some(claim) = self.pool.acquire(&selected.key, opening, &holder) else {
            return false;
        };
        let slot = claim.slot.clone();
        {
            let mut state = self.state.lock();
            state.claim = Some(claim);
            state.holder = Some(holder);
        }
        match slot.outcome().await {
            Outcome::Private => {
                self.clear().await;
                false
            }
            Outcome::Failed(failure) => {
                self.clear().await;
                events.failed(failure, false).await;
                events.settled().await;
                true
            }
            Outcome::Connected => {
                self.state.lock().shared = Some(slot.link().clone());
                events.connected().await;
                events.settled().await;
                true
            }
        }
    }

    /// Joins the shared connection, or connects on its own. The caller holds the Location's lock.
    pub fn start(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let ServerConfig::Local(local) = &self.input.config
                && local.cwd.is_none()
                && self
                    .pool
                    .inner
                    .unfixed
                    .lock()
                    .insert(self.input.name.clone())
            {
                tracing::warn!(server = %self.input.name, "mcp pool ignored: local server has no fixed cwd, so each directory runs its own");
            }
            let selected = (self.select)().await;
            self.state.lock().selected = Some(selected.clone());
            if !self.pool.unpoolable(&selected.key) && self.join(&selected).await {
                return;
            }
            let own = if self.pool.inner.legacy.lock().contains(&selected.key) {
                self.older.clone()
            } else {
                self.configured.clone()
            };
            self.state.lock().own = Some(own.clone());
            own.start().await;
        })
    }

    /// Lets go of the shared connection, or stops its own. The caller holds the Location's lock.
    pub fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.state.lock().claim.is_none() {
                return self.private().stop().await;
            }
            self.clear().await;
            self.input.events.changed(Kind::Tools).await;
            self.input.events.changed(Kind::Resources).await;
            self.input.events.changed(Kind::Prompts).await;
        })
    }

    /// Requests through a shared connection bring this Location's elicitation handler along.
    pub async fn recovering<T, F, Fut>(
        &self,
        client: Arc<Connection>,
        run: F,
    ) -> Result<T, McpError>
    where
        F: Fn(Arc<Connection>, Option<Arc<dyn ElicitationHandler>>) -> Fut,
        Fut: std::future::Future<Output = Result<T, McpError>>,
    {
        let shared = self.state.lock().shared.clone();
        match shared {
            Some(shared) => {
                let elicit = self.elicit.clone();
                shared.recovering(client, |c| run(c, elicit.clone())).await
            }
            None => self.private().recovering(client, |c| run(c, None)).await,
        }
    }
}
