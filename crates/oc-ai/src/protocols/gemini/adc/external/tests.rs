//! Unit tests for `crate::protocols::gemini::adc::external`.

use super::aws::sign_get_caller_identity;
use super::*;

#[test]
fn get_caller_identity_signature() {
    // The AWS SigV4 test-suite style check: same inputs, same signature, signed headers sorted.
    let now = chrono::DateTime::parse_from_rfc3339("2020-08-11T06:55:22Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let headers = sign_get_caller_identity(
        "https://sts.us-east-2.amazonaws.com?Action=GetCallerIdentity&Version=2011-06-15",
        "us-east-2",
        "AKIDEXAMPLE",
        "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY",
        Some("TOKEN"),
        now,
    )
    .unwrap();
    let auth = &headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .unwrap()
        .1;
    assert!(auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIDEXAMPLE/20200811/us-east-2/sts/aws4_request, SignedHeaders=host;x-amz-date;x-amz-security-token, Signature="
        ));
    assert_eq!(
        headers.iter().find(|(k, _)| k == "host").unwrap().1,
        "sts.us-east-2.amazonaws.com"
    );
}

#[test]
fn executable_command_parsing() {
    let e =
        Executable::from_json(&json!({"executable": {"command": "/bin/run \"a b\" c"}})).unwrap();
    assert_eq!(e.command, ["/bin/run", "a b", "c"]);
    assert!(
        Executable::from_json(&json!({"executable": {"command": "x", "timeout_millis": 10}}))
            .is_err()
    );
}
