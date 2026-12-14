//! CLI-owned service config (`cli/src/services/service-config.ts`): the registration file, its
//! channel naming and the [`ServiceConfig`] that reads and writes it.

use std::path::{Path, PathBuf};

use indexmap::IndexMap;
use oc_server::service::Registration;
use oc_util::Global;
use oc_util::version::{CHANNEL, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{process_env, retry_rename};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Remote {
    pub route: String,
}

/// `ServiceConfig.Info` (keys serialized in schema order).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<Remote>,
    /// Set once remote access was accepted or had been on, so turning it on again doesn't ask twice.
    #[serde(
        default,
        rename = "remoteAccepted",
        skip_serializing_if = "Option::is_none"
    )]
    pub remote_accepted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<IndexMap<String, String>>,
}

pub(super) fn decode_info(text: &str) -> Option<ServiceInfo> {
    let info: ServiceInfo = serde_json::from_str(text).ok()?;
    if info.port.is_some_and(|p| !(1..=65_535).contains(&p)) || info.remote_accepted == Some(false)
    {
        return None;
    }
    Some(info)
}

/// The legacy form with `"remote": true|false`.
pub(super) fn decode_legacy(text: &str) -> Option<(ServiceInfo, bool)> {
    let mut v: Value = serde_json::from_str(text).ok()?;
    let remote = v.as_object_mut()?.remove("remote")?.as_bool()?;
    let info = decode_info(&v.to_string())?;
    Some((info, remote))
}

pub fn filename(channel: &str) -> String {
    oc_server::service::service_file_name(channel)
}

pub fn default_port(channel: &str) -> u16 {
    oc_server::service::default_service_port(channel)
}

fn legacy_filename(channel: &str) -> Option<String> {
    if channel == "latest" || channel == "local" {
        return None;
    }
    Some(format!("service-{}.json", oc_util::hash::fast(channel)))
}

/// `versionBelongsToChannel`
pub fn version_belongs_to_channel(version: Option<&str>, channel: &str, installed: &str) -> bool {
    let Some(version) = version else { return false };
    if version == installed {
        return true;
    }
    let prefix = format!("0.0.0-{channel}-");
    let Some(rest) = version.strip_prefix(&prefix) else {
        return false;
    };
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\d+(?:\.\d+)?$").expect("constant regex"));
    RE.is_match(rest)
}

pub(super) fn write_private_new(path: &Path, text: &str) {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    if let Ok(mut f) = o.open(path) {
        use std::io::Write;
        let _ = f.write_all(text.as_bytes());
    }
}

fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    use std::io::Write;
    o.open(path)?.write_all(text.as_bytes())
}

fn random_route() -> String {
    let mut b = [0u8; 8];
    rand::fill(&mut b);
    hex::encode(b)
}

/// CLI binding of the service operations (`ServiceConfig.options()` + paths).
#[derive(Debug, Clone)]
pub struct ServiceConfig {
    pub global: Global,
    pub channel: String,
}

/// `Service.EnsureOptions`
#[derive(Debug, Clone, Default)]
pub struct EnsureOptions {
    pub file: PathBuf,
    pub version: Option<String>,
    pub env: IndexMap<String, String>,
    pub command: Vec<String>,
}

impl ServiceConfig {
    pub fn new(global: &Global) -> Self {
        ServiceConfig {
            global: global.clone(),
            channel: CHANNEL.to_string(),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.global.config.join(filename(&self.channel))
    }

    pub fn registration_file(&self) -> PathBuf {
        self.global.state.join(filename(&self.channel))
    }

    /// `options({checkVersion})`, running the registration migrations.
    pub fn options(&self, check_version: bool) -> EnsureOptions {
        let file = self.registration_file();
        let name = filename(&self.channel);
        let mut legacy = vec![];
        if let Some(l) = legacy_filename(&self.channel) {
            legacy.push(self.global.state.join(l));
        }
        if name != "service.json" && self.channel != "local" {
            legacy.push(self.global.state.join("service.json"));
        }
        for l in legacy {
            if let Ok(text) = std::fs::read_to_string(&l)
                && let Some(reg) = read_registration_text(&text)
                && version_belongs_to_channel(reg.version.as_deref(), &self.channel, VERSION)
            {
                write_private_new(&file, &text);
            }
        }
        EnsureOptions {
            file,
            version: check_version.then(|| VERSION.to_string()),
            env: process_env(self.read().env.unwrap_or_default()),
            command: vec![self_exe(), "serve".into(), "--service".into()],
        }
    }

    /// `ServiceConfig.read()`
    pub fn read(&self) -> ServiceInfo {
        let file = self.config_file();
        if let Some(l) = legacy_filename(&self.channel) {
            let legacy = self.global.config.join(l);
            if let Ok(text) = std::fs::read_to_string(&legacy)
                && decode_info(&text).is_some()
            {
                write_private_new(&file, &text);
            }
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            return ServiceInfo::default();
        };
        if let Some(info) = decode_info(&text) {
            return info;
        }
        let Some((mut info, enabled)) = decode_legacy(&text) else {
            return ServiceInfo::default();
        };
        info.remote = enabled.then(|| Remote {
            route: random_route(),
        });
        let _ = self.write(&info);
        info
    }

    /// `write(value)`: `<file>.<pid>.tmp` (0600) + rename, retried 20 times 10 ms apart for processes that
    /// update it at the same time; `JSON.stringify(value, null, 2) + "\n"`.
    pub fn write(&self, info: &ServiceInfo) -> std::io::Result<()> {
        let file = self.config_file();
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = PathBuf::from(format!("{}.{}.tmp", file.display(), std::process::id()));
        write_private(
            &tmp,
            &(serde_json::to_string_pretty(info).unwrap_or_default() + "\n"),
        )?;
        retry_rename(&tmp, &file)
    }

    /// `ServiceConfig.password(value?)`
    pub fn password(&self, value: Option<&str>) -> anyhow::Result<String> {
        let mut existing = self.read();
        if value.is_none()
            && let Some(p) = existing.password.as_ref().filter(|p| !p.is_empty())
        {
            return Ok(p.clone());
        }
        let next = value
            .map(String::from)
            .unwrap_or_else(oc_server::service::generate_password);
        existing.password = Some(next.clone());
        self.write(&existing)?;
        Ok(next)
    }

    /// `ServiceConfig.remote()`: turns remote access on and returns its route, created once and kept so the remote
    /// URL survives restarts.
    pub fn remote(&self) -> anyhow::Result<String> {
        let mut existing = self.read();
        if let Some(r) = &existing.remote {
            return Ok(r.route.clone());
        }
        let next = random_route();
        existing.remote = Some(Remote {
            route: next.clone(),
        });
        self.write(&existing)?;
        Ok(next)
    }
}

pub fn self_exe() -> String {
    std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| crate::cli::spec::CLI_NAME.into())
}

fn read_registration_text(text: &str) -> Option<Registration> {
    let r: Registration = serde_json::from_str(text).ok()?;
    (r.pid > 0).then_some(r)
}
