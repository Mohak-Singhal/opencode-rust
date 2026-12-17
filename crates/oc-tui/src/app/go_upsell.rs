use super::{App, Toast};
use crate::api::types::*;
use crate::ui::dialog::{Body, Dialog, Footer, FooterItem, TextDialog};
use crate::ui::go_upsell::{GO_URL, GoUpsell};
use crate::ui::text::{SLine, fg, seg};
use serde_json::{Value, json};
const DAY: i64 = 86_400_000;
const STORAGE: &str = "go-upsell";
/// `projectedPromptInput`: a user message as an editable prompt (attachments keep their mentions).
pub fn projected_prompt(m: &Message) -> crate::state::PromptInfo {
    let mut p = crate::state::PromptInfo::empty();
    p.text = m.text_str().to_string();
    for f in m.files.iter().flatten() {
        let v = serde_json::to_value(f).unwrap_or(Value::Null);
        // A file the server kept as a `media:<hash>` ref stays a ref.
        let uri = match v.pointer("/source/type").and_then(|t| t.as_str()) {
            Some("uri") => v
                .pointer("/source/uri")
                .and_then(|u| u.as_str())
                .unwrap_or("")
                .to_string(),
            _ if v.get("uri").and_then(|u| u.as_str()).is_some() => {
                v["uri"].as_str().unwrap_or("").to_string()
            }
            _ => format!(
                "data:{};base64,{}",
                v.get("mime").and_then(|m| m.as_str()).unwrap_or(""),
                v.get("data").and_then(|d| d.as_str()).unwrap_or("")
            ),
        };
        let mut file = json!({ "uri": uri });
        for k in ["name", "description", "mention"] {
            if let Some(x) = v.get(k).filter(|x| !x.is_null()) {
                file[k] = x.clone();
            }
        }
        p.files.push(file);
    }
    for a in m.agents.iter().flatten() {
        let v = serde_json::to_value(a).unwrap_or(Value::Null);
        let mut agent = json!({ "name": v.get("name").cloned().unwrap_or(Value::Null) });
        if let Some(x) = v.get("mention").filter(|x| !x.is_null()) {
            agent["mention"] = x.clone();
        }
        p.agents.push(agent);
    }
    let skills: Vec<Value> = m
        .skills
        .iter()
        .flatten()
        .map(|s| {
            let v = serde_json::to_value(s).unwrap_or(Value::Null);
            let mut skill = json!({ "id": v.get("id").cloned().unwrap_or(Value::Null) });
            if let Some(x) = v.get("mention").filter(|x| !x.is_null()) {
                skill["mention"] = x.clone();
            }
            skill
        })
        .collect();
    p.skills = Some(skills);
    p
}
fn prompt_empty(p: &crate::state::PromptInfo) -> bool {
    p.text.trim().is_empty()
        && p.files.is_empty()
        && p.agents.is_empty()
        && p.skills.as_ref().is_none_or(|s| s.is_empty())
        && p.pasted.is_empty()
}
/// The parts of a prompt the offer compares to decide whether the recalled prompt is still there.
fn prompt_shape(p: &crate::state::PromptInfo) -> Value {
    json!([
        p.text,
        p.files.len(),
        p.agents.len(),
        p.skills.as_ref().map(|s| s.len()).unwrap_or(0),
        p.pasted.len()
    ])
}
mod split1;
