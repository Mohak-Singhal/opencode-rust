//! `serve`, the default command (the TUI) and `mini`, with the service and updater hooks the TUI
//! is given.

use oc_util::Global;

use super::cwd;
use crate::cli::parse::Input;
use crate::connection::{Args, Mismatch};
use crate::term::write_stderr;
use crate::{connection, service};

pub(super) async fn serve(global: &Global, input: &Input) -> anyhow::Result<i32> {
    let (svc, stdio) = (input.flag("service"), input.flag("stdio"));
    if svc && stdio {
        anyhow::bail!("--service and --stdio cannot be combined");
    }
    let cors = input.list("cors");
    crate::serve::run(
        global,
        crate::serve::Options {
            mode: if svc {
                crate::serve::Mode::Service
            } else if stdio {
                crate::serve::Mode::Stdio
            } else {
                crate::serve::Mode::Default
            },
            hostname: input.str("hostname"),
            port: input.int("port"),
            cors: (!cors.is_empty()).then_some(cors),
        },
    )
    .await
}

fn on_start(reason: service::StartReason, previous: Option<&str>) {
    tracing::info!(
        reason = reason.as_str(),
        previousVersion = previous.unwrap_or(""),
        "background service starting"
    );
    write_stderr(match reason {
        service::StartReason::VersionMismatch => {
            "Restarting background server (version mismatch)...\n"
        }
        service::StartReason::Missing => "Starting background server...\n",
    });
}

fn tui_options(
    input: &Input,
    server: &connection::Resolved,
    requested_server: bool,
) -> oc_tui::TuiOptions {
    oc_tui::TuiOptions {
        url: server.endpoint.url.clone(),
        password: server.endpoint.password.clone(),
        directory: cwd(),
        session: input.str("session"),
        continue_last: input.flag("continue"),
        fork: input.flag("fork"),
        prompt: input.str("prompt"),
        model: input.str("model"),
        agent: input.str("agent"),
        auto: input.flag("auto") || input.flag("yolo") || input.flag("dangerouslySkipPermissions"),
        channel: std::env::var("OPENCODE_TUI_CHANNEL")
            .unwrap_or_else(|_| oc_util::version::CHANNEL.to_string()),
        version: oc_util::version::VERSION.to_string(),
        environment: if requested_server {
            Default::default()
        } else {
            connection::session_env().into_iter().collect()
        },
        service: server.service.clone().map(service_hooks),
        updater: None,
        // Managed and standalone servers run here; an explicit --server may be on another machine.
        local_server: !requested_server,
    }
}

/// `server.service` for the TUI (`handlers/default.ts`, `handlers/mini.ts`): `reconnect` runs
/// `Service.ensure` again, `restart` stops the service and ensures a new one.
fn service_hooks(options: service::EnsureOptions) -> oc_tui::ServiceHooks {
    fn endpoint(e: crate::client::Endpoint) -> oc_tui::api::Endpoint {
        oc_tui::api::Endpoint {
            url: e.url,
            password: e.password,
        }
    }
    let reconnect = std::sync::Arc::new(options);
    let restart = reconnect.clone();
    oc_tui::ServiceHooks {
        reconnect: std::sync::Arc::new(move || {
            let o = reconnect.clone();
            Box::pin(async move { connection::reconnect(&o).await.map(endpoint) })
        }),
        restart: std::sync::Arc::new(move || {
            let o = restart.clone();
            Box::pin(async move { connection::restart(&o).await.map(endpoint) })
        }),
    }
}

/// `$` — the TUI (`handlers/default.ts`).
pub(super) async fn default_command(global: &Global, input: &Input) -> anyhow::Result<i32> {
    if let Some(dir) = input.str("directory") {
        // `opencode-rs login` reads as a mistyped command more often than a directory, so answer with help, not ENOENT.
        if !tokio::fs::metadata(&dir).await.is_ok_and(|m| m.is_dir()) {
            let message = format!("No directory or command named \"{dir}\"");
            return Err(crate::cli::show_help(
                &[crate::cli::spec::CLI_NAME],
                vec![crate::cli::parse::CliError::Validation { message }],
            ));
        }
        std::env::set_current_dir(&dir).map_err(|e| anyhow::anyhow!("{e}: chdir '{dir}'"))?;
    }
    let requested = input.str("server");
    let cb = on_start;
    let server = connection::resolve(
        global,
        Args {
            server: requested.clone(),
            standalone: input.flag("standalone"),
            mismatch: Some(Mismatch::Replace),
            autostart: None,
            on_start: Some(&cb),
        },
    )
    .await?;
    let mut opts = tui_options(input, &server, requested.is_some());
    opts.updater = Some(updater_hooks(global));
    let code = oc_tui::run(opts).await?;
    drop(server);
    Ok(code)
}

/// `updater` for the TUI (`handlers/default.ts`): the background check runs now and every 10 minutes (the
/// release lookup itself happens at most once a day), and `/update` checks and installs on demand. Checks and
/// installs take turns.
fn updater_hooks(global: &Global) -> oc_tui::UpdaterHooks {
    use crate::release::{self, Outcome};
    let (tx, notices) = tokio::sync::watch::channel(None);
    let turn = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let source = release::Source::from_env();
    {
        let (global, source, turn) = (global.clone(), source.clone(), turn.clone());
        tokio::spawn(async move {
            loop {
                // Background auto-update must never bypass package-manager
                // ownership (or overwrite a source build): only a native
                // standalone/curl installation may be auto-updated in place.
                let blocked = !matches!(
                    super::upgrade::ownership(&source.installed),
                    super::upgrade::Ownership::Native
                );
                let result = if blocked {
                    None
                } else {
                    let _turn = turn.lock().await;
                    release::run(&global, &source, |_| {}).await
                };
                let notice = match result {
                    Some(Outcome::Available(v)) => Some(oc_tui::UpdateNotice::Available(v)),
                    Some(Outcome::Installed(v)) => Some(oc_tui::UpdateNotice::Installed(v)),
                    _ => None,
                };
                if notice.is_some() && *tx.borrow() != notice {
                    let _ = tx.send(notice);
                }
                tokio::time::sleep(std::time::Duration::from_secs(10 * 60)).await;
            }
        });
    }
    let error = |e: release::UpgradeError| {
        anyhow::anyhow!("{}. {}", e.title.trim_end_matches('.'), e.detail)
    };
    let (progress_tx, progress_rx) = tokio::sync::watch::channel(None);
    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (check_source, check_turn) = (source.clone(), turn.clone());
    let (apply_global, apply_turn) = (global.clone(), turn);
    let apply_cancel = cancel.clone();
    oc_tui::UpdaterHooks {
        notices,
        check: std::sync::Arc::new(move || {
            let (source, turn) = (check_source.clone(), check_turn.clone());
            Box::pin(async move {
                let _turn = turn.lock().await;
                Ok(match release::check(&source).await.map_err(error)? {
                    Some(Outcome::Available(v)) => Some(oc_tui::UpdateCheck::Available(v)),
                    Some(Outcome::AvailableWithNotes { version, notes }) => {
                        Some(oc_tui::UpdateCheck::AvailableWithNotes { version, notes })
                    }
                    Some(Outcome::Installed(v)) => Some(oc_tui::UpdateCheck::Installed(v)),
                    Some(Outcome::Unavailable(m)) => Some(oc_tui::UpdateCheck::Unavailable(m)),
                    None => None,
                })
            })
        }),
        apply: std::sync::Arc::new(move |version| {
            let (global, source, turn) = (apply_global.clone(), source.clone(), apply_turn.clone());
            let progress_tx = progress_tx.clone();
            let cancel = apply_cancel.clone();
            Box::pin(async move {
                let _turn = turn.lock().await;
                let _ = progress_tx.send(None);
                // The TUI must obey the same package-manager ownership rule as
                // the CLI; never replace a Homebrew/npm/Bun binary directly,
                // and never overwrite a local/source build.
                match super::upgrade::ownership(&source.installed) {
                    super::upgrade::Ownership::Managed(method) => {
                        let command = super::upgrade::package_upgrade_command(&method);
                        let guidance = command
                            .map(|c| c.join(" "))
                            .unwrap_or_else(|| format!("your {method} package manager"));
                        let _ = progress_tx.send(None);
                        return Err(anyhow::anyhow!(
                            "This installation is managed by {method}. Run `{guidance}` in a terminal, then restart OpenCode Rust. The TUI will not overwrite package-manager files."
                        ));
                    }
                    super::upgrade::Ownership::SourceBuild => {
                        let _ = progress_tx.send(None);
                        return Err(anyhow::anyhow!(
                            "This is a local/source build, not a managed release installation. Rebuild from source with ./run.sh, or install a signed release with install.sh from https://opencode-rs.github.io/."
                        ));
                    }
                    super::upgrade::Ownership::Native => {}
                }
                let result = release::apply_with_progress(
                    &global,
                    &source,
                    &version,
                    &|p| {
                        let _ = progress_tx.send(Some((p.downloaded, p.total)));
                    },
                    &cancel,
                )
                .await
                .map_err(error);
                let _ = progress_tx.send(None);
                result
            })
        }),
        progress: Some(progress_rx),
        cancel: Some(cancel),
    }
}

pub(super) async fn mini(global: &Global, input: &Input) -> anyhow::Result<i32> {
    if !crate::term::stdout_is_tty() {
        write_stderr("\x1b[91m\x1b[1mError: \x1b[0mopencode-rs mini requires a TTY stdout\n");
        return Ok(1);
    }
    let requested = input.str("server");
    let server = connection::resolve(
        global,
        Args {
            server: requested.clone(),
            standalone: input.flag("standalone"),
            mismatch: Some(Mismatch::Replace),
            autostart: None,
            on_start: None,
        },
    )
    .await?;
    if let Some(m) = input.str("model")
        && crate::run::parse_model(&m).is_err()
    {
        write_stderr(
            "\x1b[91m\x1b[1mError: \x1b[0m--model must use the format provider/model[#variant]\n",
        );
        return Ok(1);
    }
    let opts = tui_options(input, &server, server.service.is_none());
    let code = oc_tui::run_mini(
        opts,
        oc_tui::MiniOptions {
            replay: input.opt_bool("replay"),
            replay_limit: input.int("replayLimit"),
        },
    )
    .await?;
    drop(server);
    Ok(code)
}
