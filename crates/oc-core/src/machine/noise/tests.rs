use super::*;

#[test]
fn rfc7748_x25519_test_vector() {
    let sk_hex = "77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a";
    let pk_expected_hex = "8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a";
    let peer_pk_hex = "de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f";
    let shared_expected_hex = "4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742";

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
