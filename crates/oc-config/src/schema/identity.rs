//! `Config.Identity` (2.5.1, `schema/src/config/identity.ts`): named ways
//! to obtain a token from a company identity provider, which providers and
//! remote MCP servers name in `identity`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::decode::{Decode, opt, opt_with, record, req};

/// `Config.Identity.Token`: which token to send.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IdentityToken {
    Access,
    Id,
}

impl Decode for IdentityToken {
    fn decode(value: &Value) -> Option<Self> {
        match value.as_str() {
            Some("access") => Some(Self::Access),
            Some("id") => Some(Self::Id),
            _ => None,
        }
    }
}

/// `Config.Identity.Info`: an OIDC sign-in or a token command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum IdentityInfo {
    Oidc {
        name: String,
        issuer: String,
        client_id: String,
        #[serde(
            rename = "client_secret",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        client_secret: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<IdentityToken>,
        #[serde(
            rename = "callback_port",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        callback_port: Option<u16>,
        #[serde(
            rename = "redirect_uri",
            default,
            skip_serializing_if = "Option::is_none"
        )]
        redirect_uri: Option<String>,
    },
    Command {
        name: String,
        command: Vec<String>,
    },
}

impl IdentityInfo {
    pub fn name(&self) -> &str {
        match self {
            Self::Oidc { name, .. } | Self::Command { name, .. } => name,
        }
    }
}

impl Decode for IdentityInfo {
    fn decode(value: &Value) -> Option<Self> {
        let o = record(value)?;
        match o.get("type").and_then(Value::as_str) {
            Some("oidc") => {
                let callback_port: Option<u16> = opt_with(o, "callback_port", |v| {
                    v.as_u64().and_then(|n| u16::try_from(n).ok())
                })?;
                if matches!(callback_port, Some(0)) {
                    return None;
                }
                Some(Self::Oidc {
                    name: req(o, "name")?,
                    issuer: req(o, "issuer")?,
                    client_id: req(o, "client_id")?,
                    client_secret: opt(o, "client_secret")?,
                    scope: opt(o, "scope")?,
                    token: opt(o, "token")?,
                    callback_port,
                    redirect_uri: opt(o, "redirect_uri")?,
                })
            }
            Some("command") => Some(Self::Command {
                name: req(o, "name")?,
                command: req(o, "command")?,
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oidc_and_command_decode() {
        let oidc: IdentityInfo = serde_json::from_value(json!({
            "type": "oidc",
            "name": "Acme SSO",
            "issuer": "https://idp.example.com",
            "client_id": "opencode",
            "scope": "openid offline_access",
            "callback_port": 8419
        }))
        .unwrap();
        assert_eq!(oidc.name(), "Acme SSO");
        let decoded = IdentityInfo::decode(&json!({
            "type": "command",
            "name": "CLI token",
            "command": ["vault", "read", "-field=token", "secret/acme"]
        }))
        .unwrap();
        assert_eq!(decoded.name(), "CLI token");
        // Out-of-range callback ports fail the decode.
        assert!(IdentityInfo::decode(&json!({
            "type": "oidc", "name": "x", "issuer": "https://i", "client_id": "c", "callback_port": 0
        }))
        .is_none());
    }
}
