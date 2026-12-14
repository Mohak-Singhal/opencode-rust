//! The fake's HTTP API and admin handlers.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use url::Url;

use super::{
    FakeRelay, Inner, TunnelRecord, bearer, bridge, error_response, headers_json, hex_decode,
    hex_encode, issue, parse_csr, public_state, random_label,
};

pub(super) async fn create(
    State(inner): State<Arc<Inner>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    inner.record(
        json!({"http": "POST /api/tunnel", "headers": headers_json(&headers), "body": String::from_utf8_lossy(&body)}),
    );
    if let Some((status, tag)) = inner.options.lock().create_error.clone() {
        return error_response(status, &tag, "Fake failure", json!({}));
    }
    let suffix = inner.options.lock().hostname_suffix.clone();
    let tunnel = TunnelRecord {
        id: inner.id("tun"),
        hostname: format!("{}.{suffix}", random_label(12)),
        token: format!("tok_{}", random_label(32)),
        certificate_id: None,
        polls: 0,
        state: Value::Null,
    };
    let response = json!({
        "tunnel": {"id": tunnel.id, "hostname": tunnel.hostname, "state": "offline"},
        "token": tunnel.token,
    });
    inner.tunnels.lock().insert(tunnel.id.clone(), tunnel);
    (StatusCode::CREATED, axum::Json(response)).into_response()
}

#[allow(clippy::result_large_err)]
fn authorize(inner: &Inner, id: &str, headers: &HeaderMap) -> Result<TunnelRecord, Response> {
    let tunnels = inner.tunnels.lock();
    let Some(tunnel) = tunnels.get(id) else {
        return Err(error_response(
            404,
            "TunnelNotFoundError",
            "Tunnel not found",
            json!({"tunnelID": id}),
        ));
    };
    if bearer(headers).as_deref() != Some(tunnel.token.as_str()) {
        return Err(error_response(
            401,
            "UnauthorizedError",
            "Invalid token",
            json!({}),
        ));
    }
    Ok(tunnel.clone())
}

pub(super) async fn get_tunnel(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    inner.record(
        json!({"http": "GET /api/tunnel/:id", "id": id, "headers": headers_json(&headers)}),
    );
    match authorize(&inner, &id, &headers) {
        Ok(t) => axum::Json(json!({"id": t.id, "hostname": t.hostname, "state": "offline"}))
            .into_response(),
        Err(r) => r,
    }
}

pub(super) async fn remove(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    inner.record(
        json!({"http": "DELETE /api/tunnel/:id", "id": id, "headers": headers_json(&headers)}),
    );
    match authorize(&inner, &id, &headers) {
        Ok(_) => {
            inner.tunnels.lock().remove(&id);
            StatusCode::NO_CONTENT.into_response()
        }
        Err(r) => r,
    }
}

pub(super) async fn bind(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let csr = payload
        .get("csr")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let parsed = parse_csr(&csr);
    inner.record(json!({
        "http": "POST /api/tunnel/:id/certificate",
        "id": id,
        "headers": headers_json(&headers),
        "body_keys": payload.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()),
        "csr": parsed.as_ref().map(|c| json!({
            "cn": c.common_name,
            "dns": c.dns_names,
            "point_len": c.point.len(),
            "signature_valid": c.signature_valid,
            "pem_lines": csr.lines().map(str::len).collect::<Vec<_>>(),
            "der_len": c.der.len(),
        })),
    }));
    let tunnel = match authorize(&inner, &id, &headers) {
        Ok(t) => t,
        Err(r) => return r,
    };
    let Some(parsed) = parsed.filter(|c| c.signature_valid) else {
        return error_response(
            400,
            "InvalidRequestError",
            "Invalid certificate request",
            json!({}),
        );
    };
    if parsed.common_name != tunnel.hostname {
        return error_response(
            400,
            "InvalidHostnameError",
            "Hostname mismatch",
            json!({"provided": parsed.common_name, "expected": tunnel.hostname}),
        );
    }
    let mut tunnels = inner.tunnels.lock();
    let record = tunnels.get_mut(&id).expect("tunnel");
    if record.state.get("type").and_then(Value::as_str) == Some("issuing") {
        return error_response(
            409,
            "CertificateInProgressError",
            "Certificate issuance in progress",
            json!({"tunnelID": id}),
        );
    }
    let options = inner.options.lock().clone();
    let certificate_id = inner.id("cert");
    record.certificate_id = Some(certificate_id.clone());
    record.polls = options.issuing_polls;
    record.state = json!({"type": "issuing", "_point": hex_encode(&parsed.point)});
    (
        StatusCode::ACCEPTED,
        axum::Json(json!({"id": certificate_id, "state": {"type": "issuing"}})),
    )
        .into_response()
}

pub(super) async fn certificate(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    inner.record(json!({"http": "GET /api/tunnel/:id/certificate", "id": id, "headers": headers_json(&headers)}));
    if let Err(r) = authorize(&inner, &id, &headers) {
        return r;
    }
    if let Some((status, tag)) = inner.options.lock().certificate_error.clone() {
        return error_response(status, &tag, "Fake failure", json!({"tunnelID": id}));
    }
    let (fail, polls) = {
        let options = inner.options.lock();
        (options.fail_issuance.clone(), options.issuing_polls)
    };
    let mut tunnels = inner.tunnels.lock();
    let record = tunnels.get_mut(&id).expect("tunnel");
    let Some(certificate_id) = record.certificate_id.clone() else {
        return error_response(
            404,
            "CertificateNotFoundError",
            "No certificate",
            json!({"tunnelID": id}),
        );
    };
    if record.state.get("type").and_then(Value::as_str) == Some("issuing") {
        if record.polls > 0 && polls > 0 {
            record.polls -= 1;
        } else if let Some(reason) = fail {
            record.state = json!({"type": "failed", "reason": reason});
        } else {
            let point = hex_decode(
                record
                    .state
                    .get("_point")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            );
            record.state = issue(&inner, &record.hostname, &point);
        }
    }
    axum::Json(json!({"id": certificate_id, "state": public_state(&record.state)})).into_response()
}

pub(super) async fn connect(
    State(inner): State<Arc<Inner>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    inner.record(
        json!({"http": "GET /api/tunnel/:id/connect", "id": id, "headers": headers_json(&headers)}),
    );
    let options = inner.options.lock().clone();
    if let Some(status) = options.refuse_upgrade {
        return error_response(
            status,
            "TunnelNotFoundError",
            "Refused",
            json!({"tunnelID": id}),
        );
    }
    let ws = if options.omit_subprotocol {
        ws
    } else {
        ws.protocols(["opentunnel"])
    };
    ws.on_upgrade(move |socket| bridge(inner, id, socket))
}

pub(super) async fn admin_log(State(inner): State<Arc<Inner>>) -> Response {
    axum::Json(Value::Array(inner.log.lock().clone())).into_response()
}

pub(super) async fn admin(
    State(inner): State<Arc<Inner>>,
    Path(action): Path<String>,
    body: Bytes,
) -> Response {
    let relay = FakeRelay {
        api: Url::parse("http://127.0.0.1/").unwrap(),
        public: ([127, 0, 0, 1], 0).into(),
        inner: inner.clone(),
    };
    let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    match action.as_str() {
        "drain" => relay.drain(
            payload
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("maintenance"),
        ),
        "ping" => relay.ping(payload.get("time_sent").cloned().unwrap_or(json!(1))),
        "text" => relay.send_text(payload.get("text").and_then(Value::as_str).unwrap_or("")),
        "close" => relay.close_bridges(
            payload.get("code").and_then(Value::as_u64).unwrap_or(1000) as u16,
            payload.get("reason").and_then(Value::as_str).unwrap_or(""),
        ),
        "drop" => relay.drop_bridges(),
        "renew" => relay.renew(),
        "clear" => relay.clear_log(),
        "options" => relay.options(|o| {
            if let Some(v) = payload.get("issuing_polls").and_then(Value::as_u64) {
                o.issuing_polls = v as u32;
            }
            if let Some(v) = payload.get("fail_issuance") {
                o.fail_issuance = v.as_str().map(String::from);
            }
            if let Some(v) = payload.get("attach_error") {
                o.attach_error = v.as_str().map(String::from);
            }
            if let Some(v) = payload.get("omit_subprotocol").and_then(Value::as_bool) {
                o.omit_subprotocol = v;
            }
            if let Some(v) = payload.get("refuse_upgrade") {
                o.refuse_upgrade = v.as_u64().map(|s| s as u16);
            }
            if let Some(v) = payload.get("heartbeat_ms").and_then(Value::as_u64) {
                o.heartbeat_ms = v;
            }
            if let Some(v) = payload.get("idle_timeout_ms").and_then(Value::as_u64) {
                o.idle_timeout_ms = v;
            }
            if let Some(v) = payload.get("validity_days").and_then(Value::as_i64) {
                o.validity_days = v;
            }
            let pair = |v: &Value| {
                v.as_array().and_then(|a| {
                    Some((a.first()?.as_u64()? as u16, a.get(1)?.as_str()?.to_string()))
                })
            };
            if let Some(v) = payload.get("create_error") {
                o.create_error = pair(v);
            }
            if let Some(v) = payload.get("certificate_error") {
                o.certificate_error = pair(v);
            }
        }),
        "state" => {
            let tunnels: Vec<Value> = inner
                .tunnels
                .lock()
                .values()
                .map(|t| json!({"id": t.id, "hostname": t.hostname, "state": t.state.get("type")}))
                .collect();
            return axum::Json(json!({"tunnels": tunnels, "bridges": inner.bridges.lock().len()}))
                .into_response();
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    }
    StatusCode::NO_CONTENT.into_response()
}
