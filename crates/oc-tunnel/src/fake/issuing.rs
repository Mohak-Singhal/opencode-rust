//! Certificate issuing and the public view of a certificate state.

use serde_json::{Value, json};

use super::Inner;

struct EcPoint(Vec<u8>);

impl rcgen::PublicKeyData for EcPoint {
    fn der_bytes(&self) -> &[u8] {
        &self.0
    }
    fn algorithm(&self) -> &rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

fn ymd(date: chrono::DateTime<chrono::Utc>) -> (i32, u8, u8) {
    use chrono::Datelike;
    (date.year(), date.month() as u8, date.day() as u8)
}

pub(super) fn hex_decode(text: &str) -> Vec<u8> {
    (0..text.len() / 2)
        .filter_map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn issue(inner: &Inner, hostname: &str, point: &[u8]) -> Value {
    let days = inner.options.lock().validity_days;
    let mut params =
        rcgen::CertificateParams::new(vec![hostname.to_string(), format!("*.{hostname}")])
            .expect("cert params");
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, hostname);
    let now = chrono::Utc::now();
    let (y, m, d) = ymd(now - chrono::Duration::days(1));
    params.not_before = rcgen::date_time_ymd(y, m, d);
    let expiry = now + chrono::Duration::days(days);
    let (y, m, d) = ymd(expiry + chrono::Duration::days(1));
    params.not_after = rcgen::date_time_ymd(y, m, d);
    let serial: [u8; 8] = rand::random();
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    let cert = params
        .signed_by(&EcPoint(point.to_vec()), &inner.ca.cert, &inner.ca.key)
        .expect("sign");
    json!({
        "type": "ready",
        "certificate": cert.pem(),
        "chain": inner.ca_pem,
        "expiry": crate::storage::iso(&expiry),
        "_point": hex_encode(point),
    })
}

/// The public view of a certificate state (without the fake's private fields).
pub(super) fn public_state(state: &Value) -> Value {
    let mut state = state.clone();
    if let Some(o) = state.as_object_mut() {
        o.remove("_point");
    }
    state
}
