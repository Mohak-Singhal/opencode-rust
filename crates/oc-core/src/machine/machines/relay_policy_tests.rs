use super::*;

#[test]
fn relay_policy_matches_direct_public_and_custom_paths() {
    assert_eq!(
        relay_policy(false, false),
        RelayPolicy {
            chunk_bytes: 4 * 1024 * 1024,
            permits: None
        }
    );
    assert_eq!(
        relay_policy(true, false),
        RelayPolicy {
            chunk_bytes: 64 * 1024,
            permits: Some(1)
        }
    );
    assert_eq!(
        relay_policy(true, true),
        RelayPolicy {
            chunk_bytes: 256 * 1024,
            permits: Some(4)
        }
    );
}

#[tokio::test]
async fn removing_machine_records_peer_close_for_surviving_worker() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
    let machines = Machines::new(db, dir.path());
    machines.add("alpha").unwrap();
    machines.add("beta").unwrap();
    machines
        .links
        .lock()
        .insert("alpha beta".into(), "peer-link".into());

    assert!(machines.remove("alpha"));
    assert!(!machines.links.lock().contains_key("alpha beta"));
    assert_eq!(
        machines.ended_links.lock().get("beta").cloned(),
        Some(vec!["peer-link".into()])
    );
}

#[tokio::test]
async fn replacing_pairing_ends_old_peer_links_and_forgets_old_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("db.sqlite"), dir.path()).unwrap();
    let machines = Machines::new(db, dir.path());
    machines.add("alpha").unwrap();
    machines.add("beta").unwrap();
    let old_key = super::super::identity::IdentityKey::generate();
    let beta_key = super::super::identity::IdentityKey::generate();
    let alpha_invite = machines.invite("alpha", vec![], false).unwrap();
    let alpha_join = super::super::join::decode(&alpha_invite.join).unwrap();
    machines
        .join(&alpha_join.secret, &old_key.public_key)
        .unwrap();
    let beta_invite = machines.invite("beta", vec![], false).unwrap();
    let beta_join = super::super::join::decode(&beta_invite.join).unwrap();
    machines
        .join(&beta_join.secret, &beta_key.public_key)
        .unwrap();
    machines
        .links
        .lock()
        .insert("alpha beta".into(), "old-peer-link".into());

    let new_key = super::super::identity::IdentityKey::generate();
    let replacement = machines.invite("alpha", vec![], true).unwrap();
    let replacement = super::super::join::decode(&replacement.join).unwrap();
    machines
        .join(&replacement.secret, &new_key.public_key)
        .unwrap();

    assert!(machines.identify(&old_key.public_key).is_err());
    assert_eq!(machines.identify(&new_key.public_key).unwrap(), "alpha");
    assert!(!machines.links.lock().contains_key("alpha beta"));
    assert_eq!(
        machines.ended_links.lock().get("beta").cloned(),
        Some(vec!["old-peer-link".into()])
    );
}
