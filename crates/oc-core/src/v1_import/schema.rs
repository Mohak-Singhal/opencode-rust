//! SessionV1 schema validation (`@opencode/schema/session-v1`), decode success only.

use serde_json::{Map, Value};

type Obj = Map<String, Value>;

fn string(v: &Value) -> bool {
    v.is_string()
}
fn boolean(v: &Value) -> bool {
    v.is_boolean()
}
fn finite(v: &Value) -> bool {
    v.as_f64().is_some_and(f64::is_finite)
}
fn non_negative_int(v: &Value) -> bool {
    v.as_f64()
        .is_some_and(|f| f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 && f >= 0.0)
}
fn any(_: &Value) -> bool {
    true
}
fn record(v: &Value) -> bool {
    v.is_object()
}
fn record_of(v: &Value, f: fn(&Value) -> bool) -> bool {
    v.as_object().is_some_and(|o| o.values().all(f))
}
fn starts(v: &Value, prefix: &str) -> bool {
    v.as_str().is_some_and(|s| s.starts_with(prefix))
}
fn literal(v: Option<&Value>, lit: &str) -> bool {
    v.and_then(Value::as_str) == Some(lit)
}
fn req(o: &Obj, key: &str, f: impl Fn(&Value) -> bool) -> bool {
    o.get(key).is_some_and(f)
}
fn opt(o: &Obj, key: &str, f: impl Fn(&Value) -> bool) -> bool {
    o.get(key).is_none_or(f)
}
fn obj(v: &Value, f: impl Fn(&Obj) -> bool) -> bool {
    v.as_object().is_some_and(f)
}
fn array(v: &Value, f: impl Fn(&Value) -> bool) -> bool {
    v.as_array().is_some_and(|a| a.iter().all(f))
}

fn part_base(o: &Obj) -> bool {
    req(o, "id", |v| starts(v, "prt"))
        && req(o, "sessionID", |v| starts(v, "ses"))
        && req(o, "messageID", |v| starts(v, "msg"))
}

fn file_diff(v: &Value) -> bool {
    obj(v, |o| {
        opt(o, "file", string)
            && opt(o, "patch", string)
            && req(o, "additions", finite)
            && req(o, "deletions", finite)
            && opt(o, "status", |s| {
                matches!(s.as_str(), Some("added" | "deleted" | "modified"))
            })
    })
}

fn format(v: &Value) -> bool {
    obj(v, |o| match o.get("type").and_then(Value::as_str) {
        Some("text") => true,
        Some("json_schema") => req(o, "schema", record) && opt(o, "retryCount", non_negative_int),
        _ => false,
    })
}

fn user(o: &Obj) -> bool {
    req(o, "time", |t| {
        obj(t, |t| {
            req(t, "created", |c| {
                finite(c) && c.as_f64().expect("finite(c) just verified as_f64 is Some") >= 0.0
            })
        })
    }) && opt(o, "format", format)
        && opt(o, "summary", |s| {
            obj(s, |s| {
                opt(s, "title", string)
                    && opt(s, "body", string)
                    && req(s, "diffs", |d| array(d, file_diff))
            })
        })
        && req(o, "agent", string)
        && req(o, "model", |m| {
            obj(m, |m| {
                req(m, "providerID", string)
                    && req(m, "modelID", string)
                    && opt(m, "variant", string)
            })
        })
        && opt(o, "system", string)
        && opt(o, "tools", |t| record_of(t, boolean))
}

fn api_error_data(d: &Obj) -> bool {
    req(d, "message", string)
        && opt(d, "statusCode", non_negative_int)
        && req(d, "isRetryable", boolean)
        && opt(d, "responseHeaders", |h| record_of(h, string))
        && opt(d, "responseBody", string)
        && opt(d, "metadata", |h| record_of(h, string))
}

fn assistant_error(v: &Value) -> bool {
    obj(v, |e| {
        let data = |f: &dyn Fn(&Obj) -> bool| req(e, "data", |d| obj(d, f));
        match e.get("name").and_then(Value::as_str) {
            Some("ProviderAuthError") => {
                data(&|d| req(d, "providerID", string) && req(d, "message", string))
            }
            Some("UnknownError") => data(&|d| req(d, "message", string) && opt(d, "ref", string)),
            Some("MessageOutputLengthError") => data(&|_| true),
            Some("MessageAbortedError") => data(&|d| req(d, "message", string)),
            Some("StructuredOutputError") => {
                data(&|d| req(d, "message", string) && req(d, "retries", non_negative_int))
            }
            Some("ContextOverflowError") => {
                data(&|d| req(d, "message", string) && opt(d, "responseBody", string))
            }
            Some("ContentFilterError") => data(&|d| req(d, "message", string)),
            Some("APIError") => data(&api_error_data),
            _ => false,
        }
    })
}

fn tokens(v: &Value) -> bool {
    obj(v, |t| {
        opt(t, "total", finite)
            && req(t, "input", finite)
            && req(t, "output", finite)
            && req(t, "reasoning", finite)
            && req(t, "cache", |c| {
                obj(c, |c| req(c, "read", finite) && req(c, "write", finite))
            })
    })
}

fn assistant(o: &Obj) -> bool {
    req(o, "time", |t| {
        obj(t, |t| {
            req(t, "created", non_negative_int) && opt(t, "completed", non_negative_int)
        })
    }) && opt(o, "error", assistant_error)
        && req(o, "parentID", |v| starts(v, "msg"))
        && req(o, "modelID", string)
        && req(o, "providerID", string)
        && req(o, "mode", string)
        && req(o, "agent", string)
        && req(o, "path", |p| {
            obj(p, |p| req(p, "cwd", string) && req(p, "root", string))
        })
        && opt(o, "summary", boolean)
        && req(o, "cost", finite)
        && req(o, "tokens", tokens)
        && opt(o, "structured", any)
        && opt(o, "variant", string)
        && opt(o, "finish", string)
}

/// `SessionV1.Info` (the row's `id` / `sessionID` already merged in).
pub fn info(o: &Obj) -> bool {
    if !(req(o, "id", |v| starts(v, "msg")) && req(o, "sessionID", |v| starts(v, "ses"))) {
        return false;
    }
    match o.get("role").and_then(Value::as_str) {
        Some("user") => user(o),
        Some("assistant") => assistant(o),
        _ => false,
    }
}

fn source_text(o: &Obj) -> bool {
    req(o, "text", |t| {
        obj(t, |t| {
            req(t, "value", string) && req(t, "start", finite) && req(t, "end", finite)
        })
    })
}

fn position(v: &Value) -> bool {
    obj(v, |p| {
        req(p, "line", non_negative_int) && req(p, "character", non_negative_int)
    })
}

fn file_source(v: &Value) -> bool {
    obj(v, |s| {
        source_text(s)
            && match s.get("type").and_then(Value::as_str) {
                Some("file") => req(s, "path", string),
                Some("symbol") => {
                    req(s, "path", string)
                        && req(s, "range", |r| {
                            obj(r, |r| req(r, "start", position) && req(r, "end", position))
                        })
                        && req(s, "name", string)
                        && req(s, "kind", non_negative_int)
                }
                Some("resource") => req(s, "clientName", string) && req(s, "uri", string),
                _ => false,
            }
    })
}

fn file_part(o: &Obj) -> bool {
    part_base(o)
        && literal(o.get("type"), "file")
        && req(o, "mime", string)
        && opt(o, "filename", string)
        && req(o, "url", string)
        && opt(o, "source", file_source)
}

fn tool_state(v: &Value) -> bool {
    obj(v, |s| {
        let input = req(s, "input", record);
        match s.get("status").and_then(Value::as_str) {
            Some("pending") => input && req(s, "raw", string),
            Some("running") => {
                input
                    && opt(s, "title", string)
                    && opt(s, "metadata", record)
                    && req(s, "time", |t| obj(t, |t| req(t, "start", non_negative_int)))
            }
            Some("completed") => {
                input
                    && req(s, "output", string)
                    && req(s, "title", string)
                    && req(s, "metadata", record)
                    && req(s, "time", |t| {
                        obj(t, |t| {
                            req(t, "start", non_negative_int)
                                && req(t, "end", non_negative_int)
                                && opt(t, "compacted", non_negative_int)
                        })
                    })
                    && opt(s, "attachments", |a| array(a, |f| obj(f, file_part)))
            }
            Some("error") => {
                input
                    && req(s, "error", string)
                    && opt(s, "metadata", record)
                    && req(s, "time", |t| {
                        obj(t, |t| {
                            req(t, "start", non_negative_int) && req(t, "end", non_negative_int)
                        })
                    })
            }
            _ => false,
        }
    })
}

fn time_start_end(v: &Value) -> bool {
    obj(v, |t| {
        req(t, "start", non_negative_int) && opt(t, "end", non_negative_int)
    })
}

/// `SessionV1.Part` (the row's `id` / `messageID` / `sessionID` already merged in).
pub fn part(o: &Obj) -> bool {
    if !part_base(o) {
        return false;
    }
    match o.get("type").and_then(Value::as_str) {
        Some("text") => {
            req(o, "text", string)
                && opt(o, "synthetic", boolean)
                && opt(o, "ignored", boolean)
                && opt(o, "time", time_start_end)
                && opt(o, "metadata", record)
        }
        Some("subtask") => {
            req(o, "prompt", string)
                && req(o, "description", string)
                && req(o, "agent", string)
                && opt(o, "model", |m| {
                    obj(m, |m| {
                        req(m, "providerID", string) && req(m, "modelID", string)
                    })
                })
                && opt(o, "command", string)
        }
        Some("reasoning") => {
            req(o, "text", string) && opt(o, "metadata", record) && req(o, "time", time_start_end)
        }
        Some("file") => file_part(o),
        Some("tool") => {
            req(o, "callID", string)
                && req(o, "tool", string)
                && req(o, "state", tool_state)
                && opt(o, "metadata", record)
        }
        Some("step-start") => opt(o, "snapshot", string),
        Some("step-finish") => {
            req(o, "reason", string)
                && opt(o, "snapshot", string)
                && req(o, "cost", finite)
                && req(o, "tokens", tokens)
        }
        Some("snapshot") => req(o, "snapshot", string),
        Some("patch") => req(o, "hash", string) && req(o, "files", |f| array(f, string)),
        Some("agent") => {
            req(o, "name", string)
                && opt(o, "source", |s| {
                    obj(s, |s| {
                        req(s, "value", string)
                            && req(s, "start", non_negative_int)
                            && req(s, "end", non_negative_int)
                    })
                })
        }
        Some("retry") => {
            req(o, "attempt", non_negative_int)
                && req(o, "error", |e| {
                    obj(e, |e| {
                        literal(e.get("name"), "APIError")
                            && req(e, "data", |d| obj(d, api_error_data))
                    })
                })
                && req(o, "time", |t| {
                    obj(t, |t| req(t, "created", non_negative_int))
                })
        }
        Some("compaction") => {
            req(o, "auto", boolean)
                && opt(o, "overflow", boolean)
                && opt(o, "tail_start_id", |v| starts(v, "msg"))
        }
        _ => false,
    }
}
