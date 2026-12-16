use super::*;

#[test]
fn colors_follow_terminal_capabilities() {
    assert!(can_color(None, None, None, true));
    assert!(!can_color(None, None, None, false));
    assert!(!can_color(Some("dumb"), None, Some("1"), true));
    assert!(can_color(Some("xterm"), None, Some("1"), false));
    assert!(can_color(None, Some(""), Some("true"), false));
    assert!(!can_color(None, None, Some("0"), false));
    assert!(!can_color(None, None, Some("FALSE"), false));
    assert!(!can_color(None, Some("1"), Some("1"), true));
}

fn run(args: &[&str]) -> Outcome {
    resolve(
        &spec::root(),
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    )
}

// `service.test.ts`: "service set keeps the value out of the CLI log"
#[test]
fn service_set_values_stay_out_of_the_log() {
    let strings = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    for (args, logged) in [
        (
            vec!["service", "set", "password", "not-in-log"],
            vec!["service", "set", "password", "<redacted>"],
        ),
        (
            vec!["service", "set", "env", "PROVIDER_KEY", "not-in-log"],
            vec!["service", "set", "env", "PROVIDER_KEY", "<redacted>"],
        ),
        (
            vec![
                "--server",
                "http://127.0.0.1:9",
                "service",
                "set",
                "password",
                "not-in-log",
            ],
            vec![
                "--server",
                "http://127.0.0.1:9",
                "service",
                "set",
                "password",
                "<redacted>",
            ],
        ),
        (
            vec!["service", "set", "password", "a", "b"],
            vec!["service", "set", "password", "<redacted>", "<redacted>"],
        ),
        (
            vec!["service", "get", "password"],
            vec!["service", "get", "password"],
        ),
        (vec!["run", "service", "set"], vec!["run", "service", "set"]),
    ] {
        assert_eq!(logged_args(&strings(&args)), strings(&logged), "{args:?}");
    }
}

#[test]
fn help_outcomes_fail_unless_requested() {
    assert!(!run(&["--help"]).fails());
    assert!(!run(&["--version"]).fails());
    assert!(run(&["auth"]).fails());
    assert!(run(&["--nope"]).fails());
    assert!(!run(&["models"]).fails());
}

// `login-alias.test.ts`
#[test]
fn login_is_hidden_from_root_help_but_parses_like_auth_login() {
    let root = spec::root();
    let plain = help::Colors { on: false };
    let render = |path: &[&str]| {
        let path: Vec<String> = path.iter().map(|s| s.to_string()).collect();
        help::render(&root, &path, &path_globals(&root, &path), plain)
    };
    let top = render(&["opencode-rs"]);
    assert!(
        top.lines().any(|l| l.trim_start().starts_with("auth ")),
        "{top}"
    );
    assert!(
        !top.lines().any(|l| l.trim_start().starts_with("login ")),
        "{top}"
    );
    let (login, auth) = (
        render(&["opencode-rs", "login"]),
        render(&["opencode-rs", "auth", "login"]),
    );
    assert!(
        login.contains("opencode-rs login [flags] [<target>]"),
        "{login}"
    );
    let sections = |h: &str| h[h.find("ARGUMENTS").unwrap()..].to_string();
    assert_eq!(sections(&login), sections(&auth));

    let url = "http://127.0.0.1:4096";
    let args = [
        "openai",
        "--method",
        "api",
        "--answer",
        "key=value",
        "--server",
        url,
    ];
    let parse = |prefix: &[&str]| match run(&[prefix, &args[..]].concat()) {
        Outcome::Run(inv) => inv,
        other => panic!("{other:?}"),
    };
    let (login, auth) = (parse(&["login"]), parse(&["auth", "login"]));
    assert_eq!(
        (login.name.as_str(), auth.name.as_str()),
        ("login", "auth login")
    );
    assert_eq!(login.input.dump(), auth.input.dump());
    assert_eq!(
        login.settings,
        Settings {
            server: Some(url.into()),
            standalone: Some(false)
        }
    );
    assert_eq!(login.settings, auth.settings);
}

#[test]
fn hidden_commands_stay_out_of_typo_suggestions() {
    let mut root = spec::root();
    // The root takes a directory argument, so a typo there is a directory: check under a group.
    let auth = root
        .subcommands
        .iter_mut()
        .find(|c| c.name == "auth")
        .unwrap();
    auth.subcommands
        .iter_mut()
        .find(|c| c.name == "logout")
        .unwrap()
        .hidden = true;
    let args: Vec<String> = ["auth", "logot"].iter().map(|s| s.to_string()).collect();
    match resolve(&root, &args) {
        Outcome::Help { errors, .. } => match &errors[0] {
            CliError::UnknownSubcommand { suggestions, .. } => {
                assert!(
                    !suggestions.iter().any(|s| s == "logout"),
                    "{suggestions:?}"
                )
            }
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
    let auth = root.subcommands.iter().find(|c| c.name == "auth").unwrap();
    let path = vec!["opencode-rs".to_string(), "auth".to_string()];
    let text = help::render(
        &root,
        &path,
        &path_globals(&root, &path),
        help::Colors { on: false },
    );
    assert!(!text.contains("logout"), "{text}");
    assert!(auth.find("logout").is_some());
}

#[test]
fn server_flags_are_accepted_anywhere_in_their_commands() {
    let url = "http://127.0.0.1:1";
    for args in [
        vec!["--server", url, "session", "list"],
        vec!["session", "--server", url, "list"],
        vec!["session", "list", "--server", url],
        vec!["models", "--server", url],
        vec!["run", "hello", "--server", url],
        vec!["debug", "--server", url, "agents"],
        vec!["mcp", "--server", url, "auth", "linear"],
        // machine.test.ts "accept the global --server flag in any position"
        vec!["machine", "list", "--server", url],
        vec!["machine", "--server", url, "add", "gpu"],
        vec!["--server", url, "machine", "remove", "gpu"],
    ] {
        match run(&args) {
            Outcome::Run(inv) => assert_eq!(
                inv.settings,
                Settings {
                    server: Some(url.into()),
                    standalone: Some(false)
                },
                "{args:?}"
            ),
            other => panic!("{args:?}: {other:?}"),
        }
    }
    // The root keeps them as its own flags.
    match run(&["--server", url]) {
        Outcome::Run(inv) => {
            assert_eq!(inv.input.str("server").as_deref(), Some(url));
            assert_eq!(inv.settings, Settings::default());
        }
        other => panic!("{other:?}"),
    }
    for args in [
        vec!["plugin", "add", "x", "--server", url],
        vec!["mcp", "add", "x", "--url", "http://y", "--server", url],
        vec!["serve", "--server", url],
        vec!["--server", url, "serve"],
        vec!["service", "status", "--server", url],
    ] {
        match run(&args) {
            Outcome::Help { errors, .. } => {
                assert!(
                    matches!(&errors[0], CliError::UnrecognizedOption { option, .. } if option == "--server"),
                    "{args:?}: {errors:?}"
                )
            }
            other => panic!("{args:?}: {other:?}"),
        }
    }
}
