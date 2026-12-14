//! `core/test/pdf.test.ts` (v2.4.6). Fixtures were generated upstream with pypdf: `-owner` files have only an owner
//! password (permissions-only), `-user` files need "secret" to open. RC4-40 is revision 2, RC4-128 revision 3,
//! AES-128 revision 4 and AES-256 revisions 5 and 6.

use super::needs_password;

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/testdata/pdf/{name}.pdf", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|b| *b as char).collect()
}

fn from_latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| c as u32 as u8).collect()
}

#[test]
fn opens_without_a_password() {
    for name in [
        "plain",
        "owner-rc40",
        "owner-rc4",
        "owner-aes128",
        "owner-aes256-r5",
        "owner-aes256",
    ] {
        assert!(!needs_password(&fixture(name)), "{name}");
    }
}

#[test]
fn needs_a_password() {
    for name in [
        "user-rc40",
        "user-rc4",
        "user-aes128",
        "user-aes256-r5",
        "user-aes256",
    ] {
        assert!(needs_password(&fixture(name)), "{name}");
    }
}

/// Rewrites the hex `/O` and `/U` strings as literal strings with escapes, as other writers store them.
fn literal_hashes(name: &str) -> Vec<u8> {
    let re = regex::Regex::new(r"/([OU]) <([0-9a-f]+)>").unwrap();
    let text = latin1(&fixture(name));
    let rewritten = re.replace_all(&text, |caps: &regex::Captures| {
        let bytes: Vec<u8> = (0..caps[2].len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&caps[2][i..i + 2], 16).unwrap())
            .collect();
        let body: String = bytes
            .iter()
            .map(|&byte| match byte {
                0x28 | 0x29 | 0x5c => format!("\\{}", byte as char),
                0x20..0x7f => (byte as char).to_string(),
                _ => format!("\\{byte:03o}"),
            })
            .collect();
        format!("/{} ({body})", &caps[1])
    });
    from_latin1(&rewritten)
}

#[test]
fn reads_the_password_hashes_from_literal_strings() {
    assert!(!needs_password(&literal_hashes("owner-rc4")));
    assert!(needs_password(&literal_hashes("user-rc4")));
}

#[test]
fn needs_a_password_for_public_key_encryption() {
    let pdf = latin1(&fixture("owner-rc4")).replacen("/Standard", "/Adobe.PubSec", 1);
    assert!(needs_password(&from_latin1(&pdf)));
}

#[test]
fn leaves_a_pdf_whose_encryption_dictionary_it_cannot_find_to_the_provider() {
    let pdf =
        "%PDF-1.4\n1 0 obj<</Type/Catalog>>endobj\ntrailer<</Root 1 0 R/Encrypt 3 0 R>>\n%%EOF\n";
    assert!(!needs_password(pdf.as_bytes()));
}

// #69022
#[test]
fn ignores_non_array_id_entries_after_the_trailer() {
    let mut pdf = fixture("owner-aes128");
    pdf.extend_from_slice(b"\n99 0 obj\n<< /Type /StructElem /S /P /ID (elem-1) >>\nendobj\n");
    assert!(!needs_password(&pdf));
}
