use super::*;

fn auth() -> Auth {
    Auth::new(Some("secret".into()))
}

#[test]
fn basic_and_query_credentials() {
    let mut h = HeaderMap::new();
    h.insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("basic   {}", STANDARD.encode("opencode:secret"))).unwrap(),
    );
    assert!(auth().authorized_request(&[], &h));
    let q = vec![("auth_token".to_string(), STANDARD.encode("opencode:wrong"))];
    // query takes precedence over the header
    assert!(!auth().authorized_request(&q, &h));
    let q = vec![("auth_token".to_string(), STANDARD.encode("opencode:secret"))];
    assert!(auth().authorized_request(&q, &HeaderMap::new()));
    let q = vec![("auth_token".to_string(), STANDARD.encode("other:secret"))];
    assert!(!auth().authorized_request(&q, &HeaderMap::new()));
    assert!(!auth().authorized_request(&[], &HeaderMap::new()));
    assert!(Auth::new(None).authorized_request(&[], &HeaderMap::new()));
}

#[test]
fn session_tokens() {
    let a = auth();
    let now = 1_760_000_000_000;
    let t = a.issue_session_at(now).unwrap();
    assert!(t.starts_with(&format!("{}.", now / 1000 + SESSION_COOKIE_SECONDS)));
    assert!(a.verify_session_at(&t, now));
    // 2.5.1: past-stamped tokens still verify (revoked only by rotation).
    assert!(a.verify_session_at(&t, (now / 1000 + SESSION_COOKIE_SECONDS) * 1000));
    let stale = a
        .issue_session_at(now - (SESSION_COOKIE_SECONDS + 60) * 1000)
        .unwrap();
    assert!(a.verify_session_at(&stale, now));
    assert!(!Auth::new(Some("rotated".into())).verify_session_at(&stale, now));
    assert!(!Auth::new(Some("rotated".into())).verify_session_at(&t, now));
    assert!(!a.verify_session_at("abc", now));
    assert!(!a.verify_session_at("1.2.3", now));
    // a token works as the Basic password
    assert!(a.authorized(&Credentials {
        username: USERNAME.into(),
        password: a.issue_session().unwrap()
    }));
}

#[test]
fn cookie_name_and_same_origin() {
    assert_eq!(
        session_cookie_name(Some("127.0.0.1:4096")),
        "opencode_session_4096"
    );
    assert_eq!(session_cookie_name(Some("localhost")), "opencode_session");
    assert_eq!(session_cookie_name(None), "opencode_session");
    let a = auth();
    let token = a.issue_session().unwrap();
    let mut h = HeaderMap::new();
    h.insert(header::HOST, HeaderValue::from_static("127.0.0.1:4096"));
    h.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("x=1; opencode_session_4096={token}")).unwrap(),
    );
    assert!(a.authorized_request(&[], &h));
    h.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://127.0.0.1:4096"),
    );
    assert!(a.authorized_request(&[], &h));
    h.insert(
        header::ORIGIN,
        HeaderValue::from_static("http://127.0.0.1:5000"),
    );
    assert!(!a.authorized_request(&[], &h));
}

#[test]
fn challenge_only_for_navigation() {
    let mut h = HeaderMap::new();
    assert!(challenge(&h));
    h.insert("sec-fetch-mode", HeaderValue::from_static("navigate"));
    assert!(challenge(&h));
    h.insert("sec-fetch-mode", HeaderValue::from_static("cors"));
    assert!(!challenge(&h));
}

#[test]
fn pairing_codes_are_single_use() {
    let p = Pairing::new();
    let code = p.issue();
    assert_eq!(code.len(), 22);
    assert!(p.consume(&code));
    assert!(!p.consume(&code));
}

#[test]
fn tickets_match_scope() {
    let t = Tickets::new();
    let scope = TicketScope::pty("pty_1", Some("/d".into()), None);
    let k = t.issue(scope.clone());
    let other = TicketScope {
        directory: Some("/e".into()),
        ..scope.clone()
    };
    assert!(!t.consume(&k, &other));
    // A mismatch leaves the ticket for its own scope; a match uses it up.
    assert!(t.consume(&k, &scope));
    assert!(!t.consume(&k, &scope));
    // Targets are distinct even when names collide across kinds.
    let k = t.issue(TicketScope::mcp_client("web", Some("/d".into()), None));
    assert!(!t.consume(
        &k,
        &TicketScope::mcp_client("other", Some("/d".into()), None)
    ));
    assert!(!t.consume(&k, &TicketScope::pty("web", Some("/d".into()), None)));
    assert!(t.consume(&k, &TicketScope::mcp_client("web", Some("/d".into()), None)));
}

#[test]
fn ttl_cache_capacity() {
    let mut c = TtlCache::new(2, Duration::from_secs(60));
    c.insert("a".into(), 1);
    c.insert("b".into(), 2);
    c.insert("c".into(), 3);
    assert!(c.take("a").is_none());
    assert_eq!(c.take("c"), Some(3));
}

#[test]
fn file_tickets_are_scoped_and_expire() {
    let a = auth();
    let now = 1_700_000_000_000;
    let issued = a.issue_file_ticket_at("alpha:/tmp/a b", now).unwrap();
    assert_eq!(issued.expires, 1_700_003_600_000);
    assert!(
        issued
            .ticket
            .split('.')
            .next()
            .unwrap()
            .bytes()
            .all(|b| b.is_ascii_digit())
    );
    assert!(a.verify_file_ticket_at(&issued.ticket, "alpha:/tmp/a b", now + 1));
    assert!(!a.verify_file_ticket_at(&issued.ticket, "alpha:/tmp/other", now + 1));
    assert!(!a.verify_file_ticket_at(&issued.ticket, "alpha:/tmp/a b", issued.expires));
    assert!(!a.verify_file_ticket_at("not-a-ticket", "alpha:/tmp/a b", now));
    let other = Auth::new(Some("other".into()));
    assert!(!other.verify_file_ticket_at(&issued.ticket, "alpha:/tmp/a b", now + 1));
    assert!(Auth::new(None).issue_file_ticket("alpha:/x").is_none());
    assert!(
        Auth::new(Some(String::new()))
            .issue_file_ticket("alpha:/x")
            .is_none()
    );
}
