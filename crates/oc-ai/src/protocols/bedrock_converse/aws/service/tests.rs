use super::*;

#[test]
fn partitions_and_endpoints() {
    assert_eq!(partition("eu-west-1").name, "aws");
    assert_eq!(partition("cn-north-1").dns_suffix, "amazonaws.com.cn");
    assert_eq!(partition("us-gov-west-1").name, "aws-us-gov");
    assert_eq!(partition("us-isob-east-1").name, "aws-iso-b");
    assert_eq!(partition("nowhere").name, "aws");
    let env = Env::from_map([("HOME", "/nonexistent-opencode-rs-test")]);
    assert_eq!(
        endpoint(&env, Service::Sts, "eu-west-1").unwrap().url,
        "https://sts.eu-west-1.amazonaws.com"
    );
    let global = endpoint(&env, Service::Sts, "aws-global").unwrap();
    assert_eq!(
        (global.url.as_str(), global.signing_region.as_str()),
        ("https://sts.amazonaws.com", "us-east-1")
    );
    assert_eq!(
        endpoint(&env, Service::Sso, "cn-north-1").unwrap().url,
        "https://portal.sso.cn-north-1.amazonaws.com.cn"
    );
    assert_eq!(
        endpoint(&env, Service::SsoOidc, "us-east-2").unwrap().url,
        "https://oidc.us-east-2.amazonaws.com"
    );
    assert_eq!(
        endpoint(&env, Service::Signin, "us-east-1").unwrap().url,
        "https://us-east-1.signin.aws.amazon.com"
    );
    let fips = Env::from_map([
        ("HOME", "/nonexistent-opencode-rs-test"),
        ("AWS_USE_FIPS_ENDPOINT", "true"),
    ]);
    assert_eq!(
        endpoint(&fips, Service::Sts, "us-west-2").unwrap().url,
        "https://sts-fips.us-west-2.amazonaws.com"
    );
    let custom = Env::from_map([
        ("HOME", "/nonexistent-opencode-rs-test"),
        ("AWS_ENDPOINT_URL", "http://a/"),
        ("AWS_ENDPOINT_URL_SSO_OIDC", "http://b"),
    ]);
    assert_eq!(
        endpoint(&custom, Service::SsoOidc, "us-east-1")
            .unwrap()
            .url,
        "http://b"
    );
    assert_eq!(
        endpoint(&custom, Service::Sts, "us-east-1").unwrap().url,
        "http://a"
    );
    let ignored = Env::from_map([
        ("HOME", "/x"),
        ("AWS_ENDPOINT_URL", "http://a"),
        ("AWS_IGNORE_CONFIGURED_ENDPOINT_URLS", "true"),
    ]);
    assert_eq!(
        endpoint(&ignored, Service::Sts, "us-east-1").unwrap().url,
        "https://sts.us-east-1.amazonaws.com"
    );
}

#[test]
fn services_section() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config");
    std::fs::write(&config, "[default]\nservices = local\n[services local]\nsts =\n  endpoint_url = http://127.0.0.1:9\n").unwrap();
    let env = Env::from_map([
        ("AWS_CONFIG_FILE", config.to_string_lossy().to_string()),
        ("HOME", "/x".into()),
    ]);
    assert_eq!(
        endpoint(&env, Service::Sts, "us-east-1").unwrap().url,
        "http://127.0.0.1:9"
    );
    assert_eq!(
        endpoint(&env, Service::Sso, "us-east-1").unwrap().url,
        "https://portal.sso.us-east-1.amazonaws.com"
    );
}

#[test]
fn xml_helpers() {
    assert_eq!(
        xml_text("<a><Code>X&amp;Y</Code></a>", "Code").as_deref(),
        Some("X&Y")
    );
    assert_eq!(encode_component("a b!*"), "a%20b%21%2A");
}
