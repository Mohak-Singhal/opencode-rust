//! The full CLI command tree (split from `spec` for size): `root()`
//! assembles every subcommand from the builder helpers in `spec`.

use super::{
    ArgDef, ArgMode, Arity, CLI_NAME, Cmd, IntCheck, METHOD_DESCRIPTION, PATH_NAMES, Param, Prim,
    UPDATER_METHODS, UPGRADE_DESCRIPTION, arg, boolean, cmd, flag, group, login_params,
    optional_value, permission_params, server_flag, server_flags, server_params, server_url_flag,
    string, with,
};

/// The full command tree.
pub fn root() -> Cmd {
    let continue_flag = || {
        boolean("continue", "continue")
            .alias("c")
            .desc("Continue the last session")
            .p()
    };
    let session_flag = || {
        string("session", "session")
            .alias("s")
            .desc("Session ID to continue, or to create if it does not exist")
            .p()
    };
    let mut root = cmd(
        CLI_NAME,
        "opencode-rs command line interface",
        with(
            with(server_params(), permission_params()),
            vec![
                arg(
                    "directory",
                    "directory",
                    "Directory to start OpenCode in",
                    ArgMode::Optional,
                ),
                continue_flag(),
                session_flag(),
                string("prompt", "prompt")
                    .alias("p")
                    .desc("Prompt to use")
                    .p(),
            ],
        ),
    );
    let mut upgrade = cmd(
        "upgrade",
        UPGRADE_DESCRIPTION,
        vec![
            arg(
                "target",
                "target",
                "Version to upgrade to (with or without a leading v)",
                ArgMode::Optional,
            ),
            flag(
                "method",
                "method",
                Prim::Choice(UPDATER_METHODS),
                Arity::Optional,
            )
            .alias("m")
            .desc(METHOD_DESCRIPTION)
            .p(),
            boolean("check", "check")
                .desc("Check for updates without installing anything")
                .p(),
            boolean("yes", "yes")
                .alias("y")
                .desc("Confirm replacement or explicit version change without prompting")
                .p(),
            flag(
                "channel",
                "channel",
                Prim::Choice(&["stable", "prerelease"]),
                Arity::Optional,
            )
            .desc("Release channel: stable (default) or prerelease")
            .p(),
            flag(
                "targetVersion",
                "target-version",
                Prim::Str,
                Arity::Optional,
            )
            .desc("Specific application version to install (e.g. 2.6.7-rs.2)")
            .p(),
        ],
    );
    upgrade.alias = Some("update");
    let paths_arg = Param::Arg(ArgDef {
        key: "name",
        name: "name",
        description: "Print only one path: db, home, data, config, cache, state, tmp, bin, log, repos",
        prim: Prim::Choice(PATH_NAMES),
        mode: ArgMode::Optional,
    });
    let format = |choices: &'static [&'static str], default: &'static str| {
        flag(
            "format",
            "format",
            Prim::Choice(choices),
            Arity::Default(default),
        )
        .desc("Output format")
        .p()
    };
    root.subcommands = vec![
        upgrade,
        cmd(
            "uninstall",
            "Uninstall OpenCode, keeping session data, configuration, and state",
            vec![
                boolean("dryRun", "dry-run").desc("Show what would be removed without removing").p(),
                boolean("force", "force").alias("f").desc("Skip confirmation prompts").p(),
            ],
        ),
        cmd("acp", "Start an Agent Client Protocol server", vec![
            boolean("login", "login").desc("Run auth login instead of starting the server").p(),
        ]),
        cmd(
            "api",
            "Make a request to the running server",
            vec![
                arg(
                    "request",
                    "operation | method path",
                    "OpenAPI operation ID, or an HTTP method followed by a path",
                    ArgMode::Variadic { min: 1, max: Some(2) },
                ),
                string("data", "data").alias("d").desc("Request body").p(),
                flag("header", "header", Prim::Str, Arity::Many { max: Some(100) }).alias("H").desc("Request header in name:value form").p(),
                flag("param", "param", Prim::KeyValue, Arity::Optional).desc("OpenAPI path or query parameter").p(),
            ],
        )
        .globals(server_flags()),
        group(
            "debug",
            "Debugging and troubleshooting tools",
            vec![
                cmd("agents", "List all agents", vec![]).globals(server_flags()),
                cmd("config", "List configuration sources", vec![]).globals(server_flags()),
                cmd(
                    "heap-dump",
                    "Write a heap snapshot of the running server and print its path",
                    vec![
                        string("directory", "directory")
                            .desc("Directory to write the snapshot into instead of the server's log directory")
                            .p(),
                    ],
                )
                .globals(vec![server_flag()]),
                cmd("paths", "Show global paths (data, config, cache, state)", vec![paths_arg]),
            ],
        ),
        group(
            "auth",
            "manage integrations and credentials",
            vec![
                cmd("list", "list integrations and credentials", vec![format(&["default", "json"], "default")]),
                cmd("login", "connect an integration", login_params()),
                cmd(
                    "logout",
                    "log out of a saved account",
                    with(
                        vec![],
                        vec![
                            arg("target", "target", "Integration ID or name", ArgMode::Optional),
                            arg(
                                "credential",
                                "credential",
                                "Credential ID or label (opens an account picker when omitted)",
                                ArgMode::Optional,
                            ),
                        ],
                    ),
                ),
                cmd(
                    "export",
                    "print stored credentials, including secrets, as JSON",
                    with(
                        vec![],
                        vec![arg(
                            "target",
                            "target",
                            "Integration ID or name (exports every integration when omitted)",
                            ArgMode::Optional,
                        )],
                    ),
                ),
                cmd(
                    "import",
                    "import credentials exported by auth export",
                    with(
                        vec![],
                        vec![arg("file", "file", "JSON file to import (reads stdin when omitted)", ArgMode::Optional)],
                    ),
                ),
                cmd(
                    "switch",
                    "switch the active account for an integration",
                    with(
                        vec![],
                        vec![
                            arg("target", "target", "Integration ID or name", ArgMode::Optional),
                            arg(
                                "credential",
                                "credential",
                                "Credential ID or label (opens an account picker when omitted)",
                                ArgMode::Optional,
                            ),
                        ],
                    ),
                ),
            ],
        )
        .globals(server_flags()),
        cmd("login", "Connect an integration (alias for auth login)", login_params()).hidden().globals(server_flags()),
        group(
            "mcp",
            "Manage MCP (Model Context Protocol) servers",
            vec![
                cmd("list", "List configured MCP servers and their status", vec![]).globals(server_flags()),
                cmd(
                    "add",
                    "Add an MCP server to your configuration",
                    vec![
                        arg("name", "name", "Name of the MCP server", ArgMode::Required),
                        arg(
                            "command",
                            "command",
                            "Command and arguments for a local server, passed after --",
                            ArgMode::Variadic { min: 0, max: None },
                        ),
                        string("url", "url").desc("URL for a remote MCP server").p(),
                        flag("header", "header", Prim::KeyValue, Arity::Optional)
                            .desc("HTTP header for a remote server, as name=value")
                            .p(),
                        flag("env", "env", Prim::KeyValue, Arity::Optional)
                            .desc("Environment variable for a local server, as name=value")
                            .p(),
                        boolean("global", "global").desc("Write to the global config instead of the project config").p(),
                    ],
                ),
                cmd("auth", "Authenticate with an OAuth-capable remote MCP server", vec![arg(
                    "name",
                    "name",
                    "Name of the MCP server",
                    ArgMode::Optional,
                )]).globals(server_flags()),
                cmd("logout", "Remove stored OAuth credentials for an MCP server", vec![arg(
                    "name",
                    "name",
                    "Name of the MCP server",
                    ArgMode::Required,
                )]).globals(server_flags()),
            ],
        ),
        group(
            "plugin",
            "Manage plugins",
            vec![
                cmd("list", "List plugins", vec![boolean("builtin", "builtin").desc("Include built-in server plugins").p()])
                    .globals(server_flags()),
                cmd("add", "Install a plugin and add it to the global configuration", vec![arg(
                    "package",
                    "package",
                    "npm registry or Git package specifier",
                    ArgMode::Required,
                )]),
                cmd("check", "Check package plugins for updates", vec![arg(
                    "target",
                    "target",
                    "Configured package target",
                    ArgMode::Optional,
                )]).globals(server_flags()),
                cmd("update", "Update package plugins", vec![arg(
                    "target",
                    "target",
                    "Configured package target; omit to update all outdated plugins",
                    ArgMode::Optional,
                )]).globals(server_flags()),
                cmd("remove", "Remove a plugin from global configuration", vec![arg(
                    "package",
                    "package",
                    "configured package specifier",
                    ArgMode::Required,
                )]),
            ],
        ),
        cmd("models", "List all available models", vec![]).globals(server_flags()),
        cmd(
            "stats",
            "Show shareable usage statistics",
            with(
                vec![],
                vec![
                    flag("days", "days", Prim::Int(IntCheck::Min(0)), Arity::Optional).desc("Show the last N days; 0 means today").p(),
                    flag("year", "year", Prim::Int(IntCheck::Between(1970, 9999)), Arity::Optional).desc("Show a calendar year").p(),
                    boolean("all", "all").desc("Show lifetime statistics").p(),
                    string("project", "project").desc("Filter by project ID, or use \".\" for the current project").p(),
                    boolean("models", "models").desc("Show model usage").p(),
                    boolean("tools", "tools").desc("Show tool reliability").p(),
                    boolean("cost", "cost").desc("Show cost and token details").p(),
                    boolean("full", "full").desc("Show every detailed section").p(),
                    flag("limit", "limit", Prim::Int(IntCheck::Min(1)), Arity::Default("5"))
                        .desc("Number of rows in detailed sections")
                        .p(),
                    boolean("json", "json").desc("Output statistics as JSON").p(),
                ],
            ),
        )
        .globals(server_flags()),
        cmd(
            "mini",
            "Start the minimal interactive interface",
            with(
                vec![],
                vec![
                    continue_flag(),
                    session_flag(),
                    boolean("fork", "fork").desc("Fork the session when continuing").p(),
                    flag("replay", "replay", Prim::Bool, Arity::Optional)
                        .desc("Restore session history on resume and resize (disable with --no-replay)")
                        .p(),
                    flag("replayLimit", "replay-limit", Prim::Int(IntCheck::None), Arity::Optional)
                        .desc("Limit replay to the newest N messages (default: 200)")
                        .p(),
                    string("model", "model").alias("m").desc("Model to use in the format provider/model").p(),
                    string("agent", "agent").desc("Agent to use").p(),
                    string("prompt", "prompt").alias("p").desc("Prompt to use").p(),
                    boolean("demo", "demo").hidden().p(),
                ],
            ),
        )
        .globals(server_flags()),
        cmd(
            "run",
            "Run OpenCode with a message",
            with(
                with(
                    vec![],
                    vec![
                        arg("message", "message", "Message to send", ArgMode::Variadic { min: 0, max: None }),
                        continue_flag(),
                        session_flag(),
                        boolean("fork", "fork").desc("Fork the session before continuing").p(),
                        optional_value("worktree", "worktree", "name")
                            .alias("w")
                            .desc("Start a new session in a new git worktree, optionally with this name")
                            .p(),
                        string("model", "model").alias("m").desc("Model to use in the format provider/model#variant").p(),
                        string("agent", "agent").desc("Agent to use").p(),
                        format(&["default", "json"], "default"),
                        flag("file", "file", Prim::Str, Arity::Many { max: Some(100) }).alias("f").desc("File to attach to the message").p(),
                        string("title", "title").desc("Session title").p(),
                        boolean("archived", "archived")
                            .desc("Create the session archived so it stays out of session lists (useful for scripted or CI runs)")
                            .p(),
                        boolean("thinking", "thinking").desc("Show thinking blocks").p(),
                    ],
                ),
                permission_params(),
            ),
        )
        .globals(server_flags()),
        group(
            "session",
            "Manage sessions",
            vec![
                cmd(
                    "list",
                    "List top-level sessions in the current project, newest first",
                    with(
                        vec![],
                        vec![
                            flag("maxCount", "max-count", Prim::Int(IntCheck::Min(1)), Arity::Optional)
                                .alias("n")
                                .desc("Limit to N most recent sessions (default: 100)")
                                .p(),
                            format(&["table", "json"], "table"),
                        ],
                    ),
                ),
                cmd(
                    "delete",
                    "Delete a session and its child sessions",
                    with(vec![], vec![arg("sessionID", "sessionID", "Session ID to delete", ArgMode::Required)]),
                ),
                cmd(
                    "export",
                    "Export session data as JSON",
                    with(
                        vec![],
                        vec![
                            arg("session", "session", "Session ID to export", ArgMode::Optional),
                            boolean("sanitize", "sanitize").desc("Redact sensitive transcript and file data").p(),
                        ],
                    ),
                ),
                cmd(
                    "import",
                    "Import session data from a JSON file or URL",
                    with(
                        vec![],
                        vec![
                            arg("file", "file", "JSON file or URL to import", ArgMode::Required),
                            string("directory", "directory").desc("Directory in which to import the session").p(),
                        ],
                    ),
                ),
            ],
        )
        .globals(server_flags()),
        group(
            "service",
            "Manage the background server",
            vec![
                cmd("start", "Start the background server", vec![]),
                cmd("restart", "Restart the background server", vec![]),
                cmd("status", "Show background server status", vec![]),
                cmd("stop", "Stop the background server", vec![]),
                cmd("get", "Get service configuration", vec![
                    arg("key", "key", "Service setting or env", ArgMode::Optional),
                    arg("name", "name", "Environment variable name", ArgMode::Optional),
                ]),
                cmd("set", "Set service configuration", vec![
                    arg("key", "key", "Service setting or env", ArgMode::Required),
                    arg("value", "value", "Setting value or environment variable name", ArgMode::Required),
                    arg("nestedValue", "env-value", "Environment variable value", ArgMode::Optional),
                ]),
                cmd("unset", "Unset service configuration", vec![
                    arg("key", "key", "Service setting or env", ArgMode::Required),
                    arg("name", "name", "Environment variable name", ArgMode::Optional),
                ]),
            ],
        ),
        cmd("reload", "Reload configuration", vec![]).globals(server_flags()),
        group(
            "machine",
            "Manage remote machines",
            vec![
                cmd("add", "Add a machine and print a one-time join string", vec![
                    arg("name", "name", "Name of the machine", ArgMode::Required),
                    server_url_flag("Use an external HTTP(S) server URL in the join string"),
                    boolean("replace", "replace").desc("Replace the key of an already-paired machine").p(),
                ]),
                cmd("list", "List machines", vec![]),
                cmd("remove", "Remove a machine", vec![arg("name", "name", "Name of the machine", ArgMode::Required)]),
                cmd("update", "Update a machine's worker", vec![
                    arg("name", "name", "Name of the machine", ArgMode::Optional),
                    boolean("all", "all").desc("Update every online machine").p(),
                    string("to", "to")
                        .desc("Worker version to update to, such as 0.2.0 (default: the one this server recommends)")
                        .p(),
                    boolean("force", "force")
                        .desc("Stop running commands and port forwards instead of waiting for them")
                        .p(),
                    boolean("wait", "wait")
                        .desc("Wait until each machine reconnects on the new version")
                        .p(),
                ]),
            ],
        )
        .globals(server_flags()),
        cmd("pair", "Print one-time links to connect a browser or app", vec![
            server_url_flag("Use an external HTTP(S) server URL in pairing links"),
            boolean("remote", "remote")
                .desc("Pair through the OpenTunnel remote address, enabling remote access if needed (exposes the server to the internet)")
                .p(),
            boolean("yes", "yes")
                .alias("y")
                .desc("Accept exposing the server to the internet when --remote enables remote access for the first time (required without an interactive terminal)")
                .p(),
        ]),
        cmd("serve", "Start the v2 API and web server", vec![
            string("hostname", "hostname").p(),
            flag("port", "port", Prim::Int(IntCheck::None), Arity::Optional).p(),
            flag("cors", "cors", Prim::NonEmpty, Arity::Many { max: None })
                .desc("Additional allowed CORS origin (repeat for multiple origins)")
                .p(),
            boolean("service", "service").p(),
            boolean("stdio", "stdio").p(),
        ]),
    ];
    root
}
