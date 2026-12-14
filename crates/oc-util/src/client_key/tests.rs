//! Unit tests for client key loading: the PKCS#12 KDF, PEM parsing, encrypted PKCS#8 and legacy OpenSSL keys, and certificate chains.

use super::*;

#[test]
fn pkcs12_kdf_matches_the_rfc_vectors() {
    // OpenSSL's PKCS#12 KDF test vector (password "smeg", salt 0A58CF64530D823F, 1 iteration, id 1, 24 bytes).
    let key = pkcs12_kdf(
        &bmp_password("smeg"),
        &hex::decode("0A58CF64530D823F").unwrap(),
        1,
        1,
        24,
    );
    assert_eq!(
        hex::encode_upper(key),
        "8AAAE6297B6CB04642AB5B077851284EB7128F1A2A7FBCA3"
    );
    let iv = pkcs12_kdf(
        &bmp_password("smeg"),
        &hex::decode("0A58CF64530D823F").unwrap(),
        2,
        1,
        8,
    );
    assert_eq!(hex::encode_upper(iv), "79993DFE048D3B76");
}

#[test]
fn blocks_and_headers() {
    let text = "junk\n-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: AES-128-CBC,00\n\nAQID\n-----END RSA PRIVATE KEY-----\n";
    let parsed = blocks(text);
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].label, "RSA PRIVATE KEY");
    assert_eq!(parsed[0].headers.len(), 2);
    assert_eq!(parsed[0].der, vec![1, 2, 3]);
    assert!(certificates("garbage").is_err());
    assert!(private_key("garbage", None).is_err());
}

fn pem(label: &str, headers: &[(&str, &str)], der: &[u8]) -> String {
    let mut out = format!("-----BEGIN {label}-----\n");
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\n"));
    }
    if !headers.is_empty() {
        out.push('\n');
    }
    let text = base64::engine::general_purpose::STANDARD.encode(der);
    for chunk in text.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn cbc_encrypt<C>(key: &[u8], iv: &[u8], data: &[u8]) -> Vec<u8>
where
    C: cipher::BlockEncryptMut + cipher::BlockCipher + cipher::KeyInit,
{
    use cipher::{BlockEncryptMut, KeyIvInit};
    cbc::Encryptor::<C>::new_from_slices(key, iv)
        .unwrap()
        .encrypt_padded_vec_mut::<cipher::block_padding::Pkcs7>(data)
}

fn der_element(tag: u8, contents: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    if contents.len() < 0x80 {
        out.push(contents.len() as u8);
    } else {
        let len = (contents.len() as u32).to_be_bytes();
        let skip = len.iter().position(|b| *b != 0).unwrap();
        out.push(0x80 | (4 - skip) as u8);
        out.extend_from_slice(&len[skip..]);
    }
    out.extend_from_slice(contents);
    out
}

fn key_der() -> Vec<u8> {
    rcgen::KeyPair::generate().unwrap().serialize_der()
}

fn pkcs8_of(key: PrivateKeyDer<'static>) -> Vec<u8> {
    match key {
        PrivateKeyDer::Pkcs8(k) => k.secret_pkcs8_der().to_vec(),
        other => panic!("not PKCS#8: {other:?}"),
    }
}

#[test]
fn plain_and_pbes2_encrypted_pkcs8() {
    use pkcs8::der::Decode;
    let der = key_der();
    assert_eq!(
        pkcs8_of(private_key(&pem("PRIVATE KEY", &[], &der), None).unwrap()),
        der
    );
    // A passphrase for an unencrypted key is ignored.
    assert_eq!(
        pkcs8_of(private_key(&pem("PRIVATE KEY", &[], &der), Some("x")).unwrap()),
        der
    );

    let info = pkcs8::PrivateKeyInfo::from_der(&der).unwrap();
    let params =
        pkcs8::pkcs5::pbes2::Parameters::pbkdf2_sha256_aes256cbc(2048, &[7; 16], &[9; 16]).unwrap();
    let encrypted = info.encrypt_with_params(params, "secret").unwrap();
    let text = pem("ENCRYPTED PRIVATE KEY", &[], encrypted.as_bytes());
    assert_eq!(pkcs8_of(private_key(&text, Some("secret")).unwrap()), der);
    assert!(private_key(&text, Some("wrong")).is_err());
    assert!(private_key(&text, None).is_err());

    // BoringSSL refuses scrypt.
    let params = pkcs8::pkcs5::pbes2::Parameters::scrypt_aes256cbc(
        pkcs8::pkcs5::scrypt::Params::new(4, 8, 1, 32).unwrap(),
        &[7; 16],
        &[9; 16],
    )
    .unwrap();
    let encrypted = info.encrypt_with_params(params, "secret").unwrap();
    assert!(
        private_key(
            &pem("ENCRYPTED PRIVATE KEY", &[], encrypted.as_bytes()),
            Some("secret")
        )
        .is_err()
    );
}

#[test]
fn pkcs12_3des_encrypted_pkcs8() {
    let der = key_der();
    let salt = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let password = bmp_password("secret");
    for (three, oid) in [(true, PBE_SHA1_3DES), (false, PBE_SHA1_2DES)] {
        let key = pkcs12_kdf(&password, &salt, 1, 2048, if three { 24 } else { 16 });
        let iv = pkcs12_kdf(&password, &salt, 2, 2048, 8);
        let data = if three {
            cbc_encrypt::<des::TdesEde3>(&key, &iv, &der)
        } else {
            cbc_encrypt::<des::TdesEde2>(&key, &iv, &der)
        };
        let params = der_element(
            0x30,
            &[der_element(0x04, &salt), der_element(0x02, &[0x08, 0x00])].concat(),
        );
        let algorithm = der_element(0x30, &[der_element(0x06, &oid), params].concat());
        let info = der_element(0x30, &[algorithm, der_element(0x04, &data)].concat());
        let text = pem("ENCRYPTED PRIVATE KEY", &[], &info);
        assert_eq!(pkcs8_of(private_key(&text, Some("secret")).unwrap()), der);
        assert!(private_key(&text, Some("nope")).is_err());
    }
}

#[test]
fn legacy_openssl_encryption() {
    let der = key_der();
    let iv = [0x11u8; 16];
    let hex_iv = hex::encode_upper(iv);
    let cases: [(&str, Vec<u8>); 3] = [
        (
            "AES-256-CBC",
            cbc_encrypt::<aes::Aes256>(&bytes_to_key(b"secret", &iv[..8], 32), &iv, &der),
        ),
        (
            "AES-128-CBC",
            cbc_encrypt::<aes::Aes128>(&bytes_to_key(b"secret", &iv[..8], 16), &iv, &der),
        ),
        (
            "DES-EDE3-CBC",
            cbc_encrypt::<des::TdesEde3>(&bytes_to_key(b"secret", &iv[..8], 24), &iv[..8], &der),
        ),
    ];
    for (name, data) in cases {
        let dek = if name.starts_with("DES") {
            format!("{name},{}", &hex_iv[..16])
        } else {
            format!("{name},{hex_iv}")
        };
        let text = pem(
            "EC PRIVATE KEY",
            &[("Proc-Type", "4,ENCRYPTED"), ("DEK-Info", &dek)],
            &data,
        );
        match private_key(&text, Some("secret")).unwrap() {
            PrivateKeyDer::Sec1(k) => assert_eq!(k.secret_sec1_der(), &der[..], "{name}"),
            other => panic!("{other:?}"),
        }
        assert!(private_key(&text, None).is_err());
    }
}

#[test]
fn certificate_chains() {
    let key = rcgen::KeyPair::generate().unwrap();
    let cert = rcgen::CertificateParams::new(vec!["client".to_string()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    let chain = certificates(&format!("{}\n{}", cert.pem(), cert.pem())).unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].as_ref(), cert.der().as_ref());
}
