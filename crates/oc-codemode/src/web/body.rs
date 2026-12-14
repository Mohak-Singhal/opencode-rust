//! The streaming response body: Bun-style `ReadableStream` readers, async iteration, the whole-body readers, and
//! the response object handed to the program.

use std::sync::Arc;

use futures::StreamExt;

use crate::host::{
    BodyStream, HostCall, HostKey, HostProperty, HostValue, HttpStreamingResponse, host_fn,
    host_fn_async,
};

/// The body of a streaming response, shared by the response's readers (a `ReadableStream` as Bun's `fetch` gives it).
struct Body {
    state: std::sync::Mutex<BodyState>,
    /// `None` once the body ended or was cancelled. Reads queue on the lock, so they settle in order.
    stream: tokio::sync::Mutex<Option<BodyStream>>,
}

#[derive(Default)]
struct BodyState {
    /// Bun's `bodyUsed`: set by any read, a reader, async iteration or a cancel.
    used: bool,
    /// The reader holding the lock (readers are numbered; a whole-body read holds it for good).
    lock: Option<u64>,
    readers: u64,
    /// The error the body ended with, for every later read.
    error: Option<HostValue>,
}

const LOCKED: &str = "Invalid state: ReadableStream is locked";
const DETACHED: &str = "Invalid state: The reader is not attached to a stream";

pub(super) fn type_error(message: &str) -> HostValue {
    HostValue::error("TypeError", message)
}

/// `{ value, done }`, a read result.
fn read_result(value: Option<Vec<u8>>) -> HostValue {
    let done = value.is_none();
    HostValue::Object(vec![
        (
            "value".into(),
            value.map(HostValue::Bytes).unwrap_or(HostValue::Undefined),
        ),
        ("done".into(), HostValue::Bool(done)),
    ])
}

/// A transport or body error as the program catches it: the 30 s timeout is Bun's `TimeoutError` DOMException, which
/// crosses as an `Error`; anything else is a `TypeError`, like Bun's network errors.
pub(super) fn transport_error(message: String) -> HostValue {
    if message == "The operation timed out." {
        HostValue::error("Error", message)
    } else {
        type_error(&message)
    }
}

impl Body {
    fn new(stream: BodyStream) -> Arc<Body> {
        Arc::new(Body {
            state: std::sync::Mutex::new(BodyState::default()),
            stream: tokio::sync::Mutex::new(Some(stream)),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, BodyState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes the lock for a new reader.
    fn acquire(&self) -> Result<u64, HostValue> {
        let mut state = self.state();
        if state.lock.is_some() {
            return Err(type_error(LOCKED));
        }
        state.readers += 1;
        let reader = state.readers;
        state.lock = Some(reader);
        state.used = true;
        Ok(reader)
    }

    fn attached(&self, reader: u64) -> Result<(), HostValue> {
        if self.state().lock == Some(reader) {
            Ok(())
        } else {
            Err(type_error(DETACHED))
        }
    }

    fn release(&self, reader: u64) {
        let mut state = self.state();
        if state.lock == Some(reader) {
            state.lock = None;
        }
    }

    /// The next chunk, or `None` at the end.
    async fn next(&self) -> Result<Option<Vec<u8>>, HostValue> {
        if let Some(error) = self.state().error.clone() {
            return Err(error);
        }
        let mut stream = self.stream.lock().await;
        loop {
            let Some(body) = stream.as_mut() else {
                return Ok(None);
            };
            match body.next().await {
                Some(Ok(chunk)) if chunk.is_empty() => continue,
                Some(Ok(chunk)) => return Ok(Some(chunk)),
                None => {
                    *stream = None;
                    return Ok(None);
                }
                Some(Err(message)) => {
                    *stream = None;
                    let error = transport_error(message);
                    self.state().error = Some(error.clone());
                    return Err(error);
                }
            }
        }
    }

    async fn read(&self, reader: u64) -> Result<HostValue, HostValue> {
        self.attached(reader)?;
        self.state().used = true;
        Ok(read_result(self.next().await?))
    }

    async fn cancel(&self) {
        self.state().used = true;
        *self.stream.lock().await = None;
    }

    /// The whole body, once (`text`, `json`, `bytes`, `arrayBuffer`).
    async fn consume(&self) -> Result<Vec<u8>, HostValue> {
        {
            let mut state = self.state();
            if state.used || state.lock.is_some() {
                return Err(type_error("Body already used"));
            }
            state.used = true;
            state.lock = Some(u64::MAX);
        }
        let mut out = Vec::new();
        while let Some(chunk) = self.next().await? {
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }
}

/// Response text: UTF-8, its BOM dropped, malformed bytes replaced.
fn decode_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)).into_owned()
}

/// What a whole-body reader returns for the body's bytes.
#[derive(Clone, Copy)]
enum Whole {
    Text,
    Json,
    Bytes,
}

fn whole_value(kind: Whole, bytes: Vec<u8>) -> Result<HostValue, HostValue> {
    Ok(match kind {
        Whole::Text => HostValue::String(decode_text(&bytes)),
        Whole::Bytes => HostValue::Bytes(bytes),
        // Bun reads an empty body (a null one too) as no JSON text at all.
        Whole::Json if bytes.is_empty() => {
            return Err(HostValue::error(
                "SyntaxError",
                "Unexpected end of JSON input",
            ));
        }
        Whole::Json => {
            let text = decode_text(&bytes);
            let parsed = crate::stdlib::json::parse_json(&crate::value::JsStr::from(text.as_str()))
                .map_err(|m| HostValue::error("SyntaxError", m))?;
            parsed_to_host(&parsed)
        }
    })
}

/// The body stream object: `locked`, `cancel(reason)`, `getReader(options)` and `[Symbol.asyncIterator]()`.
fn stream_value(body: &Arc<Body>) -> HostValue {
    let locked = {
        let body = body.clone();
        HostProperty::Getter(Arc::new(move || {
            HostValue::Bool(body.state().lock.is_some())
        }))
    };
    let cancel = {
        let body = body.clone();
        host_fn_async("", 1, move |_| {
            let body = body.clone();
            HostCall::Pending(Box::pin(async move {
                if body.state().lock.is_some() {
                    return Err(type_error(LOCKED));
                }
                body.cancel().await;
                Ok(HostValue::Undefined)
            }))
        })
    };
    let get_reader = {
        let body = body.clone();
        host_fn("", 1, move |args| {
            let mode = args.first().and_then(|options| options.field("mode"));
            if mode.is_some_and(|mode| !matches!(mode, HostValue::Undefined)) {
                return HostCall::Ready(Err(type_error(
                    "Only the default stream reader is supported.",
                )));
            }
            HostCall::Ready(body.acquire().map(|reader| reader_value(&body, reader)))
        })
    };
    let iterator = {
        let body = body.clone();
        host_fn("", 0, move |_| {
            HostCall::Ready(body.acquire().map(|reader| iterator_value(&body, reader)))
        })
    };
    HostValue::Live(vec![
        (HostKey::String("locked".into()), locked),
        (
            HostKey::String("cancel".into()),
            HostProperty::Value(cancel),
        ),
        (
            HostKey::String("getReader".into()),
            HostProperty::Value(get_reader),
        ),
        (HostKey::AsyncIterator, HostProperty::Value(iterator)),
    ])
}

/// A default reader: `{ read, cancel, releaseLock }`.
fn reader_value(body: &Arc<Body>, reader: u64) -> HostValue {
    let read = {
        let body = body.clone();
        host_fn_async("read", 0, move |_| {
            let body = body.clone();
            HostCall::Pending(Box::pin(async move { body.read(reader).await }))
        })
    };
    let cancel = {
        let body = body.clone();
        host_fn_async("cancel", 1, move |_| {
            let body = body.clone();
            HostCall::Pending(Box::pin(async move {
                body.attached(reader)?;
                body.cancel().await;
                Ok(HostValue::Undefined)
            }))
        })
    };
    let release = {
        let body = body.clone();
        host_fn("releaseLock", 0, move |_| {
            body.release(reader);
            HostCall::Ready(Ok(HostValue::Undefined))
        })
    };
    HostValue::Object(vec![
        ("read".into(), read),
        ("cancel".into(), cancel),
        ("releaseLock".into(), release),
    ])
}

/// `body.values()` as `{ next, return }`: the lock is released at the end, and `return` cancels the body.
fn iterator_value(body: &Arc<Body>, reader: u64) -> HostValue {
    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let next = {
        let (body, finished) = (body.clone(), finished.clone());
        host_fn_async("next", 0, move |_| {
            let (body, finished) = (body.clone(), finished.clone());
            HostCall::Pending(Box::pin(async move {
                if finished.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(read_result(None));
                }
                let result = body.read(reader).await;
                if !matches!(result, Ok(HostValue::Object(ref fields)) if matches!(fields[1].1, HostValue::Bool(false)))
                {
                    finished.store(true, std::sync::atomic::Ordering::SeqCst);
                    body.release(reader);
                }
                result
            }))
        })
    };
    let finish = {
        let (body, finished) = (body.clone(), finished.clone());
        host_fn_async("return", 0, move |_| {
            let (body, finished) = (body.clone(), finished.clone());
            HostCall::Pending(Box::pin(async move {
                if !finished.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    body.cancel().await;
                    body.release(reader);
                }
                Ok(read_result(None))
            }))
        })
    };
    HostValue::Object(vec![("next".into(), next), ("return".into(), finish)])
}

pub(super) fn response_value(response: HttpStreamingResponse, method: &str) -> HostValue {
    let status = response.status;
    // Bun gives no body for a HEAD request or a null-body status.
    let null_body =
        method.eq_ignore_ascii_case("HEAD") || matches!(status, 101 | 103 | 204 | 205 | 304);
    let body = Body::new(response.body);
    let whole = |kind: Whole| {
        let body = body.clone();
        host_fn_async("", 0, move |_| {
            let body = body.clone();
            HostCall::Pending(Box::pin(async move {
                let bytes = if null_body {
                    Vec::new()
                } else {
                    body.consume().await?
                };
                whole_value(kind, bytes)
            }))
        })
    };
    let used = {
        let body = body.clone();
        HostProperty::Getter(Arc::new(move || {
            HostValue::Bool(!null_body && body.state().used)
        }))
    };
    let value = |v: HostValue| HostProperty::Value(v);
    let key = |k: &str| HostKey::String(k.into());
    HostValue::Live(vec![
        (key("url"), value(HostValue::String(response.url))),
        (key("status"), value(HostValue::Number(status as f64))),
        (
            key("statusText"),
            value(HostValue::String(response.status_text)),
        ),
        (
            key("ok"),
            value(HostValue::Bool((200..300).contains(&status))),
        ),
        (
            key("headers"),
            value(HostValue::Headers(
                response
                    .headers
                    .into_iter()
                    .map(|(k, v)| (k.to_lowercase(), v))
                    .collect(),
            )),
        ),
        (
            key("redirected"),
            value(HostValue::Bool(response.redirected)),
        ),
        (
            key("body"),
            value(if null_body {
                HostValue::Null
            } else {
                stream_value(&body)
            }),
        ),
        (key("bodyUsed"), used),
        (key("text"), value(whole(Whole::Text))),
        (key("json"), value(whole(Whole::Json))),
        (key("bytes"), value(whole(Whole::Bytes))),
        // `arrayBuffer()` crosses as a `Uint8Array`.
        (key("arrayBuffer"), value(whole(Whole::Bytes))),
    ])
}

fn parsed_to_host(p: &crate::stdlib::json::Parsed) -> HostValue {
    use crate::stdlib::json::Parsed;
    match p {
        Parsed::Null => HostValue::Null,
        Parsed::Bool(b) => HostValue::Bool(*b),
        Parsed::Number(n) => HostValue::Number(*n),
        Parsed::String(s) => HostValue::String(s.to_rust()),
        Parsed::Array(items) => HostValue::Array(items.iter().map(parsed_to_host).collect()),
        Parsed::Object(fields) => HostValue::Object(
            fields
                .iter()
                .map(|(k, v)| (k.to_rust(), parsed_to_host(v)))
                .collect(),
        ),
    }
}
