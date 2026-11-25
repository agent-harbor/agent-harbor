// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The enrollment half of `ah login` (Login-First-Onboarding M6;
//! `specs/CLI/login.md` § Planned Changes).
//!
//! `ah enroll` was folded into `ah login`, so one command connects a machine
//! to a hub whether a person signs in or an operator enrolls a host
//! unattended. This module is the `ah login` surface of that:
//!
//! - the **unattended form** — `ah login --bootstrap-token[-file]`, the
//!   identity-provider options, `--fleet-url`, `--unless-enrolled` — which
//!   writes (or promotes) an operator enrollment row and never signs a person
//!   in;
//! - the **enrollment subcommands** — `ah login list | status | pause |
//!   resume | set-default | reload | share --team | service …`.
//!
//! The registry operations themselves live in [`crate::enroll`], shared with
//! `ah logout --enrollment` and the daemons that read the same registry.
//!
//! Who may use the operator forms is decided where it is today
//! (Executor-Enrollment.md §2.3.1): the enrollment registry and the
//! enrollment-agent's control socket are group-owned by `ah-enroll-admin`, so
//! a caller outside that group cannot write the registry or reach the socket,
//! whichever command it runs.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};

use crate::config::ConfigResult;
use crate::enroll::paths::EnrollmentPaths;
use crate::enroll::{DaemonArgs, PauseArgs, ResumeArgs, SetDefaultArgs, ShareArgs, StatusArgs};

/// Where the enrollment registry and the enrollment-agent's control socket
/// live, for the commands that manage enrollments. The defaults are the ones
/// every process on the host resolves (`EnrollmentPaths::resolve_for_host`);
/// the flags exist for hosts and tests that relocate them.
#[derive(Debug, Clone, Default, Args)]
pub struct EnrollmentLocationArgs {
    /// Override the enrollment state directory (registry and per-enrollment
    /// identities). Defaults to `[enrollment] state-dir`, else
    /// `$XDG_STATE_HOME/agent-harbor/enrollment-daemon`.
    #[arg(long = "state-dir", global = true, value_name = "PATH")]
    pub state_dir: Option<PathBuf>,

    /// Override the enrollment-agent's control socket. Defaults to
    /// `$XDG_RUNTIME_DIR/agent-harbor/enrollment-daemon.ctl.sock`.
    #[arg(long = "control-socket", global = true, value_name = "PATH")]
    pub control_socket: Option<PathBuf>,
}

impl EnrollmentLocationArgs {
    /// Resolve the enrollment paths every process on this host agrees on, with
    /// these flags taking precedence.
    pub fn resolve(&self, config: &ConfigResult) -> Result<EnrollmentPaths> {
        EnrollmentPaths::resolve_for_host(
            &config.resolved_json,
            self.state_dir.as_deref(),
            self.control_socket.as_deref(),
        )
        .context("resolve enrollment-daemon paths")
    }
}

/// `ah login <SUBCOMMAND>`: manage this machine's enrollments.
#[derive(Debug, Clone, Subcommand)]
pub enum LoginCommands {
    /// Print one row per enrollment: state, source (`auto` = made by signing
    /// in, `operator` = made unattended) and server.
    List,
    /// Each enrollment's connection: the address it dials, how long it has
    /// been connecting and on which attempt, and when its identity expires.
    /// Automatic enrollments are answered by the daemon that runs them.
    /// With `--server <name>`: this host's user login on that hub instead
    /// (`active`, `none` or `ended`) and the daemon's connection to it.
    Status(LoginStatusArgs),
    /// Approve (or `--deny`) a host's login request by its user code, as the
    /// user this machine is logged in as (Hub-User-Login.md HUL-AREQ3). The
    /// requesting device's name, enrolment identity and address are shown
    /// first.
    Approve(ApproveArgs),
    /// List your logins on a hub (one per host you logged in), or revoke one
    /// with `ah login sessions revoke <id>` (Hub-User-Login.md HUL-AREQ4).
    Sessions(SessionsArgs),
    /// Pause an enrollment: keep its configuration, disconnect.
    Pause(PauseArgs),
    /// Resume a paused enrollment.
    Resume(ResumeArgs),
    /// Mark which enrollment local sessions use by default.
    SetDefault(SetDefaultArgs),
    /// Make the enrollment-agent re-read the enrollment registry now.
    Reload,
    /// Widen an owner-scoped (automatic) enrollment to a team.
    Share(ShareArgs),
    /// The enrollment service unit (`ah server enrollment-agent` under
    /// systemd / launchd / SCM): `enable`, `disable`, `status`, `restart`,
    /// `set`.
    Service(DaemonArgs),
}

/// `ah login status [NAME] [--server <name>] [--json]`.
#[derive(Debug, Clone, Args)]
pub struct LoginStatusArgs {
    #[command(flatten)]
    pub enrollments: StatusArgs,

    /// Report this host's user login on the hub NAME (a catalog name or an
    /// http(s) URL) instead of the enrollments.
    #[arg(long = "server", value_name = "NAME")]
    pub server: Option<String>,
}

/// `ah login approve <USER_CODE> --server <name> [--deny] [--yes] [--json]`.
#[derive(Debug, Clone, Args)]
pub struct ApproveArgs {
    /// The code the logging-in host shows (eight letters, such as BCDF-GHJK).
    pub user_code: String,

    /// The hub the request was made to (a catalog name or an http(s) URL).
    #[arg(long = "server", value_name = "NAME")]
    pub server: Option<String>,

    /// Deny the request instead of approving it.
    #[arg(long = "deny")]
    pub deny: bool,

    /// Decide without asking for confirmation. Required when stdin is not a
    /// terminal: the approval is a person's decision.
    #[arg(long = "yes", short = 'y')]
    pub yes: bool,

    /// Emit the decided request as JSON.
    #[arg(long = "json")]
    pub json: bool,
}

/// `ah login sessions [--server <name>] [--json] [revoke <ID>]`.
#[derive(Debug, Clone, Args)]
pub struct SessionsArgs {
    #[command(subcommand)]
    pub command: Option<SessionsCommand>,

    /// The hub (a catalog name or an http(s) URL). Its own id: clap copies
    /// a global argument's value to a parent argument of the same id, which
    /// would hand it to `ah login`'s sign-in `--server` as well.
    #[arg(
        long = "server",
        value_name = "NAME",
        global = true,
        id = "sessions_server"
    )]
    pub server: Option<String>,

    /// Emit JSON.
    #[arg(long = "json", global = true)]
    pub json: bool,
}

/// `ah login sessions <SUBCOMMAND>`.
#[derive(Debug, Clone, Subcommand)]
pub enum SessionsCommand {
    /// Revoke the login ID (from `ah login sessions`): the host it was
    /// granted to is logged out at its next request.
    Revoke {
        /// The login's id.
        id: String,
    },
}

/// Run an `ah login` enrollment subcommand.
pub async fn run_command(
    command: LoginCommands,
    location: &EnrollmentLocationArgs,
    json: bool,
    config: &ConfigResult,
) -> Result<()> {
    let paths = location.resolve(config)?;
    match command {
        LoginCommands::List => crate::enroll::run_list(&paths).await,
        LoginCommands::Status(LoginStatusArgs {
            mut enrollments,
            server,
        }) => {
            enrollments.json |= json;
            match server {
                Some(server) => {
                    super::user_login_cmd::run_status(&server, enrollments.json, config).await
                }
                None => {
                    // Self-Hosted-Fleet.md §3.2.2: the declared vault join's last
                    // pass, read from its status record without the daemon.
                    let vault_join = crate::login::credentials_dir(config)
                        .ok()
                        .and_then(|dir| crate::fleet::vault_join::read_status(&dir));
                    crate::enroll::run_status(&paths, enrollments, vault_join.as_ref()).await
                }
            }
        }
        LoginCommands::Approve(mut args) => {
            args.json |= json;
            super::user_login_cmd::run_approve(args, config).await
        }
        LoginCommands::Sessions(mut args) => {
            args.json |= json;
            super::user_login_cmd::run_sessions(args, config).await
        }
        LoginCommands::Pause(args) => crate::enroll::run_pause(&paths, args).await,
        LoginCommands::Resume(args) => crate::enroll::run_resume(&paths, args).await,
        LoginCommands::SetDefault(args) => crate::enroll::run_set_default(&paths, args).await,
        LoginCommands::Reload => crate::enroll::run_reload(&paths).await,
        LoginCommands::Share(args) => crate::enroll::run_share(&paths, config, args).await,
        LoginCommands::Service(args) => crate::enroll::run_daemon(&paths, args).await,
    }
}

/// The interactive-sign-in options the unattended form does not take, as
/// `(flag, given)`. An operator enrollment signs nobody in, so a flag that
/// steers a sign-in would be silently ignored; refusing it says so.
///
/// `--api-key-file` is among them: it signs in to an OSS server
/// (Self-Hosted-Fleet.md §3.1). A headless host that holds a long-lived API
/// key enrolls through the per-user daemon, not through this form
/// (Self-Hosted-Fleet.md §3.2).
pub(crate) fn interactive_flags_given(args: &super::LoginArgs) -> Vec<&'static str> {
    [
        ("--api-key-file", args.api_key_file.is_some()),
        ("--browser", args.browser),
        ("--device-code", args.device_code),
        ("--no-sync", args.no_sync),
        ("--passphrase-file", args.passphrase_file.is_some()),
        ("--device-name", args.device_name.is_some()),
        ("--unlock", args.unlock != super::UnlockMethod::Auto),
        ("--json", args.json),
    ]
    .into_iter()
    .filter_map(|(flag, given)| given.then_some(flag))
    .collect()
}

/// Whether `args` asks for the unattended (operator) form of `ah login`.
pub(crate) fn is_unattended(args: &super::LoginArgs) -> bool {
    args.operator.is_requested() || args.enrollment.is_some() || args.default_enrollment
}

/// Check that an unattended `ah login` is well formed, before anything is
/// written: it names a way to obtain an identity, and no sign-in option.
pub(crate) fn validate_unattended(args: &super::LoginArgs) -> Result<()> {
    let interactive = interactive_flags_given(args);
    if !interactive.is_empty() {
        bail!(
            "{} sign a person in and cannot be combined with an unattended enrollment \
             (--bootstrap-token[-file], --identity-provider, --fleet-url, --unless-enrolled)",
            interactive.join(", ")
        );
    }
    if !args.operator.is_requested() {
        bail!(
            "--enrollment and --default name an unattended enrollment: pass \
             --bootstrap-token-file <PATH> (or --bootstrap-token, or --identity-provider \
             with its options) as well"
        );
    }
    Ok(())
}

/// Check that an `ah login <SUBCOMMAND>` carries no option of the other two
/// forms: a sign-in or unattended option given with a subcommand would be
/// silently ignored, so it is refused instead. Only the location options
/// (`--state-dir`, `--control-socket`) belong to both.
pub(crate) fn validate_subcommand(args: &super::LoginArgs) -> Result<()> {
    // `--json` is an option of `status` too, and clap may hand it to either
    // level; `run_command` honours it wherever it landed.
    let mut given: Vec<&str> = interactive_flags_given(args)
        .into_iter()
        .filter(|flag| *flag != "--json")
        .collect();
    // `status`, `approve` and `sessions` take their own `--server`
    // (after the subcommand); one before it would be silently ignored.
    if args.server.is_some() {
        given.push("--server");
    }
    if is_unattended(args) {
        given.push("the unattended-enrollment options");
    }
    if !given.is_empty() {
        bail!(
            "{} cannot be combined with an `ah login` subcommand",
            given.join(", ")
        );
    }
    Ok(())
}

/// `ah login --bootstrap-token[-file] …`: write this host's operator
/// enrollment for the hub, unattended.
///
/// The hub is `--server` resolved as every `ah login` resolves it (a catalog
/// name or a raw URL); no session is read or written, and no browser or device
/// grant runs. The enrollment is named by `--enrollment`, else by the hub's
/// host — the name the daemon gives the automatic enrollment for the same hub,
/// which is what makes a bootstrap token against a hub this machine is already
/// signed in to **promote** that automatic enrollment (Executor-Enrollment.md
/// §2.4.4).
pub async fn run_unattended(args: &super::LoginArgs, config: &ConfigResult) -> Result<()> {
    validate_unattended(args)?;
    let remote_server = super::resolve_server(args.server.as_deref(), config)?;
    let name = match args.enrollment.as_deref() {
        Some("") => bail!("--enrollment must not be empty"),
        Some(name) => name.to_string(),
        None => crate::enroll::derive_name_from_server(&remote_server)?,
    };
    let paths = args.location.resolve(config)?;
    crate::enroll::install_operator_enrollment(
        &paths,
        &name,
        &remote_server,
        args.default_enrollment,
        &args.operator,
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Parsing of the M6 `ah login` surface, through the real `ah` command
    //! tree (`crate::Cli`), so what is pinned is what a user's argv reaches.

    use super::LoginCommands;
    use crate::Commands;

    /// `ah login <argv>`, parsed on `ah`'s own parse stack: the whole command
    /// tree overflows a test thread's on Windows ([`crate::on_ah_main_stack`]).
    fn login(argv: &[&str]) -> Result<crate::login::LoginArgs, clap::Error> {
        let mut full = vec!["ah", "login"];
        full.extend_from_slice(argv);
        match crate::try_parse_on_ah_main_stack(full)?.command {
            Some(Commands::Login(args)) => Ok(args),
            _ => panic!("`ah login` parsed as another command"),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_plain_login_parses_as_before() {
        let args = login(&["--server", "https://hub.example", "--device-code", "--json"]).unwrap();
        assert!(args.command.is_none());
        assert!(!super::is_unattended(&args));
        assert!(args.device_code && args.json);
        assert_eq!(args.server.as_deref(), Some("https://hub.example"));

        let bare = login(&[]).unwrap();
        assert!(bare.command.is_none() && !super::is_unattended(&bare));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_unattended_form_parses() {
        let args = login(&[
            "--server",
            "https://hub.example",
            "--fleet-url",
            "https://hub.example:4433",
            "--bootstrap-token-file",
            "/run/secrets/token",
            "--unless-enrolled",
            "--enrollment",
            "hub",
            "--default",
            "--state-dir",
            "/var/lib/ah/enrollment-daemon",
            "--control-socket",
            "/run/ah/enroll.sock",
        ])
        .unwrap();
        assert!(args.command.is_none());
        assert!(super::is_unattended(&args));
        super::validate_unattended(&args).unwrap();
        assert!(args.operator.unless_enrolled && args.default_enrollment);
        assert_eq!(args.enrollment.as_deref(), Some("hub"));
        assert_eq!(
            args.operator.bootstrap_token_file.as_deref(),
            Some(std::path::Path::new("/run/secrets/token"))
        );
        assert_eq!(
            args.location.state_dir.as_deref(),
            Some(std::path::Path::new("/var/lib/ah/enrollment-daemon"))
        );

        let files = login(&[
            "--identity-provider",
            "files",
            "--identity-cert",
            "/c.pem",
            "--identity-key",
            "/k.pem",
        ])
        .unwrap();
        assert!(super::is_unattended(&files));
        assert_eq!(
            files.operator.provider(),
            crate::enroll::CliIdentityProvider::Files
        );

        // The inline token and the token file stay mutually exclusive.
        assert!(login(&["--bootstrap-token", "t", "--bootstrap-token-file", "/f"]).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_unattended_form_refuses_sign_in_flags() {
        let mixed = login(&["--bootstrap-token-file", "/f", "--device-code", "--json"]).unwrap();
        let err = super::validate_unattended(&mixed).unwrap_err().to_string();
        assert!(
            err.contains("--device-code") && err.contains("--json"),
            "the refusal names the sign-in flags: {err}"
        );

        let nameless = login(&["--enrollment", "hub"]).unwrap();
        assert!(super::is_unattended(&nameless));
        let err = super::validate_unattended(&nameless).unwrap_err().to_string();
        assert!(err.contains("--bootstrap-token-file"), "{err}");
    }

    /// `--api-key-file` is the OSS sign-in (Self-Hosted-Fleet.md §3.1) and
    /// never an unattended-enrollment credential: a headless host that holds
    /// an API key enrolls through the per-user daemon (§3.2).
    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_api_key_file_is_only_a_sign_in() {
        // Plain `ah login --server <URL> --api-key-file <PATH>` is a sign-in.
        let sign_in = login(&[
            "--server",
            "https://hub.example",
            "--api-key-file",
            "/run/secrets/key",
        ])
        .unwrap();
        assert!(sign_in.command.is_none());
        assert!(
            !super::is_unattended(&sign_in),
            "--api-key-file must not select the unattended form"
        );
        assert_eq!(
            sign_in.api_key_file.as_deref(),
            Some(std::path::Path::new("/run/secrets/key"))
        );

        // With an unattended option it is refused as the sign-in flag it is,
        // so no unattended `ah login` mints a bootstrap token with it.
        for extra in [
            &["--unless-enrolled"][..],
            &["--fleet-url", "https://hub.example:4433"][..],
            &["--enrollment", "hub"][..],
            &["--default"][..],
            &["--bootstrap-token", "t"][..],
            &["--bootstrap-token-file", "/f"][..],
        ] {
            let mut argv = vec![
                "--server",
                "https://hub.example",
                "--api-key-file",
                "/run/secrets/key",
            ];
            argv.extend_from_slice(extra);
            let args = login(&argv).unwrap_or_else(|err| panic!("ah login {argv:?}: {err}"));
            assert!(super::is_unattended(&args), "{argv:?} is unattended");
            let err = super::validate_unattended(&args)
                .expect_err("--api-key-file must be refused in the unattended form")
                .to_string();
            assert!(err.contains("--api-key-file"), "{argv:?}: {err}");
        }

        // And it means nothing to a subcommand.
        let with_subcommand = login(&["--api-key-file", "/k", "list"]).unwrap();
        let err = super::validate_subcommand(&with_subcommand).unwrap_err().to_string();
        assert!(err.contains("--api-key-file"), "{err}");
    }

    /// An argv and the check its parsed subcommand must pass.
    type SubcommandCase = (&'static [&'static str], fn(&LoginCommands) -> bool);

    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_subcommands_parse() {
        let cases: &[SubcommandCase] = &[
            (&["list"], |c| matches!(c, LoginCommands::List)),
            (
                &["status"],
                |c| matches!(c, LoginCommands::Status(a) if a.enrollments.name.is_none() && !a.enrollments.json && a.server.is_none()),
            ),
            (
                &["status", "hub", "--json"],
                |c| matches!(c, LoginCommands::Status(a) if a.enrollments.name.as_deref() == Some("hub") && a.enrollments.json),
            ),
            (
                &["status", "--server", "hub", "--json"],
                |c| matches!(c, LoginCommands::Status(a) if a.server.as_deref() == Some("hub") && a.enrollments.json),
            ),
            (
                &["approve", "BCDF-GHJK", "--server", "hub", "--deny", "--yes"],
                |c| matches!(c, LoginCommands::Approve(a) if a.user_code == "BCDF-GHJK" && a.server.as_deref() == Some("hub") && a.deny && a.yes),
            ),
            (
                &["sessions", "--server", "hub", "--json"],
                |c| matches!(c, LoginCommands::Sessions(a) if a.command.is_none() && a.server.as_deref() == Some("hub") && a.json),
            ),
            (
                &["sessions", "revoke", "abc-1", "--server", "hub"],
                |c| matches!(c, LoginCommands::Sessions(a) if matches!(&a.command, Some(super::SessionsCommand::Revoke { id }) if id == "abc-1") && a.server.as_deref() == Some("hub")),
            ),
            (
                &["pause", "hub"],
                |c| matches!(c, LoginCommands::Pause(a) if a.name == "hub"),
            ),
            (
                &["resume", "hub"],
                |c| matches!(c, LoginCommands::Resume(a) if a.name == "hub"),
            ),
            (
                &["set-default", "hub"],
                |c| matches!(c, LoginCommands::SetDefault(a) if a.name == "hub"),
            ),
            (&["reload"], |c| matches!(c, LoginCommands::Reload)),
            (
                &["share", "--team", "t-1", "--name", "hub"],
                |c| matches!(c, LoginCommands::Share(a) if a.team == "t-1" && a.name.as_deref() == Some("hub")),
            ),
            (
                &["service", "enable"],
                |c| matches!(c, LoginCommands::Service(a) if matches!(a.command, crate::enroll::DaemonCommands::Enable)),
            ),
            (
                &["service", "disable"],
                |c| matches!(c, LoginCommands::Service(a) if matches!(a.command, crate::enroll::DaemonCommands::Disable)),
            ),
            (
                &["service", "status"],
                |c| matches!(c, LoginCommands::Service(a) if matches!(a.command, crate::enroll::DaemonCommands::Status)),
            ),
            (
                &["service", "restart"],
                |c| matches!(c, LoginCommands::Service(a) if matches!(a.command, crate::enroll::DaemonCommands::Restart)),
            ),
            (
                &["service", "set", "--idle-shutdown", "never"],
                |c| matches!(c, LoginCommands::Service(a) if matches!(&a.command, crate::enroll::DaemonCommands::Set(s) if s.idle_shutdown.as_deref() == Some("never"))),
            ),
        ];
        for (argv, check) in cases {
            let args = login(argv).unwrap_or_else(|err| panic!("ah login {argv:?}: {err}"));
            let command =
                args.command.as_ref().unwrap_or_else(|| panic!("{argv:?}: no subcommand"));
            assert!(check(command), "ah login {argv:?} parsed as {command:?}");
        }

        // The location flags reach every subcommand, before or after it.
        let after = login(&["status", "--state-dir", "/s"]).unwrap();
        assert_eq!(
            after.location.state_dir.as_deref(),
            Some(std::path::Path::new("/s"))
        );
        let before = login(&["--control-socket", "/c.sock", "list"]).unwrap();
        assert_eq!(
            before.location.control_socket.as_deref(),
            Some(std::path::Path::new("/c.sock"))
        );

        // Sign-in or unattended flags and a subcommand are two different
        // commands; the location flags belong to both.
        super::validate_subcommand(&before).unwrap();
        for argv in [
            &["--device-code", "status"][..],
            &["--bootstrap-token-file", "/f", "list"][..],
            &["--server", "https://hub.example", "list"][..],
        ] {
            let args = login(argv).unwrap();
            assert!(
                super::validate_subcommand(&args).is_err(),
                "ah login {argv:?} must be refused"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_logout_enrollment_parses() {
        let parse = |argv: &[&str]| {
            let mut full = vec!["ah", "logout"];
            full.extend_from_slice(argv);
            crate::try_parse_on_ah_main_stack(full).map(|cli| match cli.command {
                Some(Commands::Logout(args)) => args,
                _ => panic!("`ah logout` parsed as another command"),
            })
        };
        let plain = parse(&["--server", "https://hub.example"]).unwrap();
        assert!(plain.enrollment.is_none());
        let named = parse(&["--enrollment", "hub", "--state-dir", "/s"]).unwrap();
        assert_eq!(named.enrollment.as_deref(), Some("hub"));
        assert_eq!(
            named.location.state_dir.as_deref(),
            Some(std::path::Path::new("/s"))
        );
        // Removing an operator enrollment is not a sign-out.
        assert!(parse(&["--enrollment", "hub", "--server", "https://hub.example"]).is_err());
        assert!(parse(&["--enrollment", "hub", "--all"]).is_err());
    }
}
