//! Domain change tracking: gating, projection bookkeeping, and the notices sent when a domain changes.

use serde_json::json;

use super::{GATED_DOMAINS, Notice, Plugins, domain_event};

impl Plugins {
    pub(super) fn gated(domain: &str) -> Option<&'static str> {
        GATED_DOMAINS.iter().copied().find(|d| *d == domain)
    }

    /// `State.changes`: whether `domain`'s projection at `key` differs from the last notified one (recording
    /// it). Ungated domains, and every domain without a projector, always notify.
    pub async fn domain_changed(&self, key: &str, domain: &str) -> bool {
        let Some(domain) = Self::gated(domain) else {
            return true;
        };
        let projector = self.projector.read().clone();
        let Some(projector) = projector else {
            return true;
        };
        let Some(projection) = projector(key.to_string(), domain).await else {
            return true;
        };
        self.note_projection(key, domain, projection)
    }

    /// [`Plugins::domain_changed`] for a notify that follows the location's boot burst: with nothing recorded
    /// since the boot, the projection is compared with what the boot announced, which is taken to be the current
    /// one (recorded now, so the next notify compares with it).
    pub async fn domain_changed_since_boot(&self, key: &str, domain: &str) -> bool {
        if Self::gated(domain).is_some() && !self.has_projection(key, domain) {
            self.domain_changed(key, domain).await;
            return false;
        }
        self.domain_changed(key, domain).await
    }

    /// Waits until the notifications queued at `key` so far were published (each compares what it announces with
    /// the state at that point, like upstream's States notifying as they change).
    pub async fn flush_notices(&self, key: &str) {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.notice(key, Notice::Flushed(tx));
        let _ = rx.await;
    }

    /// Records `domain`'s current projection at `key` unless one was recorded since the location's boot, so a
    /// built-in plugin's reload right after compares with what the location announced before its change.
    pub async fn baseline(&self, key: &str, domain: &str) {
        if Self::gated(domain).is_some() && !self.has_projection(key, domain) {
            self.domain_changed(key, domain).await;
        }
    }

    /// Whether a projection was recorded for `domain` at `key`.
    pub fn has_projection(&self, key: &str, domain: &str) -> bool {
        Self::gated(domain)
            .is_some_and(|d| self.published.lock().contains_key(&(key.to_string(), d)))
    }

    /// Drops the projections recorded at `key` (a fresh boot notifies every domain again).
    pub fn forget_projections(&self, key: &str) {
        self.published.lock().retain(|(k, _), _| k != key);
    }

    /// Records a gated domain's projection at `key`; whether it differs from the last one recorded.
    pub fn note_projection(&self, key: &str, domain: &str, projection: String) -> bool {
        let Some(domain) = Self::gated(domain) else {
            return true;
        };
        let mut published = self.published.lock();
        let entry = (key.to_string(), domain);
        if published.get(&entry) == Some(&projection) {
            return false;
        }
        published.insert(entry, projection);
        true
    }

    /// Publishes `<domain>.updated` at `at` unless the domain's projection is unchanged. Runs in its own task
    /// so a projection that needs the plugin host never waits on the host's event loop.
    pub(super) fn notify_domain(
        &self,
        key: &str,
        domain: &str,
        at: Option<oc_schema::types::LocationRef>,
    ) {
        let Some(kind) = domain_event(domain) else {
            return;
        };
        self.notice(
            key,
            Notice::Domain {
                domain: domain.to_string(),
                kind,
                at,
            },
        );
    }

    /// Queues a location notification. Each location publishes its notifications in the order they were
    /// queued, like upstream's States notifying one after another (a disabled plugin's refreshed domains,
    /// then its inventory). The queue runs in its own task, so a projection that needs the plugin host never
    /// waits on the host's event loop.
    pub(super) fn notice(&self, key: &str, notice: Notice) {
        let tx = {
            let mut notices = self.notices.lock();
            notices
                .entry(key.to_string())
                .or_insert_with(|| {
                    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<Notice>();
                    let (me, key) = (self.me.clone(), key.to_string());
                    tokio::spawn(async move {
                        while let Some(notice) = rx.recv().await {
                            let Some(me) = me.upgrade() else { return };
                            match notice {
                                Notice::Domain { domain, kind, at } => {
                                    if me.domain_changed(&key, &domain).await {
                                        me.bus.publish(kind, json!({}), at);
                                    }
                                }
                                Notice::Inventory { at } => {
                                    // Recorded, so a later configuration reload compares with what this announced.
                                    me.domain_changed(&key, "plugin").await;
                                    me.bus.publish("plugin.updated", json!({}), at);
                                }
                                Notice::Flushed(done) => {
                                    let _ = done.send(());
                                }
                            }
                        }
                    });
                    tx
                })
                .clone()
        };
        let _ = tx.send(notice);
    }
}
