//! Request bodies of media calls: multipart form data and JSON or binary payloads.

use super::Query;
use crate::json::Object;

/// One multipart field (`FormData.append`).
#[derive(Debug, Clone, PartialEq)]
pub enum FormPart {
    Text {
        name: String,
        value: String,
    },
    File {
        name: String,
        data: Vec<u8>,
        content_type: String,
        filename: String,
    },
}

/// A `FormData` body, encoded the way Bun's `fetch` sends it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FormData {
    pub parts: Vec<FormPart>,
}

impl FormData {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.parts.push(FormPart::Text {
            name: name.into(),
            value: value.into(),
        });
    }
    pub fn append_file(
        &mut self,
        name: impl Into<String>,
        data: Vec<u8>,
        content_type: impl Into<String>,
        filename: impl Into<String>,
    ) {
        self.parts.push(FormPart::File {
            name: name.into(),
            data,
            content_type: content_type.into(),
            filename: filename.into(),
        });
    }
    /// Text fields by name, in order (tests).
    pub fn text(&self, name: &str) -> Vec<&str> {
        self.parts
            .iter()
            .filter_map(|p| match p {
                FormPart::Text { name: n, value } if n == name => Some(value.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Bun's multipart encoding: a `----WebKitFormBoundary<32 hex>` boundary, `Content-Disposition` per part,
    /// `Content-Type` for files, CRLF line endings.
    pub fn encode(&self, boundary: &str) -> Vec<u8> {
        let mut out = Vec::new();
        for part in &self.parts {
            out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
            match part {
                FormPart::Text { name, value } => {
                    out.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{}\"\r\n\r\n",
                            escape(name)
                        )
                        .as_bytes(),
                    );
                    out.extend_from_slice(value.as_bytes());
                }
                FormPart::File {
                    name,
                    data,
                    content_type,
                    filename,
                } => {
                    out.extend_from_slice(
                        format!(
                            "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {content_type}\r\n\r\n",
                            escape(name),
                            escape(filename)
                        )
                        .as_bytes(),
                    );
                    out.extend_from_slice(data);
                }
            }
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        out
    }
}

fn escape(value: &str) -> String {
    value
        .replace('"', "%22")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

pub(super) fn boundary() -> String {
    let bytes: [u8; 16] = rand::random();
    format!(
        "----WebKitFormBoundary{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

/// `MediaProtocol.Body`.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaBody {
    Json {
        value: Object,
        query: Option<Query>,
    },
    Multipart(FormData),
    Binary {
        value: Vec<u8>,
        content_type: String,
        query: Option<Query>,
    },
}

impl MediaBody {
    pub fn json(value: Object) -> Self {
        Self::Json { value, query: None }
    }
    /// The JSON body (tests and protocols that read back what they sent).
    pub fn json_value(&self) -> Option<&Object> {
        match self {
            Self::Json { value, .. } => Some(value),
            _ => None,
        }
    }
    pub(super) fn query(&self) -> Option<&Query> {
        match self {
            Self::Json { query, .. } | Self::Binary { query, .. } => query.as_ref(),
            Self::Multipart(_) => None,
        }
    }
}
