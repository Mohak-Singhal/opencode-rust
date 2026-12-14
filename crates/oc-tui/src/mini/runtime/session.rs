//! Session, catalog, and model state, including saved model variants.

use super::boot::resolve_target;
use super::{Msg, Resolved, Runtime, Sink2};
use crate::mini::footer::FooterEvent;
use crate::mini::types::ModelSel;
use crate::mini::variant::{format_model_label, pick_variant};
use crate::mini::{catalog, splash};
use serde_json::{Value, json};
use std::time::Instant;

impl Runtime {
    pub(super) fn start_session(&mut self) {
        if self.resolving || !self.session_id.is_empty() {
            return;
        }
        self.resolving = true;
        let client = self.client.clone();
        let tx = self.tx.clone();
        let dir = self.directory.clone();
        let o = self.opts.clone();
        let model = self.requested_model();
        let env = o
            .service
            .as_ref()
            .map(|_| serde_json::to_value(&o.environment).unwrap_or(Value::Null));
        tokio::spawn(async move {
            let r = resolve_target(
                client,
                dir,
                o.session.clone(),
                o.continue_last,
                o.fork,
                model,
                o.agent.clone(),
                env,
            )
            .await;
            let _ = tx.send(Msg::Session(r));
        });
    }

    pub(super) fn requested_model(&self) -> Option<(ModelSel, Option<String>)> {
        let m = self.opts.model.as_deref()?;
        let (base, variant) = match m.split_once('#') {
            Some((b, v)) => (b, Some(v.to_string())),
            None => (m, None),
        };
        let (p, id) = base.split_once('/')?;
        Some((
            ModelSel {
                provider_id: p.into(),
                model_id: id.into(),
            },
            variant,
        ))
    }

    pub(super) fn on_session(&mut self, r: Resolved) {
        self.session_id = r.session.id.clone();
        self.session_title = r.session.title.clone();
        let t = self.session_title.clone();
        self.set_title(t.as_deref());
        self.agent = r.agent.clone();
        self.location = r.location.clone();
        self.model = r.model.clone();
        self.variant = r.variant.clone();
        self.footer.event(FooterEvent::Agent(self.agent.clone()));
        if r.resume {
            let client = self.client.clone();
            let tx = self.tx.clone();
            let sid = self.session_id.clone();
            let session = r.session.clone();
            let model = r.model.clone();
            tokio::spawn(async move {
                let msg = match client.messages(&sid, 200, None).await {
                    Ok(page) => {
                        let s = super::super::session_shared::current_session(&page.data, &session);
                        let history = super::super::session_shared::session_history(&s);
                        let variant = pick_variant(model.as_ref().or(s.model.as_ref()), &s);
                        Msg::SessionInfo {
                            first: s.first,
                            history,
                            model: s.model.clone(),
                            variant,
                        }
                    }
                    Err(_) => Msg::SessionInfo {
                        first: true,
                        history: vec![],
                        model: None,
                        variant: None,
                    },
                };
                let _ = tx.send(msg);
            });
            return;
        }
        self.after_session();
    }

    pub(super) fn after_session(&mut self) {
        self.ensure_stream();
        // `modelTask` and `initialCatalog`; the default model loads with the catalog refresh.
        self.load_models(false);
        self.load_catalog(false);
    }

    pub(super) fn reset_for_replay(&mut self) {
        self.footer.finish_startup();
        let mut sink = Sink2 {
            split: &mut self.split,
        };
        self.footer.idle(&mut sink);
        let (buf, cursor) = self.footer.render(Instant::now());
        self.split.footer_images.next = self.footer.placed_images();
        self.split.render(&buf, cursor);
        self.footer.reset_for_replay(true);
        self.split.reset_for_replay(true);
        let c = splash::entry_splash(
            self.split.width(),
            &self.opts.version,
            Some(&self.directory_label()),
            self.settings.mono,
            &self.footer.theme.splash,
        );
        self.split.enqueue(c);
        self.write_out();
    }

    fn directory_label(&self) -> String {
        let home = super::super::util::home_dir();
        let dir = self.location.clone();
        if dir == home {
            return "~".into();
        }
        if !home.is_empty() && dir.starts_with(&format!("{home}/")) {
            return format!("~{}", &dir[home.len()..]);
        }
        dir
    }

    pub(super) fn load_catalog(&self, models_too: bool) {
        let client = self.client.clone();
        let tx = self.tx.clone();
        let dir = self.location.clone();
        tokio::spawn(async move {
            let q = [("location[directory]", dir.clone())];
            let (a, r, c) = tokio::join!(
                client.get_value("/api/agent", &q),
                client.get_value("/api/reference", &q),
                client.get_value("/api/command", &q)
            );
            let list = |v: anyhow::Result<Value>| {
                v.ok()
                    .and_then(|v| v.get("data").and_then(|d| d.as_array()).cloned())
                    .unwrap_or_default()
            };
            let agents = list(a).iter().map(catalog::run_agent).collect();
            let references = catalog::run_references(&list(r));
            let commands = list(c).iter().map(catalog::run_command).collect();
            let _ = tx.send(Msg::Catalog {
                agents,
                references,
                commands,
            });
        });
        if models_too {
            self.load_models(true);
        }
    }

    fn load_models(&self, with_default: bool) {
        let client = self.client.clone();
        let tx = self.tx.clone();
        let dir = self.location.clone();
        let need_default = with_default && self.model.is_none();
        tokio::spawn(async move {
            let q = [("location[directory]", dir.clone())];
            let (p, m) = tokio::join!(
                client.get_value("/api/provider", &q),
                client.get_value("/api/model", &q)
            );
            let list = |v: anyhow::Result<Value>| {
                v.ok()
                    .and_then(|v| v.get("data").and_then(|d| d.as_array()).cloned())
                    .unwrap_or_default()
            };
            let providers = catalog::run_providers(&list(p), &list(m));
            let _ = tx.send(Msg::Models(providers));
            if need_default && let Ok(Some(d)) = client.default_model(Some(&dir)).await {
                let _ = tx.send(Msg::DefaultModel(Some(ModelSel {
                    provider_id: d.provider_id,
                    model_id: d.id,
                })));
            }
        });
    }

    pub(super) fn variants_for(&self, model: Option<&ModelSel>) -> Vec<String> {
        let Some(m) = model else { return vec![] };
        self.providers
            .iter()
            .find(|p| p.id == m.provider_id)
            .and_then(|p| p.models.get(&m.model_id))
            .map(|x| x.variants.clone())
            .unwrap_or_default()
    }

    pub(super) fn model_events(&mut self) {
        let model = self.model.clone().or(self.default_model.clone());
        self.footer.event(FooterEvent::Variants {
            variants: self.variants.clone(),
            current: self.variant.clone(),
        });
        if let Some(m) = model {
            let label = format_model_label(&m, self.variant.as_deref(), Some(&self.providers));
            self.footer.event(FooterEvent::Model {
                label,
                selection: Some(m),
            });
        }
    }

    fn preferences_path(&self) -> std::path::PathBuf {
        crate::util::paths::state_dir().join("model.json")
    }

    pub(super) fn saved_variant(&self, model: &ModelSel) -> Option<String> {
        let text = std::fs::read_to_string(self.preferences_path()).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("variant")
            .and_then(|x| x.get(format!("{}/{}", model.provider_id, model.model_id)))
            .and_then(|x| x.as_str())
            .map(str::to_string)
    }

    pub(super) fn save_variant(&self, model: &ModelSel, variant: Option<&str>) {
        let path = self.preferences_path();
        let mut v: Value = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(json!({}));
        if !v.is_object() {
            v = json!({});
        }
        let k = format!("{}/{}", model.provider_id, model.model_id);
        let map = v
            .as_object_mut()
            .expect("v was just made an object")
            .entry("variant")
            .or_insert(json!({}));
        if let Some(m) = map.as_object_mut() {
            match variant {
                Some(x) => {
                    m.insert(k, json!(x));
                }
                None => {
                    m.remove(&k);
                }
            }
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&path, serde_json::to_string_pretty(&v).unwrap_or_default());
    }
}
