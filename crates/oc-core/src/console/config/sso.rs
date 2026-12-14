//! Console SSO URLs: server normalization and URI component encoding.

/// `normalizeServer`: origin + pathname without trailing slashes; HTTP(S) only.
pub(super) fn normalize_server(input: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(input)
        .map_err(|_| "Invalid OpenCode server URL: Invalid URL".to_string())?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("Invalid OpenCode server URL: expected HTTP(S)".into());
    }
    Ok(url)
}

/// `ssoUrl(server, connectionID)`: Console only redirects to paths under its own base path after SSO.
pub fn sso_url(server: &str, connection_id: &str) -> Result<String, String> {
    let url = normalize_server(server)?;
    let path = url.path().trim_end_matches('/');
    let base = format!("{}{path}", url.origin().ascii_serialization());
    let redirect = format!("{path}/");
    let encode = |s: &str| percent_encode(s);
    Ok(format!(
        "{base}/auth/sso/{}/start?redirectTo={}",
        encode(connection_id),
        encode(&redirect)
    ))
}

/// `encodeURIComponent`.
pub(crate) fn encode_uri_component(input: &str) -> String {
    percent_encode(input)
}

fn percent_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `encodeURIComponent`'s unreserved set.
pub(super) const URI_COMPONENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');
