//! Noise_XX_25519_AESGCM_SHA256 (`packages/core/src/machine/noise.ts`, Noise rev 34).
//!
//! Uses `ring` (SHA-256, HMAC-SHA256, AES-256-GCM) and a pure constant-time RFC 7748 X25519
//! Montgomery ladder so reusable static/ephemeral keys can participate in multiple DH steps (`ee`, `es`, `se`).

use rand::RngCore;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest::{self, SHA256};
use ring::hmac;

const PROTOCOL_NAME: &[u8] = b"Noise_XX_25519_AESGCM_SHA256";
const DHLEN: usize = 32;
const HASHLEN: usize = 32;
const TAGLEN: usize = 16;
const MAX_MESSAGE: usize = 65_535;
const MAX_NONCE: u64 = u64::MAX;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    WrongStep,
    BadMessage,
    TooLong,
    BadKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPair {
    pub public_key: [u8; DHLEN],
    pub private_key: [u8; DHLEN],
}

impl KeyPair {
    pub fn generate() -> Self {
        let mut sk = [0u8; DHLEN];
        rand::rng().fill_bytes(&mut sk);
        Self::from_private(sk)
    }

    pub fn from_private(private_key: [u8; DHLEN]) -> Self {
        Self {
            public_key: x25519_public(&private_key),
            private_key,
        }
    }
}

pub struct CipherHalf {
    k: Option<[u8; 32]>,
    n: u64,
    failed: bool,
}

impl CipherHalf {
    fn new(k: Option<[u8; 32]>) -> Self {
        Self {
            k,
            n: 0,
            failed: false,
        }
    }

    fn has_key(&self) -> bool {
        self.k.is_some()
    }

    fn encrypt_with_ad(&mut self, ad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, Failure> {
        let Some(k) = self.k else {
            return Ok(plaintext.to_vec());
        };
        if self.failed || self.n == MAX_NONCE {
            return Err(Failure::WrongStep);
        }
        if plaintext.len() + TAGLEN > MAX_MESSAGE {
            self.failed = true;
            return Err(Failure::TooLong);
        }
        let ct = aes_gcm_encrypt(&k, self.n, ad, plaintext);
        self.n += 1;
        Ok(ct)
    }

    fn decrypt_with_ad(&mut self, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
        let Some(k) = self.k else {
            return Ok(ciphertext.to_vec());
        };
        if self.failed || self.n == MAX_NONCE {
            return Err(Failure::WrongStep);
        }
        if ciphertext.len() > MAX_MESSAGE {
            self.failed = true;
            return Err(Failure::TooLong);
        }
        let res = aes_gcm_decrypt(&k, self.n, ad, ciphertext);
        if res.is_err() {
            self.failed = true;
        }
        self.n += 1;
        res
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, Failure> {
        self.encrypt_with_ad(&[], plaintext)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
        self.decrypt_with_ad(&[], ciphertext)
    }

    pub fn rekey(&mut self) {
        if let Some(k) = self.k {
            let out = aes_gcm_encrypt(&k, MAX_NONCE, &[], &[0u8; 32]);
            let mut next = [0u8; 32];
            next.copy_from_slice(&out[..32]);
            self.k = Some(next);
        }
    }
}

pub struct Transport {
    pub send: CipherHalf,
    pub receive: CipherHalf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token {
    E,
    S,
    Ee,
    Es,
    Se,
}

const PATTERN: [&[Token]; 3] = [
    &[Token::E],
    &[Token::E, Token::Ee, Token::S, Token::Es],
    &[Token::S, Token::Se],
];

pub struct Handshake {
    initiator: bool,
    s: KeyPair,
    e: KeyPair,
    re: Option<[u8; DHLEN]>,
    rs: Option<[u8; DHLEN]>,
    h: [u8; HASHLEN],
    ck: [u8; HASHLEN],
    cipher: CipherHalf,
    step: usize,
    taken: bool,
    failed: bool,
}

impl Handshake {
    pub fn new(
        initiator: bool,
        prologue: &[u8],
        static_kp: KeyPair,
        ephemeral_kp: Option<KeyPair>,
    ) -> Self {
        let mut h = [0u8; HASHLEN];
        h[..PROTOCOL_NAME.len()].copy_from_slice(PROTOCOL_NAME);
        let ck = h;
        let mut hs = Self {
            initiator,
            s: static_kp,
            e: ephemeral_kp.unwrap_or_else(KeyPair::generate),
            re: None,
            rs: None,
            h,
            ck,
            cipher: CipherHalf::new(None),
            step: 0,
            taken: false,
            failed: false,
        };
        hs.mix_hash(prologue);
        hs
    }

    fn mix_hash(&mut self, data: &[u8]) {
        let mut ctx = digest::Context::new(&SHA256);
        ctx.update(&self.h);
        ctx.update(data);
        let d = ctx.finish();
        self.h.copy_from_slice(d.as_ref());
    }

    fn mix_key(&mut self, ikm: &[u8]) {
        let (ck, temp_k) = hkdf2(&self.ck, ikm);
        self.ck = ck;
        self.cipher = CipherHalf::new(Some(temp_k));
    }

    fn encrypt_and_hash(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, Failure> {
        let ct = self.cipher.encrypt_with_ad(&self.h, plaintext)?;
        self.mix_hash(&ct);
        Ok(ct)
    }

    fn decrypt_and_hash(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
        let pt = self.cipher.decrypt_with_ad(&self.h, ciphertext)?;
        self.mix_hash(ciphertext);
        Ok(pt)
    }

    fn mix_dh(&mut self, tok: Token) -> Result<(), Failure> {
        let (local_is_e, remote_is_e) = match (self.initiator, tok) {
            (_, Token::Ee) => (true, true),
            (true, Token::Es) => (true, false),
            (false, Token::Es) => (false, true),
            (true, Token::Se) => (false, true),
            (false, Token::Se) => (true, false),
            _ => return Err(Failure::WrongStep),
        };
        let remote_pk = if remote_is_e { self.re } else { self.rs }.ok_or(Failure::BadMessage)?;
        let local_sk = if local_is_e {
            self.e.private_key
        } else {
            self.s.private_key
        };
        let shared = x25519_dh(&local_sk, &remote_pk).ok_or(Failure::BadMessage)?;
        self.mix_key(&shared);
        Ok(())
    }

    fn turn(&self, writing: bool) -> bool {
        !self.failed
            && self.step < PATTERN.len()
            && self.step.is_multiple_of(2) == (self.initiator == writing)
    }

    pub fn write(&mut self, payload: &[u8]) -> Result<Vec<u8>, Failure> {
        if !self.turn(true) {
            self.failed = true;
            return Err(Failure::WrongStep);
        }
        let mut message = Vec::new();
        for &tok in PATTERN[self.step] {
            match tok {
                Token::E => {
                    message.extend_from_slice(&self.e.public_key);
                    self.mix_hash(&self.e.public_key.clone());
                }
                Token::S => {
                    let s_pk = self.s.public_key;
                    let enc = match self.encrypt_and_hash(&s_pk) {
                        Ok(v) => v,
                        Err(e) => {
                            self.failed = true;
                            return Err(e);
                        }
                    };
                    message.extend_from_slice(&enc);
                }
                dh => {
                    if let Err(e) = self.mix_dh(dh) {
                        self.failed = true;
                        return Err(e);
                    }
                }
            }
        }
        let enc = match self.encrypt_and_hash(payload) {
            Ok(v) => v,
            Err(e) => {
                self.failed = true;
                return Err(e);
            }
        };
        message.extend_from_slice(&enc);
        if message.len() > MAX_MESSAGE {
            self.failed = true;
            return Err(Failure::TooLong);
        }
        self.step += 1;
        Ok(message)
    }

    pub fn read(&mut self, message: &[u8]) -> Result<Vec<u8>, Failure> {
        if !self.turn(false) {
            self.failed = true;
            return Err(Failure::WrongStep);
        }
        if message.len() > MAX_MESSAGE {
            self.failed = true;
            return Err(Failure::TooLong);
        }
        let mut offset = 0usize;
        for &tok in PATTERN[self.step] {
            match tok {
                Token::E => {
                    if message.len() - offset < DHLEN {
                        self.failed = true;
                        return Err(Failure::BadMessage);
                    }
                    let mut re = [0u8; DHLEN];
                    re.copy_from_slice(&message[offset..offset + DHLEN]);
                    offset += DHLEN;
                    self.re = Some(re);
                    self.mix_hash(&re);
                }
                Token::S => {
                    let length = DHLEN + if self.cipher.has_key() { TAGLEN } else { 0 };
                    if message.len() - offset < length {
                        self.failed = true;
                        return Err(Failure::BadMessage);
                    }
                    let pt = match self.decrypt_and_hash(&message[offset..offset + length]) {
                        Ok(v) => v,
                        Err(e) => {
                            self.failed = true;
                            return Err(e);
                        }
                    };
                    let mut rs = [0u8; DHLEN];
                    rs.copy_from_slice(&pt);
                    self.rs = Some(rs);
                    offset += length;
                }
                dh => {
                    if let Err(e) = self.mix_dh(dh) {
                        self.failed = true;
                        return Err(e);
                    }
                }
            }
        }
        let payload = match self.decrypt_and_hash(&message[offset..]) {
            Ok(v) => v,
            Err(e) => {
                self.failed = true;
                return Err(e);
            }
        };
        self.step += 1;
        Ok(payload)
    }

    pub fn remote_static(&self) -> Option<[u8; DHLEN]> {
        if self.failed { None } else { self.rs }
    }

    pub fn hash(&self) -> Option<[u8; HASHLEN]> {
        if self.failed { None } else { Some(self.h) }
    }

    pub fn split(&mut self) -> Result<Transport, Failure> {
        if self.failed || self.taken || self.step < PATTERN.len() {
            self.failed = true;
            return Err(Failure::WrongStep);
        }
        self.taken = true;
        let (c1, c2) = hkdf2(&self.ck, &[]);
        let (send, receive) = if self.initiator { (c1, c2) } else { (c2, c1) };
        Ok(Transport {
            send: CipherHalf::new(Some(send)),
            receive: CipherHalf::new(Some(receive)),
        })
    }
}

fn nonce_bytes(n: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..12].copy_from_slice(&n.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

fn aes_gcm_encrypt(k: &[u8; 32], n: u64, ad: &[u8], plaintext: &[u8]) -> Vec<u8> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("32-byte key"));
    let mut in_out = plaintext.to_vec();
    key.seal_in_place_append_tag(nonce_bytes(n), Aad::from(ad), &mut in_out)
        .expect("aes-gcm seal");
    in_out
}

fn aes_gcm_decrypt(k: &[u8; 32], n: u64, ad: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, Failure> {
    if ciphertext.len() < TAGLEN {
        return Err(Failure::BadMessage);
    }
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, k).expect("32-byte key"));
    let mut in_out = ciphertext.to_vec();
    let plain = key
        .open_in_place(nonce_bytes(n), Aad::from(ad), &mut in_out)
        .map_err(|_| Failure::BadMessage)?;
    Ok(plain.to_vec())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let k = hmac::Key::new(hmac::HMAC_SHA256, key);
    let tag = hmac::sign(&k, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(tag.as_ref());
    out
}

fn hkdf2(ck: &[u8; 32], ikm: &[u8]) -> ([u8; 32], [u8; 32]) {
    let temp = hmac_sha256(ck, ikm);
    let out1 = hmac_sha256(&temp, &[0x01]);
    let mut in2 = [0u8; 33];
    in2[..32].copy_from_slice(&out1);
    in2[32] = 0x02;
    let out2 = hmac_sha256(&temp, &in2);
    (out1, out2)
}

// ---- Constant-time RFC 7748 X25519 over GF(2^255 - 19) using 16-limb i64 representation ----

#[derive(Clone, Copy)]
struct Fe([i64; 16]);

const GF_ZERO: Fe = Fe([0; 16]);
const GF_ONE: Fe = Fe([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
const A24: Fe = Fe([0xdb41, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);

fn fe_carry(o: &mut Fe) {
    for i in 0..16 {
        o.0[i] += 1 << 16;
        let c = o.0[i] >> 16;
        let next = (i + 1) * ((i < 15) as usize);
        let mul = if i == 15 { 38 } else { 1 };
        o.0[next] += (c - 1) * mul;
        o.0[i] -= c << 16;
    }
}

fn fe_add(a: Fe, b: Fe) -> Fe {
    let mut out = GF_ZERO;
    for i in 0..16 {
        out.0[i] = a.0[i] + b.0[i];
    }
    out
}

fn fe_sub(a: Fe, b: Fe) -> Fe {
    let mut out = GF_ZERO;
    for i in 0..16 {
        out.0[i] = a.0[i] - b.0[i];
    }
    out
}

fn fe_mul(a: Fe, b: Fe) -> Fe {
    let mut t = [0i64; 31];
    for i in 0..16 {
        for j in 0..16 {
            t[i + j] += a.0[i] * b.0[j];
        }
    }
    for i in 0..15 {
        t[i] += 38 * t[i + 16];
    }
    let mut out = GF_ZERO;
    out.0.copy_from_slice(&t[..16]);
    fe_carry(&mut out);
    fe_carry(&mut out);
    out
}

fn fe_sq(a: Fe) -> Fe {
    fe_mul(a, a)
}

fn fe_cswap(p: &mut Fe, q: &mut Fe, bit: u8) {
    let c = !((bit as i64) - 1); // bit=1 -> -1 (all 1s), bit=0 -> 0
    for i in 0..16 {
        let t = c & (p.0[i] ^ q.0[i]);
        p.0[i] ^= t;
        q.0[i] ^= t;
    }
}

fn fe_unpack(bytes: &[u8; 32]) -> Fe {
    let mut out = GF_ZERO;
    for i in 0..16 {
        out.0[i] = (bytes[2 * i] as i64) + ((bytes[2 * i + 1] as i64) << 8);
    }
    out.0[15] &= 0x7fff;
    out
}

fn fe_pack(n: Fe) -> [u8; 32] {
    let mut t = n;
    fe_carry(&mut t);
    fe_carry(&mut t);
    fe_carry(&mut t);
    let mut m = GF_ZERO;
    for _ in 0..2 {
        m.0[0] = t.0[0] - 0xffed;
        for i in 1..15 {
            m.0[i] = t.0[i] - 0xffff - ((m.0[i - 1] >> 16) & 1);
            m.0[i - 1] &= 0xffff;
        }
        m.0[15] = t.0[15] - 0x7fff - ((m.0[14] >> 16) & 1);
        let b = ((m.0[15] >> 16) & 1) as u8;
        m.0[14] &= 0xffff;
        fe_cswap(&mut t, &mut m, 1 - b);
    }
    let mut out = [0u8; 32];
    for i in 0..16 {
        out[2 * i] = (t.0[i] & 0xff) as u8;
        out[2 * i + 1] = (t.0[i] >> 8) as u8;
    }
    out
}

fn fe_inv(i: Fe) -> Fe {
    let mut c = i;
    for a in (0..=253).rev() {
        c = fe_sq(c);
        if a != 2 && a != 4 {
            c = fe_mul(c, i);
        }
    }
    c
}

fn x25519_scalarmult(scalar: &[u8; 32], u_bytes: &[u8; 32]) -> [u8; 32] {
    let mut z = *scalar;
    z[0] &= 248;
    z[31] = (z[31] & 127) | 64;

    let x = fe_unpack(u_bytes);
    let mut a = GF_ONE;
    let mut b = x;
    let mut c = GF_ZERO;
    let mut d = GF_ONE;

    for i in (0..=254).rev() {
        let r = (z[i >> 3] >> (i & 7)) & 1;
        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);
        let e = fe_add(a, c);
        a = fe_sub(a, c);
        c = fe_add(b, d);
        b = fe_sub(b, d);
        d = fe_sq(e);
        let f = fe_sq(a);
        a = fe_mul(c, a);
        c = fe_mul(b, e);
        let e = fe_add(a, c);
        a = fe_sub(a, c);
        b = fe_sq(a);
        c = fe_sub(d, f);
        a = fe_mul(c, A24);
        a = fe_add(a, d);
        c = fe_mul(c, a);
        a = fe_mul(d, f);
        d = fe_mul(b, x);
        b = fe_sq(e);
        fe_cswap(&mut a, &mut b, r);
        fe_cswap(&mut c, &mut d, r);
    }

    let c_inv = fe_inv(c);
    fe_pack(fe_mul(a, c_inv))
}

pub fn x25519_public(private_key: &[u8; 32]) -> [u8; 32] {
    let mut base = [0u8; 32];
    base[0] = 9;
    x25519_scalarmult(private_key, &base)
}

pub fn x25519_dh(private_key: &[u8; 32], public_key: &[u8; 32]) -> Option<[u8; 32]> {
    let shared = x25519_scalarmult(private_key, public_key);
    let nonzero = shared.iter().fold(0u8, |acc, &b| acc | b);
    if nonzero == 0 { None } else { Some(shared) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc7748_x25519_test_vector() {
        let sk_hex = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";
        let pk_expected_hex = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
        let peer_pk_hex = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
        let shared_expected_hex =
            "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";

        let sk: [u8; 32] = hex::decode(sk_hex).unwrap().try_into().unwrap();
        let peer_pk: [u8; 32] = hex::decode(peer_pk_hex).unwrap().try_into().unwrap();
        assert_eq!(hex::encode(x25519_public(&sk)), pk_expected_hex);
        assert_eq!(
            hex::encode(x25519_dh(&sk, &peer_pk).unwrap()),
            shared_expected_hex
        );
        // Low-order all-zero public point must return None.
        assert!(x25519_dh(&sk, &[0u8; 32]).is_none());
    }

    #[test]
    fn noise_xx_handshake_split_and_rekey() {
        let init_static = KeyPair::generate();
        let resp_static = KeyPair::generate();
        let mut init = Handshake::new(true, b"opencode-link-v1", init_static, None);
        let mut resp = Handshake::new(false, b"opencode-link-v1", resp_static, None);

        let m1 = init.write(&[]).unwrap();
        assert_eq!(m1.len(), 32);
        assert_eq!(init.write(&[]).unwrap_err(), Failure::WrongStep);
        assert!(resp.read(&m1).unwrap().is_empty());

        let m2 = resp.write(b"server-auth").unwrap();
        assert_eq!(resp.read(&m2).unwrap_err(), Failure::BadMessage);

        // Fresh handshake to test complete 3-way flow cleanly:
        let mut init = Handshake::new(true, b"opencode-link-v1", init_static, None);
        let mut resp = Handshake::new(false, b"opencode-link-v1", resp_static, None);
        let m1 = init.write(&[]).unwrap();
        resp.read(&m1).unwrap();
        let m2 = resp.write(b"server-auth").unwrap();
        assert_eq!(init.read(&m2).unwrap(), b"server-auth");
        let m3 = init.write(b"client-auth").unwrap();
        assert_eq!(resp.read(&m3).unwrap(), b"client-auth");

        assert_eq!(init.remote_static(), Some(resp_static.public_key));
        assert_eq!(resp.remote_static(), Some(init_static.public_key));
        assert_eq!(init.hash(), resp.hash());

        let mut it = init.split().unwrap();
        let mut rt = resp.split().unwrap();
        let ct = it.send.encrypt(b"hello remote").unwrap();
        assert_eq!(rt.receive.decrypt(&ct).unwrap(), b"hello remote");
        it.send.rekey();
        rt.receive.rekey();
        let ct2 = it.send.encrypt(b"after rekey").unwrap();
        assert_eq!(rt.receive.decrypt(&ct2).unwrap(), b"after rekey");
    }
}
