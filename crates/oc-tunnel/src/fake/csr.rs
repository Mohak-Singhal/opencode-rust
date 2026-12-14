//! Minimal DER reading of a certificate signing request.

use base64::Engine;

/// (tag, whole element, contents, rest)
type Element<'a> = (u8, &'a [u8], &'a [u8], &'a [u8]);

fn der_element(data: &[u8]) -> Option<Element<'_>> {
    let tag = *data.first()?;
    let first = *data.get(1)? as usize;
    let (len, header) = if first < 0x80 {
        (first, 2)
    } else {
        let n = first & 0x7f;
        let mut len = 0usize;
        for i in 0..n {
            len = (len << 8) | *data.get(2 + i)? as usize;
        }
        (len, 2 + n)
    };
    let end = header.checked_add(len)?;
    if data.len() < end {
        return None;
    }
    Some((tag, &data[..end], &data[header..end], &data[end..]))
}

fn der_children(mut data: &[u8]) -> Vec<(u8, &[u8], &[u8])> {
    let mut out = Vec::new();
    while let Some((tag, whole, contents, rest)) = der_element(data) {
        out.push((tag, whole, contents));
        data = rest;
    }
    out
}

/// What the fake checks in a request: the subject CN, SANs, the EC point and whether the signature verifies.
#[derive(Debug, Clone, PartialEq)]
pub struct CsrInfo {
    pub common_name: String,
    pub dns_names: Vec<String>,
    pub point: Vec<u8>,
    pub signature_valid: bool,
    pub der: Vec<u8>,
}

pub fn parse_csr(pem: &str) -> Option<CsrInfo> {
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .ok()?;
    let (_, _, outer, _) = der_element(&der)?;
    let parts = der_children(outer);
    let (_, info_whole, info) = *parts.first()?;
    let (_, _, signature_bits) = *parts.get(2)?;
    let fields = der_children(info);
    let subject = fields.get(1)?.2;
    let mut common_name = String::new();
    for (_, _, rdn) in der_children(subject) {
        for (_, _, attr) in der_children(rdn) {
            let kv = der_children(attr);
            if kv.len() == 2 && kv[0].2 == [0x55, 0x04, 0x03] {
                common_name = String::from_utf8_lossy(kv[1].2).into_owned();
            }
        }
    }
    let spki = der_children(fields.get(2)?.2);
    let point = spki.get(1)?.2.get(1..)?.to_vec();
    let mut dns_names = Vec::new();
    if let Some((0xa0, _, attributes)) = fields.get(3).copied() {
        for (_, _, attribute) in der_children(attributes) {
            let kv = der_children(attribute);
            for (_, _, extensions) in kv.get(1).map(|v| der_children(v.2)).unwrap_or_default() {
                for (_, _, extension) in der_children(extensions) {
                    let e = der_children(extension);
                    if e.len() >= 2 && e[0].2 == [0x55, 0x1d, 0x11] {
                        let names = der_children(e[e.len() - 1].2);
                        for (_, _, seq) in names {
                            for (tag, _, name) in der_children(seq) {
                                if tag == 0x82 {
                                    dns_names.push(String::from_utf8_lossy(name).into_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let signature = signature_bits.get(1..)?;
    let key =
        ring::signature::UnparsedPublicKey::new(&ring::signature::ECDSA_P256_SHA256_ASN1, &point);
    let signature_valid = key.verify(info_whole, signature).is_ok();
    Some(CsrInfo {
        common_name,
        dns_names,
        point,
        signature_valid,
        der,
    })
}
