//! MCP Skills extension (SEP-2640): validates skill manifests and verifies resource bytes before exposing them.

use std::collections::HashSet;

use base64::Engine;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::error::{McpError, SdkErrorCode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillResource {
    pub uri: String,
    pub digest: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillResources {
    Manifest(Vec<SkillResource>),
    Dynamic,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SkillEntry {
    pub uri: String,
    pub frontmatter: Map<String, Value>,
    pub resources: SkillResources,
    pub raw: Map<String, Value>,
}

/// A skill catalog item tagged with the MCP server that owns it.
#[derive(Debug, Clone, PartialEq)]
pub struct McpSkill {
    pub server: String,
    pub entry: SkillEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    pub bytes: Vec<u8>,
    pub text: Option<String>,
    /// The Markdown body after the YAML frontmatter, only present for `SKILL.md`.
    pub body: Option<String>,
    pub mime_type: Option<String>,
}

impl SkillEntry {
    /// Parse and validate one `skills/list` or `skills/get` result. Invalid entries are expected to be skipped by
    /// callers when processing a list; a direct `skills/get` should surface this error.
    pub fn from_value(value: Value) -> Result<Self, String> {
        let raw = value
            .as_object()
            .cloned()
            .ok_or("skill entry must be an object")?;
        let uri = raw
            .get("uri")
            .and_then(Value::as_str)
            .filter(|u| is_skill_uri(u))
            .ok_or("skill URI must identify a SKILL.md resource")?
            .to_string();
        let frontmatter = raw
            .get("frontmatter")
            .and_then(Value::as_object)
            .cloned()
            .ok_or("skill frontmatter must be an object")?;
        if frontmatter
            .get("name")
            .and_then(Value::as_str)
            .is_none_or(str::is_empty)
            || frontmatter
                .get("description")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
        {
            return Err("skill frontmatter must have non-empty name and description fields".into());
        }
        let resources = match raw.get("resources") {
            Some(Value::String(kind)) if kind == "dynamic" => SkillResources::Dynamic,
            Some(Value::Array(items)) => {
                let mut seen = HashSet::new();
                let root = skill_root(&uri);
                let mut resources = Vec::with_capacity(items.len());
                for item in items {
                    let obj = item.as_object().ok_or("skill resource must be an object")?;
                    let uri = obj
                        .get("uri")
                        .and_then(Value::as_str)
                        .ok_or("skill resource URI must be a string")?
                        .to_string();
                    let relative = uri
                        .strip_prefix(&root)
                        .ok_or("skill resource URI must be within its skill directory")?;
                    if !safe_relative_path(relative) || !seen.insert(uri.clone()) {
                        return Err("skill resource URI is unsafe or duplicated".into());
                    }
                    let size = obj
                        .get("size")
                        .and_then(Value::as_u64)
                        .ok_or("skill resource size must be a non-negative integer")?;
                    let digest = obj
                        .get("digest")
                        .and_then(Value::as_str)
                        .ok_or("skill resource digest must be a string")?
                        .to_string();
                    if !valid_digest(&digest) {
                        return Err(
                            "skill resource digest must be sha256:<64 lowercase hex digits>".into(),
                        );
                    }
                    resources.push(SkillResource { uri, digest, size });
                }
                if resources.iter().filter(|r| r.uri == uri).count() != 1 {
                    return Err(
                        "skill resource manifest must include its SKILL.md URI exactly once".into(),
                    );
                }
                SkillResources::Manifest(resources)
            }
            _ => return Err("skill resources must be a manifest or \"dynamic\"".into()),
        };
        Ok(Self {
            uri,
            frontmatter,
            resources,
            raw,
        })
    }

    /// Get the declared manifest file. `None` selects the SKILL.md entry.
    pub fn resource(&self, reference: Option<&str>) -> Option<&SkillResource> {
        let SkillResources::Manifest(resources) = &self.resources else {
            return None;
        };
        match reference {
            None => resources.iter().find(|r| r.uri == self.uri),
            Some(reference) if safe_relative_path(reference) => resources
                .iter()
                .find(|r| r.uri == format!("{}{reference}", skill_root(&self.uri))),
            Some(_) => None,
        }
    }
}

/// Verify a `resources/read` result against the skill's declared resource digest and byte count. A text response is
/// UTF-8 encoded before integrity checking; a blob response is base64-decoded first, as the manifest hashes bytes.
pub fn read_verified(
    skill: &SkillEntry,
    resource: &SkillResource,
    result: Value,
) -> Result<SkillFile, String> {
    let parts = result
        .get("contents")
        .and_then(Value::as_array)
        .ok_or("resources/read result must contain a contents array")?;
    let part = parts
        .iter()
        .find(|item| item.get("uri").and_then(Value::as_str) == Some(&resource.uri))
        .ok_or("resources/read did not return the requested skill URI")?;
    let (bytes, text) = if let Some(text) = part.get("text").and_then(Value::as_str) {
        (text.as_bytes().to_vec(), Some(text.to_string()))
    } else if let Some(blob) = part.get("blob").and_then(Value::as_str) {
        (
            base64::engine::general_purpose::STANDARD
                .decode(blob)
                .map_err(|e| format!("invalid base64 resource: {e}"))?,
            None,
        )
    } else {
        return Err("resources/read returned neither text nor blob".into());
    };
    if bytes.len() as u64 != resource.size {
        return Err(format!(
            "skill resource size mismatch: expected {}, received {}",
            resource.size,
            bytes.len()
        ));
    }
    let digest = format!("sha256:{}", hex::encode(Sha256::digest(&bytes)));
    if digest != resource.digest {
        return Err(format!(
            "skill resource digest mismatch: expected {}, received {digest}",
            resource.digest
        ));
    }
    let body = if resource.uri == skill.uri {
        let text = std::str::from_utf8(&bytes).map_err(|_| "SKILL.md must be UTF-8")?;
        Some(verified_body(text, &skill.frontmatter)?)
    } else {
        None
    };
    let text = text.or_else(|| std::str::from_utf8(&bytes).ok().map(str::to_string));
    Ok(SkillFile {
        bytes,
        text,
        body,
        mime_type: part
            .get("mimeType")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

fn verified_body(text: &str, expected: &Map<String, Value>) -> Result<String, String> {
    let rest = text
        .strip_prefix("---")
        .ok_or("SKILL.md is missing YAML frontmatter")?;
    let end = rest
        .find("\n---")
        .ok_or("SKILL.md has unterminated YAML frontmatter")?;
    let yaml = &rest[..end];
    let parsed: serde_yaml::Value =
        serde_yaml::from_str(yaml).map_err(|e| format!("invalid SKILL.md frontmatter: {e}"))?;
    let actual =
        serde_json::to_value(parsed).map_err(|e| format!("invalid SKILL.md frontmatter: {e}"))?;
    let actual = actual
        .as_object()
        .ok_or("SKILL.md frontmatter must be an object")?;
    if actual != expected {
        return Err("SKILL.md frontmatter does not match the published skill entry".into());
    }
    let body = &rest[end + 4..];
    Ok(body
        .strip_prefix("\r\n")
        .or_else(|| body.strip_prefix('\n'))
        .unwrap_or(body)
        .to_string())
}

fn is_skill_uri(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
        && rest.ends_with("/SKILL.md")
        && safe_relative_path(rest)
}

fn skill_root(uri: &str) -> String {
    match uri.rsplit_once('/') {
        Some((root, _)) => format!("{root}/"),
        None => String::new(),
    }
}

fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.chars().any(|c| matches!(c, '\\' | '\0' | '?' | '#'))
        && path.split('/').all(|part| {
            if part.is_empty() {
                return false;
            }
            let Ok(decoded) = percent_encoding::percent_decode_str(part).decode_utf8() else {
                return false;
            };
            decoded != "."
                && decoded != ".."
                && !decoded.contains('/')
                && !decoded.contains('\\')
                && !decoded.contains('\0')
        })
}

fn valid_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// Converts validation failures into the same invalid-result class used for malformed MCP responses.
pub(crate) fn invalid_result(error: String) -> McpError {
    McpError::sdk(SdkErrorCode::InvalidResult, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(text: &str, other: &str) -> Value {
        let hash = |s: &str| format!("sha256:{}", hex::encode(Sha256::digest(s.as_bytes())));
        json!({
            "uri": "skill://deploy/SKILL.md",
            "frontmatter": {"name":"deploy", "description":"Deploy the app"},
            "resources": [
                {"uri":"skill://deploy/SKILL.md", "size":text.len(), "digest":hash(text)},
                {"uri":"skill://deploy/scripts/run.sh", "size":other.len(), "digest":hash(other)}
            ]
        })
    }

    #[test]
    fn validates_manifest_and_resource_containment() {
        let skill = SkillEntry::from_value(manifest(
            "---\nname: deploy\ndescription: Deploy the app\n---\nBody\n",
            "echo run",
        ))
        .unwrap();
        assert_eq!(skill.resource(None).unwrap().uri, "skill://deploy/SKILL.md");
        assert_eq!(
            skill.resource(Some("scripts/run.sh")).unwrap().uri,
            "skill://deploy/scripts/run.sh"
        );
        assert!(skill.resource(Some("../secret")).is_none());
        assert!(skill.resource(Some("%2e%2e/secret")).is_none());
        let mut bad = manifest(
            "---\nname: deploy\ndescription: Deploy the app\n---\nBody\n",
            "echo run",
        );
        bad["resources"][1]["uri"] = json!("skill://other/secret");
        assert!(SkillEntry::from_value(bad).is_err());
    }

    #[test]
    fn verifies_size_digest_frontmatter_and_returns_body() {
        let text = "---\nname: deploy\ndescription: Deploy the app\n---\n# Deploy\n";
        let skill = SkillEntry::from_value(manifest(text, "echo run")).unwrap();
        let file = read_verified(
            &skill,
            skill.resource(None).unwrap(),
            json!({"contents":[{"uri":skill.uri,"text":text,"mimeType":"text/markdown"}]}),
        )
        .unwrap();
        assert_eq!(file.body.as_deref(), Some("# Deploy\n"));
        assert!(
            read_verified(
                &skill,
                skill.resource(None).unwrap(),
                json!({"contents":[{"uri":skill.uri,"text":"different"}]})
            )
            .unwrap_err()
            .contains("size mismatch")
        );
        let mismatched = text.replace("Deploy the app", "Deploy differently");
        let mut entry = manifest(&mismatched, "echo run");
        entry["frontmatter"]["description"] = json!("Deploy the app");
        let skill = SkillEntry::from_value(entry).unwrap();
        assert!(
            read_verified(
                &skill,
                skill.resource(None).unwrap(),
                json!({"contents":[{"uri":skill.uri,"text":mismatched}]})
            )
            .unwrap_err()
            .contains("frontmatter")
        );
    }

    #[test]
    fn verifies_base64_resources_as_raw_bytes() {
        let mut value = manifest(
            "---\nname: deploy\ndescription: Deploy the app\n---\nBody\n",
            "ABC",
        );
        let skill = SkillEntry::from_value(value.clone()).unwrap();
        let resource = skill.resource(Some("scripts/run.sh")).unwrap();
        let file = read_verified(
            &skill,
            resource,
            json!({"contents":[{"uri":resource.uri,"blob":"QUJD","mimeType":"application/octet-stream"}]}),
        )
        .unwrap();
        assert_eq!(file.bytes, b"ABC");
        assert_eq!(file.text.as_deref(), Some("ABC"));
        assert_eq!(file.mime_type.as_deref(), Some("application/octet-stream"));

        value["resources"][1]["size"] = json!(4);
        let bad = SkillEntry::from_value(value).unwrap();
        assert!(
            read_verified(
                &bad,
                bad.resource(Some("scripts/run.sh")).unwrap(),
                json!({"contents":[{"uri":"skill://deploy/scripts/run.sh","blob":"QUJD"}]}),
            )
            .unwrap_err()
            .contains("size mismatch")
        );
    }
}
