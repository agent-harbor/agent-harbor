// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M6: `ah session attach --split` / `--running` — open the
//! attachment in the user's terminal multiplexer instead of this terminal
//! (`specs/Self-Hosted-Fleet.md` §3.5, `specs/CLI/session.md`).
//!
//! The placed window or pane runs the plain attach, `ah session attach
//! [--server <S>] [--read-only] [--backlog <B>] <ID>`, so everything about
//! reaching and driving the session — server resolution, authentication,
//! reconnecting across server restarts, the detach key — is the one attach
//! runtime ([`crate::session_attach`]), not a second copy of it.
//!
//! **No credential leaves this process.** The pane is given the server the
//! user named (a catalog name or URL), never a key or token: it authenticates
//! the way any `ah` started by this user does (the session `ah login` stored,
//! the catalog entry's `api_key_file`, the user's own environment). An
//! explicit `--api-key`, `--bearer-token` or share `--token` therefore cannot
//! be honoured by a placement and is refused with a message saying so.
//!
//! Placement and idempotence are the library's
//! ([`ah_tui_multiplexer::open_or_focus_attach`]): the same `SplitMode`
//! algorithm the dashboard's session launcher uses, and a pane marker that
//! identifies a pane already attached to a session.

#![allow(clippy::disallowed_methods)] // The command's results are its stdout.

use std::path::Path;

use ah_domain_types::{MultiplexerType, SplitMode};
use ah_mux_core::Multiplexer;
use ah_tui_multiplexer::{
    AttachPlacement, AttachPlacementRequest, AwMultiplexer, find_attach_placement,
    open_or_focus_attach,
};
use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::rest_cli::RestTargetArgs;
use crate::session_cmd::{
    SessionAttachArgs, attach_server_choice, local_daemon_origin_holding, session_exists_in_fleet,
    unauthorized_message,
};

/// `--split <MODE>`: the CLI spelling of [`SplitMode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum AttachSplit {
    /// A new full window named after the session.
    None,
    /// Split the current window, new pane below.
    Horizontal,
    /// Split the current window, new pane beside.
    Vertical,
    /// Split the current window in the direction the multiplexer chooses.
    Auto,
}

impl From<AttachSplit> for SplitMode {
    fn from(split: AttachSplit) -> Self {
        match split {
            AttachSplit::None => SplitMode::None,
            AttachSplit::Horizontal => SplitMode::Horizontal,
            AttachSplit::Vertical => SplitMode::Vertical,
            AttachSplit::Auto => SplitMode::Auto,
        }
    }
}

/// `--multiplexer <NAME>`, spelled as the configuration spells it.
pub fn parse_multiplexer(value: &str) -> std::result::Result<MultiplexerType, String> {
    value.parse()
}

/// The command line a placed pane runs: the plain attach, addressed at
/// `server`, with this binary's absolute path so the pane does not depend on
/// `PATH`. Every argument is shell-quoted (the multiplexers run it through a
/// shell).
pub fn pane_attach_command(
    ah: &Path,
    server: Option<&str>,
    read_only: bool,
    backlog: Option<&str>,
    session_id: &str,
) -> String {
    let ah = ah.to_string_lossy();
    let mut argv: Vec<&str> = vec![ah.as_ref(), "session", "attach"];
    if let Some(server) = server {
        argv.extend(["--server", server]);
    }
    if read_only {
        argv.push("--read-only");
    }
    if let Some(backlog) = backlog {
        argv.extend(["--backlog", backlog]);
    }
    // `--` so a session id can never be taken for a flag.
    argv.extend(["--", session_id]);
    shell_words::join(argv)
}

/// Flag combinations clap cannot express. `--executor` only selects sessions
/// for `--running`; clap's `requires` would count `--running`'s default
/// (`false`) as present, so the rule is checked here.
pub fn validate_flags(args: &SessionAttachArgs) -> Result<()> {
    if args.executor.is_some() && !args.running {
        bail!(
            "--executor selects the sessions --running places; pass --running or drop --executor"
        );
    }
    Ok(())
}

/// Refuse what a placed pane cannot be given (see the module documentation).
fn refuse_credentials_on_the_command_line(args: &SessionAttachArgs) -> Result<()> {
    if args.rest.api_key.is_some() || args.rest.bearer_token.is_some() {
        bail!(
            "--split and --running never pass a credential to the pane they open, so an explicit \
             --api-key or --bearer-token cannot be used with them. Sign in with \
             `ah login --server <NAME|URL>`, or give the server's `[servers.<name>]` entry an \
             `api_key_file`"
        );
    }
    if args.token.is_some() {
        bail!(
            "a share token is a credential and is never put on a pane's command line; run \
             `ah session attach --token <TOKEN> <SESSION_ID>` inside the pane instead"
        );
    }
    Ok(())
}

/// The multiplexer the placement goes to: `--multiplexer`, else the
/// configured `terminal-multiplexer` (or the TUI's `multiplexer`), else the
/// one this command runs in.
fn user_multiplexer(
    config: &Config,
    explicit: Option<MultiplexerType>,
) -> Result<AwMultiplexer<Box<dyn Multiplexer + Send + Sync>>> {
    let tui = config.tui();
    let configured = tui.terminal_multiplexer.as_deref().or(tui.multiplexer.as_deref());
    let detected = ah_tui_multiplexer::determine_multiplexer_choice(
        &ah_mux::detection::detect_terminal_environments(),
    );
    let choice = ah_tui_multiplexer::resolve_user_multiplexer_type(explicit, configured, &detected)
        .map_err(anyhow::Error::msg)?;
    let mux = ah_tui_multiplexer::build_user_multiplexer(choice).map_err(anyhow::Error::msg)?;
    Ok(AwMultiplexer::new(mux))
}

/// Make sure `session_id` is somewhere an attach can reach before opening a
/// window for it, so a mistyped id is an error here rather than a pane that
/// prints one and dies.
async fn ensure_attachable(
    config: &Config,
    rest: &RestTargetArgs,
    server: Option<&str>,
    session_id: &str,
    connect_timeout: std::time::Duration,
) -> Result<()> {
    if crate::session_cmd::discover_session_socket(session_id, None).is_ok() {
        return Ok(());
    }
    match server {
        Some(server) => {
            let target = rest.client_for_server(server, config)?;
            let origin = target.base_url().as_str().trim_end_matches('/').to_string();
            let mut backoff = crate::session_attach::FirstConnectBackoff::new(connect_timeout);
            if !session_exists_in_fleet(&target, session_id, &origin, &mut backoff).await? {
                bail!("the server at {origin} has no session {session_id}");
            }
        }
        None => {
            if local_daemon_origin_holding(config, rest, session_id).await.is_none() {
                bail!(
                    "no session {session_id} on this machine; pass --server <NAME|URL> to attach \
                     to a session in your fleet"
                );
            }
        }
    }
    Ok(())
}

/// One line saying what happened, naming the multiplexer and where.
fn describe(mux_id: &str, session_id: &str, outcome: &AttachPlacement) -> String {
    match outcome {
        AttachPlacement::Focused { window, pane } => match pane {
            Some(pane) => format!(
                "Session {session_id} is already attached in {mux_id} window {window} (pane \
                 {pane}); focused it."
            ),
            None => format!(
                "Session {session_id} is already attached in {mux_id} window {window}; focused it."
            ),
        },
        AttachPlacement::Opened {
            window,
            pane,
            split_mode,
            split_fallback,
            ..
        } => {
            let place = match split_mode {
                SplitMode::None => format!("a new {mux_id} window {window}"),
                _ => format!("a new {mux_id} pane {pane} of window {window}"),
            };
            let mut line = match split_fallback {
                Some(why) => format!(
                    "Attached session {session_id} in {place} (the split was not possible: {why})."
                ),
                None => format!("Attached session {session_id} in {place}."),
            };
            if !outcome.will_be_found_again() {
                line.push_str(&format!(
                    "\nWarning: {mux_id} cannot mark this pane, so placing session {session_id} \
                     again opens another pane instead of focusing this one; `--split none` opens \
                     a window, which is found again by its title."
                ));
            }
            line
        }
    }
}

/// `ah session attach --split <MODE> <ID>`.
pub async fn attach_placed(
    config: &Config,
    args: &SessionAttachArgs,
    split_mode: SplitMode,
) -> Result<()> {
    refuse_credentials_on_the_command_line(args)?;
    let session_id = args.session_id.as_deref().context("--split needs a session id")?;
    let server = attach_server_choice(config, &args.rest);
    ensure_attachable(
        config,
        &args.rest,
        server.as_deref(),
        session_id,
        args.connect_timeout
            .unwrap_or(crate::session_attach::DEFAULT_FIRST_CONNECT_DEADLINE),
    )
    .await?;

    let mux = user_multiplexer(config, args.multiplexer.clone())?;
    let ah = std::env::current_exe().context("resolve this ah binary for the pane")?;
    let cwd = std::env::current_dir().context("read the current directory")?;
    let command = pane_attach_command(
        &ah,
        server.as_deref(),
        args.read_only,
        args.backlog.as_deref(),
        session_id,
    );
    let outcome = open_or_focus_attach(
        &mux,
        &AttachPlacementRequest {
            session_id,
            command: &command,
            cwd: &cwd,
            split_mode,
            title: args.title.as_deref(),
            focus: true,
        },
    )
    .with_context(|| format!("placing the attachment in {}", mux.inner().id()))?;
    println!("{}", describe(mux.inner().id(), session_id, &outcome));
    Ok(())
}

/// `ah session attach --running [--executor <ID>]`: a placement for every
/// running session that has none yet. Sessions already placed are left as
/// they are (not focused: focusing a dozen windows in turn helps nobody).
pub async fn attach_running(config: &Config, args: &SessionAttachArgs) -> Result<()> {
    use ah_rest_client::RestClientError;

    refuse_credentials_on_the_command_line(args)?;
    let split_mode = args.split.map(SplitMode::from).unwrap_or(SplitMode::None);
    let server = attach_server_choice(config, &args.rest);
    let target = match server.as_deref() {
        Some(server) => args.rest.client_for_server(server, config)?,
        None => args.rest.client_or_observe_local_daemon(config).await?,
    };
    let origin = target.base_url().as_str().trim_end_matches('/').to_string();
    let client = target.rest_client();

    let filters = ah_rest_api_contract::FilterQuery {
        status: Some("running".to_string()),
        // `0` asks for the whole list: a restore must not stop at page one.
        per_page: Some(0),
        ..Default::default()
    };
    let listing = match client.list_sessions(Some(&filters)).await {
        Ok(listing) => listing,
        Err(RestClientError::ServerError { status, .. })
            if status == reqwest::StatusCode::UNAUTHORIZED =>
        {
            bail!("{}", unauthorized_message(&origin, client))
        }
        Err(err) => bail!(
            "could not list the running sessions on {origin}: {}",
            crate::rest_cli::describe_rest_client_error(&err)
        ),
    };

    let mut session_ids = Vec::new();
    for session in listing.items {
        if let Some(wanted) = args.executor.as_deref() {
            let info = client.get_session_info(&session.id).await.map_err(|err| {
                anyhow::anyhow!(
                    "could not read where session {} runs: {}",
                    session.id,
                    crate::rest_cli::describe_rest_client_error(&err)
                )
            })?;
            if info.executor_id.as_deref() != Some(wanted) {
                continue;
            }
        }
        session_ids.push(session.id);
    }

    if session_ids.is_empty() {
        match args.executor.as_deref() {
            Some(executor) => println!("No running sessions on executor {executor} at {origin}."),
            None => println!("No running sessions at {origin}."),
        }
        return Ok(());
    }

    let mux = user_multiplexer(config, args.multiplexer.clone())?;
    let ah = std::env::current_exe().context("resolve this ah binary for the panes")?;
    let cwd = std::env::current_dir().context("read the current directory")?;
    let (mut opened, mut already) = (0usize, 0usize);
    for session_id in &session_ids {
        if find_attach_placement(mux.inner(), session_id, None)
            .with_context(|| format!("looking for an attachment to {session_id}"))?
            .is_some()
        {
            already += 1;
            continue;
        }
        let command = pane_attach_command(
            &ah,
            server.as_deref(),
            args.read_only,
            args.backlog.as_deref(),
            session_id,
        );
        let outcome = open_or_focus_attach(
            &mux,
            &AttachPlacementRequest {
                session_id,
                command: &command,
                cwd: &cwd,
                split_mode,
                title: None,
                // Opening several: leave focus where the user is.
                focus: false,
            },
        )
        .with_context(|| format!("placing the attachment to {session_id}"))?;
        if matches!(outcome, AttachPlacement::Opened { .. }) {
            opened += 1;
        } else {
            already += 1;
        }
        println!("{}", describe(mux.inner().id(), session_id, &outcome));
    }
    println!(
        "{opened} attachment(s) opened, {already} running session(s) already had one ({}).",
        mux.inner().id()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pane runs the plain attach addressed at the server the user named,
    /// quoted for a shell, and nothing that could carry a credential.
    #[test]
    #[serial_test::parallel(env)]
    fn the_pane_runs_the_plain_attach_with_the_server() {
        let command = pane_attach_command(
            Path::new("/opt/ah dir/ah"),
            Some("home-hub"),
            true,
            Some("none"),
            "0f1e-session",
        );
        assert_eq!(
            shell_words::split(&command).expect("a valid shell command line"),
            vec![
                "/opt/ah dir/ah",
                "session",
                "attach",
                "--server",
                "home-hub",
                "--read-only",
                "--backlog",
                "none",
                "--",
                "0f1e-session",
            ]
        );
        assert!(!command.contains("--split") && !command.contains("--running"));
    }

    /// Without a server the pane resolves the session locally, as this
    /// terminal would have.
    #[test]
    #[serial_test::parallel(env)]
    fn without_a_server_the_pane_attaches_locally() {
        let command = pane_attach_command(Path::new("/bin/ah"), None, false, None, "s-1");
        assert_eq!(command, "/bin/ah session attach -- s-1");
    }

    /// A hostile session id stays one argument.
    #[test]
    #[serial_test::parallel(env)]
    fn a_hostile_session_id_is_one_argument() {
        let command = pane_attach_command(Path::new("/bin/ah"), None, false, None, "x; rm -rf ~ #");
        let argv = shell_words::split(&command).expect("valid");
        assert_eq!(argv.last().map(String::as_str), Some("x; rm -rf ~ #"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn split_spellings_map_onto_split_modes() {
        assert_eq!(SplitMode::from(AttachSplit::None), SplitMode::None);
        assert_eq!(
            SplitMode::from(AttachSplit::Horizontal),
            SplitMode::Horizontal
        );
        assert_eq!(SplitMode::from(AttachSplit::Vertical), SplitMode::Vertical);
        assert_eq!(SplitMode::from(AttachSplit::Auto), SplitMode::Auto);
        assert_eq!(parse_multiplexer("wezterm"), Ok(MultiplexerType::WezTerm));
        assert!(parse_multiplexer("not-a-mux").is_err());
    }

    fn args(extra: &[&str]) -> SessionAttachArgs {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            attach: SessionAttachArgs,
        }
        let mut argv = vec!["attach"];
        argv.extend_from_slice(extra);
        Wrapper::try_parse_from(argv).expect("parse").attach
    }

    /// An explicit credential or share token is refused rather than dropped
    /// silently or put on the pane's command line.
    #[test]
    #[serial_test::parallel(env)]
    fn explicit_credentials_are_refused() {
        for extra in [
            &["--split", "none", "--api-key", "k", "s-1"][..],
            &["--split", "none", "--bearer-token", "t", "s-1"][..],
            &["--split", "none", "--token", "st", "s-1"][..],
        ] {
            let err =
                refuse_credentials_on_the_command_line(&args(extra)).expect_err("must be refused");
            let message = err.to_string();
            assert!(message.contains("credential"), "{message}");
        }
        refuse_credentials_on_the_command_line(&args(&["--split", "none", "s-1"]))
            .expect("no credential, nothing to refuse");
    }

    /// The flag set parses as specified: `--running` without an id, an id
    /// otherwise, `--executor` only with `--running`, `--title` only with a
    /// single placement.
    #[test]
    #[serial_test::parallel(env)]
    fn flags_parse_as_specified() {
        use clap::Parser;
        #[derive(clap::Parser)]
        struct Wrapper {
            #[command(flatten)]
            attach: SessionAttachArgs,
        }
        let parse = |extra: &[&str]| {
            let mut argv = vec!["attach"];
            argv.extend_from_slice(extra);
            Wrapper::try_parse_from(argv).map(|w| w.attach)
        };
        let running = parse(&["--running", "--executor", "e-1"]).expect("--running");
        assert!(running.running && running.session_id.is_none());
        assert_eq!(running.executor.as_deref(), Some("e-1"));
        let placed = parse(&[
            "--split",
            "vertical",
            "--title",
            "T",
            "--multiplexer",
            "zellij",
            "s-1",
        ])
        .expect("--split");
        assert_eq!(placed.split, Some(AttachSplit::Vertical));
        assert_eq!(placed.multiplexer, Some(MultiplexerType::Zellij));
        assert!(parse(&[]).is_err(), "an id or --running is required");
        let lone_executor =
            parse(&["--executor", "e-1", "s-1"]).expect("clap leaves this to validate_flags");
        assert!(
            validate_flags(&lone_executor).is_err(),
            "--executor needs --running"
        );
        validate_flags(&running).expect("--running --executor is valid");
        assert!(
            parse(&["--running", "s-1"]).is_err(),
            "--running takes no id"
        );
        assert!(
            parse(&["--title", "T", "s-1"]).is_err(),
            "--title needs --split"
        );
        assert!(
            parse(&["--running", "--split", "none", "--title", "T"]).is_err(),
            "one title cannot name every window"
        );
    }
}
