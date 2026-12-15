//! `Loader`: the location config loader assembling the ordered entry list
//! (`config.ts` `Loader.load`; extracted from `load.rs`, re-exported at `load::`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{
    LoadError, References, WellKnown, load_content_with, load_directory_with, load_file_with,
    load_preferences_with, parse_info,
};
use crate::discovery::{self, Options, Sources};
use crate::schema::{Entry, Info};

/// Location config loader.
#[derive(Clone)]
pub struct Loader {
    /// Global config directory `G`.
    pub global_config: PathBuf,
    /// `Global.home`.
    pub home: PathBuf,
    /// Location working directory `D`.
    pub directory: PathBuf,
    pub options: Options,
    pub wellknown: Option<Arc<dyn WellKnown>>,
    /// Documents integration connections contribute (`Config.integration`), such as the OpenCode Console's.
    pub integrations: Vec<Entry>,
    /// Resolved project identity, used only for the optional personal project overlay.
    pub project_id: Option<String>,
}

impl Loader {
    pub fn new(
        global: &oc_util::global::Global,
        directory: impl Into<PathBuf>,
        options: Options,
    ) -> Loader {
        Loader {
            global_config: global.config.clone(),
            home: global.home.clone(),
            directory: directory.into(),
            options,
            wellknown: None,
            integrations: Vec::new(),
            project_id: None,
        }
    }

    /// Load these integration documents right after managed policies (`Config.integration`).
    pub fn with_integrations(mut self, integrations: Vec<Entry>) -> Loader {
        self.integrations = integrations;
        self
    }

    /// Supplies `Location.project.id` for the 2.4.2 `project_overlay` config layer.
    pub fn with_project_id(mut self, project_id: impl Into<String>) -> Loader {
        self.project_id = Some(project_id.into());
        self
    }

    pub fn with_wellknown(mut self, wellknown: Arc<dyn WellKnown>) -> Loader {
        self.wellknown = Some(wellknown);
        self
    }

    pub fn discover(&self) -> Sources {
        discovery::discover(
            &self.global_config,
            &self.home,
            &self.directory,
            &self.options,
        )
    }

    /// Wellknown documents (lowest priority), each tagged with the origin that delivered it
    /// (`ConfigIntegration.WellKnownDocument`), grouped by origin.
    pub async fn load_wellknown(&self) -> Result<Vec<(String, Vec<Entry>)>, LoadError> {
        self.load_wellknown_with(&References::default()).await
    }

    async fn load_wellknown_with(
        &self,
        references: &References,
    ) -> Result<Vec<(String, Vec<Entry>)>, LoadError> {
        let Some(wellknown) = &self.wellknown else {
            return Ok(vec![]);
        };
        let entries = match wellknown.entries().await {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(error = %error, "failed to discover wellknown config");
                return Ok(vec![]);
            }
        };
        let mut out = Vec::new();
        for entry in entries {
            let mut documents = Vec::new();
            let variables = wellknown.variables(&entry).await;
            let configs = match &variables {
                Some(vars) => match wellknown.resolve(&entry, vars).await {
                    Ok(configs) => configs,
                    Err(error) => {
                        tracing::warn!(source = %entry.origin, error = %error, "failed to load wellknown config");
                        wellknown.cached(&entry.origin).await
                    }
                },
                // Logging out drops the saved remote config, so the source supplies nothing until a fresh fetch
                // succeeds (2.2.7).
                None => {
                    wellknown.clear_cached(&entry.origin).await;
                    Vec::new()
                }
            };
            for config in configs {
                let text = serde_json::to_string(&config).unwrap_or_default();
                let substituted = oc_util::variable::substitute(oc_util::variable::Input {
                    text: &text,
                    dir: Path::new(&entry.origin),
                    source: &entry.origin,
                    env: variables.as_ref(),
                    references: Some(references),
                });
                if let Some(info) = parse_info(&substituted, &entry.origin) {
                    documents.push(Entry::Document {
                        path: None,
                        info: Box::new(info),
                        integration: None,
                        wellknown: Some(entry.origin.clone()),
                    });
                }
            }
            out.push((entry.origin.clone(), documents));
        }
        Ok(out)
    }

    /// `Config.load(sources)`: managed policies, wellknown, global dir, explicit, direct, `.opencode`
    /// dirs, content, then managed settings.
    pub async fn load(&self, sources: &Sources) -> Result<Vec<Entry>, LoadError> {
        self.load_with(sources, &References::default()).await
    }

    /// [`Loader::load`] recording the config inputs it read in `references`.
    pub async fn load_with(
        &self,
        sources: &Sources,
        references: &References,
    ) -> Result<Vec<Entry>, LoadError> {
        self.load_effective_with(sources, references)
            .await
            .map(|(entries, _)| entries)
    }

    /// Loads entries and returns the overlay root that became part of the effective discovery sources.
    async fn load_effective_with(
        &self,
        sources: &Sources,
        references: &References,
    ) -> Result<(Vec<Entry>, Option<crate::discovery::ProjectRoot>), LoadError> {
        // Managed settings load last so they override everything, and MDM preferences outrank the
        // system directory as in V1. Policies evaluate in reverse load order, so managed policies split
        // off and load first to keep final file-based authority.
        let mut managed = match sources.system.as_ref().filter(|s| s.present) {
            Some(system) => load_directory_with(&system.path, references)?,
            None => vec![],
        };
        if let Some(plist) = &sources.preferences {
            managed.extend(load_preferences_with(plist, references).await);
        }
        let mut managed_policies: Vec<Entry> = managed
            .iter()
            .filter_map(|entry| match entry {
                Entry::Document { path, info, .. } if info.policies.is_some() => {
                    Some(Entry::Document {
                        path: path.clone(),
                        info: Box::new(Info {
                            policies: info.policies.clone(),
                            ..Default::default()
                        }),
                        integration: None,
                        wellknown: None,
                    })
                }
                _ => None,
            })
            .collect();
        managed_policies.reverse();
        let managed_settings: Vec<Entry> = managed
            .into_iter()
            .map(|entry| match entry {
                Entry::Document {
                    path,
                    mut info,
                    integration,
                    wellknown,
                } if info.policies.is_some() => {
                    info.policies = None;
                    Entry::Document {
                        path,
                        info,
                        integration,
                        wellknown,
                    }
                }
                other => other,
            })
            .collect();
        // `integration.use` decides whether an integration may supply anything. Only managed policies can withhold
        // the documents an integration delivers, so a project file can never strip the Console document carrying org
        // policy. A withheld document keeps its policies, so denying an integration never lifts the restrictions it
        // carries.
        let lockdown = crate::policy::statements(&managed_policies);
        let withhold = |entry: Entry| match entry {
            Entry::Document {
                path,
                info,
                integration,
                wellknown,
            } => Entry::Document {
                path,
                info: Box::new(Info {
                    policies: info.policies,
                    ..Default::default()
                }),
                integration,
                wellknown,
            },
            other => other,
        };
        let integrated: Vec<Entry> = self
            .integrations
            .iter()
            .cloned()
            .map(|entry| {
                let denied = entry.integration().is_some_and(|source| {
                    crate::policy::integration_denied(
                        &lockdown,
                        &source.integration_id,
                        source.account.as_deref(),
                    )
                });
                if denied { withhold(entry) } else { entry }
            })
            .collect();
        let wellknown: Vec<Entry> = self
            .load_wellknown_with(references)
            .await?
            .into_iter()
            .flat_map(|(origin, documents)| {
                let denied = crate::policy::integration_denied(&lockdown, &origin, None);
                documents
                    .into_iter()
                    .map(move |d| if denied { withhold(d) } else { d })
            })
            .collect();
        // Integration documents load right after managed policies: every remote, user, and project layer
        // overrides their settings, and since policies evaluate earliest-loaded first, only managed policies
        // outrank theirs. Project overlay is deliberately resolved from every layer *except itself*, then inserted
        // above repository project config and below inline content / managed settings, matching 2.4.2.
        let (local_below, content) = self.load_local_parts_with(sources, references)?;
        let mut without_overlay = Vec::new();
        without_overlay.extend(managed_policies.iter().cloned());
        without_overlay.extend(integrated.iter().cloned());
        without_overlay.extend(wellknown.iter().cloned());
        without_overlay.extend(local_below.iter().cloned());
        without_overlay.extend(content.iter().cloned());
        without_overlay.extend(managed_settings.iter().cloned());
        let overlay = self.project_overlay(&without_overlay);
        let overlay_entries = match overlay.as_ref().filter(|root| root.present) {
            Some(root) => load_directory_with(&root.path, references)?,
            None => Vec::new(),
        };
        Ok((
            [
                managed_policies,
                integrated,
                wellknown,
                local_below,
                overlay_entries,
                content,
                managed_settings,
            ]
            .concat(),
            overlay,
        ))
    }

    /// The optional personal project root. It cannot enable itself because `entries` excludes this root.
    fn project_overlay(&self, entries: &[Entry]) -> Option<crate::discovery::ProjectRoot> {
        let id = self.project_id.as_deref()?;
        if self.options.global == Some(false)
            || self.options.project == Some(false)
            || id == "global"
        {
            return None;
        }
        if !crate::flag::enabled(entries, "project_overlay") {
            return None;
        }
        let path = self.global_config.join("project").join(id);
        let present = std::fs::metadata(&path).is_ok_and(|m| m.is_dir());
        Some(crate::discovery::ProjectRoot { path, present })
    }

    /// Wellknown-less, managed-less local entries, in priority order.
    pub fn load_local(&self, sources: &Sources) -> Result<Vec<Entry>, LoadError> {
        self.load_local_with(sources, &References::default())
    }

    fn load_local_with(
        &self,
        sources: &Sources,
        references: &References,
    ) -> Result<Vec<Entry>, LoadError> {
        let (below, content) = self.load_local_parts_with(sources, references)?;
        Ok([below, content].concat())
    }

    /// Local layers split at the project-overlay insertion point: global/explicit/direct/project, then content.
    fn load_local_parts_with(
        &self,
        sources: &Sources,
        references: &References,
    ) -> Result<(Vec<Entry>, Vec<Entry>), LoadError> {
        let mut direct = Vec::new();
        for file in &sources.direct {
            if let Some(entry) = load_file_with(file, references)? {
                direct.push(entry);
            }
        }
        let explicit = match &sources.explicit {
            Some(file) => load_file_with(file, references)?.into_iter().collect(),
            None => vec![],
        };
        let content = match &self.options.content {
            Some(content) => load_content_with(content, &self.directory, references)?
                .into_iter()
                .collect(),
            None => vec![],
        };
        let global = match &sources.global {
            Some(dir) => load_directory_with(dir, references)?,
            None => vec![],
        };
        let mut project = Vec::new();
        for root in sources.project.iter().filter(|r| r.present) {
            project.extend(load_directory_with(&root.path, references)?);
        }
        Ok(([global, explicit, direct, project].concat(), content))
    }

    /// Discover and load in one step.
    pub async fn entries(&self) -> Result<(Sources, Vec<Entry>), LoadError> {
        let (sources, entries, _) = self.entries_with_inputs().await?;
        Ok((sources, entries))
    }

    /// [`Loader::entries`] with the paths whose changes feed the loaded config (`ConfigWatch.inputs`).
    pub async fn entries_with_inputs(
        &self,
    ) -> Result<(Sources, Vec<Entry>, crate::discovery::Inputs), LoadError> {
        let mut sources = self.discover();
        let references = References::default();
        let (entries, overlay) = self.load_effective_with(&sources, &references).await?;
        if let Some(overlay) = overlay {
            sources.project.push(overlay);
        }
        let references = references.into_inner().unwrap_or_else(|e| e.into_inner());
        let inputs = crate::discovery::inputs(&sources, &references);
        Ok((sources, entries, inputs))
    }
}
