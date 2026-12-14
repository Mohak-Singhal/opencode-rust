//! Provider calls: authorization, destinations, reads, deletes, and publishing.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use super::{AuthorizeFn, Error, LOCAL, LocalFile, Service, Target, js_entries, view_url};
use crate::artifact::bundle::{Bundle, detect_file_mime, normalize_path};
use crate::artifact::provider::{Provider, Providers};
use crate::artifact::store::Row;

/// What a provider publish produced (`ArtifactPublished`).
pub(super) struct Published {
    pub(super) url: Option<String>,
    pub(super) receipt: Option<Value>,
}

/// One publish: the bundle's data plus where it goes.
pub(super) struct PublishCall<'a> {
    pub(super) id: &'a str,
    pub(super) title: &'a str,
    pub(super) visibility: &'a str,
    pub(super) destination: &'a str,
    pub(super) session_id: Option<&'a str>,
    pub(super) receipt: Option<&'a Value>,
}

impl<'a> Service<'a> {
    /// `readLocalFile(id, subpath?)`: a file of a local artifact (its entry without a subpath).
    pub fn read_local_file(&self, id: &str, subpath: Option<&str>) -> Result<LocalFile, Error> {
        self.require_enabled()?;
        let existing = self.require_record(id)?;
        if existing.provider != LOCAL {
            return Err(Error::invalid(
                format!(
                    "Artifact {id} is hosted by provider \"{}\", not the local server",
                    existing.provider
                ),
                "artifactID",
            ));
        }
        let requested = match subpath {
            Some(s) if !js_trim(s).is_empty() => normalize_path(s)?,
            _ => existing.entry.clone(),
        };
        let mut target = self.item_dir(id);
        if let Some(assets) = &existing.manifest.assets {
            for part in assets.split('/') {
                target.push(part);
            }
        }
        for part in requested.split('/') {
            target.push(part);
        }
        if !std::fs::metadata(&target).is_ok_and(|m| m.is_file()) {
            return Err(Error::FileMissing {
                artifact_id: id.to_string(),
                path: requested,
            });
        }
        let bytes = std::fs::read(&target).map_err(|e| Error::Defect(e.to_string()))?;
        let mime = detect_file_mime(&requested, &bytes);
        Ok(LocalFile { bytes, mime })
    }

    /// Runs the caller's approval for a non-local publish (`PublishOptions.authorize`).
    pub(super) async fn authorize(
        &self,
        provider: &Provider,
        destination: &str,
        visibility: &str,
        authorize: &Option<AuthorizeFn>,
    ) -> Result<(), Error> {
        if provider.id == LOCAL {
            return Ok(());
        }
        if let Some(authorize) = authorize {
            authorize(Target {
                provider: provider.id.clone(),
                destination: destination.to_string(),
                visibility: visibility.to_string(),
            })
            .await
            .map_err(Error::Defect)?;
        }
        Ok(())
    }

    /// Whether the provider can read a live copy (`read` exists).
    pub(super) fn has_read(&self, provider: &Provider) -> bool {
        if provider.is_console() {
            return true;
        }
        provider.handles.as_ref().is_some_and(|h| h.read.is_some())
    }

    /// `destinationOf`: where publishing would go right now. A destination with a wildcard would
    /// approve more than itself when saved as a permission rule, so it is refused as a provider error.
    pub(super) async fn provider_destination(
        &self,
        provider: &Provider,
        id: &str,
        title: &str,
        receipt: Option<&Value>,
    ) -> Result<String, Error> {
        let destination = if provider.is_local() {
            LOCAL.to_string()
        } else if provider.is_console() {
            crate::console::artifacts::destination(self.key())
                .await
                .map_err(|m| provider_error(provider, m))?
        } else {
            let handles = provider
                .handles
                .as_ref()
                .expect("plugin provider has handles");
            let Some(handle) = &handles.destination else {
                return Err(Error::Provider {
                    provider_id: provider.id.clone(),
                    message: Some("missing destination".into()),
                });
            };
            let mut target = Map::new();
            target.insert("id".into(), json!(id));
            target.insert("title".into(), json!(title));
            if let Some(receipt) = receipt {
                target.insert("receipt".into(), receipt.clone());
            }
            let out = self
                .call(provider, handle, vec![Value::Object(target)])
                .await?;
            out.as_str()
                .map(str::to_string)
                .ok_or_else(|| Error::Defect("artifact provider returned no destination".into()))?
        };
        check_destination(&provider.id, destination)
    }

    /// An artifact pinned elsewhere is never changed or forgotten from here. One published before
    /// destinations were pinned takes the current one only once the provider reads it there.
    pub(super) async fn require_destination(
        &self,
        provider: &Provider,
        row: &Row,
    ) -> Result<String, Error> {
        let destination = self
            .provider_destination(provider, &row.id, &row.title, row.receipt.as_ref())
            .await?;
        if row.destination.as_deref() == Some(destination.as_str()) {
            return Ok(destination);
        }
        if row.destination.is_none()
            && self.has_read(provider)
            && self.provider_read(provider, row).await.is_ok()
        {
            return Ok(destination);
        }
        Err(Error::invalid(
            if row.destination.is_none() {
                format!(
                    "Provider {} can't find artifact {} at {}, so it isn't changed or deleted there.",
                    provider.id, row.id, destination
                )
            } else {
                format!(
                    "Artifact {} was published to {}, but provider {} now publishes to {}. Switch back to change or delete it.",
                    row.id,
                    row.destination.as_deref().unwrap_or_default(),
                    provider.id,
                    destination
                )
            },
            "provider",
        ))
    }

    /// The provider's live files (`read`), keyed by their path as the provider serves them.
    pub(super) async fn provider_read(
        &self,
        provider: &Provider,
        row: &Row,
    ) -> Result<Vec<(String, Vec<u8>)>, Error> {
        if provider.is_console() {
            return crate::console::artifacts::read(&self.app.db, self.key(), &row.id)
                .await
                .map_err(|m| provider_error(provider, m));
        }
        let handles = provider
            .handles
            .as_ref()
            .expect("plugin provider has handles");
        let Some(handle) = &handles.read else {
            return Err(Error::Defect("artifact provider has no read".into()));
        };
        let receipt = row.receipt.clone().unwrap_or(Value::Null);
        let out = self
            .call(provider, handle, vec![json!(row.id), receipt])
            .await?;
        Ok(js_entries(out.as_object().into_iter().flatten().map(
            |(k, v)| {
                let bytes = v
                    .as_str()
                    .and_then(|s| STANDARD.decode(s).ok())
                    .unwrap_or_default();
                (k.clone(), bytes)
            },
        )))
    }

    /// The provider's `delete`: the record is kept unless its host deleted the artifact.
    pub(super) async fn provider_delete(
        &self,
        provider: &Provider,
        row: &Row,
    ) -> Result<(), Error> {
        if provider.is_console() {
            return crate::console::artifacts::delete(&self.app.db, self.key(), &row.id)
                .await
                .map_err(|m| provider_error(provider, m));
        }
        if let Some(handles) = &provider.handles {
            let receipt = row.receipt.clone().unwrap_or(Value::Null);
            self.call(provider, &handles.delete, vec![json!(row.id), receipt])
                .await?;
        }
        Ok(())
    }

    /// The provider's `create` (or `update`): the URL and receipt it reports, if any.
    pub(super) async fn provider_publish(
        &self,
        provider: &Provider,
        create: bool,
        call: &PublishCall<'_>,
        bundle: &Bundle,
    ) -> Result<Published, Error> {
        if provider.is_console() {
            let files: Vec<(String, Vec<u8>)> = bundle
                .assets
                .iter()
                .map(|(p, b, _)| (p.clone(), b.clone()))
                .collect();
            let session_id = match call.session_id {
                Some(session) if crate::console::artifacts::wakes(self.key()) => {
                    Some(self.root_session(session))
                }
                other => other.map(str::to_string),
            };
            let url = if create {
                crate::console::artifacts::create(
                    &self.app.db,
                    self.key(),
                    call.id,
                    call.title,
                    &bundle.entry,
                    &files,
                    session_id.as_deref(),
                )
                .await
            } else {
                crate::console::artifacts::update(
                    &self.app.db,
                    self.key(),
                    call.id,
                    call.title,
                    &bundle.entry,
                    &files,
                    session_id.as_deref(),
                )
                .await
            };
            return url
                .map(|url| Published {
                    url: Some(url),
                    receipt: None,
                })
                .map_err(|m| provider_error(provider, m));
        }
        let Some(handles) = &provider.handles else {
            // The local provider: this server serves the snapshot, so publishing has nothing to do.
            return Ok(Published {
                url: Some(view_url(call.id)),
                receipt: None,
            });
        };
        let input = plugin_publish_input(call, bundle);
        let out = if create {
            self.call(provider, &handles.create, vec![input]).await?
        } else {
            self.call(provider, &handles.update, vec![json!(call.id), input])
                .await?
        };
        Ok(Published {
            url: out.get("url").and_then(Value::as_str).map(str::to_string),
            receipt: out.get("receipt").filter(|r| !r.is_null()).cloned(),
        })
    }

    /// Calls a plugin provider's wrapped function: `{ok}` or `{error}` (a typed failure).
    pub(super) async fn call(
        &self,
        provider: &Provider,
        handle: &str,
        args: Vec<Value>,
    ) -> Result<Value, Error> {
        let out = self
            .app
            .plugins
            .call_handle(self.key(), handle, args)
            .await
            .map_err(|e| Error::Defect(e.message))?;
        if let Some(ok) = out.get("ok") {
            return Ok(ok.clone());
        }
        if out.get("error").is_some() {
            let message = out.get("error").and_then(Value::as_str).map(str::to_string);
            return Err(Error::Provider {
                provider_id: provider.id.clone(),
                message,
            });
        }
        Err(Error::Defect("artifact provider returned no result".into()))
    }
}

/// The `ArtifactPublishInput` a plugin provider receives (bytes base64, as on the wire).
pub(super) fn plugin_publish_input(call: &PublishCall<'_>, bundle: &Bundle) -> Value {
    let mut assets = Map::new();
    for (path, bytes, mime) in &bundle.assets {
        assets.insert(
            path.clone(),
            json!({ "bytes": STANDARD.encode(bytes), "contentType": mime }),
        );
    }
    let mut server_files = Map::new();
    for (path, bytes) in &bundle.server_files {
        server_files.insert(path.clone(), json!(STANDARD.encode(bytes)));
    }
    let mut input = Map::new();
    input.insert("id".into(), json!(call.id));
    input.insert("title".into(), json!(call.title));
    input.insert("entry".into(), json!(bundle.entry));
    input.insert("visibility".into(), json!(call.visibility));
    input.insert("destination".into(), json!(call.destination));
    input.insert(
        "manifest".into(),
        serde_json::to_value(&bundle.manifest).unwrap_or(Value::Null),
    );
    input.insert("assets".into(), Value::Object(assets));
    input.insert("serverFiles".into(), Value::Object(server_files));
    if let Some(receipt) = call.receipt {
        input.insert("receipt".into(), receipt.clone());
    }
    if let Some(session_id) = call.session_id {
        input.insert("sessionID".into(), json!(session_id));
    }
    Value::Object(input)
}

/// Checked before any prompt or upload, so a provider never publishes what it can't serve to whom
/// it can't. The providers it suggests need the same audience only when one was chosen.
pub(super) fn require_support(
    registry: &Providers,
    provider: &Provider,
    needs: &[String],
    visibility: &str,
    chosen: Option<&str>,
) -> Result<(), Error> {
    let fits = |item: &Provider, audience: Option<&str>| {
        audience.is_none_or(|a| item.audiences.iter().any(|x| x == a))
            && needs.iter().all(|need| item.capabilities.contains(need))
    };
    if fits(provider, Some(visibility)) {
        return Ok(());
    }
    let mut lacks: Vec<String> = needs
        .iter()
        .filter(|need| !provider.capabilities.contains(*need))
        .cloned()
        .collect();
    if !provider.audiences.iter().any(|a| a == visibility) {
        lacks.push(format!("{visibility} artifacts"));
    }
    let capable: Vec<&Provider> = registry
        .list
        .iter()
        .filter(|item| fits(item, chosen))
        .collect();
    Err(Error::invalid(
        format!(
            "Provider {} can't publish this artifact: it doesn't support {}. {}",
            provider.id,
            lacks.join(", "),
            if capable.is_empty() {
                "No active provider can.".to_string()
            } else {
                format!(
                    "Active providers that can: {}.",
                    capable
                        .iter()
                        .map(|item| item.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        ),
        "provider",
    ))
}

/// Saved approvals match destinations as rules, so one with a wildcard would approve more than itself.
pub(super) fn check_destination(provider_id: &str, destination: String) -> Result<String, Error> {
    if destination.contains('*') || destination.contains('?') {
        return Err(Error::Provider {
            provider_id: provider_id.to_string(),
            message: Some(format!("Destination {destination} must not contain * or ?")),
        });
    }
    Ok(destination)
}

/// `ProviderError` of a native provider's failure (an Error with this message).
pub(super) fn provider_error(provider: &Provider, message: String) -> Error {
    Error::Provider {
        provider_id: provider.id.clone(),
        message: (!message.is_empty()).then_some(message),
    }
}

pub(super) fn js_trim(s: &str) -> &str {
    oc_tools::util::js::trim(s)
}
