//! Model initialization phases and resolution errors.

/// `ModelResolver.InitializationPhase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitializationPhase {
    Load,
    Init,
    Construct,
}

impl InitializationPhase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::Init => "init",
            Self::Construct => "construct",
        }
    }
}

fn variables_message(variables: &[String]) -> String {
    format!(
        "{} {}",
        variables.join(", "),
        if variables.len() == 1 { "is" } else { "are" }
    )
}

/// Model resolution failures (messages match upstream).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ResolveError {
    /// The selected model is not in the catalog (upstream returns `undefined`).
    /// An identity token could not be obtained for the provider (upstream wraps it as
    /// `Integration.AuthorizationError`).
    #[error("{detail}")]
    Identity { detail: String },
    #[error("Model not found: {provider_id}/{model_id}")]
    ModelNotFound {
        provider_id: String,
        model_id: String,
    },
    #[error("Variant unavailable for {provider_id}/{model_id}: {variant}")]
    VariantUnavailable {
        provider_id: String,
        model_id: String,
        variant: String,
    },
    #[error("Unsupported package for {provider_id}/{model_id}: {package}")]
    UnsupportedPackage {
        provider_id: String,
        model_id: String,
        package: String,
    },
    /// `aisdk:` packages need the AI SDK bridge, which the Rust port does not have.
    #[error("Unsupported package for {provider_id}/{model_id}: {package}")]
    AisdkPackage {
        provider_id: String,
        model_id: String,
        package: String,
    },
    #[error("Cannot initialize {provider_id}/{model_id}: {detail}")]
    ModelConfiguration {
        provider_id: String,
        model_id: String,
        package: String,
        detail: String,
    },
    #[error("Cannot initialize {provider_id}/{model_id}: {detail}")]
    ModelInitialization {
        provider_id: String,
        model_id: String,
        package: String,
        phase: InitializationPhase,
        detail: String,
    },
    #[error("Cannot initialize {provider_id}/{model_id}: {} required to resolve the provider endpoint", variables_message(.variables))]
    UnresolvedProviderVariables {
        provider_id: String,
        model_id: String,
        variables: Vec<String>,
    },
    #[error("Provider compaction is not supported by {provider_id}/{model_id} ({route})")]
    UnsupportedCompaction {
        provider_id: String,
        model_id: String,
        route: String,
    },
}

impl ResolveError {
    /// Upstream `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::ModelNotFound { .. } => "SessionRunnerModel.ModelNotFoundError",
            Self::VariantUnavailable { .. } => "SessionRunnerModel.VariantUnavailableError",
            Self::UnsupportedPackage { .. } | Self::AisdkPackage { .. } => {
                "SessionRunnerModel.UnsupportedPackageError"
            }
            Self::ModelConfiguration { .. } => "SessionRunnerModel.ModelConfigurationError",
            Self::ModelInitialization { .. } => "SessionRunnerModel.ModelInitializationError",
            Self::UnresolvedProviderVariables { .. } => {
                "SessionRunnerModel.UnresolvedProviderVariablesError"
            }
            Self::UnsupportedCompaction { .. } => "SessionRunnerModel.UnsupportedCompactionError",
            Self::Identity { .. } => "Integration.AuthorizationError",
        }
    }
}
