use super::*;

#[test]
fn request_body_limits_preserve_file_payloads_and_bound_ordinary_json() {
    for operation in [
        Op::ExperimentalBlobCreate,
        Op::ExperimentalFsWrite,
        Op::ExperimentalSessionImport,
        Op::SessionPrompt,
        Op::SessionCommand,
        Op::ExperimentalGenerateImage,
        Op::ExperimentalGenerateVideoCreate,
        Op::ExperimentalArtifactsCreate,
    ] {
        assert_eq!(body_limit(operation), LARGE_BODY_LIMIT, "{operation:?}");
    }
    assert_eq!(body_limit(Op::SessionUpdate), JSON_BODY_LIMIT);
    assert_eq!(body_budget_units(JSON_BODY_LIMIT), 64);
    assert_eq!(body_budget_units(LARGE_BODY_LIMIT), 512);
}

#[test]
fn js_numbers() {
    assert_eq!(parse_js_number("20"), Some(20.0));
    assert_eq!(parse_js_number(" 1e3 "), Some(1000.0));
    assert_eq!(parse_js_number(""), Some(0.0));
    assert_eq!(parse_js_number("abc"), None);
    assert_eq!(parse_js_number("-Infinity"), Some(f64::NEG_INFINITY));
}

#[test]
fn query_pairs_decode_deep_object_keys() {
    let q = parse_query(Some("location%5Bdirectory%5D=%2Ftmp%2Fa+b&limit=2"));
    assert_eq!(
        q[0],
        ("location[directory]".to_string(), "/tmp/a b".to_string())
    );
    assert_eq!(q[1].1, "2");
}

#[test]
fn v267_removed_secret_route_is_absent_from_contract_and_dispatch() {
    assert!(
        !OPS.iter()
            .any(|meta| meta.route == "/api/experimental/secret")
    );
    let spec: serde_json::Value = serde_json::from_str(crate::OPENAPI_JSON).unwrap();
    assert!(spec["paths"].get("/api/experimental/secret").is_none());
    let parameters = spec["paths"]["/api/experimental/job/{id}/cancel"]["post"]["parameters"]
        .as_array()
        .unwrap();
    assert!(parameters.iter().any(|parameter| {
        parameter["name"] == "quiet"
            && parameter["in"] == "query"
            && parameter["schema"]["enum"] == serde_json::json!(["true", "false"])
            && parameter["required"] == false
    }));
}
