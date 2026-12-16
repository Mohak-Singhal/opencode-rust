//! [`Integrations`] queries, credential resolution and refresh, and key/external connects.

use super::connections::{ConnectionInfo, ConnectionStatus, IntegrationInfo, IntegrationRef};
use super::methods::Method;
use super::oauth::OAuthMethod;
use super::{
    IntegrationError, IntegrationEvent, Integrations, PENDING_REFRESHES, defect, expiring,
    locale_compare, refresh_stored,
};
use crate::credentials::form::FormAnswer;
use crate::credentials::store::{CreateCredential, CredentialUpdate, unique_label};
use crate::credentials::{Credential, CredentialValue, OAuthValue, form};
use std::sync::Arc;

impl Integrations {
    /// One integration with its methods and current connections.
    pub async fn get(&self, id: &str) -> Result<Option<IntegrationInfo>, IntegrationError> {
        let Some((reference, methods)) = self
            .registry
            .read()
            .get(id)
            .map(|e| (e.reference.clone(), e.methods.clone()))
        else {
            return Ok(None);
        };
        let saved = self.store.list(id).await.map_err(defect)?;
        let all = self.store.all().await.map_err(defect)?;
        let shared = self.shared_groups(id, Some(&all));
        let connections = self.resolve_connections(&methods, &saved, &shared);
        Ok(Some(self.project(&reference, methods, connections)))
    }

    /// All integrations sorted by name.
    pub async fn list(&self) -> Result<Vec<IntegrationInfo>, IntegrationError> {
        let all = self.store.all().await.map_err(defect)?;
        let entries: Vec<(IntegrationRef, Vec<Method>)> = self
            .registry
            .read()
            .values()
            .map(|e| (e.reference.clone(), e.methods.clone()))
            .collect();
        let mut out: Vec<IntegrationInfo> = entries
            .into_iter()
            .map(|(reference, methods)| {
                let saved: Vec<Credential> = all
                    .iter()
                    .filter(|c| c.integration_id == reference.id)
                    .cloned()
                    .collect();
                let shared = self.shared_groups(&reference.id, Some(&all));
                let connections = self.resolve_connections(&methods, &saved, &shared);
                self.project(&reference, methods, connections)
            })
            .collect();
        out.sort_by(|a, b| locale_compare(&a.name, &b.name));
        Ok(out)
    }

    // ---- connections -----------------------------------------------------------------------

    /// The active connection: stored credentials (selected first, then newest) beat env connections.
    pub async fn active(&self, id: &str) -> Result<Option<ConnectionInfo>, IntegrationError> {
        let methods = self.methods(id);
        let saved = self.store.list(id).await.map_err(defect)?;
        let all = self.store.all().await.map_err(defect)?;
        let shared = self.shared_groups(id, Some(&all));
        Ok(self
            .resolve_connections(&methods, &saved, &shared)
            .into_iter()
            .next())
    }

    /// The active connection's **stored** credential, without resolving it (nothing is refreshed), or `None`
    /// when the integration has no saved credential connection.
    pub async fn stored(&self, id: &str) -> Option<CredentialValue> {
        match self.active(id).await.ok().flatten()? {
            ConnectionInfo::Credential { id, .. } => {
                Some(self.store.get(&id).await.ok().flatten()?.value)
            }
            ConnectionInfo::Env { .. } => None,
        }
    }

    /// Resolves a connection into credential material, refreshing OAuth credentials that expire within 5 min.
    pub async fn resolve(
        &self,
        connection: &ConnectionInfo,
    ) -> Result<Option<CredentialValue>, IntegrationError> {
        let id = match connection {
            ConnectionInfo::Env { name, .. } => {
                return Ok((self.env)(name)
                    .filter(|v| !v.is_empty())
                    .map(CredentialValue::key));
            }
            ConnectionInfo::Credential { id, .. } => id,
        };
        let Some(credential) = self.store.get(id).await.map_err(defect)? else {
            return Ok(None);
        };
        let Some(oauth) = credential.value.as_oauth() else {
            return Ok(Some(credential.value));
        };
        let Some(implementation) =
            self.implementation(&credential.integration_id, &oauth.method_id)
        else {
            return Ok(Some(credential.value));
        };
        if !implementation.can_refresh() {
            return Ok(Some(credential.value));
        }
        if !expiring(&oauth, self.now()) {
            return Ok(Some(credential.value));
        }
        self.refresh_locked(&credential.id, implementation, None)
            .await
            .map_err(IntegrationError::authorization)
    }

    /// `Credential.refresh(id, {stale: expiring, refresh})`: concurrent callers for the same credential share the
    /// running refresh and its result, including failures. The refresh runs in its own task under the cross-process
    /// file lock `credential-refresh:<id>`, re-reads the stored credential (another location or process may have
    /// refreshed it meanwhile), takes at most 30 s and is discarded if the row changed while it ran.
    /// Force-refreshes the integration's active OAuth credential when it
    /// still holds `method_id`'s rejected access token, whatever its expiry
    /// (`credentials.refresh(id, { stale: access === rejected })`): another
    /// process may have rotated it meanwhile, in which case its current
    /// value comes back. Any failure is `None` (the caller keeps its decision).
    pub async fn force_refresh_active(
        &self,
        integration_id: &str,
        method_id: &str,
    ) -> Option<CredentialValue> {
        let ConnectionInfo::Credential { id, .. } =
            self.active(integration_id).await.ok().flatten()?
        else {
            return None;
        };
        let credential = self.store.get(&id).await.ok().flatten()?;
        let oauth = credential.value.as_oauth()?;
        if oauth.method_id != method_id {
            return None;
        }
        let implementation = self.implementation(integration_id, method_id)?;
        if !implementation.can_refresh() {
            return None;
        }
        self.refresh_locked(&id, implementation, Some(oauth.access.clone()))
            .await
            .ok()
            .flatten()
    }

    async fn refresh_locked(
        &self,
        id: &str,
        implementation: Arc<dyn OAuthMethod>,
        force_access: Option<String>,
    ) -> Result<Option<CredentialValue>, String> {
        use futures::FutureExt;
        let pending = {
            let mut pending = PENDING_REFRESHES.lock();
            match pending.get(id) {
                Some(running) => running.clone(),
                None => {
                    let (key, store, clock, root, force_access) = (
                        id.to_string(),
                        self.store.clone(),
                        self.clock.clone(),
                        self.lock_root.lock().clone(),
                        force_access.clone(),
                    );
                    let timeout = *self.refresh_timeout.lock();
                    let task = tokio::spawn(async move {
                        let lease = match &root {
                            Some(root) => Some(
                                oc_util::flock::acquire(
                                    root,
                                    &format!("credential-refresh:{key}"),
                                    oc_util::flock::Options::default(),
                                )
                                .await
                                .map_err(|e| e.to_string()),
                            ),
                            None => None,
                        };
                        let result = match lease {
                            Some(Err(ref error)) => Err(error.clone()),
                            _ => {
                                refresh_stored(
                                    &store,
                                    &clock,
                                    &key,
                                    implementation,
                                    timeout,
                                    force_access,
                                )
                                .await
                            }
                        };
                        if let Some(Ok(lease)) = lease {
                            let _ = lease.release();
                        }
                        PENDING_REFRESHES.lock().remove(&key);
                        result
                    });
                    let shared = async move { task.await.unwrap_or_else(|e| Err(e.to_string())) }
                        .boxed()
                        .shared();
                    pending.insert(id.to_string(), shared.clone());
                    shared
                }
            }
        };
        pending.await
    }

    /// `createCredential`: an explicit label wins, otherwise a unique `"<name>"`, `"<name> 2"`, ... label.
    pub async fn create_credential(
        &self,
        mut input: CreateCredential,
    ) -> Result<Credential, IntegrationError> {
        if input.label.is_none() {
            let name = self
                .registry
                .read()
                .get(&input.integration_id)
                .map(|e| e.reference.name.clone())
                .unwrap_or_else(|| input.integration_id.clone());
            let labels: Vec<String> = self
                .store
                .list(&input.integration_id)
                .await
                .map_err(defect)?
                .into_iter()
                .map(|c| c.label)
                .collect();
            input.label = Some(unique_label(&name, &labels));
        }
        self.store.create(input).await.map_err(defect)
    }

    /// `connection.key`: stores `{type:"key", key, metadata?: answer}`.
    pub async fn connect_key(
        &self,
        integration_id: &str,
        key: &str,
        answer: Option<FormAnswer>,
        label: Option<String>,
    ) -> Result<(), IntegrationError> {
        let method = self
            .methods(integration_id)
            .into_iter()
            .find(|m| matches!(m, Method::Key { .. }))
            .ok_or_else(|| {
                IntegrationError::Defect(format!("Key method not found: {integration_id}"))
            })?;
        let answer = answer.unwrap_or_default();
        if let Some(invalid) = form::check(method.form(), &answer) {
            return Err(IntegrationError::authorization(invalid));
        }
        if method.form().is_none() && !answer.is_empty() {
            return Err(IntegrationError::authorization(
                "Key method does not accept a form answer",
            ));
        }
        let value = CredentialValue::Key {
            key: key.to_string(),
            metadata: (!answer.is_empty()).then_some(answer),
        };
        let mut input = CreateCredential::new(integration_id, value);
        input.label = label;
        self.create_credential(input).await.map(|_| ())
    }

    /// `connection.external`: stores `{type:"external", methodID, metadata?: answer}`.
    pub async fn connect_external(
        &self,
        integration_id: &str,
        method_id: &str,
        answer: Option<FormAnswer>,
        label: Option<String>,
    ) -> Result<(), IntegrationError> {
        let method = self
            .methods(integration_id)
            .into_iter()
            .find(|m| matches!(m, Method::External { id, .. } if id == method_id))
            .ok_or_else(|| {
                IntegrationError::authorization(format!("External method not found: {method_id}"))
            })?;
        let answer = answer.unwrap_or_default();
        if let Some(invalid) = form::check(method.form(), &answer) {
            return Err(IntegrationError::authorization(invalid));
        }
        if method.form().is_none() && !answer.is_empty() {
            return Err(IntegrationError::authorization(
                "External method does not accept a form answer",
            ));
        }
        let value = CredentialValue::External {
            method_id: method_id.to_string(),
            metadata: (!answer.is_empty()).then_some(answer),
        };
        let mut input = CreateCredential::new(integration_id, value);
        input.label = label;
        self.create_credential(input).await.map(|_| ())
    }

    pub async fn activate(&self, credential_id: &str) -> Result<(), IntegrationError> {
        self.store.activate(credential_id).await.map_err(defect)
    }

    pub async fn update_label(
        &self,
        credential_id: &str,
        label: Option<String>,
    ) -> Result<(), IntegrationError> {
        self.store
            .update(credential_id, CredentialUpdate { label, value: None })
            .await
            .map_err(defect)
    }

    pub async fn remove_credential(&self, credential_id: &str) -> Result<(), IntegrationError> {
        self.store.remove(credential_id).await.map_err(defect)
    }

    /// `connection.remove`: a sign-in method that can revoke the credential remotely does so first (a failure is
    /// logged and the local credential is still removed), then the credential is removed.
    pub async fn remove_connection(&self, credential_id: &str) -> Result<(), IntegrationError> {
        let credential = self.store.get(credential_id).await.map_err(defect)?;
        if let Some(credential) = credential
            && let CredentialValue::Oauth {
                method_id,
                refresh,
                access,
                expires,
                metadata,
            } = &credential.value
            && let Some(implementation) = self
                .implementation(&credential.integration_id, method_id)
                .filter(|i| i.can_revoke())
        {
            let value = OAuthValue {
                method_id: method_id.clone(),
                refresh: refresh.clone(),
                access: access.clone(),
                expires: *expires,
                metadata: metadata.clone(),
            };
            if let Err(cause) = implementation.revoke(value).await {
                tracing::warn!(integration_id = %credential.integration_id, cause = %cause.message, "remote sign-out was not confirmed; removing the local credential");
            }
        }
        self.store.remove(credential_id).await.map_err(defect)
    }

    /// Reports or clears a runtime problem with a connection.
    /// Returns whether the status changed.
    pub fn set_status(
        &self,
        integration_id: &str,
        connection: &ConnectionInfo,
        status: Option<ConnectionStatus>,
    ) -> bool {
        let key = Self::status_key(integration_id, &connection.without_status());
        {
            let mut statuses = self.statuses.lock();
            if statuses.get(&key) == status.as_ref() {
                return false;
            }
            match status {
                Some(status) => statuses.insert(key, status),
                None => statuses.remove(&key),
            };
        }
        let _ = self.events.send(IntegrationEvent::Updated);
        true
    }

    // ---- OAuth attempts --------------------------------------------------------------------
}
