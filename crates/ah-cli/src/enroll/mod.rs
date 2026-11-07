// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah enroll` — user-facing management of the enrollment-daemon's
//! enrollment registry (M9). Mutating subcommands write
//! `$STATE/agent-harbor/enrollment-daemon/enrollments.toml` atomically
//! and (best-effort) signal the running daemon's control socket so it
//! hot-reloads its connection pool.
//!
//! The control-socket protocol itself lives in
//! [`control_protocol`]; the daemon side is in
//! `crate::server::enrollment_agent`.

pub(crate) mod bootstrap_token;
pub(crate) use bootstrap_token::bootstrap_token_expiry_unix;
pub mod control_protocol;
pub mod daemon_config;
pub mod paths;

use std::path::PathBuf;
use std::{fs, io::Write};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use tracing::warn;

use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState, IdentityProviderKind,
    RegistryLock,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum, Default)]
#[value(rename_all = "lowercase")]
pub enum CliIdentityProvider {
    #[default]
    Spiffe,
    Files,
    Vault,
    Exec,
}

impl From<CliIdentityProvider> for IdentityProviderKind {
    fn from(value: CliIdentityProvider) -> Self {
        match value {
            CliIdentityProvider::Spiffe => IdentityProviderKind::Spiffe,
            CliIdentityProvider::Files => IdentityProviderKind::Files,
            CliIdentityProvider::Vault => IdentityProviderKind::Vault,
            CliIdentityProvider::Exec => IdentityProviderKind::Exec,
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct EnrollArgs {
    /// Override the state-directory root used by the registry +
    /// per-enrollment subdirs. Defaults to
    /// `$XDG_STATE_HOME/agent-harbor/enrollment-daemon`.
    #[arg(long = "state-dir", global = true)]
    pub state_dir: Option<PathBuf>,

    /// Override the daemon's control-socket path. Defaults to
    /// `$XDG_RUNTIME_DIR/agent-harbor/enrollment-daemon.ctl.sock`.
    #[arg(long = "control-socket", global = true)]
    pub control_socket: Option<PathBuf>,

    #[command(subcommand)]
    pub command: EnrollCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum EnrollCommands {
    /// Add or update an enrollment row in enrollments.toml.
    Install(Box<InstallArgs>),
    /// Print one row per enrollment with status + last connect.
    List,
    /// Detailed status for one or all enrollments.
    Status(StatusArgs),
    /// Pause an enrollment — keep config, disconnect.
    Pause(PauseArgs),
    /// Resume a paused enrollment.
    Resume(ResumeArgs),
    /// Mark which enrollment local sessions use by default.
    SetDefault(SetDefaultArgs),
    /// Remove an enrollment + wipe its identity material.
    Uninstall(UninstallArgs),
    /// Widen an owner-scoped (self-enrolled) enrollment to a team.
    Share(ShareArgs),
    /// Force the daemon to re-read enrollments.toml right now.
    Reload,
    /// OS-service lifecycle subgroup (`enable`, `disable`, `status`, `restart`).
    Daemon(DaemonArgs),
}

#[derive(Debug, Clone, Args)]
pub struct InstallArgs {
    /// HTTPS browser/API origin used to redeem the bootstrap token.
    #[arg(long)]
    pub remote_server: String,

    /// Logical name for this enrollment. Defaults to the URL host.
    #[arg(long)]
    pub name: Option<String>,

    /// Mark this enrollment as the default for local sessions.
    #[arg(long)]
    pub default: bool,

    #[command(flatten)]
    pub operator: OperatorEnrollmentArgs,

    /// Mint the bootstrap token at install time with the API key in this file
    /// (surrounding whitespace trimmed), authenticating to `--remote-server`
    /// as `Authorization: ApiKey <key>`, exactly as `ah executors mint-token`
    /// does. Lets a headless host hold a long-lived, revocable key instead of
    /// a single-use token that expires within minutes (Self-Hosted-Fleet.md
    /// §3.2). With `--unless-enrolled`, an enrollment that already holds an
    /// SVID makes no mint request at all. The executor id is this host's
    /// hostname, and the minted `fleet_url` is used when `--fleet-url` is
    /// absent. Neither the key nor the minted token is printed or logged.
    //
    // Not part of `OperatorEnrollmentArgs`: `ah login` declares its own
    // `--api-key-file` (an OSS sign-in, or this mint in its unattended form;
    // CLI/login.md) and hands it to `install_operator_enrollment` itself.
    #[arg(
        long = "api-key-file",
        value_name = "PATH",
        conflicts_with_all = ["bootstrap_token", "bootstrap_token_file"]
    )]
    pub api_key_file: Option<PathBuf>,
}

/// The options an operator enrollment is made with, shared by
/// `ah enroll install` and the unattended form of `ah login`
/// (CLI/login.md § Planned Changes), so the two parse — and are validated —
/// by one definition.
///
/// Every field is optional and none has a clap default, so the unattended form
/// of `ah login` can tell from [`Self::is_requested`] whether any of them was
/// given: a plain `ah login` leaves them all unset.
#[derive(Debug, Clone, Default, Args)]
pub struct OperatorEnrollmentArgs {
    /// Dedicated QUIC gateway URL (for hosted Agent Harbor this is
    /// `https://exec.agent-harbor.com:443`).
    #[arg(long)]
    pub fleet_url: Option<String>,

    /// Short-lived single-use token minted by `ah executors mint-token` or
    /// copied from the hosted executor setup UI. It is written mode 0600 and
    /// redeemed by the enrollment daemon. When neither this nor
    /// `--bootstrap-token-file` is given, `AH_EXECUTOR_BOOTSTRAP_TOKEN` is
    /// read instead.
    #[arg(long)]
    pub bootstrap_token: Option<String>,

    /// Read the bootstrap token from this file (surrounding whitespace
    /// trimmed) instead of the command line or environment, so it never
    /// appears in a process listing. This is how declarative deployments
    /// (the NixOS enrollment-daemon module) hand a headless host its token.
    #[arg(long = "bootstrap-token-file", conflicts_with = "bootstrap_token")]
    pub bootstrap_token_file: Option<PathBuf>,

    /// Leave an enrollment of this name untouched when it already holds an
    /// SVID. Lets a declarative setup run the same command at every boot: the
    /// first run enrolls, later runs keep the live identity instead of
    /// replacing it with a token that has already been spent.
    #[arg(long = "unless-enrolled")]
    pub unless_enrolled: bool,

    /// Where the enrollment's identity comes from (default: spiffe).
    #[arg(long = "identity-provider", value_enum)]
    pub identity_provider: Option<CliIdentityProvider>,

    #[arg(long = "identity-spiffe-socket")]
    pub identity_spiffe_socket: Option<PathBuf>,

    #[arg(long = "identity-cert")]
    pub identity_cert: Option<PathBuf>,

    #[arg(long = "identity-key")]
    pub identity_key: Option<PathBuf>,

    /// SC20: Vault server URL for `--identity-provider vault`.
    /// Example: `https://vault.example.com`.
    #[arg(long = "identity-vault-addr")]
    pub identity_vault_addr: Option<String>,

    /// SC20: Vault PKI mount path. Defaults to `pki` when unset.
    #[arg(long = "identity-vault-mount")]
    pub identity_vault_mount: Option<String>,

    /// SC20: Vault PKI role name passed to `pki/issue/<role>`.
    #[arg(long = "identity-vault-role")]
    pub identity_vault_role: Option<String>,

    /// SC20: Vault auth token. Prefer AppRole / Kubernetes auth in
    /// production; the production connector will accept those in a
    /// follow-up.
    #[arg(long = "identity-vault-token")]
    pub identity_vault_token: Option<String>,

    /// SC20: shell-style command line for `--identity-provider exec`.
    /// The command must emit PEM blocks (cert chain, key, CA roots)
    /// on stdout.
    #[arg(long = "identity-exec-command")]
    pub identity_exec_command: Option<String>,
}

impl OperatorEnrollmentArgs {
    /// Whether any operator-enrollment option was given. This is what selects
    /// the unattended form of `ah login`; plain `ah login` sets none of them.
    pub fn is_requested(&self) -> bool {
        self.fleet_url.is_some()
            || self.bootstrap_token.is_some()
            || self.bootstrap_token_file.is_some()
            || self.unless_enrolled
            || self.identity_provider.is_some()
            || self.identity_spiffe_socket.is_some()
            || self.identity_cert.is_some()
            || self.identity_key.is_some()
            || self.identity_vault_addr.is_some()
            || self.identity_vault_mount.is_some()
            || self.identity_vault_role.is_some()
            || self.identity_vault_token.is_some()
            || self.identity_exec_command.is_some()
    }

    /// The identity provider, `spiffe` when none was named.
    pub fn provider(&self) -> CliIdentityProvider {
        self.identity_provider.unwrap_or_default()
    }
}

/// `ah enroll share --team <id>` — widen an owner-scoped enrollment.
///
/// A self-enrolled executor is owner-scoped: placement only considers it for
/// its enrolling user's own sessions (Executor-Enrollment.md §2.4.5). This
/// command is the documented way to widen that, and the widening is authorized
/// **server-side** against the caller's live team membership — passing a team
/// you do not belong to is refused rather than recorded.
#[derive(Debug, Clone, Args)]
pub struct ShareArgs {
    /// The team to widen this enrollment to.
    #[arg(long = "team")]
    pub team: String,

    /// Which enrollment to widen. Defaults to the registry's default row.
    #[arg(long)]
    pub name: Option<String>,

    /// Override the executor id instead of reading it from the enrollment's
    /// staged bootstrap identity. Useful for an operator widening a row this
    /// host does not hold.
    #[arg(long)]
    pub executor: Option<String>,
}

#[derive(Debug, Clone, Args)]
pub struct StatusArgs {
    pub name: Option<String>,

    /// Emit one JSON object per enrollment (an array) instead of text: the
    /// answering daemon's status row, or the registry's when no daemon
    /// reports it (Fleet-Observability.md §4.2).
    #[arg(long = "json")]
    pub json: bool,
}

#[derive(Debug, Clone, Args)]
pub struct PauseArgs {
    pub name: String,
}

#[derive(Debug, Clone, Args)]
pub struct ResumeArgs {
    pub name: String,
}

#[derive(Debug, Clone, Args)]
pub struct SetDefaultArgs {
    pub name: String,
}

#[derive(Debug, Clone, Args)]
pub struct UninstallArgs {
    pub name: String,
}

#[derive(Debug, Clone, Args)]
pub struct DaemonArgs {
    #[command(subcommand)]
    pub command: DaemonCommands,
}

#[derive(Debug, Clone, Subcommand)]
pub enum DaemonCommands {
    /// Enable + start the per-host enrollment-daemon service (systemd / launchd / SCM).
    Enable,
    /// Stop + disable the per-host enrollment-daemon service.
    Disable,
    /// Print whether the daemon is running.
    Status,
    /// Force a restart (rare; reload covers most cases).
    Restart,
    /// LR1: persist a daemon-config knob to `$STATE/.../config.toml`.
    Set(DaemonSetArgs),
}

#[derive(Debug, Clone, Args)]
pub struct DaemonSetArgs {
    /// Idle-shutdown window. Accepts `<N>ms`, `<N>s`, `<N>m`, or the
    /// literal `never` to disable the idle-shutdown ticker. The daemon
    /// reads this at startup; an already-running daemon picks up
    /// changes on its next restart.
    #[arg(long = "idle-shutdown")]
    pub idle_shutdown: Option<String>,
}

impl EnrollArgs {
    pub async fn run(self, config: &crate::config::ConfigResult) -> Result<()> {
        // `resolve_for_host`, not `resolve`: `ah enroll` must land on the same
        // `enrollments.toml` the per-user daemon writes `auto` rows to and the
        // enrollment-agent reads `operator` rows from, including when an
        // operator relocated it with `[enrollment] state-dir`. The explicit
        // flags still win, so a caller pinning a directory keeps doing so.
        let paths = paths::EnrollmentPaths::resolve_for_host(
            &config.resolved_json,
            self.state_dir.as_deref(),
            self.control_socket.as_deref(),
        )
        .context("resolve enrollment-daemon paths")?;

        match self.command {
            EnrollCommands::Install(args) => run_install(&paths, *args).await,
            EnrollCommands::List => run_list(&paths).await,
            EnrollCommands::Status(args) => run_status(&paths, args).await,
            EnrollCommands::Pause(args) => run_pause(&paths, args).await,
            EnrollCommands::Resume(args) => run_resume(&paths, args).await,
            EnrollCommands::SetDefault(args) => run_set_default(&paths, args).await,
            EnrollCommands::Uninstall(args) => run_uninstall(&paths, args).await,
            EnrollCommands::Share(args) => run_share(&paths, config, args).await,
            EnrollCommands::Reload => run_reload(&paths).await,
            EnrollCommands::Daemon(args) => run_daemon(&paths, args).await,
        }
    }
}

/// The trimmed content of the secret file named by `flag`; an empty file is
/// an error. The content itself never appears in an error message.
fn read_secret_file(path: &std::path::Path, flag: &str) -> Result<String> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("read {flag} {}", path.display()))?;
    let secret = raw.trim();
    if secret.is_empty() {
        bail!("{flag} {} is empty", path.display());
    }
    Ok(secret.to_string())
}

/// The environment variable that supplies the bootstrap token when neither
/// `--bootstrap-token` nor `--bootstrap-token-file` does (CLI/server.md
/// § ah enroll). Read only once an operator enrollment is being made, so an
/// ambient value never turns a person's `ah login` into one.
pub const BOOTSTRAP_TOKEN_ENV: &str = "AH_EXECUTOR_BOOTSTRAP_TOKEN";

/// The bootstrap token named by `--bootstrap-token` or `--bootstrap-token-file`,
/// else by [`BOOTSTRAP_TOKEN_ENV`].
fn resolve_bootstrap_token(args: &OperatorEnrollmentArgs) -> Result<Option<String>> {
    match (&args.bootstrap_token, &args.bootstrap_token_file) {
        (Some(_), Some(_)) => bail!("use only one of --bootstrap-token and --bootstrap-token-file"),
        (Some(token), None) => Ok(Some(token.clone())),
        (None, Some(path)) => read_secret_file(path, "--bootstrap-token-file").map(Some),
        (None, None) => Ok(bootstrap_token_from_env()),
    }
}

/// [`BOOTSTRAP_TOKEN_ENV`], when set to something other than whitespace.
fn bootstrap_token_from_env() -> Option<String> {
    std::env::var(BOOTSTRAP_TOKEN_ENV)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// What [`install_operator_enrollment`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallOutcome {
    /// A new operator row was written.
    Installed,
    /// An existing operator row was rewritten.
    Updated,
    /// A daemon-owned (`auto`) row was promoted to `operator` in place.
    Promoted,
    /// `--unless-enrolled` found an enrollment that already holds an identity.
    AlreadyEnrolled,
}

/// How long `--api-key-file` waits for the server to mint a token. The
/// registry lock is held across the mint, so it must not wait forever.
const API_KEY_MINT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// `--api-key-file`: mint a fresh bootstrap token for this host at
/// `remote_server` (Self-Hosted-Fleet.md §3.2).
///
/// The key is sent only as `Authorization: ApiKey <key>` and the returned
/// token only goes on to [`write_bootstrap_source`]; error messages name the
/// server and the server's reason, never either secret.
async fn mint_with_api_key_file(
    remote_server: &str,
    key_file: &std::path::Path,
) -> Result<crate::executor::mint_token::MintResponse> {
    use crate::executor::mint_token::{default_executor_id, mint_bootstrap_token};

    let key = read_secret_file(key_file, "--api-key-file")?;
    let auth = ah_rest_client::AuthConfig {
        method: ah_rest_client::AuthMethod::api_key(key),
        ..ah_rest_client::AuthConfig::default()
    };
    let target = crate::rest_cli::RestTarget::from_base_url(remote_server, auth)?;
    let executor_id = default_executor_id();
    let minted = tokio::time::timeout(
        API_KEY_MINT_TIMEOUT,
        mint_bootstrap_token(&target, &executor_id, None, None),
    )
    .await
    .unwrap_or_else(|_| {
        Err(anyhow::anyhow!(
            "no answer within {} s",
            API_KEY_MINT_TIMEOUT.as_secs()
        ))
    })
    .with_context(|| {
        format!(
            "mint an executor bootstrap token for '{executor_id}' against {remote_server} \
             with --api-key-file"
        )
    })?;
    Ok(minted)
}

async fn run_install(paths: &paths::EnrollmentPaths, args: InstallArgs) -> Result<()> {
    let name = derive_name(&args)?;
    install_operator_enrollment(
        paths,
        &name,
        &args.remote_server,
        args.default,
        &args.operator,
        args.api_key_file.as_deref(),
    )
    .await?;
    Ok(())
}

/// Write (or promote) the operator enrollment `name` for `remote_server`,
/// signal the daemons that own the row before and after, and print what
/// happened.
///
/// The one implementation behind `ah enroll install` and the unattended form
/// of `ah login` (`--bootstrap-token[-file]`, `--api-key-file`, the
/// identity-provider options, `--fleet-url`, `--unless-enrolled`;
/// CLI/login.md § Planned Changes), so a declarative deployment that moves
/// from one to the other writes the same row.
///
/// `api_key_file` is `--api-key-file`: when given, the bootstrap token is
/// minted against `remote_server` with that key (Self-Hosted-Fleet.md §3.2)
/// instead of being read from `args`. It is a parameter rather than a field of
/// [`OperatorEnrollmentArgs`] because `ah login` already owns a
/// `--api-key-file` flag (the OSS sign-in) and passes the same value here in
/// its unattended form. It must not be combined with a bootstrap token; both
/// commands refuse that at parse time, and this function refuses it again.
pub(crate) async fn install_operator_enrollment(
    paths: &paths::EnrollmentPaths,
    name: &str,
    remote_server: &str,
    make_default: bool,
    args: &OperatorEnrollmentArgs,
    api_key_file: Option<&std::path::Path>,
) -> Result<InstallOutcome> {
    let name = name.to_string();
    if api_key_file.is_some()
        && (args.bootstrap_token.is_some() || args.bootstrap_token_file.is_some())
    {
        bail!("use only one of --api-key-file, --bootstrap-token and --bootstrap-token-file");
    }
    let has_token_arg = args.bootstrap_token.is_some()
        || args.bootstrap_token_file.is_some()
        || api_key_file.is_some()
        || bootstrap_token_from_env().is_some();
    if has_token_arg && !matches!(args.provider(), CliIdentityProvider::Spiffe) {
        bail!(
            "--bootstrap-token, --bootstrap-token-file and --api-key-file require \
             --identity-provider spiffe"
        );
    }
    // Fleet Connect M2: hold the registry lock across the whole
    // read-modify-write. The daemon's reconciliation pass takes the same lock,
    // so an install racing a reconcile can no longer lose whichever row was
    // written first — `save_atomic` makes one write atomic, not one cycle.
    let lock = RegistryLock::acquire(&paths.registry_path())
        .context("acquire the enrollment-registry lock")?;
    let mut registry =
        EnrollmentRegistry::load_or_default(&paths.registry_path()).context("load registry")?;

    // Self-Hosted-Fleet M3: a declarative re-run (every boot) must not replace
    // a live identity with a token that was already redeemed. Checked before
    // the token is read (or, with --api-key-file, minted), so a token file that
    // was removed after enrollment does not fail the boot either, and an
    // enrolled host spends no mint.
    if args.unless_enrolled
        && registry.get(&name).is_some()
        && crate::fleet::has_identity_material(paths, &name)
    {
        println_line(&format!(
            "enrollment '{name}' already holds an identity; left unchanged"
        ));
        return Ok(InstallOutcome::AlreadyEnrolled);
    }

    // A promotion keeps the automatic enrollment's identity (§2.4.4), so a
    // bootstrap token given with it is not staged when that identity exists.
    // Staging it would overwrite the row's `bootstrap.json` — whose `vm_id`
    // and tenant are what the QUIC `Hello` presents beside the SVID — with the
    // token's executor id, while the connector, finding an SVID on disk, would
    // never redeem the token: the `Hello` would then name an executor the SVID
    // was not issued to, and the hub would refuse the promoted enrollment.
    // For the same reason `--api-key-file` mints nothing then: the token would
    // be spent on a host that cannot use it.
    let keeps_auto_identity = registry.get(&name).is_some_and(|row| row.is_daemon_owned())
        && crate::fleet::has_identity_material(paths, &name);
    // Self-Hosted-Fleet.md §3.2: with --api-key-file the token is minted here,
    // after the --unless-enrolled guard, and its `fleet_url` stands in for an
    // absent --fleet-url.
    let (bootstrap_token, minted_fleet_url) = match (keeps_auto_identity, api_key_file) {
        (true, _) => (None, None),
        (false, Some(key_file)) => {
            let minted = mint_with_api_key_file(remote_server, key_file).await?;
            let fleet_url = Some(minted.fleet_url).filter(|url| !url.trim().is_empty());
            (Some(minted.bootstrap_token), fleet_url)
        }
        (false, None) => (resolve_bootstrap_token(args)?, None),
    };
    let token_unused = keeps_auto_identity && has_token_arg;
    let bootstrap_source = bootstrap_token
        .as_deref()
        .map(|token| write_bootstrap_source(paths, &name, token))
        .transpose()?;

    // Executor-Enrollment.md §2.4.4: "`ah enroll install --remote-server <url>`
    // against a server that already has an `auto` row **promotes** that row to
    // `operator` in place, **keeping the existing SVID**."
    //
    // Keeping the SVID is not automatic, and before Fleet Connect M3 it did not
    // happen: the row written below is assembled entirely from the arguments, so
    // an install with no `--bootstrap-token` cleared `bootstrap_source` — the
    // only pointer to the identity directory the daemon's redemption wrote — and
    // an install with no `--fleet-url` cleared the QUIC target the mint had
    // handed back. The promoted row would have kept its name and lost its
    // identity, and the escape hatch would have cost the user a re-enrollment
    // ceremony, which is the opposite of what it is for.
    //
    // So a daemon-owned row's identity is carried forward field by field,
    // wherever the operator did not state a replacement. Only `auto` rows are
    // treated this way: an operator re-installing over their own row is
    // restating a configuration they hold, and silently keeping fields they
    // omitted would make `ah enroll install` un-idempotent for the flow it was
    // written for.
    let promoted_from_auto = registry.get(&name).is_some_and(|row| row.is_daemon_owned());
    let inherited = promoted_from_auto.then(|| registry.get(&name).cloned()).flatten();

    let entry = EnrollmentEntry {
        name: name.clone(),
        remote_server: remote_server.to_string(),
        fleet_url: args
            .fleet_url
            .clone()
            .or(minted_fleet_url)
            .or_else(|| inherited.as_ref().and_then(|row| row.fleet_url.clone())),
        identity_provider: args.provider().into(),
        identity_spiffe_socket: args.identity_spiffe_socket.clone(),
        identity_cert: args
            .identity_cert
            .clone()
            .or_else(|| inherited.as_ref().and_then(|row| row.identity_cert.clone())),
        identity_key: args
            .identity_key
            .clone()
            .or_else(|| inherited.as_ref().and_then(|row| row.identity_key.clone())),
        identity_vault_addr: args.identity_vault_addr.clone(),
        identity_vault_mount: args.identity_vault_mount.clone(),
        identity_vault_role: args.identity_vault_role.clone(),
        identity_vault_token: args.identity_vault_token.clone(),
        identity_exec_command: args.identity_exec_command.clone(),
        bootstrap_source: bootstrap_source
            .or_else(|| inherited.as_ref().and_then(|row| row.bootstrap_source.clone())),
        state: EnrollmentState::Active,
        // §2.4.4: an operator install is the operator flow, so the row it
        // writes is operator-owned. When it lands on top of an existing `auto`
        // row this is the spec's documented escape hatch — the row is
        // *promoted* to operator in place, and the daemon stops reconciling it
        // away.
        source: EnrollmentSource::Operator,
        // An operator install is an assertion, not a reconciliation outcome;
        // clear any diagnostic a previous auto row left behind.
        last_error: None,
        operations_config: None,
    };

    let replaced = registry.upsert(entry);
    if make_default {
        registry.set_default(&name).expect("just inserted");
    }
    registry.save_atomic(&paths.registry_path()).context("save registry")?;
    // Released before the daemons are signalled: the per-user daemon's
    // reconcile pass takes this lock, and holding it across the poke below
    // would make that pass wait out this process.
    drop(lock);

    // Best-effort daemon poke; tolerate "no daemon running yet".
    let _ = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Reload,
    )
    .await;
    // A promoted row changes owner: the per-user daemon was running its
    // connection loop and must let it go, or the host would dial the fleet
    // twice with one identity until that daemon's next reconcile. The daemon
    // is told, never started — with no daemon running there is no loop to end.
    if promoted_from_auto {
        crate::fleet::poke_daemon_reconcile_best_effort(crate::fleet::DaemonSpawn::Never).await;
    }

    let (outcome, action) = if promoted_from_auto {
        (InstallOutcome::Promoted, "promoted to operator")
    } else if replaced {
        (InstallOutcome::Updated, "updated")
    } else {
        (InstallOutcome::Installed, "installed")
    };
    println_line(&format!(
        "enrollment '{}' {} (remote-server={})",
        name, action, remote_server
    ));
    if token_unused {
        // With --api-key-file nothing was minted, so name what was skipped.
        let skipped = if api_key_file.is_some() {
            "no bootstrap token was minted"
        } else {
            "the bootstrap token was not used"
        };
        println_line(&format!(
            "enrollment '{name}' kept the identity it already holds; {skipped}"
        ));
    }
    Ok(outcome)
}

fn write_bootstrap_source(
    paths: &paths::EnrollmentPaths,
    enrollment_name: &str,
    token: &str,
) -> Result<PathBuf> {
    let token_identity = bootstrap_token::decode_bootstrap_token_identity(token)
        .context("validate executor bootstrap token identity")?;
    let dir = paths.per_enrollment_dir(enrollment_name);
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("chmod 0700 {}", dir.display()))?;
    }
    let path = dir.join("bootstrap.json");
    let tmp = dir.join(format!(".bootstrap.json.{}.tmp", uuid::Uuid::new_v4()));
    let payload = serde_json::json!({
        // `enrollment_name` is a local profile key. The token's `vm_id` is
        // the server-authoritative executor identity and is what the QUIC
        // Hello must later present alongside the issued SVID.
        "vm_id": token_identity.vm_id,
        "enrollment": { "token": token },
    });
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp).with_context(|| format!("create {}", tmp.display()))?;
    serde_json::to_writer(&mut file, &payload).context("serialize executor bootstrap payload")?;
    file.write_all(b"\n").context("finish executor bootstrap payload")?;
    file.sync_all().context("sync executor bootstrap payload")?;
    fs::rename(&tmp, &path)
        .with_context(|| format!("rename {} to {}", tmp.display(), path.display()))?;
    Ok(path)
}

/// What each of the two enrollment owners on this host reports, for the
/// reporting subcommands (`list` / `status`).
///
/// Fleet Connect M2 splits the rows of one registry by provenance (§2.4.4):
/// `ah server enrollment-agent` runs the `operator` rows and answers the
/// enrollment control socket, and the per-user daemon runs the `auto` rows and
/// answers `GetFleetEnrollments` on its own control socket. Each field is
/// `None` when that owner did not answer.
#[derive(Debug, Default)]
pub(crate) struct LiveViews {
    /// The enrollment-agent's rows (its `status` verb).
    pub(crate) agent: Option<Vec<control_protocol::EnrollmentStatus>>,
    /// The per-user daemon's rows (`GetFleetEnrollments`).
    pub(crate) daemon: Option<Vec<control_protocol::EnrollmentStatus>>,
}

impl LiveViews {
    /// Ask both owners. Neither being reachable is not an error: the registry
    /// still answers, marked as such.
    pub(crate) async fn query(paths: &paths::EnrollmentPaths) -> Result<Self> {
        let agent = match control_protocol::send_request(
            &paths.control_socket,
            &control_protocol::ControlRequest::Status,
        )
        .await
        {
            Ok(control_protocol::ControlResponse::Status { enrollments }) => Some(enrollments),
            Ok(other) => bail!("unexpected enrollment-agent response: {:?}", other),
            Err(err) => {
                tracing::debug!(
                    component = "ah-cli",
                    error = %format!("{err:#}"),
                    "the enrollment-agent did not answer; its rows are reported from the registry"
                );
                None
            }
        };
        let daemon = match crate::fleet::daemon_fleet_enrollments().await {
            Ok(rows) => rows,
            Err(err) => {
                warn!(
                    component = "ah-cli",
                    error = %format!("{err:#}"),
                    "the per-user daemon did not report its enrollments; its rows are \
                     reported from the registry"
                );
                None
            }
        };
        Ok(Self { agent, daemon })
    }

    fn any_answered(&self) -> bool {
        self.agent.is_some() || self.daemon.is_some()
    }

    /// The view of the daemon that owns rows of `source`, and whether it
    /// answered at all.
    fn owner_of(&self, source: EnrollmentSource) -> Option<&[control_protocol::EnrollmentStatus]> {
        if source.is_daemon_owned() {
            self.daemon.as_deref()
        } else {
            self.agent.as_deref()
        }
    }

    /// The live row named `name`: from its owner first, then from the other
    /// daemon (a row whose owner changed a moment ago, such as one just
    /// promoted from `auto`, is still run by its previous one).
    fn find(
        &self,
        name: &str,
        source: EnrollmentSource,
    ) -> Option<&control_protocol::EnrollmentStatus> {
        fn in_view<'v>(
            view: Option<&'v [control_protocol::EnrollmentStatus]>,
            name: &str,
        ) -> Option<&'v control_protocol::EnrollmentStatus> {
            view.and_then(|rows| rows.iter().find(|st| st.name == name))
        }
        let other = if source.is_daemon_owned() {
            self.agent.as_deref()
        } else {
            self.daemon.as_deref()
        };
        in_view(self.owner_of(source), name).or_else(|| in_view(other, name))
    }

    fn all_live(&self) -> impl Iterator<Item = &control_protocol::EnrollmentStatus> {
        self.agent.iter().flatten().chain(self.daemon.iter().flatten())
    }
}

pub(crate) async fn run_list(paths: &paths::EnrollmentPaths) -> Result<()> {
    // §2.2 promises "one row in `ah enroll list` output per enrollment", and
    // after Fleet Connect M2 no single daemon can supply them all. The union
    // of both owners' live views and the registry is what keeps that promise —
    // see `union_rows`, which `status` renders through as well.
    let live = LiveViews::query(paths).await?;
    let registry = load_registry_for_report(paths, live.any_answered())?;

    let lines: Vec<String> = union_rows(&live, &registry, None)
        .iter()
        .map(|row| match row {
            ReportRow::Live(st) => format_enrollment_list_line(st),
            ReportRow::Registry {
                entry,
                is_default,
                absent,
            } => format_registry_list_line(entry, *is_default, *absent),
        })
        .collect();
    if lines.is_empty() {
        println_line("(no enrollments registered)");
    }
    for line in &lines {
        println_line(line);
    }
    Ok(())
}

pub(crate) async fn run_status(paths: &paths::EnrollmentPaths, args: StatusArgs) -> Result<()> {
    let live = LiveViews::query(paths).await?;
    let registry = load_registry_for_report(paths, live.any_answered())?;
    let rows = union_rows(&live, &registry, args.name.as_deref());

    if rows.is_empty() {
        if let Some(name) = args.name {
            bail!("enrollment '{name}' not found");
        }
    }
    if args.json {
        let docs: Vec<serde_json::Value> = rows.iter().map(ReportRow::to_json).collect();
        crate::rest_cli::print_json(&serde_json::Value::Array(docs))?;
        return Ok(());
    }
    for row in &rows {
        println_line(&match row {
            ReportRow::Live(st) => format_enrollment_status_line(st),
            ReportRow::Registry {
                entry,
                is_default,
                absent,
            } => format_registry_status_line(entry, *is_default, *absent),
        });
    }
    if rows.is_empty() {
        println_line("(no enrollments registered)");
    }
    Ok(())
}

/// Load the registry for a reporting subcommand (`list` / `status`).
///
/// The registry is the union of both owners' rows, so a reporting command reads
/// it whether or not a daemon answered. When one did, an unreadable registry
/// degrades to reporting the daemons' own rows rather than failing outright —
/// half an answer beats none. When nothing answered either, the load error *is*
/// the answer and is returned.
fn load_registry_for_report(
    paths: &paths::EnrollmentPaths,
    daemon_answered: bool,
) -> Result<EnrollmentRegistry> {
    match EnrollmentRegistry::load_or_default(&paths.registry_path()) {
        Ok(registry) => Ok(registry),
        Err(err) if daemon_answered => {
            warn!(
                component = "ah-cli",
                error = %format!("{err:#}"),
                registry = %paths.registry_path().display(),
                "could not read the enrollment registry; reporting only the rows the \
                 responding daemons own"
            );
            Ok(EnrollmentRegistry::default())
        }
        Err(err) => Err(err.into()),
    }
}

/// Why a row is rendered from the on-disk registry rather than from a daemon's
/// live view of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoLiveStatus {
    /// The daemon that owns the row (the enrollment-agent for `operator`
    /// rows, the per-user daemon for `auto` rows) did not answer.
    DaemonOffline,
    /// The owning daemon answered and is not running this row: an `auto` row
    /// whose self-enrollment failed (it carries the reason as `last_error`),
    /// or a row written after the daemon last reloaded.
    NotRunByOwner,
}

impl NoLiveStatus {
    fn marker(self) -> &'static str {
        match self {
            Self::DaemonOffline => "(daemon offline)",
            Self::NotRunByOwner => "(no live status; its daemon is not running it)",
        }
    }

    /// The JSON spelling (`no_live_status`).
    fn code(self) -> &'static str {
        match self {
            Self::DaemonOffline => "daemon_offline",
            Self::NotRunByOwner => "not_running",
        }
    }
}

/// One enrollment as a reporting subcommand renders it.
#[derive(Debug)]
enum ReportRow<'a> {
    /// A daemon's live view of the row.
    Live(control_protocol::EnrollmentStatus),
    /// The registry's row, because no daemon reports it.
    Registry {
        entry: &'a EnrollmentEntry,
        is_default: bool,
        absent: NoLiveStatus,
    },
}

impl ReportRow<'_> {
    /// The `--json` document: the live status row as its daemon answered it
    /// (Fleet-Observability.md §4: "each command's `--json` output is its
    /// RPC's answer, unchanged"), or the same fields read from the registry
    /// and the identity on disk, with `no_live_status` saying why.
    fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Live(st) => serde_json::to_value(st).unwrap_or(serde_json::Value::Null),
            Self::Registry {
                entry,
                is_default,
                absent,
            } => {
                let not_after = identity_not_after(entry);
                let mut doc = serde_json::json!({
                    "name": entry.name,
                    "remote_server": entry.remote_server,
                    "state": match entry.state {
                        EnrollmentState::Active => "active",
                        EnrollmentState::Paused => "paused",
                    },
                    "is_default": is_default,
                    "source": entry.source,
                    "dialed_address": dialed_address(entry),
                    "no_live_status": absent.code(),
                });
                if let Some(err) = registry_row_failure_reason(entry) {
                    doc["last_error"] = serde_json::json!(err);
                }
                if let Some(at) = not_after {
                    doc["not_after"] =
                        serde_json::json!(at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
                    doc["expired"] = serde_json::json!(at <= chrono::Utc::now());
                }
                doc
            }
        }
    }
}

/// The union of what the two owning daemons report and what the registry
/// holds, one row per enrollment. Shared by `list` and `status`, which differ
/// only in their renderers and in whether a name filter applies.
///
/// A row a daemon reports is rendered from its live view; every other
/// registered row is rendered from disk, which is where §2.4.2's `last_error`
/// lives, marked with why ([`NoLiveStatus`]). That diagnostic is also copied
/// onto a live `auto` row that carries none of its own, so "why is this machine
/// not in my fleet?" has one answer whichever daemon is up.
///
/// Registry order is preserved so the output is stable across runs; rows a
/// daemon reports that the registry does not know about (a registry truncated
/// under a running daemon) are appended rather than dropped.
fn union_rows<'a>(
    live: &LiveViews,
    registry: &'a EnrollmentRegistry,
    filter: Option<&str>,
) -> Vec<ReportRow<'a>> {
    let matches_filter = |name: &str| filter.is_none_or(|wanted| wanted == name);

    let mut rows = Vec::new();
    for entry in &registry.enrollments {
        if !matches_filter(&entry.name) {
            continue;
        }
        match live.find(&entry.name, entry.source) {
            Some(st) => {
                let mut st = st.clone();
                if st.last_error.as_deref().is_none_or(str::is_empty) {
                    st.last_error = registry_row_failure_reason(entry);
                }
                rows.push(ReportRow::Live(st));
            }
            None => {
                let absent = if live.owner_of(entry.source).is_some() {
                    NoLiveStatus::NotRunByOwner
                } else {
                    NoLiveStatus::DaemonOffline
                };
                rows.push(ReportRow::Registry {
                    entry,
                    is_default: registry.default.as_deref() == Some(&entry.name),
                    absent,
                });
            }
        }
    }
    let mut appended: Vec<&str> = Vec::new();
    for st in live.all_live() {
        if !matches_filter(&st.name) || appended.contains(&st.name.as_str()) {
            continue;
        }
        if !registry.enrollments.iter().any(|entry| entry.name == st.name) {
            appended.push(&st.name);
            rows.push(ReportRow::Live(st.clone()));
        }
    }
    rows
}

/// The fleet endpoint an enrollment's connection loop dials — its `fleet-url`,
/// else its `remote-server`, as the production connector chooses — without any
/// userinfo, query or fragment, so it can be printed and logged.
pub(crate) fn dialed_address(entry: &EnrollmentEntry) -> String {
    let raw = entry.fleet_url.as_deref().unwrap_or(&entry.remote_server);
    match url::Url::parse(raw) {
        Ok(mut parsed) => {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string().trim_end_matches('/').to_string()
        }
        // Unparseable: keep only what follows a userinfo separator, so a
        // credential written into a malformed URL is never echoed.
        Err(_) => raw.rsplit('@').next().unwrap_or_default().to_string(),
    }
}

/// The identity certificate an enrollment presents, when it is a file on this
/// host: the SVID the `spiffe` bootstrap path redeemed into the enrollment's
/// identity directory, or the `files` provider's `identity-cert`. `None` for
/// `vault` and `exec`, which fetch their certificate on every connect.
pub(crate) fn identity_cert_path(entry: &EnrollmentEntry) -> Option<PathBuf> {
    match entry.identity_provider {
        IdentityProviderKind::Files => entry.identity_cert.clone(),
        IdentityProviderKind::Spiffe => {
            let source = entry.bootstrap_source.as_deref()?;
            crate::server::enrollment_pool::production_connector::identity_dir_for_bootstrap_source(
                source,
                &entry.name,
            )
            .ok()
            .map(|dir| dir.join("cert.pem"))
        }
        IdentityProviderKind::Vault | IdentityProviderKind::Exec => None,
    }
}

/// The `notAfter` of [`identity_cert_path`]'s certificate, when there is one
/// and it parses.
pub(crate) fn identity_not_after(entry: &EnrollmentEntry) -> Option<chrono::DateTime<chrono::Utc>> {
    crate::fleet::svid_not_after(&identity_cert_path(entry)?)
}

pub(crate) async fn run_pause(paths: &paths::EnrollmentPaths, args: PauseArgs) -> Result<()> {
    let _lock = RegistryLock::acquire(&paths.registry_path())
        .context("acquire the enrollment-registry lock")?;
    let mut registry = EnrollmentRegistry::load_or_default(&paths.registry_path())?;
    let entry = registry
        .get_mut(&args.name)
        .with_context(|| format!("enrollment '{}' not found", args.name))?;
    entry.state = EnrollmentState::Paused;
    registry.save_atomic(&paths.registry_path())?;
    let _ = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Pause {
            name: args.name.clone(),
        },
    )
    .await;
    println_line(&format!("enrollment '{}' paused", args.name));
    Ok(())
}

pub(crate) async fn run_resume(paths: &paths::EnrollmentPaths, args: ResumeArgs) -> Result<()> {
    let _lock = RegistryLock::acquire(&paths.registry_path())
        .context("acquire the enrollment-registry lock")?;
    let mut registry = EnrollmentRegistry::load_or_default(&paths.registry_path())?;
    let entry = registry
        .get_mut(&args.name)
        .with_context(|| format!("enrollment '{}' not found", args.name))?;
    entry.state = EnrollmentState::Active;
    registry.save_atomic(&paths.registry_path())?;
    let _ = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Resume {
            name: args.name.clone(),
        },
    )
    .await;
    println_line(&format!("enrollment '{}' resumed", args.name));
    Ok(())
}

pub(crate) async fn run_set_default(
    paths: &paths::EnrollmentPaths,
    args: SetDefaultArgs,
) -> Result<()> {
    let _lock = RegistryLock::acquire(&paths.registry_path())
        .context("acquire the enrollment-registry lock")?;
    let mut registry = EnrollmentRegistry::load_or_default(&paths.registry_path())?;
    registry.set_default(&args.name)?;
    registry.save_atomic(&paths.registry_path())?;
    let _ = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Reload,
    )
    .await;
    println_line(&format!("default enrollment set to '{}'", args.name));
    Ok(())
}

async fn run_uninstall(paths: &paths::EnrollmentPaths, args: UninstallArgs) -> Result<()> {
    remove_enrollment(paths, &args.name, RemovalScope::AnyRow).await?;
    println_line(&format!("enrollment '{}' uninstalled", args.name));
    Ok(())
}

/// Which rows [`remove_enrollment`] may remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemovalScope {
    /// Any row (`ah enroll uninstall`, unchanged).
    AnyRow,
    /// Operator rows only (`ah logout --enrollment <NAME>`). An automatic row
    /// belongs to the user's sign-in: removing it here would be undone by the
    /// next reconcile pass while the session lasts, so the command refuses and
    /// names the form that does remove it.
    OperatorOnly,
}

/// Remove the enrollment `name` and wipe its identity material, then tell the
/// enrollment-agent to drop its connection.
///
/// The one implementation behind `ah enroll uninstall` and
/// `ah logout --enrollment <NAME>` (CLI/login.md § Planned Changes).
pub(crate) async fn remove_enrollment(
    paths: &paths::EnrollmentPaths,
    name: &str,
    scope: RemovalScope,
) -> Result<()> {
    let lock = RegistryLock::acquire(&paths.registry_path())
        .context("acquire the enrollment-registry lock")?;
    let mut registry = EnrollmentRegistry::load_or_default(&paths.registry_path())?;
    let Some(row) = registry.get(name) else {
        bail!("enrollment '{name}' not found");
    };
    if scope == RemovalScope::OperatorOnly && row.is_daemon_owned() {
        bail!(
            "enrollment '{name}' is this computer's automatic enrollment for {}; it is \
             removed by signing out: `ah logout --server {}`",
            row.remote_server,
            row.remote_server
        );
    }
    registry.remove(name);
    registry.save_atomic(&paths.registry_path())?;

    // Wipe the per-enrollment subdir so a future install with the same name
    // can't inherit a stale SVID. Still under the registry lock: an install of
    // the same name running between the save and the wipe would otherwise
    // have the identity it just staged wiped.
    let per_dir = paths.per_enrollment_dir(name);
    if per_dir.exists() {
        std::fs::remove_dir_all(&per_dir)
            .with_context(|| format!("wipe per-enrollment dir {}", per_dir.display()))?;
    }
    // Released before the enrollment-agent is signalled, as in
    // `install_operator_enrollment`.
    drop(lock);

    let _ = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Reload,
    )
    .await;
    Ok(())
}

/// `ah enroll share --team <id>`.
///
/// Resolves which enrollment to widen, which executor row it holds, and which
/// platform session authenticates the call, then asks the server to widen it.
/// The client does **no** authorization of its own: whether the caller may
/// widen this enrollment, and whether they are a live member of the target
/// team, are decided server-side against current database membership
/// (Executor-Enrollment.md §3.4.1), because a client-side check is advice and a
/// server-side one is a control.
pub(crate) async fn run_share(
    paths: &paths::EnrollmentPaths,
    config: &crate::config::ConfigResult,
    args: ShareArgs,
) -> Result<()> {
    let team = args.team.trim();
    if team.is_empty() {
        bail!("ah enroll share: --team requires a team id");
    }

    let registry = EnrollmentRegistry::load_or_default(&paths.registry_path())
        .context("load enrollment registry")?;
    let name = match args.name.as_deref() {
        Some(name) => name.to_string(),
        None => registry
            .default
            .clone()
            .context("no default enrollment; pass --name <enrollment>")?,
    };
    let entry = registry.get(&name).with_context(|| format!("enrollment '{name}' not found"))?;

    let executor_id = match args.executor.as_deref() {
        Some(executor) => executor.to_string(),
        None => read_staged_executor_id(entry)?,
    };

    // The bearer token comes from the platform session for this enrollment's
    // server, which is the same credential §2.4.2's self-enroll mint uses.
    let credentials_dir = crate::login::credentials_dir(config)?;
    let session_path = crate::login::session::SessionStore::path_in(&credentials_dir);
    let sessions = crate::login::session::SessionStore::load(&session_path)
        .with_context(|| format!("load platform sessions from {}", session_path.display()))?;
    let server = entry.remote_server.trim_end_matches('/').to_string();
    let session = sessions.get(&server).with_context(|| {
        format!("no platform session for {server}; run `ah login --server {server}` first")
    })?;

    let url = format!("{server}/api/v1/executors/{executor_id}/share");
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .context("build HTTP client")?;
    let response = client
        .post(&url)
        .bearer_auth(&session.access_token)
        .json(&serde_json::json!({ "team_id": team }))
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if !status.is_success() {
        // Surface the server's error body verbatim: for a withheld verb it is
        // the diagnostic that names the policy, and paraphrasing it would
        // discard the only actionable part.
        bail!("POST {url} -> HTTP {status}: {body}");
    }

    println_line(&format!(
        "enrollment '{name}' ({executor_id}) shared with team {team}"
    ));
    Ok(())
}

/// The server-authoritative executor id for an enrollment, read back from the
/// bootstrap payload the redemption path persisted.
fn read_staged_executor_id(entry: &EnrollmentEntry) -> Result<String> {
    let bootstrap = entry.bootstrap_source.as_ref().with_context(|| {
        format!(
            "enrollment '{}' has no staged bootstrap identity; pass --executor <id>",
            entry.name
        )
    })?;
    let raw =
        fs::read_to_string(bootstrap).with_context(|| format!("read {}", bootstrap.display()))?;
    let parsed: serde_json::Value =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", bootstrap.display()))?;
    parsed
        .pointer("/vm_id")
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .with_context(|| format!("{} has no vm_id", bootstrap.display()))
}

pub(crate) async fn run_reload(paths: &paths::EnrollmentPaths) -> Result<()> {
    let resp = control_protocol::send_request(
        &paths.control_socket,
        &control_protocol::ControlRequest::Reload,
    )
    .await?;
    match resp {
        control_protocol::ControlResponse::Reloaded {
            added,
            removed,
            updated,
        } => {
            println_line(&format!(
                "reloaded: added={} removed={} updated={}",
                added.len(),
                removed.len(),
                updated.len()
            ));
            Ok(())
        }
        other => bail!("unexpected daemon response: {:?}", other),
    }
}

/// M12: drive the platform service supervisor — SCM on Windows,
/// systemd on Linux, launchd on macOS — through the shared back-end in
/// [`crate::service`].
///
/// The supervisor calls are blocking (`systemctl`/`launchctl`
/// subprocesses, `advapi32` SCM calls that wait for a state
/// transition), so they run on a blocking thread rather than stalling a
/// tokio worker for up to the 30-second transition timeout.
pub(crate) async fn run_daemon(paths: &paths::EnrollmentPaths, args: DaemonArgs) -> Result<()> {
    // `Set` is pure file I/O against the enrollment state dir; it never
    // touches the service supervisor.
    if let DaemonCommands::Set(set_args) = args.command {
        return run_daemon_set(paths, set_args).await;
    }

    let spec = crate::service::enrollment_daemon_spec(paths)
        .context("resolve the enrollment-daemon service definition")?;
    let command = args.command.clone();
    let spec_for_task = spec.clone();
    let lines = tokio::task::spawn_blocking(move || -> Result<Vec<String>> {
        let spec = spec_for_task;
        match command {
            DaemonCommands::Enable => {
                crate::service::enable(&spec)
                    .with_context(|| format!("enable the '{}' service", spec.name))?;
                let state = crate::service::status(&spec)?;
                Ok(vec![format!(
                    "enrollment-daemon service '{}' enabled and {} ({})",
                    spec.name,
                    state,
                    spec.command_line()
                )])
            }
            DaemonCommands::Disable => {
                crate::service::disable(&spec)
                    .with_context(|| format!("disable the '{}' service", spec.name))?;
                Ok(vec![format!(
                    "enrollment-daemon service '{}' stopped and removed",
                    spec.name
                )])
            }
            DaemonCommands::Status => {
                let state = crate::service::status(&spec)
                    .with_context(|| format!("query the '{}' service", spec.name))?;
                let mut out = vec![format!("{:<24}  {}", spec.name, state)];
                match crate::daemon::read_pid_file_opt(&spec.pid_file) {
                    Ok(Some(pid)) => out.push(format!(
                        "pid-file                  {} (pid {})",
                        spec.pid_file.display(),
                        pid.pid
                    )),
                    Ok(None) => out.push(format!(
                        "pid-file                  {} (absent)",
                        spec.pid_file.display()
                    )),
                    Err(err) => out.push(format!(
                        "pid-file                  {} (unreadable: {err})",
                        spec.pid_file.display()
                    )),
                }
                Ok(out)
            }
            DaemonCommands::Restart => {
                crate::service::restart(&spec)
                    .with_context(|| format!("restart the '{}' service", spec.name))?;
                let state = crate::service::status(&spec)?;
                Ok(vec![format!(
                    "enrollment-daemon service '{}' restarted and {}",
                    spec.name, state
                )])
            }
            // Handled above; kept exhaustive so a new subcommand is a
            // compile error rather than a silent no-op.
            DaemonCommands::Set(_) => unreachable!("`set` is dispatched before the blocking task"),
        }
    })
    .await
    .context("run the service-supervisor call on a blocking thread")??;

    for line in lines {
        println_line(&line);
    }
    Ok(())
}

async fn run_daemon_set(paths: &paths::EnrollmentPaths, args: DaemonSetArgs) -> Result<()> {
    let cfg_path = paths.daemon_config_path();
    let mut cfg = daemon_config::DaemonConfig::load_or_default(&cfg_path)?;

    let mut touched = false;
    if let Some(spec) = args.idle_shutdown.as_deref() {
        // Validate up-front so a typo doesn't get persisted as a
        // string the daemon then refuses to load.
        let _ = daemon_config::parse_idle_shutdown(spec)?;
        cfg.idle_shutdown = Some(spec.to_string());
        touched = true;
    }

    if !touched {
        bail!("ah enroll daemon set: no knob specified (pass --idle-shutdown=<spec>)");
    }

    cfg.save_atomic(&cfg_path)?;
    println_line(&format!(
        "daemon config written to {} (idle-shutdown={})",
        cfg_path.display(),
        cfg.idle_shutdown.as_deref().unwrap_or("<unset>")
    ));
    Ok(())
}

fn derive_name(args: &InstallArgs) -> Result<String> {
    if let Some(name) = &args.name {
        if name.is_empty() {
            bail!("--name must not be empty");
        }
        return Ok(name.clone());
    }
    derive_name_from_server(&args.remote_server)
}

/// The enrollment `<name>` a server URL maps to: its host.
///
/// Extracted from [`derive_name`] because the Fleet Connect M2 reconciler must
/// derive **the same** name from a platform session's server URL that
/// `ah enroll install --remote-server <same url>` would derive. If the two ever
/// disagreed, `ah enroll install` against a server the daemon already
/// auto-enrolled would create a second row instead of performing §2.4.4's
/// documented in-place promotion — and the daemon would go on reconciling the
/// orphan.
pub fn derive_name_from_server(remote_server: &str) -> Result<String> {
    let parsed = url::Url::parse(remote_server)
        .with_context(|| format!("not a valid server URL: {remote_server}"))?;
    let host = parsed
        .host_str()
        .with_context(|| format!("server URL has no host: {remote_server}"))?;
    Ok(host.to_string())
}

/// Reason an **automatic** (daemon-owned, §2.4.4) enrollment is not currently
/// connected, or `None` when the row looks healthy.
///
/// Operator rows always return `None`: their disconnection is an operator
/// alert raised elsewhere (§6.7.1), not something `ah enroll status`
/// editorialises about. For auto rows the reason is the daemon's own last
/// error when it recorded one, and otherwise the state that explains the
/// absence of a connection — a laptop that is merely paused is not a failure,
/// but the user still deserves to be told why nothing is connected.
fn auto_row_disconnect_reason(st: &control_protocol::EnrollmentStatus) -> Option<String> {
    if !st.source.is_daemon_owned() {
        return None;
    }
    if let Some(err) = st.last_error.as_deref().filter(|err| !err.is_empty()) {
        return Some(err.to_string());
    }
    match st.state {
        control_protocol::EnrollmentStatusState::Paused => Some(format!(
            "paused; run `ah enroll resume {}` to reconnect this device",
            st.name
        )),
        control_protocol::EnrollmentStatusState::Active if st.spawned_secs == 0 => Some(
            "the daemon has not established this device's enrollment connection yet".to_string(),
        ),
        control_protocol::EnrollmentStatusState::Active => None,
    }
}

fn format_enrollment_list_line(st: &control_protocol::EnrollmentStatus) -> String {
    let mut line = format!(
        "{name:<24}  {state:?}  source={source}  default={default}  {url}",
        name = st.name,
        state = st.state,
        source = st.source,
        default = st.is_default,
        url = st.remote_server,
    );
    if let Some(err) = st.last_error.as_deref().filter(|err| !err.is_empty()) {
        line.push_str("  last-error=");
        line.push_str(err);
    }
    line
}

/// The exact line `ah enroll status` prints for one enrollment.
///
/// Public so a test can assert on what a user actually sees rather than on the
/// struct behind it: every field here exists to be read by a person, and a
/// field that reaches the struct but never the line is not surfaced.
pub fn format_enrollment_status_line(st: &control_protocol::EnrollmentStatus) -> String {
    let mut line = format!(
        "{}: state={:?} source={} remote-server={} default={} spawned-secs={}",
        st.name, st.state, st.source, st.remote_server, st.is_default, st.spawned_secs
    );
    // Login-First-Onboarding M6 (Fleet-Observability.md §4.2): where the
    // connection stands, where it dials, how long it has been trying, and when
    // its identity runs out. Each is printed only when the daemon reported it,
    // so a pre-M6 daemon's row reads as it always did.
    if let Some(connection) = st.connection {
        line.push_str(&format!(" connection={connection}"));
    }
    if let Some(address) = st.dialed_address.as_deref() {
        line.push_str(&format!(" dialed={address}"));
    }
    if let Some(since) = st.connecting_since.as_deref() {
        line.push_str(&format!(" connecting-since={since} attempt={}", st.attempt));
    }
    push_identity_expiry(&mut line, st.not_after.as_deref(), st.expired);
    // Fleet Connect M3 (§2.4.1): re-mint activity, reported only while there is
    // any. A steady-state enrollment has never re-minted, and a column of zeroes
    // on every healthy row would bury the one row that is actually struggling.
    if st.remint_attempts > 0 || st.remints_succeeded > 0 {
        line.push_str(&format!(
            " remint-attempts={} remints-succeeded={}",
            st.remint_attempts, st.remints_succeeded
        ));
    }
    if let Some(err) = st.last_error.as_deref().filter(|err| !err.is_empty()) {
        line.push_str(" last-error=");
        line.push_str(err);
    }
    if let Some(reason) = auto_row_disconnect_reason(st) {
        line.push_str(" not-connected-because=");
        line.push_str(&reason);
    }
    line
}

/// Append ` identity-not-after=<RFC 3339> identity-expired=<bool>` when the
/// identity's expiry is known.
fn push_identity_expiry(line: &mut String, not_after: Option<&str>, expired: Option<bool>) {
    if let Some(not_after) = not_after {
        line.push_str(&format!(" identity-not-after={not_after}"));
        if let Some(expired) = expired {
            line.push_str(&format!(" identity-expired={expired}"));
        }
    }
}

/// `ah enroll list` rendering for a row no responding daemon reports: the
/// on-disk registry knows the provenance even though it knows nothing about
/// connection state, so the source column is still honest here.
fn format_registry_list_line(
    entry: &EnrollmentEntry,
    is_default: bool,
    absent: NoLiveStatus,
) -> String {
    let mut line = format!(
        "{name:<24}  state={state:?}  source={source}  default={default}  {url}  {marker}",
        name = entry.name,
        state = entry.state,
        source = entry.source,
        default = is_default,
        url = entry.remote_server,
        marker = absent.marker(),
    );
    // Fleet Connect M2 (§2.4.2): a self-enrollment failure is recorded on the
    // row precisely so it survives the daemon that observed it. The daemon
    // being offline is the case where that matters most, so the fallback
    // renderer must not be the one place the diagnostic is dropped.
    if let Some(err) = registry_row_failure_reason(entry) {
        line.push_str("  last-error=");
        line.push_str(&err);
    }
    line
}

/// `ah enroll status` rendering for a row no responding daemon reports.
///
/// Mirrors [`format_enrollment_status_line`]'s shape for the fields the
/// on-disk row actually knows, and carries the recorded reconciliation failure
/// so `ah enroll status` answers "why is this device not in my fleet?" whether
/// the row's owner is down (`DaemonOffline`) or simply is not the daemon that
/// answered (`NotOwnedByResponder`).
fn format_registry_status_line(
    entry: &EnrollmentEntry,
    is_default: bool,
    absent: NoLiveStatus,
) -> String {
    let mut line = format!(
        "{}: state={:?} source={} remote-server={} default={} {}",
        entry.name,
        entry.state,
        entry.source,
        entry.remote_server,
        is_default,
        absent.marker()
    );
    // What the registry and the identity on disk know without a daemon: the
    // address the row would dial and when its identity expires.
    line.push_str(&format!(" dialed={}", dialed_address(entry)));
    if let Some(at) = identity_not_after(entry) {
        let not_after = at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        push_identity_expiry(&mut line, Some(&not_after), Some(at <= chrono::Utc::now()));
    }
    if let Some(err) = registry_row_failure_reason(entry) {
        line.push_str(" last-error=");
        line.push_str(&err);
        line.push_str(" not-connected-because=");
        line.push_str(&err);
    }
    line
}

/// The recorded reconciliation failure for a row, if it has one.
///
/// Only daemon-owned rows report one: `last_error` is written exclusively by
/// reconciliation, which never touches an operator row (§2.4.4), so a non-empty
/// value on an operator row could only be hand-edited — and narrating a
/// hand-edited field back at the operator would be inventing a diagnostic.
fn registry_row_failure_reason(entry: &EnrollmentEntry) -> Option<String> {
    if !entry.is_daemon_owned() {
        return None;
    }
    entry.last_error.as_deref().filter(|err| !err.is_empty()).map(str::to_string)
}

/// User-facing line of output. Avoids `println!` directly so we can
/// keep the CLI's overall stdout discipline (see `messages` module
/// pattern in other subcommands).
fn println_line(line: &str) {
    #[allow(clippy::disallowed_methods)]
    {
        println!("{line}");
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

    use ah_enroll_config::{EnrollmentEntry, EnrollmentSource, EnrollmentState};

    use super::control_protocol::{EnrollmentStatus, EnrollmentStatusState};
    use super::{
        NoLiveStatus, format_enrollment_list_line, format_enrollment_status_line,
        format_registry_list_line, write_bootstrap_source,
    };
    use crate::enroll::paths::EnrollmentPaths;

    struct TestLog {
        path: PathBuf,
        file: std::fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            use std::io::Write as _;

            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = PathBuf::from("target/test-logs/ah-cli/enroll");
            std::fs::create_dir_all(&dir).expect("create enrollment CLI test log dir");
            let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
            let mut file = std::fs::File::create(&path).expect("create enrollment CLI test log");
            writeln!(file, "test={name}").expect("write enrollment CLI test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            use std::io::Write as _;

            writeln!(self.file, "{}", message.as_ref()).expect("write enrollment CLI test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let _ = self.file.flush();
                let size = std::fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    fn bootstrap_token(vm_id: &str, org_claim: (&str, &str)) -> String {
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
        let mut claims = serde_json::json!({
            "iss": "ah-enrollment",
            "aud": "ah-executors-enroll",
            "exp": 2_000_000_000_i64,
            "iat": 1_999_999_000_i64,
            "jti": "single-use-test-jti",
            "vm_id": vm_id,
        });
        claims[org_claim.0] = serde_json::json!(org_claim.1);
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        format!("{header}.{payload}.test-signature")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn enrollment_status_output_includes_last_error() {
        let status = EnrollmentStatus {
            name: "127.0.0.1".to_string(),
            remote_server: "http://127.0.0.1:3001".to_string(),
            state: EnrollmentStatusState::Active,
            spawned_secs: 42,
            is_default: true,
            last_error: Some(
                "LR4: redeem bootstrap JWT: enrollment response missing cert_pem".to_string(),
            ),
            source: EnrollmentSource::Operator,
            remint_attempts: 0,
            remints_succeeded: 0,
            ..Default::default()
        };

        let list_line = format_enrollment_list_line(&status);
        assert!(
            list_line.contains("last-error=LR4: redeem bootstrap JWT"),
            "list output should expose the daemon's last error, got: {list_line}"
        );

        let status_line = format_enrollment_status_line(&status);
        assert!(
            status_line.contains("enrollment response missing cert_pem"),
            "status output should expose the full failure context, got: {status_line}"
        );
    }

    /// Fleet Connect M0 verification: "`ah enroll list` output distinguishes
    /// daemon-managed rows from operator rows, and `ah enroll status` names
    /// the failure reason on a disconnected auto row."
    ///
    /// Exercises the two renderers `run_list`/`run_status` print through, plus
    /// the daemon-offline fallback renderer, because a user whose daemon is
    /// down still needs to see which rows the daemon owns.
    ///
    /// @tag fleet-connect
    /// @spec specs/Executor-Enrollment.md#244-source--auto-rows-are-daemon-owned
    #[test]
    #[serial_test::parallel(env)]
    fn test_enroll_list_renders_source_column() {
        let mut log = TestLog::new("test_enroll_list_renders_source_column");

        let operator = EnrollmentStatus {
            name: "ops.example.com".to_string(),
            remote_server: "https://ops.example.com:4111".to_string(),
            state: EnrollmentStatusState::Active,
            spawned_secs: 120,
            is_default: false,
            last_error: None,
            source: EnrollmentSource::Operator,
            remint_attempts: 0,
            remints_succeeded: 0,
            ..Default::default()
        };
        let auto = EnrollmentStatus {
            name: "fleet.example.com".to_string(),
            remote_server: "https://fleet.example.com:4111".to_string(),
            state: EnrollmentStatusState::Active,
            spawned_secs: 0,
            is_default: true,
            last_error: Some("self-enroll refused: executor.self_enroll not granted".to_string()),
            source: EnrollmentSource::Auto,
            remint_attempts: 0,
            remints_succeeded: 0,
            ..Default::default()
        };

        let operator_line = format_enrollment_list_line(&operator);
        let auto_line = format_enrollment_list_line(&auto);
        log.record(format!("list operator: {operator_line}"));
        log.record(format!("list auto:     {auto_line}"));
        assert!(
            operator_line.contains("source=operator"),
            "`ah enroll list` must tag operator rows, got: {operator_line}"
        );
        assert!(
            auto_line.contains("source=auto"),
            "`ah enroll list` must tag daemon-managed rows, got: {auto_line}"
        );
        assert_ne!(
            operator_line.contains("source=auto"),
            auto_line.contains("source=auto"),
            "the two row kinds must be distinguishable in `ah enroll list` output"
        );

        // `ah enroll status` names *why* a daemon-managed row is not connected.
        let auto_status = format_enrollment_status_line(&auto);
        log.record(format!("status auto: {auto_status}"));
        assert!(
            auto_status.contains("source=auto"),
            "status output must carry the provenance too, got: {auto_status}"
        );
        assert!(
            auto_status.contains("not-connected-because=")
                && auto_status.contains("executor.self_enroll not granted"),
            "status must name the reason the auto row is not connected, got: {auto_status}"
        );

        // A healthy auto row is not editorialised about...
        let healthy_auto = EnrollmentStatus {
            last_error: None,
            spawned_secs: 30,
            ..auto.clone()
        };
        let healthy_line = format_enrollment_status_line(&healthy_auto);
        log.record(format!("status healthy auto: {healthy_line}"));
        assert!(
            !healthy_line.contains("not-connected-because="),
            "a connected auto row must not claim a failure, got: {healthy_line}"
        );

        // ...but a paused one is, because "nothing is connected" still needs an
        // explanation the user can act on.
        let paused_auto = EnrollmentStatus {
            state: EnrollmentStatusState::Paused,
            last_error: None,
            spawned_secs: 30,
            ..auto.clone()
        };
        let paused_line = format_enrollment_status_line(&paused_auto);
        log.record(format!("status paused auto: {paused_line}"));
        assert!(
            paused_line.contains("not-connected-because=paused")
                && paused_line.contains("ah enroll resume fleet.example.com"),
            "a paused auto row must name the reason and the remedy, got: {paused_line}"
        );

        // An operator row that is down is an operator alert (§6.7.1), not
        // something `ah enroll status` narrates on the daemon's behalf.
        let down_operator = EnrollmentStatus {
            state: EnrollmentStatusState::Paused,
            ..operator.clone()
        };
        let down_line = format_enrollment_status_line(&down_operator);
        log.record(format!("status paused operator: {down_line}"));
        assert!(
            !down_line.contains("not-connected-because="),
            "operator rows must not get the auto-row reason annotation, got: {down_line}"
        );

        // Daemon-offline fallback: the registry still knows the provenance.
        let offline_auto = format_registry_list_line(
            &EnrollmentEntry::new("fleet.example.com", "https://fleet.example.com:4111")
                .with_source(EnrollmentSource::Auto),
            true,
            NoLiveStatus::DaemonOffline,
        );
        let mut offline_operator_entry =
            EnrollmentEntry::new("ops.example.com", "https://ops.example.com:4111");
        offline_operator_entry.state = EnrollmentState::Paused;
        let offline_operator =
            format_registry_list_line(&offline_operator_entry, false, NoLiveStatus::DaemonOffline);
        log.record(format!("offline auto:     {offline_auto}"));
        log.record(format!("offline operator: {offline_operator}"));
        assert!(
            offline_auto.contains("source=auto") && offline_auto.contains("(daemon offline)"),
            "the offline listing must still tag daemon-managed rows, got: {offline_auto}"
        );
        assert!(
            offline_operator.contains("source=operator"),
            "the offline listing must still tag operator rows, got: {offline_operator}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_token_is_staged_outside_registry_with_private_permissions() {
        let mut log =
            TestLog::new("bootstrap_token_is_staged_outside_registry_with_private_permissions");
        let tmp = tempfile::tempdir().unwrap();
        let paths = EnrollmentPaths {
            state_dir: tmp.path().join("state"),
            control_socket: tmp.path().join("control.sock"),
        };
        let token = bootstrap_token(
            "byo-9f80f2fc51521691-gha-32583074998-1",
            ("org_id", "org-production"),
        );
        let path = write_bootstrap_source(&paths, "production-smoke", &token).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        log.record(format!("path={} payload={value}", path.display()));
        assert_eq!(
            value["vm_id"], "byo-9f80f2fc51521691-gha-32583074998-1",
            "the server-authoritative token identity, not the local profile name, drives Hello"
        );
        assert_eq!(value["enrollment"]["token"], token);
        assert_eq!(
            path.parent().and_then(std::path::Path::file_name),
            Some(std::ffi::OsStr::new("production-smoke")),
            "the local enrollment name remains the on-disk profile key"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    /// Self-Hosted-Fleet M3: `--bootstrap-token-file` reads and trims the
    /// token, refuses an empty file, and cannot be combined with the inline
    /// flag.
    #[test]
    #[serial_test::parallel(env)]
    fn bootstrap_token_file_is_read_trimmed_and_exclusive() {
        use clap::Parser as _;

        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            install: super::InstallArgs,
        }

        let dir = tempfile::tempdir().unwrap();
        let token_file = dir.path().join("token");
        std::fs::write(&token_file, "\n  header.payload.sig \n").unwrap();
        let cli = Cli::try_parse_from([
            "install",
            "--remote-server",
            "https://hub.example.test",
            "--bootstrap-token-file",
            token_file.to_str().unwrap(),
            "--unless-enrolled",
        ])
        .unwrap();
        assert!(cli.install.operator.unless_enrolled);
        assert_eq!(
            super::resolve_bootstrap_token(&cli.install.operator).unwrap().as_deref(),
            Some("header.payload.sig")
        );

        let empty = dir.path().join("empty");
        std::fs::write(&empty, " \n").unwrap();
        let cli = Cli::try_parse_from([
            "install",
            "--remote-server",
            "https://hub.example.test",
            "--bootstrap-token-file",
            empty.to_str().unwrap(),
        ])
        .unwrap();
        assert!(super::resolve_bootstrap_token(&cli.install.operator).is_err());

        assert!(
            Cli::try_parse_from([
                "install",
                "--remote-server",
                "https://hub.example.test",
                "--bootstrap-token",
                "t",
                "--bootstrap-token-file",
                token_file.to_str().unwrap(),
            ])
            .is_err(),
            "the inline token and the token file are mutually exclusive"
        );
    }

    /// Login-First-Onboarding M6: `ah login status` names each enrollment's
    /// connection, dial target, attempt and identity expiry in its text form
    /// (Fleet-Observability.md §4.2), and prints only what the daemon reported.
    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_status_line_carries_the_connection_fields() {
        use super::control_protocol::EnrollmentConnection;

        let connecting = EnrollmentStatus {
            name: "hub".to_string(),
            remote_server: "https://hub.example".to_string(),
            source: EnrollmentSource::Operator,
            connection: Some(EnrollmentConnection::Lost),
            dialed_address: Some("https://hub.example:4433".to_string()),
            connecting_since: Some("2026-11-07T10:02:00Z".to_string()),
            attempt: 4,
            not_after: Some("2026-11-08T10:00:00Z".to_string()),
            expired: Some(false),
            ..Default::default()
        };
        let line = format_enrollment_status_line(&connecting);
        for field in [
            "connection=lost",
            "dialed=https://hub.example:4433",
            "connecting-since=2026-11-07T10:02:00Z attempt=4",
            "identity-not-after=2026-11-08T10:00:00Z identity-expired=false",
        ] {
            assert!(line.contains(field), "{field} missing from: {line}");
        }

        // Connected: no connecting episode to report.
        let connected = EnrollmentStatus {
            connection: Some(EnrollmentConnection::Connected),
            connecting_since: None,
            ..connecting.clone()
        };
        let line = format_enrollment_status_line(&connected);
        assert!(line.contains("connection=connected"), "{line}");
        assert!(
            !line.contains("connecting-since=") && !line.contains("attempt="),
            "{line}"
        );

        // A pre-M6 daemon's row reads as it always did.
        let old = EnrollmentStatus {
            name: "hub".to_string(),
            source: EnrollmentSource::Operator,
            ..Default::default()
        };
        let line = format_enrollment_status_line(&old);
        for absent in ["connection=", "dialed=", "connecting-since=", "identity-"] {
            assert!(
                !line.contains(absent),
                "{absent} printed for an old daemon: {line}"
            );
        }

        // The JSON names are the spec's.
        let doc = serde_json::to_value(&connecting).unwrap();
        for key in [
            "dialed_address",
            "connecting_since",
            "attempt",
            "not_after",
            "expired",
        ] {
            assert!(doc.get(key).is_some(), "{key} missing from {doc}");
        }
        assert_eq!(doc["connection"], "lost");
    }

    /// Login-First-Onboarding M6: each row is answered by the daemon that owns
    /// it — `operator` rows by the enrollment-agent, `auto` rows by the
    /// per-user daemon — and a row its owner does not report says whether the
    /// owner is down or simply not running it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_status_rows_are_answered_by_their_owner() {
        use super::{LiveViews, ReportRow, union_rows};
        use ah_enroll_config::EnrollmentRegistry;

        let mut registry = EnrollmentRegistry::default();
        registry.upsert(EnrollmentEntry::new("ops", "https://ops.example"));
        let mut failed_auto = EnrollmentEntry::new("fleet", "https://fleet.example")
            .with_source(EnrollmentSource::Auto);
        failed_auto.last_error = Some("self-enroll refused".to_string());
        registry.upsert(failed_auto);
        registry.upsert(
            EnrollmentEntry::new("laptop", "https://laptop.example")
                .with_source(EnrollmentSource::Auto),
        );

        let live = |name: &str, source: EnrollmentSource| EnrollmentStatus {
            name: name.to_string(),
            source,
            spawned_secs: 7,
            ..Default::default()
        };
        let describe = |rows: &[ReportRow<'_>]| -> Vec<String> {
            rows.iter()
                .map(|row| match row {
                    ReportRow::Live(st) => format!("{}:live", st.name),
                    ReportRow::Registry { entry, absent, .. } => {
                        format!("{}:{}", entry.name, absent.code())
                    }
                })
                .collect()
        };

        // Nothing answers: every row is from disk, its owner offline.
        let rows = union_rows(&LiveViews::default(), &registry, None);
        assert_eq!(
            describe(&rows),
            [
                "ops:daemon_offline",
                "fleet:daemon_offline",
                "laptop:daemon_offline"
            ]
        );

        // Only the per-user daemon answers, running `laptop`: the automatic
        // rows are its to answer, the operator row's owner is offline.
        let views = LiveViews {
            agent: None,
            daemon: Some(vec![live("laptop", EnrollmentSource::Auto)]),
        };
        let rows = union_rows(&views, &registry, None);
        assert_eq!(
            describe(&rows),
            ["ops:daemon_offline", "fleet:not_running", "laptop:live"]
        );
        // The failed row still carries its reason.
        let ReportRow::Registry { entry, absent, .. } = &rows[1] else {
            panic!("fleet is from disk");
        };
        let line = super::format_registry_status_line(entry, false, *absent);
        assert!(
            line.contains("not-connected-because=self-enroll refused")
                && line.contains("(no live status; its daemon is not running it)"),
            "{line}"
        );

        // Both answer: each row from its owner; a row only the other daemon
        // still runs (just promoted) is reported live, not lost.
        let views = LiveViews {
            agent: Some(vec![
                live("ops", EnrollmentSource::Operator),
                live("orphan", EnrollmentSource::Operator),
            ]),
            daemon: Some(vec![
                live("laptop", EnrollmentSource::Auto),
                live("ops", EnrollmentSource::Auto),
            ]),
        };
        let rows = union_rows(&views, &registry, None);
        assert_eq!(
            describe(&rows),
            [
                "ops:live",
                "fleet:not_running",
                "laptop:live",
                "orphan:live"
            ]
        );
        let ReportRow::Live(ops) = &rows[0] else {
            panic!("ops is live")
        };
        assert_eq!(
            ops.source,
            EnrollmentSource::Operator,
            "ops is answered by its owner"
        );

        // The name filter applies to every source.
        let rows = union_rows(&views, &registry, Some("laptop"));
        assert_eq!(describe(&rows), ["laptop:live"]);
    }

    /// The dial target `ah login status` prints carries no credential.
    #[test]
    #[serial_test::parallel(env)]
    fn test_login_m6_dialed_address_drops_credentials() {
        let mut entry = EnrollmentEntry::new("hub", "https://user:pw@hub.example:8443/?token=x#f");
        assert_eq!(super::dialed_address(&entry), "https://hub.example:8443");
        entry.fleet_url = Some("https://hub.example:4433".to_string());
        assert_eq!(super::dialed_address(&entry), "https://hub.example:4433");
        entry.fleet_url = Some("not a url with user:pw@host:1".to_string());
        assert!(!super::dialed_address(&entry).contains("pw"));
    }

    /// Self-Hosted-Fleet.md §3.2: `--api-key-file` is an alternative to a
    /// staged token, never a companion to one, and an empty key file is
    /// refused without echoing anything.
    #[test]
    #[serial_test::parallel(env)]
    fn api_key_file_is_exclusive_with_token_flags_and_refuses_an_empty_file() {
        use clap::Parser as _;

        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            install: super::InstallArgs,
        }

        let mut log =
            TestLog::new("api_key_file_is_exclusive_with_token_flags_and_refuses_an_empty_file");
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("api-key");
        std::fs::write(&key_file, "\n  ahk_example_key \n").unwrap();
        let key_arg = key_file.to_str().unwrap();

        let cli = Cli::try_parse_from([
            "install",
            "--remote-server",
            "https://hub.example.test",
            "--api-key-file",
            key_arg,
            "--unless-enrolled",
        ])
        .unwrap();
        assert_eq!(
            cli.install.api_key_file.as_deref(),
            Some(key_file.as_path())
        );
        assert_eq!(
            super::read_secret_file(&key_file, "--api-key-file").unwrap(),
            "ahk_example_key"
        );

        for other in [
            ["--bootstrap-token", "t"],
            ["--bootstrap-token-file", key_arg],
        ] {
            let parsed = Cli::try_parse_from([
                "install",
                "--remote-server",
                "https://hub.example.test",
                "--api-key-file",
                key_arg,
                other[0],
                other[1],
            ]);
            log.record(format!(
                "{} with --api-key-file: ok={}",
                other[0],
                parsed.is_ok()
            ));
            assert!(
                parsed.is_err(),
                "--api-key-file and {} are mutually exclusive",
                other[0]
            );
        }

        let empty = dir.path().join("empty");
        std::fs::write(&empty, " \n").unwrap();
        let error = super::read_secret_file(&empty, "--api-key-file").unwrap_err();
        log.record(format!("empty key file: {error:#}"));
        assert!(format!("{error:#}").contains("is empty"));
    }
}
