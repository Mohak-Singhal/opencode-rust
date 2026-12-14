//! Pagination cursors: the base64url JSON anchor a list page starts after.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// The decoded cursor: the filter of the request that produced it, and the blob the page starts after.
#[derive(Debug, Clone)]
pub(super) struct Anchor {
    pub(super) session_id: Option<String>,
    pub(super) mime: Option<String>,
    pub(super) time: i64,
    pub(super) id: String,
    pub(super) previous: bool,
}

pub(super) struct CursorAnchor {
    pub(super) session_id: Option<String>,
    pub(super) mime: Option<String>,
    pub(super) time: i64,
    pub(super) id: String,
    pub(super) previous: bool,
}

/// Base64url JSON of the anchor: {sessionID?, mime?, time, id, direction}.
pub(super) fn make_cursor(anchor: &CursorAnchor) -> String {
    let mut object = serde_json::Map::new();
    if let Some(session) = &anchor.session_id {
        object.insert(
            "sessionID".into(),
            serde_json::Value::String(session.clone()),
        );
    }
    if let Some(mime) = &anchor.mime {
        object.insert("mime".into(), serde_json::Value::String(mime.clone()));
    }
    object.insert("time".into(), serde_json::Value::Number(anchor.time.into()));
    object.insert("id".into(), serde_json::Value::String(anchor.id.clone()));
    object.insert(
        "direction".into(),
        serde_json::Value::String(if anchor.previous { "previous" } else { "next" }.into()),
    );
    URL_SAFE_NO_PAD.encode(serde_json::Value::Object(object).to_string())
}

pub(super) fn parse_cursor(cursor: &str) -> Option<Anchor> {
    let bytes = URL_SAFE_NO_PAD.decode(cursor).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let object = value.as_object()?;
    let time = object.get("time")?.as_i64()?;
    let id = object.get("id")?.as_str()?.to_string();
    if !crate::blob::is_id(&id) {
        return None;
    }
    let previous = match object.get("direction")?.as_str()? {
        "previous" => true,
        "next" => false,
        _ => return None,
    };
    let session_id = match object.get("sessionID") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
        None => None,
    };
    let mime = match object.get("mime") {
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
        None => None,
    };
    Some(Anchor {
        session_id,
        mime,
        time,
        id,
        previous,
    })
}
