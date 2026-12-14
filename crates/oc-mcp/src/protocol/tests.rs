use super::*;

#[test]
fn probe_classification() {
    let modern = vec![MODERN_PROTOCOL_VERSION.to_string()];
    assert!(matches!(
        classify_result(
            &json!({"supportedVersions":["2026-07-28"],"capabilities":{}}),
            &modern,
            "2026-07-28",
            true
        )
        .unwrap(),
        Verdict::Modern(..)
    ));
    assert!(matches!(
        classify_result(&json!({}), &modern, "2026-07-28", true).unwrap(),
        Verdict::Legacy
    ));
    assert!(
        classify_result(
            &json!({"supportedVersions":["2027-01-01"],"capabilities":{}}),
            &modern,
            "2026-07-28",
            false
        )
        .is_err()
    );
    assert!(matches!(
        classify_rpc(-32601, "x".into(), None, &modern, "2026-07-28", true).unwrap(),
        Verdict::Legacy
    ));
    assert!(matches!(
        classify_rpc(
            -32022,
            "x".into(),
            Some(json!({"supported":["2026-07-28"]})),
            &modern,
            "2027",
            true
        )
        .unwrap(),
        Verdict::Corrective(..)
    ));
}
