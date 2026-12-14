//! Unit tests for the HTTP client setup: trust store locations, client certificates, TLS settings and redirects.

use super::*;
use std::collections::HashMap;

fn ca_pem(name: &str) -> String {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params.self_signed(&key).unwrap().pem()
}

fn load(env: &[(&str, &str)], files: &[&str], dirs: &[&str]) -> Trust {
    let env: HashMap<String, OsString> = env
        .iter()
        .map(|(k, v)| (k.to_string(), OsString::from(v)))
        .collect();
    Trust::load_with(|name| env.get(name).cloned(), files, dirs)
}

#[test]
fn system_locations_and_overrides() {
    let base = webpki_roots::TLS_SERVER_ROOTS.len();
    let tmp = tempfile::tempdir().unwrap();
    let (a, b, c) = (ca_pem("a"), ca_pem("b"), ca_pem("c"));
    let bundle = tmp.path().join("bundle.crt");
    std::fs::write(&bundle, format!("{a}{b}")).unwrap();
    let dir = tmp.path().join("certs");
    std::fs::create_dir_all(dir.join("nested")).unwrap();
    // Same certificate under two names (hash link and file) counts once; subdirectories are not read.
    std::fs::write(dir.join("c.pem"), &c).unwrap();
    std::fs::write(dir.join("1234abcd.0"), &c).unwrap();
    std::fs::write(dir.join("nested").join("a.pem"), ca_pem("nested")).unwrap();
    let (bundle, dir) = (bundle.to_str().unwrap(), dir.to_str().unwrap());

    assert_eq!(load(&[], &[], &[]).roots(), base);
    assert_eq!(
        load(&[], &[bundle, "/nonexistent"], &[dir]).roots(),
        base + 3
    );
    // SSL_CERT_FILE replaces the bundle list, SSL_CERT_DIR the directory list; set but empty means none.
    assert_eq!(
        load(&[("SSL_CERT_FILE", dir)], &[bundle], &[dir]).roots(),
        base + 1
    );
    assert_eq!(
        load(&[("SSL_CERT_DIR", "")], &[bundle], &[dir]).roots(),
        base + 2
    );
    assert_eq!(
        load(
            &[("SSL_CERT_FILE", ""), ("SSL_CERT_DIR", "")],
            &[bundle],
            &[dir]
        )
        .roots(),
        base
    );
    assert_eq!(
        load(
            &[("SSL_CERT_FILE", bundle), ("SSL_CERT_DIR", dir)],
            &[],
            &[]
        )
        .roots(),
        base + 3
    );
    // NODE_EXTRA_CA_CERTS adds; an empty value is ignored without a warning.
    let extra = load(&[("NODE_EXTRA_CA_CERTS", bundle)], &[], &[]);
    assert_eq!((extra.roots(), extra.warnings.len()), (base + 2, 0));
    assert!(
        load(&[("NODE_EXTRA_CA_CERTS", "")], &[], &[])
            .warnings
            .is_empty()
    );
    let dir_warning = load(&[("NODE_EXTRA_CA_CERTS", dir)], &[], &[]).warnings;
    let reason = if cfg!(windows) {
        "Permission denied"
    } else {
        "Is a directory"
    };
    assert_eq!(
        dir_warning,
        vec![format!(
            "warn: ignoring extra certs from {dir}, load failed: {reason}"
        )]
    );
}

#[test]
fn self_issued_names() {
    let key = rcgen::KeyPair::generate().unwrap();
    let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.distinguished_name.push(rcgen::DnType::CommonName, "ca");
    ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca = ca.self_signed(&key).unwrap();
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let mut leaf = rcgen::CertificateParams::new(vec!["localhost".to_string()]).unwrap();
    leaf.distinguished_name
        .push(rcgen::DnType::CommonName, "leaf");
    let leaf = leaf.signed_by(&leaf_key, &ca, &key).unwrap();
    assert!(is_self_issued(ca.der()));
    assert!(!is_self_issued(leaf.der()));
    assert!(!is_self_issued(b"\x30\x03\x02\x01"));
}

fn client_cert() -> (String, String) {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["client".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    (cert.pem(), key.serialize_pem())
}

#[test]
fn client_certificates() {
    let (cert, key) = client_cert();
    let tls = ClientTls {
        cert: cert.clone(),
        key: key.clone(),
        passphrase: None,
    };
    assert!(certified_client(&tls).is_ok());
    // The key of another certificate, a key that isn't one, or no certificate.
    let (_, other) = client_cert();
    assert!(
        certified_client(&ClientTls {
            key: other,
            ..tls.clone()
        })
        .is_err()
    );
    assert!(
        certified_client(&ClientTls {
            key: cert.clone(),
            ..tls.clone()
        })
        .is_err()
    );
    assert!(
        certified_client(&ClientTls {
            cert: key.clone(),
            ..tls.clone()
        })
        .is_err()
    );
}

#[test]
fn tls_settings() {
    use serde_json::json;
    let tls = |v: serde_json::Value| ClientTls::from_settings(Some(&v));
    assert_eq!(
        tls(json!({"cert": "C", "key": "K"})),
        Some(ClientTls {
            cert: "C".into(),
            key: "K".into(),
            passphrase: None
        })
    );
    assert_eq!(
        tls(json!({"cert": "C", "key": "K", "passphrase": "p", "extra": 1}))
            .unwrap()
            .passphrase
            .as_deref(),
        Some("p")
    );
    // A missing `{file:}` is an empty string; a wrong shape is no certificate.
    assert_eq!(tls(json!({"cert": "", "key": "K"})), None);
    assert_eq!(tls(json!({"cert": "C", "key": ""})), None);
    assert_eq!(tls(json!({"cert": "C"})), None);
    assert_eq!(tls(json!({"cert": "C", "key": "K", "passphrase": 1})), None);
    assert_eq!(tls(json!("pem")), None);
    assert_eq!(ClientTls::from_settings(None), None);
}

#[test]
fn redirects() {
    let mut headers = reqwest::header::HeaderMap::new();
    assert!(!is_redirect(307, &headers));
    headers.insert(
        reqwest::header::LOCATION,
        "https://elsewhere/".parse().unwrap(),
    );
    for status in [301, 302, 303, 307, 308] {
        assert!(is_redirect(status, &headers));
    }
    assert!(!is_redirect(200, &headers));
    assert_eq!(
        unexpected_redirect("https://h/v1"),
        "UnexpectedRedirect fetching \"https://h/v1\". For more information, pass `verbose: true` in the second argument to fetch()"
    );
}

#[test]
fn reject_unauthorized_switch() {
    assert!(load(&[], &[], &[]).verifies());
    assert!(!load(&[("NODE_TLS_REJECT_UNAUTHORIZED", "0")], &[], &[]).verifies());
    for value in ["", "1", "false", " 0", "00"] {
        assert!(
            load(&[("NODE_TLS_REJECT_UNAUTHORIZED", value)], &[], &[]).verifies(),
            "{value:?}"
        );
    }
}
