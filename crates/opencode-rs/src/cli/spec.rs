//! The command tree (`cli/src/commands/commands.ts`), declared as data so the Effect-CLI
//! compatible parser (`parse.rs`) and help renderer (`help.rs`) can walk it.

/// Value primitive of a flag or argument (`effect/cli` `Primitive`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Prim {
    Bool,
    Str,
    /// `Flag.Int`, optionally checked (`Schema.Int.check(...)`).
    Int(IntCheck),
    Choice(&'static [&'static str]),
    /// `Flag.KeyValuePair` — collected into one record.
    KeyValue,
    /// `Flag.String` + `Schema.NonEmptyString`.
    NonEmpty,
    /// `serverURLFlag`: `pair --url` and `machine add --url` (`Flag.mapTryCatch(parseServerURL)`).
    ServerUrl,
    /// The global `--server` flag (`Flag.mapTryCatch(inferServerURL)`, v2.4.6 `commands/commands.ts:22-28`): a bare
    /// host gets a scheme inferred.
    InferServerUrl,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IntCheck {
    None,
    Min(i64),
    Between(i64, i64),
}

/// How many values a flag yields (`Flag.withDefault`, `Flag.optional`, `Flag.atMost`, ...).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Arity {
    /// Boolean with default false / string with default.
    Default(&'static str),
    Optional,
    /// `Flag.atMost(n)` (`max`) / `Flag.atLeast(0)`: every occurrence.
    Many {
        max: Option<usize>,
    },
}

#[derive(Debug, Clone)]
pub struct FlagDef {
    /// Input key (TS property name).
    pub key: &'static str,
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub description: Option<&'static str>,
    pub prim: Prim,
    pub arity: Arity,
    pub hidden: bool,
    /// Help metavar overriding the type name (`Flag.withMetavar`).
    pub metavar: Option<&'static str>,
    /// The raw value of a bare flag (`Flag.withOptionalValue`): the flag never takes the next argument, only an
    /// attached `=value`, and help shows its type as `[=metavar]`.
    pub optional_value: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArgMode {
    Required,
    Optional,
    Variadic { min: usize, max: Option<usize> },
}

#[derive(Debug, Clone)]
pub struct ArgDef {
    pub key: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub prim: Prim,
    pub mode: ArgMode,
}

#[derive(Debug, Clone)]
pub enum Param {
    Flag(FlagDef),
    Arg(ArgDef),
}

#[derive(Debug, Clone)]
pub struct Cmd {
    pub name: &'static str,
    pub alias: Option<&'static str>,
    pub description: &'static str,
    pub params: Vec<Param>,
    pub subcommands: Vec<Cmd>,
    /// Whether a handler is registered (`$` for groups).
    pub handler: bool,
    /// `Command.withGlobalFlags`: settings accepted anywhere on this command and its descendants.
    pub globals: Vec<FlagDef>,
    /// `Command.unlisted` (`hidden` in `Spec.make`): still parses, but stays out of its parent's help,
    /// completions, typo suggestions and wizard.
    pub hidden: bool,
}

impl Cmd {
    pub fn flags(&self) -> impl Iterator<Item = &FlagDef> {
        self.params.iter().filter_map(|p| match p {
            Param::Flag(f) => Some(f),
            _ => None,
        })
    }
    pub fn args(&self) -> impl Iterator<Item = &ArgDef> {
        self.params.iter().filter_map(|p| match p {
            Param::Arg(a) => Some(a),
            _ => None,
        })
    }
    pub fn find(&self, name: &str) -> Option<&Cmd> {
        self.subcommands
            .iter()
            .find(|c| c.name == name || c.alias == Some(name))
    }
    /// The subcommands help, completions, typo suggestions and the wizard show.
    pub fn listed(&self) -> impl Iterator<Item = &Cmd> {
        self.subcommands.iter().filter(|c| !c.hidden)
    }
    fn globals(mut self, g: Vec<FlagDef>) -> Cmd {
        self.globals = g;
        self
    }
    fn hidden(mut self) -> Cmd {
        self.hidden = true;
        self
    }
}

// ---------------------------------------------------------------------------------------------
// builders

fn flag(key: &'static str, name: &'static str, prim: Prim, arity: Arity) -> FlagDef {
    FlagDef {
        key,
        name,
        alias: None,
        description: None,
        prim,
        arity,
        hidden: false,
        metavar: None,
        optional_value: None,
    }
}

impl FlagDef {
    fn alias(mut self, a: &'static str) -> Self {
        self.alias = Some(a);
        self
    }
    fn desc(mut self, d: &'static str) -> Self {
        self.description = Some(d);
        self
    }
    fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }
    pub fn metavar(mut self, m: &'static str) -> Self {
        self.metavar = Some(m);
        self
    }
    fn p(self) -> Param {
        Param::Flag(self)
    }
}

/// `CliFlag.optionalValue(name, metavar)` (`cli/src/framework/flag.ts`): `--name` and `--name=` give `true`,
/// `--name=value` the value; like git's `--color[=when]`, the next argument is never consumed.
fn optional_value(key: &'static str, name: &'static str, metavar: &'static str) -> FlagDef {
    let mut f = flag(key, name, Prim::Str, Arity::Optional).metavar(metavar);
    f.optional_value = Some("");
    f
}

fn boolean(key: &'static str, name: &'static str) -> FlagDef {
    flag(key, name, Prim::Bool, Arity::Default("false"))
}
fn string(key: &'static str, name: &'static str) -> FlagDef {
    flag(key, name, Prim::Str, Arity::Optional)
}
fn arg(key: &'static str, name: &'static str, description: &'static str, mode: ArgMode) -> Param {
    Param::Arg(ArgDef {
        key,
        name,
        description,
        prim: Prim::Str,
        mode,
    })
}

fn cmd(name: &'static str, description: &'static str, params: Vec<Param>) -> Cmd {
    Cmd {
        name,
        alias: None,
        description,
        params,
        subcommands: vec![],
        handler: true,
        globals: vec![],
        hidden: false,
    }
}
fn group(name: &'static str, description: &'static str, subcommands: Vec<Cmd>) -> Cmd {
    Cmd {
        name,
        alias: None,
        description,
        params: vec![],
        subcommands,
        handler: false,
        globals: vec![],
        hidden: false,
    }
}

/// `Standalone` (`GlobalFlag.Setting("standalone")`).
pub fn standalone_flag() -> FlagDef {
    boolean("standalone", "standalone")
        .desc("Run with a private server instead of the background service")
}

/// `Server` (`GlobalFlag.Setting("server")`).
pub fn server_flag() -> FlagDef {
    flag("server", "server", Prim::InferServerUrl, Arity::Optional)
        .desc("Connect to a server URL instead of the background service")
}

/// `ServerFlags`: the server settings, accepted anywhere in the commands that declare them (2.2).
fn server_flags() -> Vec<FlagDef> {
    vec![standalone_flag(), server_flag()]
}

/// `ServerParams`: the root (default TUI) keeps them as its own flags.
fn server_params() -> Vec<Param> {
    server_flags().into_iter().map(FlagDef::p).collect()
}

/// `serverURLFlag(description)`: `--url`, an HTTP(S) server URL without credentials, query or fragment.
fn server_url_flag(description: &'static str) -> Param {
    flag("url", "url", Prim::ServerUrl, Arity::Optional)
        .desc(description)
        .p()
}

fn permission_params() -> Vec<Param> {
    vec![
        boolean("auto", "auto")
            .desc("Auto-approve permissions that are not explicitly denied")
            .p(),
        boolean("yolo", "yolo").hidden().p(),
        boolean("dangerouslySkipPermissions", "dangerously-skip-permissions")
            .hidden()
            .p(),
    ]
}

/// `LoginParams`: `auth login` and the hidden top-level `login` shortcut.
fn login_params() -> Vec<Param> {
    vec![
        arg(
            "target",
            "target",
            "Integration ID, name, or well-known provider URL",
            ArgMode::Optional,
        ),
        string("method", "method")
            .desc("Authentication method ID")
            .p(),
        flag(
            "answer",
            "answer",
            Prim::Str,
            Arity::Many { max: Some(100) },
        )
        .desc("Provider form answer (key=value; repeat for multiple fields)")
        .p(),
    ]
}

fn with(mut a: Vec<Param>, b: Vec<Param>) -> Vec<Param> {
    a.extend(b);
    a
}

/// The executable's own name (`OPENCODE_CLI_NAME` build constant upstream).
pub const CLI_NAME: &str = "opencode-rs";

/// `upgrade` texts, verbatim from upstream (`commands.ts`): the wizard
/// prompts and root Command-select render these.
pub const UPGRADE_DESCRIPTION: &str = "Upgrade OpenCode to the latest or a specific version";
pub const METHOD_DESCRIPTION: &str = "Installation method to use";

pub const UPDATER_METHODS: &[&str] =
    &["curl", "npm", "pnpm", "bun", "yarn", "vp", "brew", "winget"];
pub const PATH_NAMES: &[&str] = &[
    "db", "home", "data", "config", "cache", "state", "tmp", "bin", "log", "repos",
];

/// Global flags (`GlobalFlag.BuiltIns` + the app's `--print-logs`), in help order.
pub fn global_flags() -> Vec<FlagDef> {
    vec![
        boolean("help", "help")
            .alias("h")
            .desc("Show help information"),
        boolean("version", "version")
            .alias("v")
            .desc("Show version information"),
        boolean("wizard", "wizard").desc("Start wizard mode for a command"),
        flag(
            "completions",
            "completions",
            Prim::Choice(&["bash", "zsh", "fish", "powershell", "sh", "pwsh"]),
            Arity::Optional,
        )
        .metavar("<bash|zsh|fish|powershell|sh|pwsh>")
        .desc("Print shell completion script"),
        flag(
            "logLevel",
            "log-level",
            Prim::Choice(&[
                "all", "trace", "debug", "info", "warn", "warning", "error", "fatal", "none",
            ]),
            Arity::Optional,
        )
        .desc("Sets the minimum log level")
        .metavar("<all|trace|debug|info|warn|warning|error|fatal|none>"),
        boolean("printLogs", "print-logs")
            .desc("Print logs to stderr (server logs require --standalone)"),
    ]
}

mod root;

pub use root::root;
