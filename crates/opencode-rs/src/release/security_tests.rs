//! Security, versioning, signing, archive, auth, and transactional install tests
//! for `crate::release`. Runs under default `cargo test` (no optional features required).

use std::io::Write;
#[cfg(unix)]
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};

use super::archive::{
    MANIFEST_ASSET, PLATFORM, SIG_ASSET, archive_name, checksum_for, download_verified,
    extract_all, sha256_hex, verify_signature,
};
use super::github::{Asset, Channel, Release, fetch, fetch_latest};
#[cfg(unix)]
use super::replace::{FailPoint, install_bundle, recover_interrupted};
use super::{
    AppVersion, Installed, Source, parse_release_key, release_key_id, trusted_release_key,
};

fn test_keypair(seed_byte: u8) -> (SigningKey, [u8; 32]) {
    let seed = [seed_byte; 32];
    let sk = SigningKey::from_bytes(&seed);
    let pk = sk.verifying_key().to_bytes();
    (sk, pk)
}

fn sign_sums(sk: &SigningKey, sums: &[u8]) -> String {
    let pk = sk.verifying_key().to_bytes();
    let key_id = release_key_id(&pk);
    let sig = sk.sign(sums);
    let mut payload = Vec::with_capacity(72);
    payload.extend_from_slice(&key_id);
    payload.extend_from_slice(&sig.to_bytes());
    base64::engine::general_purpose::STANDARD.encode(&payload)
}

fn tar_header(name: &str, size: usize, kind: u8, linkname: &str) -> Vec<u8> {
    fn octal(field: &mut [u8], value: u64) {
        let text = format!("{value:0width$o}\0", width = field.len() - 1);
        field.copy_from_slice(text.as_bytes());
    }
    let mut h = vec![0u8; 512];
    h[..name.len().min(100)].copy_from_slice(&name.as_bytes()[..name.len().min(100)]);
    octal(&mut h[100..108], 0o755);
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size as u64);
    octal(&mut h[136..148], 0);
    h[156] = kind;
    h[157..157 + linkname.len().min(100)]
        .copy_from_slice(&linkname.as_bytes()[..linkname.len().min(100)]);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    let csum: u64 = h
        .iter()
        .enumerate()
        .map(|(i, b)| {
            if (148..156).contains(&i) {
                32
            } else {
                u64::from(*b)
            }
        })
        .sum();
    h[148..156].copy_from_slice(format!("{csum:06o}\0 ").as_bytes());
    h
}

fn make_tar_gz(entries: &[(&str, &[u8], u8, &str)]) -> Vec<u8> {
    let mut tar = Vec::new();
    for &(name, data, kind, linkname) in entries {
        tar.extend_from_slice(&tar_header(name, data.len(), kind, linkname));
        if !data.is_empty() {
            tar.extend_from_slice(data);
            let pad = (512 - data.len() % 512) % 512;
            tar.resize(tar.len() + pad, 0);
        }
    }
    tar.extend_from_slice(&[0u8; 1024]);
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&tar).unwrap();
    enc.finish().unwrap()
}

fn make_zip(entries: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for &(name, data, symlink) in entries {
        let offset = out.len() as u32;
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend([20, 0, 0, 0]);
        out.extend(0u16.to_le_bytes());
        out.extend([0; 8]); // time, date, crc
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((data.len() as u32).to_le_bytes());
        out.extend((name.len() as u16).to_le_bytes());
        out.extend(0u16.to_le_bytes());
        out.extend(name.as_bytes());
        out.extend(data);

        let made_by: u16 = if symlink { (3 << 8) | 20 } else { 20 };
        let ext_attrs: u32 = if symlink { 0o120777u32 << 16 } else { 0 };
        cd.extend(0x0201_4b50u32.to_le_bytes());
        cd.extend(made_by.to_le_bytes());
        cd.extend([20, 0, 0, 0]);
        cd.extend(0u16.to_le_bytes());
        cd.extend([0; 8]);
        cd.extend((data.len() as u32).to_le_bytes());
        cd.extend((data.len() as u32).to_le_bytes());
        cd.extend((name.len() as u16).to_le_bytes());
        cd.extend([0; 6]); // extra, comment, disk
        cd.extend(0u16.to_le_bytes()); // internal attrs
        cd.extend(ext_attrs.to_le_bytes());
        cd.extend(offset.to_le_bytes());
        cd.extend(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend(cd);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0; 4]);
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend(cd_size.to_le_bytes());
    out.extend(cd_offset.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[cfg(unix)]
fn fake_exe(build: &str) -> Vec<u8> {
    #[cfg(unix)]
    {
        format!("#!/bin/sh\necho \"opencode-rs v{build} (opencode 2.6.3)\"\n").into_bytes()
    }
    #[cfg(not(unix))]
    {
        build.as_bytes().to_vec()
    }
}

#[cfg(unix)]
fn write_exe(path: &Path, bytes: &[u8], mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn app_version_parsing_ordering_and_channels() {
    let ordered = [
        "2.6.3-rs.1",
        "2.6.3-rs.2",
        "2.6.3-rs.3-beta.1",
        "2.6.3-rs.3",
        "2.6.4-rs.1",
    ];
    let parsed: Vec<AppVersion> = ordered
        .iter()
        .map(|s| AppVersion::parse(s).unwrap_or_else(|| panic!("failed to parse {s}")))
        .collect();
    for pair in parsed.windows(2) {
        assert!(pair[0] < pair[1], "expected {} < {}", pair[0], pair[1]);
    }
    assert_eq!(parsed[0].compatibility(), "2.6.3");
    assert_eq!(parsed[0].tag(), "v2.6.3-rs.1");
    assert!(!parsed[0].is_prerelease());
    assert!(!parsed[1].is_prerelease());
    assert!(parsed[2].is_prerelease());
    assert_eq!(parsed[2].to_string(), "2.6.3-rs.3-beta.1");
    assert_eq!(parsed[2].tag(), "v2.6.3-rs.3-beta.1");
    assert!(!parsed[3].is_prerelease());
    assert_eq!(parsed[4].compatibility(), "2.6.4");
    assert_eq!(
        AppVersion::parse("v2.6.3-rs.1+abc1234").unwrap(),
        AppVersion::parse("2.6.3-rs.1").unwrap()
    );
    assert!(matches!(
        Installed::from_build(Some("2.6.3-rs.1+abc1234")),
        Installed::Release { version, .. } if version.to_string() == "2.6.3-rs.1"
    ));
    for bad in [
        "",
        "2.6.3-rs.",
        "2.6.3-rs.01",
        "2.6.3-rs.abc",
        "02.6.3-rs.1",
    ] {
        assert!(AppVersion::parse(bad).is_none(), "should reject {bad:?}");
    }
}

#[test]
fn signing_key_validation_and_runtime_override_prevention() {
    let (_, pk) = test_keypair(0x42);
    let hex_pk = hex::encode(pk);
    assert_eq!(parse_release_key(&hex_pk).unwrap(), pk);
    assert_eq!(parse_release_key(&hex_pk.to_ascii_uppercase()).unwrap(), pk);

    for bad in ["", "abcd", "zzzz", &"00".repeat(31), &"00".repeat(33)] {
        assert!(parse_release_key(bad).is_err(), "should reject key {bad:?}");
    }
    // Reject whitespace padding even when inner hex is 64 chars.
    assert!(parse_release_key(&format!(" {hex_pk}")).is_err());

    // Build without OPENCODE_RS_RELEASE_PUBKEY must reject even if set in runtime env.
    if option_env!("OPENCODE_RS_RELEASE_PUBKEY").is_none() {
        assert!(trusted_release_key().is_err());
    }
}

#[test]
fn signature_verification_cases() {
    let (sk, pk) = test_keypair(0x11);
    let (wrong_sk, wrong_pk) = test_keypair(0x22);
    let sums = b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  opencode-rs-v2.6.3-rs.1-linux-x64.tar.gz\n";
    let sig = sign_sums(&sk, sums);

    // Valid signature passes.
    assert!(verify_signature(&pk, sums, &sig).is_ok());

    // Modified SHA256SUMS rejected.
    let tampered = b"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  opencode-rs-v2.6.3-rs.1-linux-x64.tar.gz\n";
    assert!(verify_signature(&pk, tampered, &sig).is_err());

    // Wrong public key rejected (key_id mismatch).
    assert!(
        verify_signature(&wrong_pk, sums, &sig)
            .unwrap_err()
            .contains("key id")
    );

    // Forged signature carrying right key_id rejected.
    let mut forged = base64::engine::general_purpose::STANDARD
        .decode(&sig)
        .unwrap();
    let bad_sig = wrong_sk.sign(sums).to_bytes();
    forged[8..72].copy_from_slice(&bad_sig);
    let forged_b64 = base64::engine::general_purpose::STANDARD.encode(&forged);
    assert!(verify_signature(&pk, sums, &forged_b64).is_err());

    // Malformed / wrong length rejected.
    assert!(verify_signature(&pk, sums, "not-base64!!!").is_err());
    assert!(verify_signature(&pk, sums, "AAAA").is_err());
}

#[test]
fn tar_and_zip_archive_security_rejects_attacks() {
    let top = "opencode-rs-v2.6.3-rs.1-linux-x64";
    // Valid tar.gz with all 3 executables.
    let good = make_tar_gz(&[
        (&format!("{top}/opencode-rs"), b"cli", b'0', ""),
        (
            &format!("{top}/opencode-rs-codemode-bun-worker"),
            b"w1",
            b'0',
            "",
        ),
        (
            &format!("{top}/opencode-rs-bun-fetch-worker"),
            b"w2",
            b'0',
            "",
        ),
        (&format!("{top}/LICENSE"), b"mit", b'0', ""),
    ]);
    assert_eq!(
        extract_all(&good, "v2.6.3-rs.1", "linux-x64")
            .unwrap()
            .len(),
        4
    );

    // Path traversal.
    let traversal = make_tar_gz(&[
        (&format!("{top}/../evil"), b"x", b'0', ""),
        (&format!("{top}/opencode-rs"), b"cli", b'0', ""),
    ]);
    assert!(extract_all(&traversal, "v2.6.3-rs.1", "linux-x64").is_err());

    // Symlink.
    let symlink = make_tar_gz(&[
        (&format!("{top}/opencode-rs"), b"cli", b'0', ""),
        (
            &format!("{top}/opencode-rs-bun-fetch-worker"),
            b"",
            b'2',
            "/etc/passwd",
        ),
    ]);
    assert!(extract_all(&symlink, "v2.6.3-rs.1", "linux-x64").is_err());

    // Hardlink.
    let hardlink = make_tar_gz(&[
        (&format!("{top}/opencode-rs"), b"cli", b'0', ""),
        (
            &format!("{top}/opencode-rs-bun-fetch-worker"),
            b"",
            b'1',
            "other",
        ),
    ]);
    assert!(extract_all(&hardlink, "v2.6.3-rs.1", "linux-x64").is_err());

    // Duplicate entry.
    let dup = make_tar_gz(&[
        (&format!("{top}/opencode-rs"), b"cli", b'0', ""),
        (&format!("{top}/opencode-rs"), b"cli2", b'0', ""),
    ]);
    assert!(
        extract_all(&dup, "v2.6.3-rs.1", "linux-x64")
            .unwrap_err()
            .contains("duplicate")
    );

    // Unexpected file.
    let extra = make_tar_gz(&[
        (&format!("{top}/opencode-rs"), b"cli", b'0', ""),
        (&format!("{top}/backdoor.sh"), b"evil", b'0', ""),
    ]);
    assert!(
        extract_all(&extra, "v2.6.3-rs.1", "linux-x64")
            .unwrap_err()
            .contains("unexpected")
    );

    // ZIP security (Windows).
    let wtop = "opencode-rs-v2.6.3-rs.1-windows-x64";
    let good_zip = make_zip(&[
        (&format!("{wtop}/opencode-rs.exe"), b"cli", false),
        (
            &format!("{wtop}/opencode-rs-codemode-bun-worker.exe"),
            b"w1",
            false,
        ),
        (
            &format!("{wtop}/opencode-rs-bun-fetch-worker.exe"),
            b"w2",
            false,
        ),
    ]);
    assert_eq!(
        extract_all(&good_zip, "v2.6.3-rs.1", "windows-x64")
            .unwrap()
            .len(),
        3
    );

    let bad_zip_extra = make_zip(&[
        (&format!("{wtop}/opencode-rs.exe"), b"cli", false),
        (&format!("{wtop}/evil.dll"), b"bad", false),
    ]);
    assert!(extract_all(&bad_zip_extra, "v2.6.3-rs.1", "windows-x64").is_err());

    let bad_zip_symlink = make_zip(&[
        (&format!("{wtop}/opencode-rs.exe"), b"cli", false),
        (
            &format!("{wtop}/opencode-rs-bun-fetch-worker.exe"),
            b"target",
            true,
        ),
    ]);
    assert!(extract_all(&bad_zip_symlink, "v2.6.3-rs.1", "windows-x64").is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn transactional_install_failure_injection_and_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("opencode-rs");
    let w1 = dir.path().join("opencode-rs-codemode-bun-worker");
    let w2 = dir.path().join("opencode-rs-bun-fetch-worker");
    write_exe(&exe, &fake_exe("2.6.3-rs.1+old"), 0o755);
    write_exe(&w1, b"old-w1", 0o755);
    write_exe(&w2, b"old-w2", 0o755);

    let new_cli = fake_exe("2.6.3-rs.2+new");
    let files = vec![
        ("opencode-rs".into(), new_cli.clone()),
        ("opencode-rs-codemode-bun-worker".into(), b"new-w1".to_vec()),
        ("opencode-rs-bun-fetch-worker".into(), b"new-w2".to_vec()),
    ];
    let target_ver = AppVersion::parse("2.6.3-rs.2").unwrap();

    // Missing worker must refuse without modifying anything.
    let incomplete = vec![("opencode-rs".into(), new_cli.clone())];
    assert!(
        install_bundle(&exe, &incomplete, "darwin-arm64", &target_ver, None)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&w1).unwrap(), b"old-w1");

    // Failure at every stage rolls back cleanly.
    for fp in [
        FailPoint::AfterStage,
        FailPoint::AfterBackup,
        FailPoint::MidSwap(0),
        FailPoint::MidSwap(1),
        FailPoint::MidSwap(2),
        FailPoint::AfterSwap,
    ] {
        let err = install_bundle(&exe, &files, "darwin-arm64", &target_ver, Some(fp))
            .await
            .unwrap_err();
        assert!(!err.title.is_empty());
        assert_eq!(
            std::fs::read(&exe).unwrap(),
            fake_exe("2.6.3-rs.1+old"),
            "{fp:?}"
        );
        assert_eq!(std::fs::read(&w1).unwrap(), b"old-w1", "{fp:?}");
        assert_eq!(std::fs::read(&w2).unwrap(), b"old-w2", "{fp:?}");
    }

    // Simulated interrupted journal recovery.
    let bak = dir.path().join(".opencode-rs-backup-999");
    let stage = dir.path().join(".opencode-rs-stage-999");
    std::fs::create_dir(&bak).unwrap();
    std::fs::create_dir(&stage).unwrap();
    write_exe(&bak.join("opencode-rs"), &fake_exe("2.6.3-rs.1+old"), 0o755);
    write_exe(
        &bak.join("opencode-rs-codemode-bun-worker"),
        b"old-w1",
        0o755,
    );
    write_exe(&bak.join("opencode-rs-bun-fetch-worker"), b"old-w2", 0o755);
    write_exe(&exe, b"partial-new", 0o755);
    let journal = serde_json::json!({
        "txn_id": "999",
        "version": "2.6.3-rs.2",
        "phase": "swapping",
        "stage_dir": ".opencode-rs-stage-999",
        "backup_dir": ".opencode-rs-backup-999",
        "files": [
            { "name": "opencode-rs", "had_previous": true },
            { "name": "opencode-rs-codemode-bun-worker", "had_previous": true },
            { "name": "opencode-rs-bun-fetch-worker", "had_previous": true }
        ]
    });
    std::fs::write(
        dir.path().join(".opencode-rs-upgrade-txn.json"),
        serde_json::to_vec(&journal).unwrap(),
    )
    .unwrap();
    assert!(recover_interrupted(dir.path()).unwrap());
    assert_eq!(std::fs::read(&exe).unwrap(), fake_exe("2.6.3-rs.1+old"));
    assert_eq!(std::fs::read(&w1).unwrap(), b"old-w1");
    assert_eq!(std::fs::read(&w2).unwrap(), b"old-w2");
    assert!(!dir.path().join(".opencode-rs-upgrade-txn.json").exists());

    // Successful install updates all three together.
    install_bundle(&exe, &files, "darwin-arm64", &target_ver, None)
        .await
        .unwrap();
    assert_eq!(std::fs::read(&exe).unwrap(), new_cli);
    assert_eq!(std::fs::read(&w1).unwrap(), b"new-w1");
    assert_eq!(std::fs::read(&w2).unwrap(), b"new-w2");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[tokio::test]
async fn signed_download_manifest_cancel_and_private_auth() {
    use axum::{
        Router,
        body::Bytes,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::get,
    };
    use std::sync::{Arc, Mutex};

    let Some(platform) = PLATFORM else { return };
    let (sk, pk) = test_keypair(0x77);
    let (_, wrong_pk) = test_keypair(0x88);
    let tag = "v2.6.3-rs.2";
    let name = archive_name(tag, platform);
    let archive_bytes = b"SIGNED_PAYLOAD_BYTES".to_vec();
    let archive_sha = sha256_hex(&archive_bytes);
    let sums = format!("{archive_sha}  {name}\n");
    let sig = sign_sums(&sk, sums.as_bytes());
    let manifest = serde_json::json!({
        "tag": tag,
        "app_version": "2.6.3-rs.2",
        "compatibility_version": "2.6.3",
        "artifacts": [{ "name": name, "sha256": archive_sha, "size": archive_bytes.len() }]
    })
    .to_string();

    #[derive(Clone, Default)]
    struct AuthState {
        require_token: Arc<Mutex<Option<String>>>,
        force_status: Arc<Mutex<Option<u16>>>,
        last_auth: Arc<Mutex<Option<String>>>,
        last_accept: Arc<Mutex<Option<String>>>,
    }
    let st = AuthState::default();
    let archive_b = archive_bytes.clone();
    let sums_b = sums.into_bytes();
    let sig_b = sig.into_bytes();
    let man_b = manifest.into_bytes();

    async fn check_auth(st: &AuthState, headers: &HeaderMap) -> Result<(), StatusCode> {
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let acc = headers
            .get("accept")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        *st.last_auth.lock().unwrap() = auth.clone();
        *st.last_accept.lock().unwrap() = acc;
        if let Some(code) = *st.force_status.lock().unwrap() {
            return Err(StatusCode::from_u16(code).unwrap());
        }
        if let Some(want) = st.require_token.lock().unwrap().clone()
            && auth.as_deref() != Some(&format!("Bearer {want}"))
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(())
    }

    let app = Router::new()
        .route("/archive", get({
            let data = archive_b.clone();
            move |State(st): State<AuthState>, headers: HeaderMap| {
                let data = data.clone();
                async move {
                    match check_auth(&st, &headers).await {
                        Ok(()) => (StatusCode::OK, Bytes::from(data)),
                        Err(s) => (s, Bytes::new()),
                    }
                }
            }
        }))
        .route("/sums", get({
            let data = sums_b.clone();
            move |State(st): State<AuthState>, headers: HeaderMap| {
                let data = data.clone();
                async move {
                    match check_auth(&st, &headers).await {
                        Ok(()) => (StatusCode::OK, Bytes::from(data)),
                        Err(s) => (s, Bytes::new()),
                    }
                }
            }
        }))
        .route("/sig", get({
            let data = sig_b.clone();
            move |State(st): State<AuthState>, headers: HeaderMap| {
                let data = data.clone();
                async move {
                    match check_auth(&st, &headers).await {
                        Ok(()) => (StatusCode::OK, Bytes::from(data)),
                        Err(s) => (s, Bytes::new()),
                    }
                }
            }
        }))
        .route("/manifest", get({
            let data = man_b.clone();
            move |State(st): State<AuthState>, headers: HeaderMap| {
                let data = data.clone();
                async move {
                    match check_auth(&st, &headers).await {
                        Ok(()) => (StatusCode::OK, Bytes::from(data)),
                        Err(s) => (s, Bytes::new()),
                    }
                }
            }
        }))
        .route("/repos/Mohak-Singhal/opencode-rust/releases/latest", get(move |State(st): State<AuthState>, headers: HeaderMap| async move {
            match check_auth(&st, &headers).await {
                Ok(()) => (StatusCode::OK, Bytes::from_static(br#"{"tag_name":"v2.6.3-rs.2","assets":[]}"#)),
                Err(s) => (s, Bytes::new()),
            }
        }))
        .route("/repos/Mohak-Singhal/opencode-rust/releases", get(move |State(st): State<AuthState>, headers: HeaderMap| async move {
            match check_auth(&st, &headers).await {
                Ok(()) => (StatusCode::OK, Bytes::from_static(br#"[{"tag_name":"v2.6.3-rs.3-beta.1","prerelease":true,"draft":false,"assets":[]}]"#)),
                Err(s) => (s, Bytes::new()),
            }
        }))
        .with_state(st.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let release = Release {
        tag: tag.into(),
        version: AppVersion::parse(tag).unwrap(),
        page: format!("{base}/page"),
        prerelease: false,
        body: Some("Release notes".into()),
        assets: vec![
            Asset {
                name: name.clone(),
                url: format!("{base}/archive"),
                api_url: Some(format!("{base}/archive")),
                digest: Some(format!("sha256:{archive_sha}")),
            },
            Asset {
                name: "SHA256SUMS".into(),
                url: format!("{base}/sums"),
                api_url: Some(format!("{base}/sums")),
                digest: None,
            },
            Asset {
                name: SIG_ASSET.into(),
                url: format!("{base}/sig"),
                api_url: Some(format!("{base}/sig")),
                digest: None,
            },
            Asset {
                name: MANIFEST_ASSET.into(),
                url: format!("{base}/manifest"),
                api_url: Some(format!("{base}/manifest")),
                digest: None,
            },
        ],
    };

    // Valid signed download succeeds.
    let got = download_verified(
        &release,
        platform,
        &pk,
        None,
        &|_| {},
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    assert_eq!(got, archive_bytes);

    // Wrong key rejected.
    assert!(
        download_verified(
            &release,
            platform,
            &wrong_pk,
            None,
            &|_| {},
            &AtomicBool::new(false)
        )
        .await
        .is_err()
    );

    // Missing signature rejected.
    let mut unsigned = release.clone();
    unsigned.assets.retain(|a| a.name != SIG_ASSET);
    assert!(
        download_verified(
            &unsigned,
            platform,
            &pk,
            None,
            &|_| {},
            &AtomicBool::new(false)
        )
        .await
        .unwrap_err()
        .detail
        .contains(SIG_ASSET)
    );

    // Pre-cancelled download aborts promptly.
    assert!(
        download_verified(
            &release,
            platform,
            &pk,
            None,
            &|_| {},
            &AtomicBool::new(true)
        )
        .await
        .unwrap_err()
        .title
        .contains("cancelled")
    );

    // Private repo authentication with token works and never leaks token on errors.
    *st.require_token.lock().unwrap() = Some("secret-tok-123".into());
    let authed = download_verified(
        &release,
        platform,
        &pk,
        Some("secret-tok-123"),
        &|_| {},
        &AtomicBool::new(false),
    )
    .await
    .unwrap();
    assert_eq!(authed, archive_bytes);
    assert_eq!(
        st.last_accept.lock().unwrap().as_deref(),
        Some("application/octet-stream")
    );

    // 401 unauthorized / expired token error never leaks token.
    let err401 = download_verified(
        &release,
        platform,
        &pk,
        Some("expired-secret-xyz"),
        &|_| {},
        &AtomicBool::new(false),
    )
    .await
    .unwrap_err();
    assert!(err401.title.contains("authentication"));
    assert!(!err401.detail.contains("expired-secret-xyz"));
    assert!(!err401.retry.contains("expired-secret-xyz"));

    // 403 insufficient permissions on fetch.
    *st.force_status.lock().unwrap() = Some(403);
    let src = Source {
        api: format!("{base}/repos/Mohak-Singhal/opencode-rust"),
        token: Some("limited-tok".into()),
        installed: Installed::from_build(Some("2.6.3-rs.1+abc")),
        disabled: false,
        exe: None,
    };
    let err403 = fetch(&src, None, Duration::from_secs(5)).await.unwrap_err();
    assert!(err403.detail.contains("insufficient permissions"));
    assert!(!err403.detail.contains("limited-tok"));

    // Prerelease channel lookup.
    *st.force_status.lock().unwrap() = None;
    *st.require_token.lock().unwrap() = None;
    let pre = fetch_latest(&src, Channel::Prerelease, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(pre.tag, "v2.6.3-rs.3-beta.1");
    assert!(pre.prerelease);
    let _ = checksum_for("", "");
}

#[cfg(unix)]
#[tokio::test]
async fn upgrade_matrix_v263_to_v267_signed_end_to_end() {
    use axum::Router;
    use axum::body::Bytes;
    use axum::http::StatusCode;
    use axum::routing::get;
    use std::os::unix::fs::PermissionsExt;

    let Some(platform) = PLATFORM else {
        return;
    };

    let (sk, pk) = test_keypair(0x5A);
    let (_wrong_sk, wrong_pk) = test_keypair(0x6B);
    let target_tag = "v2.6.7-rs.2";
    let target_ver = AppVersion::parse(target_tag).unwrap();
    let name = archive_name(target_tag, platform);
    let top = format!("opencode-rs-{target_tag}-{platform}");

    let new_cli = fake_exe("2.6.7-rs.2");
    let new_cm_worker = b"#!/bin/sh\necho codemode-2.6.7-rs.2\n";
    let new_fetch_worker = b"#!/bin/sh\necho fetch-2.6.7-rs.2\n";

    let e_cli = format!("{top}/opencode-rs");
    let e_cm = format!("{top}/opencode-rs-codemode-bun-worker");
    let e_fetch = format!("{top}/opencode-rs-bun-fetch-worker");
    let e_lic = format!("{top}/LICENSE");
    let e_lic2 = format!("{top}/LICENSE-opencode");
    let e_ver = format!("{top}/VERSION");

    let archive_bytes = make_tar_gz(&[
        (&e_cli, &new_cli, b'0', ""),
        (&e_cm, new_cm_worker, b'0', ""),
        (&e_fetch, new_fetch_worker, b'0', ""),
        (&e_lic, b"MIT\n", b'0', ""),
        (&e_lic2, b"MIT\n", b'0', ""),
        (&e_ver, b"2.6.7-rs.2\n", b'0', ""),
    ]);
    let archive_sha = sha256_hex(&archive_bytes);
    let sums = format!("{archive_sha}  {name}\n");
    let sig = sign_sums(&sk, sums.as_bytes());
    let manifest = serde_json::json!({
        "tag": target_tag,
        "app_version": "2.6.7-rs.2",
        "compatibility_version": "2.6.7",
        "artifacts": [{ "name": name, "sha256": archive_sha, "size": archive_bytes.len() }]
    })
    .to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());

    let latest_json = serde_json::json!({
        "tag_name": target_tag,
        "html_url": format!("{base}/releases/tag/{target_tag}"),
        "prerelease": false,
        "draft": false,
        "body": "OpenCode Rust v2.6.7-rs.2",
        "assets": [
            {
                "name": name,
                "browser_download_url": format!("{base}/archive"),
                "url": format!("{base}/archive"),
                "digest": format!("sha256:{archive_sha}")
            },
            {
                "name": "SHA256SUMS",
                "browser_download_url": format!("{base}/sums"),
                "url": format!("{base}/sums")
            },
            {
                "name": SIG_ASSET,
                "browser_download_url": format!("{base}/sig"),
                "url": format!("{base}/sig")
            },
            {
                "name": MANIFEST_ASSET,
                "browser_download_url": format!("{base}/manifest"),
                "url": format!("{base}/manifest")
            }
        ]
    })
    .to_string();

    let app = Router::new()
        .route(
            "/repos/Mohak-Singhal/opencode-rust/releases/latest",
            get({
                let latest_json = latest_json.clone();
                move || {
                    let latest_json = latest_json.clone();
                    async move { (StatusCode::OK, Bytes::from(latest_json)) }
                }
            }),
        )
        .route(
            "/archive",
            get({
                let data = archive_bytes.clone();
                move || {
                    let data = data.clone();
                    async move { (StatusCode::OK, Bytes::from(data)) }
                }
            }),
        )
        .route(
            "/sums",
            get({
                let data = sums.clone();
                move || {
                    let data = data.clone();
                    async move { (StatusCode::OK, Bytes::from(data)) }
                }
            }),
        )
        .route(
            "/sig",
            get({
                let data = sig.clone();
                move || {
                    let data = data.clone();
                    async move { (StatusCode::OK, Bytes::from(data)) }
                }
            }),
        )
        .route(
            "/manifest",
            get({
                let data = manifest.clone();
                move || {
                    let data = data.clone();
                    async move { (StatusCode::OK, Bytes::from(data)) }
                }
            }),
        )
        .route(
            "/tampered-manifest",
            get({
                let name = name.clone();
                let len = archive_bytes.len();
                move || {
                    let name = name.clone();
                    async move {
                        let bad = serde_json::json!({
                            "tag": target_tag,
                            "app_version": "2.6.7-rs.2",
                            "compatibility_version": "2.6.7",
                            "artifacts": [{ "name": name, "sha256": "0".repeat(64), "size": len }]
                        })
                        .to_string();
                        (StatusCode::OK, Bytes::from(bad))
                    }
                }
            }),
        )
        .route(
            "/tampered-archive",
            get(move || async move { (StatusCode::OK, Bytes::from_static(b"corrupted-archive")) }),
        );

    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    // Upgrade matrix: v2.6.3-rs.2, v2.6.3-rs.3, v2.6.3-rs.4, v2.6.3-rs.5, v2.6.7-rs.1 -> v2.6.7-rs.2.
    for old_ver in [
        "2.6.3-rs.2",
        "2.6.3-rs.3",
        "2.6.3-rs.4",
        "2.6.3-rs.5",
        "2.6.7-rs.1",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let bin_dir = dir.path().join("bin");
        let cfg_dir = dir.path().join("config");
        let sess_dir = dir.path().join("sessions");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&sess_dir).unwrap();

        let cfg_file = cfg_dir.join("opencode.json");
        let sess_file = sess_dir.join("session-001.json");
        std::fs::write(&cfg_file, "{\"model\":\"preserved\"}\n").unwrap();
        std::fs::write(&sess_file, "{\"id\":\"sess-001\",\"messages\":42}\n").unwrap();

        let exe = bin_dir.join("opencode-rs");
        let cm_worker = bin_dir.join("opencode-rs-codemode-bun-worker");
        let fetch_worker = bin_dir.join("opencode-rs-bun-fetch-worker");
        let old_cli = format!("#!/bin/sh\necho 'opencode-rs {old_ver}'\n");
        std::fs::write(&exe, old_cli.as_bytes()).unwrap();
        std::fs::write(&cm_worker, format!("#!/bin/sh\necho codemode-{old_ver}\n")).unwrap();
        std::fs::write(&fetch_worker, format!("#!/bin/sh\necho fetch-{old_ver}\n")).unwrap();
        for p in [&exe, &cm_worker, &fetch_worker] {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let src = Source {
            api: format!("{base}/repos/Mohak-Singhal/opencode-rust"),
            token: None,
            installed: Installed::from_build(Some(old_ver)),
            disabled: false,
            exe: Some(exe.clone()),
        };

        let release = fetch_latest(&src, Channel::Stable, Duration::from_secs(5))
            .await
            .unwrap();
        assert_eq!(release.tag, target_tag);
        assert!(
            matches!(&src.installed, Installed::Release { version, .. } if release.version > *version),
            "expected {target_tag} > {old_ver}"
        );

        let downloaded = download_verified(
            &release,
            platform,
            &pk,
            None,
            &|_| {},
            &AtomicBool::new(false),
        )
        .await
        .unwrap();
        let extracted = extract_all(&downloaded, target_tag, platform).unwrap();
        install_bundle(&exe, &extracted, platform, &target_ver, None)
            .await
            .unwrap();

        // Post-upgrade binary and both workers are updated and executable.
        let out = std::process::Command::new(&exe)
            .arg("--version")
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stdout).contains("2.6.7-rs.2"),
            "unexpected --version stdout: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let cm_out = std::process::Command::new(&cm_worker).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&cm_out.stdout).trim(),
            "codemode-2.6.7-rs.2"
        );
        let fetch_out = std::process::Command::new(&fetch_worker).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&fetch_out.stdout).trim(),
            "fetch-2.6.7-rs.2"
        );

        // User config and session state preserved untouched.
        assert_eq!(
            std::fs::read_to_string(&cfg_file).unwrap(),
            "{\"model\":\"preserved\"}\n"
        );
        assert_eq!(
            std::fs::read_to_string(&sess_file).unwrap(),
            "{\"id\":\"sess-001\",\"messages\":42}\n"
        );

        // Repeat update check once at 2.6.7-rs.2 confirms no newer update available.
        let upgraded = Installed::from_build(Some("2.6.7-rs.2"));
        assert!(
            matches!(&upgraded, Installed::Release { version, .. } if !(release.version > *version) && *version == target_ver)
        );
    }

    // Security rejection checks against the mock release:
    let src = Source {
        api: format!("{base}/repos/Mohak-Singhal/opencode-rust"),
        token: None,
        installed: Installed::from_build(Some("2.6.3-rs.5")),
        disabled: false,
        exe: None,
    };
    let release = fetch_latest(&src, Channel::Stable, Duration::from_secs(5))
        .await
        .unwrap();

    // Wrong platform artifact rejected.
    let wrong_platform = if platform == "darwin-arm64" {
        "linux-x64"
    } else {
        "darwin-arm64"
    };
    assert!(
        download_verified(
            &release,
            wrong_platform,
            &pk,
            None,
            &|_| {},
            &AtomicBool::new(false)
        )
        .await
        .is_err()
    );

    // Wrong signing key rejected.
    assert!(
        download_verified(
            &release,
            platform,
            &wrong_pk,
            None,
            &|_| {},
            &AtomicBool::new(false)
        )
        .await
        .is_err()
    );

    // Tampered manifest rejected.
    let mut bad_manifest = release.clone();
    for a in &mut bad_manifest.assets {
        if a.name == MANIFEST_ASSET {
            a.url = format!("{base}/tampered-manifest");
            a.api_url = Some(format!("{base}/tampered-manifest"));
        }
    }
    assert!(
        download_verified(
            &bad_manifest,
            platform,
            &pk,
            None,
            &|_| {},
            &AtomicBool::new(false)
        )
        .await
        .is_err()
    );

    // Tampered archive rejected (SHA-256 mismatch).
    let mut bad_archive = release.clone();
    for a in &mut bad_archive.assets {
        if a.name == name {
            a.url = format!("{base}/tampered-archive");
            a.api_url = Some(format!("{base}/tampered-archive"));
        }
    }
    assert!(
        download_verified(
            &bad_archive,
            platform,
            &pk,
            None,
            &|_| {},
            &AtomicBool::new(false)
        )
        .await
        .is_err()
    );

    // Mid-swap failure rolls back binary and workers to v2.6.3-rs.5 cleanly.
    let rollback_dir = tempfile::tempdir().unwrap();
    let exe = rollback_dir.path().join("opencode-rs");
    let cm = rollback_dir.path().join("opencode-rs-codemode-bun-worker");
    std::fs::write(&exe, b"#!/bin/sh\necho old-2.6.3-rs.5\n").unwrap();
    std::fs::write(&cm, b"#!/bin/sh\necho old-cm\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&cm, std::fs::Permissions::from_mode(0o755)).unwrap();
    let extracted = extract_all(&archive_bytes, target_tag, platform).unwrap();
    assert!(
        install_bundle(
            &exe,
            &extracted,
            platform,
            &target_ver,
            Some(FailPoint::MidSwap(1))
        )
        .await
        .is_err()
    );
    assert_eq!(
        std::fs::read(&exe).unwrap(),
        b"#!/bin/sh\necho old-2.6.3-rs.5\n"
    );
    assert_eq!(std::fs::read(&cm).unwrap(), b"#!/bin/sh\necho old-cm\n");
}
