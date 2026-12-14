//! The blob model shared by the store and the API (packages/schema/src/blob-store.ts).
//!
//! The row's columns are flat; which facts a blob has depends on its type. The API's tagged union
//! (Blob.Info) is derived from this with the type chosen from the mime type.

pub mod store;

/// A stored blob's ID: blob_ + 12 lowercase hex + 14 base62.
pub fn is_id(id: &str) -> bool {
    let Some(body) = id.strip_prefix("blob_") else {
        return false;
    };
    let bytes = body.as_bytes();
    if bytes.len() != 26 {
        return false;
    }
    bytes[..12]
        .iter()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
        && bytes[12..].iter().all(u8::is_ascii_alphanumeric)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Time {
    pub created: i64,
    pub updated: i64,
}

/// Display size in pixels, rotation applied, read from the bytes when stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub width: i64,
    pub height: i64,
}

/// The fields every blob has.
#[derive(Debug, Clone, PartialEq)]
pub struct Base {
    pub id: String,
    /// The session the blob was made in. A label only: deleting the session keeps the blob.
    pub session_id: Option<String>,
    pub mime: String,
    pub bytes: i64,
    pub name: Option<String>,
    /// Client-owned annotations, opaque to the server.
    pub metadata: Option<serde_json::Map<String, serde_json::Value>>,
    pub created: i64,
    pub updated: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlobImage {
    pub base: Base,
    pub size: Option<Size>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlobVideo {
    pub base: Base,
    pub size: Option<Size>,
    /// Length in milliseconds, read from the bytes when stored. Missing when the headers don't say.
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlobAudio {
    pub base: Base,
    pub duration_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlobFile {
    pub base: Base,
}

/// What the blob is, from its type.
#[derive(Debug, Clone, PartialEq)]
pub enum BlobInfo {
    Image(BlobImage),
    Video(BlobVideo),
    Audio(BlobAudio),
    File(BlobFile),
}

impl BlobInfo {
    pub fn base(&self) -> &Base {
        match self {
            BlobInfo::Image(b) => &b.base,
            BlobInfo::Video(b) => &b.base,
            BlobInfo::Audio(b) => &b.base,
            BlobInfo::File(b) => &b.base,
        }
    }

    pub fn id(&self) -> &str {
        &self.base().id
    }

    pub fn session_id(&self) -> Option<&str> {
        self.base().session_id.as_deref()
    }

    pub fn mime(&self) -> &str {
        &self.base().mime
    }

    pub fn bytes(&self) -> i64 {
        self.base().bytes
    }

    pub fn name(&self) -> Option<&str> {
        self.base().name.as_deref()
    }

    pub fn metadata(&self) -> Option<&serde_json::Map<String, serde_json::Value>> {
        self.base().metadata.as_ref()
    }

    pub fn time(&self) -> Time {
        let base = self.base();
        Time {
            created: base.created,
            updated: base.updated,
        }
    }

    pub fn size(&self) -> Option<Size> {
        match self {
            BlobInfo::Image(b) => b.size,
            BlobInfo::Video(b) => b.size,
            _ => None,
        }
    }

    pub fn duration_ms(&self) -> Option<i64> {
        match self {
            BlobInfo::Video(b) => b.duration_ms,
            BlobInfo::Audio(b) => b.duration_ms,
            _ => None,
        }
    }

    /// The API's tagged-union JSON (Blob.Info), which is also what a video job lists.
    pub fn to_json(&self) -> serde_json::Value {
        let base = self.base();
        let mut object = serde_json::Map::new();
        object.insert("type".into(), serde_json::Value::String(self.tag().into()));
        object.insert("id".into(), serde_json::Value::String(base.id.clone()));
        if let Some(session) = &base.session_id {
            object.insert(
                "sessionID".into(),
                serde_json::Value::String(session.clone()),
            );
        }
        object.insert("mime".into(), serde_json::Value::String(base.mime.clone()));
        object.insert("bytes".into(), serde_json::Value::Number(base.bytes.into()));
        if let Some(name) = &base.name {
            object.insert("name".into(), serde_json::Value::String(name.clone()));
        }
        if let Some(metadata) = &base.metadata {
            object.insert(
                "metadata".into(),
                serde_json::Value::Object(metadata.clone()),
            );
        }
        object.insert(
            "time".into(),
            serde_json::json!({ "created": base.created, "updated": base.updated }),
        );
        if let Some(size) = self.size() {
            object.insert(
                "size".into(),
                serde_json::json!({ "width": size.width, "height": size.height }),
            );
        }
        if let Some(duration) = self.duration_ms() {
            object.insert(
                "durationMs".into(),
                serde_json::Value::Number(duration.into()),
            );
        }
        serde_json::Value::Object(object)
    }

    /// The union's tag: image, video, audio or file.
    pub fn tag(&self) -> &'static str {
        match self {
            BlobInfo::Image(_) => "image",
            BlobInfo::Video(_) => "video",
            BlobInfo::Audio(_) => "audio",
            BlobInfo::File(_) => "file",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_id;

    #[test]
    fn accepts_the_generated_shape() {
        assert!(is_id(&oc_schema::id::descending("blob")));
    }

    #[test]
    fn rejects_anything_else() {
        for bad in [
            "",
            "blob_",
            "blob_000000000000AAAAAAAAAAAAA",
            "blob_00000000000gAAAAAAAAAAAAAA",
            "video_000000000000AAAAAAAAAAAAAA",
            "blob_000000000000AAAAAAAAAAAAA-",
        ] {
            assert!(!is_id(bad), "{bad} should not be an ID");
        }
    }
}
