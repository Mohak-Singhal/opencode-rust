//! Mobile notification key agreement and encrypted payloads (`core/src/push/crypto.ts`).

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey},
    agreement::{self, ECDH_P256},
    hkdf::{self, KeyType, Salt},
    rand::{SecureRandom, SystemRandom},
};

pub const CONTEXT: &str = "OpenCode mobile notifications v2";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agreement {
    pub server_key: String,
    pub secret: String,
}

/// Establish the v2 push secret for a canonical base64 uncompressed P-256 phone public key.
pub fn agree(phone_key: &str, id: &str) -> Option<Agreement> {
    let phone = STANDARD.decode(phone_key).ok()?;
    if STANDARD.encode(&phone) != phone_key || phone.len() != 65 || phone[0] != 4 {
        return None;
    }
    let rng = SystemRandom::new();
    let server = agreement::EphemeralPrivateKey::generate(&ECDH_P256, &rng).ok()?;
    let server_key = server.compute_public_key().ok()?;
    let secret = agreement::agree_ephemeral(
        server,
        &agreement::UnparsedPublicKey::new(&ECDH_P256, phone),
        |shared| derive(shared, id),
    )
    .ok()??;
    Some(Agreement {
        server_key: STANDARD.encode(server_key.as_ref()),
        secret: STANDARD.encode(secret),
    })
}

struct HkdfLen;
impl KeyType for HkdfLen {
    fn len(&self) -> usize {
        32
    }
}

fn derive(shared: &[u8], id: &str) -> Option<[u8; 32]> {
    let salt = Salt::new(hkdf::HKDF_SHA256, id.as_bytes());
    let prk = salt.extract(shared);
    let info = [CONTEXT.as_bytes()];
    let okm = prk.expand(&info, HkdfLen).ok()?;
    let mut secret = [0u8; 32];
    okm.fill(&mut secret).ok()?;
    Some(secret)
}

/// Seal UTF-8 JSON as canonical base64(nonce || ciphertext || GCM tag).
pub fn seal(secret: &str, id: &str, plaintext: &str) -> Option<String> {
    let mut nonce = [0u8; 12];
    SystemRandom::new().fill(&mut nonce).ok()?;
    seal_with_nonce(secret, id, plaintext, nonce)
}

fn seal_with_nonce(secret: &str, id: &str, plaintext: &str, nonce: [u8; 12]) -> Option<String> {
    let key = STANDARD.decode(secret).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).ok()?);
    let mut data = plaintext.as_bytes().to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(format!("{CONTEXT}:{id}")),
        &mut data,
    )
    .ok()?;
    let mut sealed = nonce.to_vec();
    sealed.extend(data);
    Some(STANDARD.encode(sealed))
}

/// Open a canonical `base64(nonce || ciphertext || GCM tag)` box sealed for `id`.
pub fn open(secret: &str, id: &str, boxed: &str) -> Option<String> {
    let key = STANDARD.decode(secret).ok()?;
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &key).ok()?);
    let mut bytes = STANDARD.decode(boxed).ok()?;
    if bytes.len() < 12 {
        return None;
    }
    let nonce: [u8; 12] = bytes.drain(..12).collect::<Vec<_>>().try_into().ok()?;
    let plain = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(format!("{CONTEXT}:{id}")),
            &mut bytes,
        )
        .ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_phone_keys_and_seals_with_the_device_bound_aad() {
        let public = STANDARD.encode([
            4, 0x6b, 0x17, 0xd1, 0xf2, 0xe1, 0x2c, 0x42, 0x47, 0xf8, 0xbc, 0xe6, 0xe5, 0x63, 0xa4,
            0x40, 0xf2, 0x77, 0x03, 0x7d, 0x81, 0x2d, 0xeb, 0x33, 0xa0, 0xf4, 0xa1, 0x39, 0x45,
            0xd8, 0x98, 0xc2, 0x96, 0x4f, 0xe3, 0x42, 0xe2, 0xfe, 0x1a, 0x7f, 0x9b, 0x8e, 0xe7,
            0xeb, 0x4a, 0x7c, 0x0f, 0x9e, 0x16, 0x2b, 0xce, 0x33, 0x57, 0x6b, 0x31, 0x5e, 0xce,
            0xcb, 0xb6, 0x40, 0x68, 0x37, 0xbf, 0x51, 0xf5,
        ]);
        let agreement =
            agree(&public, "00000000-0000-0000-0000-000000000001").expect("valid P-256 point");
        assert_eq!(STANDARD.decode(&agreement.server_key).unwrap().len(), 65);
        assert_eq!(STANDARD.decode(&agreement.secret).unwrap().len(), 32);
        let sealed = seal(&agreement.secret, "device-1", "{\"v\":1}").unwrap();
        let mut bytes = STANDARD.decode(sealed).unwrap();
        let nonce: [u8; 12] = bytes.drain(..12).collect::<Vec<_>>().try_into().unwrap();
        let key = LessSafeKey::new(
            UnboundKey::new(&AES_256_GCM, &STANDARD.decode(agreement.secret).unwrap()).unwrap(),
        );
        let clear = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from("OpenCode mobile notifications v2:device-1"),
                &mut bytes,
            )
            .unwrap();
        assert_eq!(clear, b"{\"v\":1}");
        assert!(agree(&STANDARD.encode([4u8; 65]), "id").is_none());
        assert!(agree("not canonical base64", "id").is_none());
    }

    #[test]
    fn matches_the_upstream_node_push_crypto_vector() {
        // Generated with OpenCode v2.4.2's packages/core/src/push/crypto.ts using fixed ECDH
        // private scalars 1 and 2, then fixed nonce 00..0b.
        let shared =
            hex::decode("7cf27b188d034f7e8a52380304b51ac3c08969e277f21b35a60b48fc47669978")
                .unwrap();
        let secret = derive(&shared, "device-fixture-1").unwrap();
        assert_eq!(
            STANDARD.encode(secret),
            "40p6SF3E9S0DizzJlMR5oG5cHi5xx+y80aVNkaboLGc="
        );
        // Fixed v2.4.2 fixture public keys: phone scalar 1, server scalar 2. The shared secret
        // above is the x-coordinate Node derives for those two keys.
        assert_eq!(
            STANDARD
                .decode("BGsX0fLhLEJH+Lzm5WOkQPJ3A32BLeszoPShOUXYmMKWT+NC4v4af5uO5+tKfA+eFivOM1drMV7Oy7ZAaDe/UfU=")
                .unwrap()[0],
            4
        );
        let server_public = STANDARD
            .decode("BHzyexiNA09+ilI4AwS1GsPAiWnid/IbNaYLSPxHZpl4B3dVENuO0EApPZrGn3Qw27p9reY86YIpngS3nSJ4c9E=")
            .unwrap();
        assert_eq!(server_public.len(), 65);
        assert_eq!(server_public[0], 4);
        assert_eq!(
            seal_with_nonce(
                &STANDARD.encode(secret),
                "device-fixture-1",
                "{\"v\":1,\"type\":\"turn\",\"id\":\"ses_1\"}",
                [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            )
            .unwrap(),
            "AAECAwQFBgcICQoLzN49x1S/trG02RdHqU1u637hBWlVl+ymHC8fw4BUIfVDlaU5RrSHSflmy8MZrLppESo="
        );
    }

    #[test]
    fn client_and_server_p256_keys_derive_the_same_push_secret() {
        // Node's v2.4.2 interop fixture uses phone scalar 1 and server scalar 2. ring only exposes
        // generated EphemeralPrivateKeys (not scalar import), so exercise the same two-sided
        // agreement with ring-generated keys and keep the independent fixed Node HKDF/AES vector
        // above as the deterministic cross-runtime check.
        let rng = SystemRandom::new();
        let phone = agreement::EphemeralPrivateKey::generate(&ECDH_P256, &rng).unwrap();
        let phone_public = phone.compute_public_key().unwrap();
        let device_id = "device-agreement-fixture";
        let server = agree(&STANDARD.encode(phone_public.as_ref()), device_id).unwrap();
        let server_public = STANDARD.decode(server.server_key).unwrap();
        let phone_secret = agreement::agree_ephemeral(
            phone,
            &agreement::UnparsedPublicKey::new(&ECDH_P256, server_public),
            |shared| derive(shared, device_id),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            phone_secret,
            STANDARD.decode(server.secret).unwrap().as_slice()
        );
    }
}
