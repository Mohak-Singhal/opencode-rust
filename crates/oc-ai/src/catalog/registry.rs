//! Provider and model registries (`packages/core/src/provider.ts`, `packages/core/src/model.ts`):
//! plugin folds over provider definitions, availability, model transforms, effective model merge,
//! sorting, default and small model selection.

use super::models_dev::VoiceEntry;

mod editor;

use super::types::{ModelInfo, ModelStatus, ProviderInfo, supports_text};
pub use editor::{
    Access, CatalogPlugin, ModelEditor, ProviderEditor, SMALL_MODEL_FAMILIES, effective_model,
    is_available,
};
use indexmap::IndexMap;
use std::sync::Arc;

/// PHASE2-PROFILING (env-gated, no-op unless RAMPROF set): log own phys footprint at
/// catalog-build stages. RAMPROF=/abs/path appends to that file (server stderr is
/// swallowed under `serve --stdio`); any other value logs to stderr.
#[cfg(target_os = "macos")]
pub(crate) fn ramprof(label: &str) {
    let Some(target) = std::env::var_os("RAMPROF") else {
        return;
    };
    // SAFETY: the declaration matches libproc's `proc_pid_rusage(pid, flavor, buffer)` on macOS.
    unsafe extern "C" {
        fn proc_pid_rusage(pid: i32, flavor: i32, buf: *mut u8) -> i32;
    }
    // SAFETY: `buf` is a live 1024-byte stack buffer, larger than the rusage_info_v4 record (flavor 4) the call fills, and the pid is our own. The byte reads stay below offset 248.
    unsafe {
        let mut buf = [0u8; 1024];
        if proc_pid_rusage(std::process::id() as i32, 4, buf.as_mut_ptr()) == 0 {
            let u = |off: usize| {
                u64::from_le_bytes(
                    buf[off..off + 8]
                        .try_into()
                        .expect("an 8-byte slice always converts to [u8; 8]"),
                )
            };
            let line = format!(
                "RAMPROF {label} pid={} footprint={:.1}MiB lifetime_max={:.1}MiB\n",
                std::process::id(),
                u(72) as f64 / 1048576.0,
                u(240) as f64 / 1048576.0
            );
            if target.to_string_lossy().starts_with('/') {
                use std::io::Write;
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .append(true)
                    .create(true)
                    .open(&target)
                {
                    let _ = f.write_all(line.as_bytes());
                }
            } else {
                eprint!("{line}");
            }
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn ramprof(_label: &str) {}

/// A provider definition with its model inventory (`Provider.Definition`).
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderRecord {
    pub provider: ProviderInfo,
    pub models: IndexMap<String, ModelInfo>,
    /// The provider's voice models from models.dev (`voices` on the snapshot): offered by `Voice.models`
    /// whether or not the provider has a connection.
    pub voices: Vec<VoiceEntry>,
    /// Key of the integration connection the models were discovered with (account-specific inventories).
    pub source_connection: Option<String>,
}

impl ProviderRecord {
    fn empty(id: &str) -> Self {
        Self {
            provider: ProviderInfo::empty(id),
            models: IndexMap::new(),
            voices: vec![],
            source_connection: None,
        }
    }
}

/// Model definitions take the registering provider's identity.
fn index(provider_id: &str, models: Vec<ModelInfo>) -> IndexMap<String, ModelInfo> {
    models
        .into_iter()
        .map(|mut m| {
            m.provider_id = provider_id.to_string();
            (m.id.clone(), m)
        })
        .collect()
}

/// The materialized catalog for one location. Immutable once built and cheap to clone (the data is
/// shared), so a location can keep its catalog and hand it to every request.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    inner: Arc<CatalogData>,
}

#[derive(Debug, Default)]
struct CatalogData {
    records: IndexMap<String, ProviderRecord>,
    available: Vec<String>,
    /// Indexes into `all` (the single owned copy of every chat model).
    by_provider: IndexMap<String, IndexMap<String, usize>>,
    all: Vec<ModelInfo>,
    /// Indexes into `all` of the enabled models, in `Model.available` order.
    enabled: Vec<usize>,
    /// Enabled non-chat models (image, decision…) by type, newest first. They only show up when listed by
    /// type, so nothing that picks or resolves a session model can reach them.
    other: IndexMap<String, Vec<ModelInfo>>,
    default_model: Option<(String, String)>,
}

/// Signed out, only free OpenCode models are enabled. Clients default to the first available model,
/// so these free models stay ahead of each new free launch instead of letting release order pick
/// the default (`model.ts` `PREFERRED_FREE`).
pub const PREFERRED_FREE: &[&str] = &[
    "big-pickle",
    "deepseek-v4.1-flash-free",
    "muse-spark-1.3-contributor-free",
];

fn is_free(model: &ModelInfo) -> bool {
    !model.cost.iter().any(|c| c.input > 0.0)
}

/// The effective models of the available providers, materialized (`Model.snapshot` `read`).
fn materialize(
    mut records: IndexMap<String, ProviderRecord>,
    available: Vec<String>,
    models: IndexMap<String, IndexMap<String, ModelInfo>>,
    default_model: Option<(String, String)>,
) -> Catalog {
    // One owned copy of every chat model lives in `all`; `by_provider` indexes
    // into it. (Previously the catalog deep-cloned every model twice more —
    // once into `by_provider`, once into `all` — tripling its resident size
    // for the process lifetime.)
    let free_disabled = super::plugins::free_models_disabled();
    let mut all: Vec<ModelInfo> = vec![];
    let mut by_provider: IndexMap<String, IndexMap<String, usize>> = IndexMap::new();
    let mut other: IndexMap<String, Vec<ModelInfo>> = IndexMap::new();
    for (pid, pid_models) in models {
        let provider = records.get(&pid).map(|r| &r.provider);
        let mut pid_map: IndexMap<String, usize> = IndexMap::new();
        for (mid, m) in pid_models {
            if free_disabled && (pid == "opencode" || pid == "opencode-go") && is_free(&m) {
                continue;
            }
            let eff = effective_model(m, provider);
            let kind = eff.kind.as_deref().unwrap_or("chat").to_string();
            if kind == "chat" {
                pid_map.insert(mid, all.len());
                all.push(eff);
            } else if eff.enabled {
                other.entry(kind).or_default().push(eff);
            }
        }
        by_provider.insert(pid, pid_map);
    }
    // Sort `all` newest-first, remapping the by-provider indexes to match.
    let mut order: Vec<usize> = (0..all.len()).collect();
    order.sort_by(|&a, &b| {
        all[b]
            .time
            .released
            .partial_cmp(&all[a].time.released)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut remap = vec![0usize; all.len()];
    let mut taken: Vec<Option<ModelInfo>> = all.into_iter().map(Some).collect();
    let mut all: Vec<ModelInfo> = Vec::with_capacity(taken.len());
    for (new_pos, &old) in order.iter().enumerate() {
        remap[old] = new_pos;
        all.push(taken[old].take().expect("each model moves exactly once"));
    }
    for pid_map in by_provider.values_mut() {
        for idx in pid_map.values_mut() {
            *idx = remap[*idx];
        }
    }
    let mut enabled: Vec<usize> = (0..all.len()).filter(|i| all[*i].enabled).collect();
    // `preferFree`: when every available model is a free OpenCode model, the preferred ones lead.
    if enabled
        .iter()
        .all(|i| all[*i].provider_id == "opencode" && is_free(&all[*i]))
    {
        let picks: Vec<usize> = PREFERRED_FREE
            .iter()
            .filter_map(|id| enabled.iter().copied().find(|i| all[*i].id == *id))
            .collect();
        let rest: Vec<usize> = enabled
            .iter()
            .copied()
            .filter(|i| !picks.contains(i))
            .collect();
        enabled = picks.into_iter().chain(rest).collect();
    }
    for models in other.values_mut() {
        models.sort_by(|a, b| {
            b.time
                .released
                .partial_cmp(&a.time.released)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    }
    // The editor's model map became the owned catalog above; the records' model
    // maps were only build inputs. Drop them so one catalog copy stays resident
    // (records are retained for provider info and voices).
    for record in records.values_mut() {
        std::mem::take(&mut record.models);
    }
    Catalog {
        inner: Arc::new(CatalogData {
            records,
            available,
            by_provider,
            all,
            enabled,
            other,
            default_model,
        }),
    }
}

impl Catalog {
    /// Run the provider folds, compute availability, run the model folds and materialize.
    pub fn build(plugins: &mut [Box<dyn CatalogPlugin + '_>], access: &Access) -> Catalog {
        let mut providers = ProviderEditor::new();
        for plugin in plugins.iter_mut() {
            plugin.providers(&mut providers);
        }
        let records = providers.into_records();
        let available: Vec<String> = records
            .values()
            .filter(|r| is_available(r, access))
            .map(|r| r.provider.id.clone())
            .collect();
        let models: IndexMap<String, IndexMap<String, ModelInfo>> = available
            .iter()
            .map(|id| (id.clone(), records[id].models.clone()))
            .collect();
        let mut editor = ModelEditor {
            models,
            default_model: None,
            records: &records,
        };
        for plugin in plugins.iter_mut() {
            plugin.models(&mut editor);
        }
        let ModelEditor {
            models,
            default_model,
            ..
        } = editor;
        materialize(records, available, models, default_model)
    }

    /// [`Catalog::build`] with hooks between the plugins before `post` and those from `post` on (the
    /// place upstream's plugin host runs plugin `provider`/`model` transforms: after the internal
    /// `pre` plugins, before the `post` ones such as the configured-provider plugin). The hooks get
    /// and return the provider records, and the available models with the default model.
    pub async fn build_staged<P, PF, M, MF>(
        plugins: &mut [Box<dyn CatalogPlugin + Send + '_>],
        post: usize,
        access: &Access,
        provider_hook: P,
        model_hook: M,
    ) -> Catalog
    where
        P: FnOnce(IndexMap<String, ProviderRecord>) -> PF,
        PF: std::future::Future<Output = IndexMap<String, ProviderRecord>>,
        M: FnOnce(
            IndexMap<String, IndexMap<String, ModelInfo>>,
            Option<(String, String)>,
            IndexMap<String, ProviderRecord>,
        ) -> MF,
        MF: std::future::Future<
                Output = (
                    IndexMap<String, IndexMap<String, ModelInfo>>,
                    Option<(String, String)>,
                    IndexMap<String, ProviderRecord>,
                ),
            >,
    {
        let post = post.min(plugins.len());
        let mut providers = ProviderEditor::new();
        for plugin in plugins[..post].iter_mut() {
            plugin.providers(&mut providers);
        }
        providers.records = provider_hook(std::mem::take(&mut providers.records)).await;
        for plugin in plugins[post..].iter_mut() {
            plugin.providers(&mut providers);
        }
        let mut records = providers.into_records();
        ramprof("build_staged after into_records");
        let available: Vec<String> = records
            .values()
            .filter(|r| is_available(r, access))
            .map(|r| r.provider.id.clone())
            .collect();
        let models: IndexMap<String, IndexMap<String, ModelInfo>> = available
            .iter()
            .map(|id| (id.clone(), records[id].models.clone()))
            .collect();
        ramprof("build_staged after models clone");
        let (models, default_model) = {
            let mut editor = ModelEditor {
                models,
                default_model: None,
                records: &records,
            };
            for plugin in plugins[..post].iter_mut() {
                plugin.models(&mut editor);
            }
            (editor.models, editor.default_model)
        };
        ramprof("build_staged after pre plugins");
        // Move (not clone) records into the hook: it only reads them and returns them,
        // so the full provider/model maps are not duplicated per catalog build.
        let (models, default_model, records) =
            model_hook(models, default_model, std::mem::take(&mut records)).await;
        ramprof("build_staged after model_hook (records moved, not cloned)");
        let mut editor = ModelEditor {
            models,
            default_model,
            records: &records,
        };
        for plugin in plugins[post..].iter_mut() {
            plugin.models(&mut editor);
        }
        let ModelEditor {
            models,
            default_model,
            ..
        } = editor;
        ramprof("build_staged before materialize");
        let catalog = materialize(records, available, models, default_model);
        ramprof("build_staged after materialize");
        catalog
    }

    /// Whether both handles share one built catalog (no rebuild happened in between).
    pub fn ptr_eq(&self, other: &Catalog) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Any provider definition (`Provider.get`), available or not.
    pub fn provider(&self, id: &str) -> Option<&ProviderInfo> {
        self.inner.records.get(id).map(|r| &r.provider)
    }

    pub fn record(&self, id: &str) -> Option<&ProviderRecord> {
        self.inner.records.get(id)
    }

    /// Every provider definition (`Provider.all`).
    pub fn providers(&self) -> impl Iterator<Item = &ProviderInfo> {
        self.inner.records.values().map(|r| &r.provider)
    }

    /// Available providers (`Provider.available`).
    pub fn available_providers(&self) -> Vec<&ProviderInfo> {
        self.inner
            .available
            .iter()
            .filter_map(|id| self.provider(id))
            .collect()
    }

    pub fn is_available(&self, provider_id: &str) -> bool {
        self.inner.available.iter().any(|id| id == provider_id)
    }

    /// Ids of the providers available when the catalog was built, in definition order.
    pub fn available_ids(&self) -> &[String] {
        &self.inner.available
    }

    /// Ids of this catalog's providers available with other connections (`Provider.snapshot` filtering the
    /// same records again after a credential or integration change), in definition order.
    pub fn available_with(&self, access: &Access) -> Vec<String> {
        self.inner
            .records
            .values()
            .filter(|r| is_available(r, access))
            .map(|r| r.provider.id.clone())
            .collect()
    }

    /// Identity of this build: clones share it, every build has its own (`Provider.snapshot` keeps reusing a
    /// snapshot while its records are the same object).
    pub fn build_id(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// Integration owning a provider's credentials (`integrationID ?? providerID`).
    pub fn integration_id(&self, provider_id: &str) -> String {
        self.provider(provider_id)
            .and_then(|p| p.integration_id.clone())
            .unwrap_or_else(|| provider_id.to_string())
    }

    /// Effective model (`Model.get`).
    pub fn model(&self, provider_id: &str, model_id: &str) -> Option<&ModelInfo> {
        let idx = *self.inner.by_provider.get(provider_id)?.get(model_id)?;
        Some(&self.inner.all[idx])
    }

    /// Every model of available providers, newest release first (`Model.all`).
    pub fn models(&self) -> &[ModelInfo] {
        &self.inner.all
    }

    /// Models of one available provider in definition order.
    pub fn provider_models(&self, provider_id: &str) -> Vec<&ModelInfo> {
        self.inner
            .by_provider
            .get(provider_id)
            .map(|m| m.values().map(|&i| &self.inner.all[i]).collect())
            .unwrap_or_default()
    }

    /// The provider's models.dev voice entries for one realtime API, newest first.
    /// These are deliberately independent of provider availability: upstream still lists models as unavailable
    /// when the server has no credential for their provider.
    pub fn voice_entries(&self, provider_id: &str, api: &str) -> Vec<VoiceEntry> {
        let Some(record) = self.inner.records.get(provider_id) else {
            return Vec::new();
        };
        let mut voices: Vec<VoiceEntry> = record
            .voices
            .iter()
            .filter(|voice| voice.api == api)
            .cloned()
            .collect();
        voices.sort_by(|a, b| b.release_date.cmp(&a.release_date));
        voices
    }

    /// Enabled models, newest first, with the preferred free models first when only free OpenCode
    /// models are available (`Model.available`).
    pub fn available_models(&self) -> Vec<&ModelInfo> {
        self.inner
            .enabled
            .iter()
            .map(|i| &self.inner.all[*i])
            .collect()
    }

    /// `Model.available(types)`: enabled models of the given types, chat when none are given. Each
    /// distinct type is listed once, in request order; only chat models are offered for sessions.
    pub fn available_models_of(&self, types: &[String]) -> Vec<&ModelInfo> {
        if types.is_empty() {
            return self.available_models();
        }
        let mut seen: Vec<&str> = vec![];
        let mut out = vec![];
        for kind in types {
            if seen.contains(&kind.as_str()) {
                continue;
            }
            seen.push(kind);
            if kind == "chat" {
                out.extend(self.available_models());
            } else if let Some(models) = self.inner.other.get(kind) {
                out.extend(models.iter());
            }
        }
        out
    }

    /// Configured default selection, if any.
    pub fn configured_default(&self) -> Option<&(String, String)> {
        self.inner.default_model.as_ref()
    }

    /// `Model.default`: the configured model when enabled, else the newest available text model.
    pub fn default_model(&self) -> Option<&ModelInfo> {
        if let Some((pid, mid)) = &self.inner.default_model
            && let Some(model) = self.model(pid, mid)
            && model.enabled
        {
            return Some(model);
        }
        self.available_models()
            .into_iter()
            .find(|m| supports_text(&m.capabilities))
    }

    /// `Model.small(providerID)`: first active text model of the highest-priority small family.
    pub fn small_model(&self, provider_id: &str) -> Option<&ModelInfo> {
        let candidates: Vec<&ModelInfo> = self
            .available_models()
            .into_iter()
            .filter(|m| {
                m.provider_id == provider_id
                    && m.status == ModelStatus::Active
                    && m.capabilities.input.iter().any(|i| i.starts_with("text"))
                    && m.capabilities.output.iter().any(|i| i.starts_with("text"))
            })
            .collect();
        SMALL_MODEL_FAMILIES.iter().find_map(|family| {
            candidates
                .iter()
                .find(|m| m.family.as_deref() == Some(*family))
                .copied()
        })
    }
}
