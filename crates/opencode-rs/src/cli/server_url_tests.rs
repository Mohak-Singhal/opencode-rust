//! v2.4.6 `fix(cli): infer the scheme for a bare --server host` (#68410): the global `--server` flag maps its value
//! through `inferServerURL` (`commands/commands.ts:22-28`, `services/service-urls.ts:11-22`). Vectors are upstream's
//! `packages/cli/test/server-connection.test.ts` "global --server and --standalone flags parse in any position".

use super::*;

fn run(args: &[&str]) -> Outcome {
    resolve(
        &spec::root(),
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
}

#[test]
fn bare_server_hosts_get_an_inferred_scheme() {
    for (server, expected) in [
        ("example.com", "https://example.com"),
        ("example.com:8443/base", "https://example.com:8443/base"),
        ("localhost:4096", "http://localhost:4096"),
        ("127.0.0.1:4096", "http://127.0.0.1:4096"),
        ("[::1]:4096", "http://[::1]:4096"),
        ("http://example.com", "http://example.com"),
    ] {
        match run(&["--server", server, "session", "list"]) {
            Outcome::Run(inv) => assert_eq!(
                inv.settings,
                Settings {
                    server: Some(expected.into()),
                    standalone: Some(false)
                },
                "{server}"
            ),
            other => panic!("{server}: {other:?}"),
        }
    }
}

#[test]
fn non_http_or_malformed_server_values_are_rejected() {
    for server in ["ftp://example.com", "exa mple.com"] {
        match run(&["--server", server, "session", "list"]) {
            Outcome::Help { errors, .. } => assert_eq!(
                errors.iter().map(CliError::message).collect::<Vec<_>>(),
                vec![format!(
                    "Invalid value for flag --server: \"{server}\". Expected an http(s) server URL or a host such as example.com"
                )],
                "{server}"
            ),
            other => panic!("{server}: {other:?}"),
        }
    }
}

#[test]
fn loopback_detection_matches_service_urls() {
    use super::parse::infer_server_url;
    assert_eq!(
        infer_server_url("app.localhost:1").as_deref(),
        Ok("http://app.localhost:1")
    );
    assert_eq!(
        infer_server_url("localhost.:1").as_deref(),
        Ok("http://localhost.:1")
    );
    assert_eq!(
        infer_server_url("127.9.9.9").as_deref(),
        Ok("http://127.9.9.9")
    );
    assert_eq!(
        infer_server_url("10.0.0.1:4096").as_deref(),
        Ok("https://10.0.0.1:4096")
    );
}
