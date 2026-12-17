// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud codex env …`: Codex Cloud environment configurations
//! (`specs/Browser-Automation/Codex.md` § Environment operations, CODEX-AREQ1
//! and CODEX-AREQ2).
//!
//! The commands are thin: they turn flags into the `ah-codex-cloud` request
//! types, call the library and print its answer. The library owns the
//! protocol, the login rules (read, never refreshed) and the publication
//! sequence.
//!
//! Codex Cloud's tasks (milestone CENV-M7, `specs/Cloud-Environments.md` §
//! Commands) go through [`ah_codex_cloud::CodexService`]:
//! `ah cloud codex launch <env>` starts a thread in the environment `ah
//! cloud env apply` bound, and `ah cloud status|send|land --service codex
//! <thread>` follow it, message it and land its patch. Each records the
//! thread in the service-neutral registry (service `codex`).

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::cloud_service::{
    Account, CloudService as _, Cursor, ServiceError, SessionRef, TaskResult, TaskSpec, UserMessage,
};
use ah_cloud_sessions::state::CloudState;
use ah_codex_cloud::client::resolve_base_url;
use ah_codex_cloud::exec::{DEFAULT_PROGRAM, ExecLauncher, PROGRAM_ENV};
use ah_codex_cloud::login::now_unix;
use ah_codex_cloud::repos::GhRepoResolver;
use ah_codex_cloud::service::is_thread_id;
use ah_codex_cloud::threads::{GRPC_ORIGIN_ENV, ThreadClient, resolve_grpc_origin};
use ah_codex_cloud::{
    CodexCloudError, CodexEnv, CodexLogin, CodexService, EgressRule, EnvironmentClient,
    EnvironmentConfig, EnvironmentSettings, EnvironmentUpdate, LAUNCH_CAVEAT, ListScope,
    MetadataChange, NetworkPolicy, Repository, SettingsChange, ShareSettings,
};
use ah_domain_types::cloud_session::{CloudSessionRecord, CloudSessionState};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use super::commands::{
    CloudCommandFailed, CmdResult, Ctx, LandArgs, RegistryLandRecorder, SendArgs, StatusArgs,
    print_land_report, warn_unshared,
};
use super::registry::Sharing;
use crate::rest_cli::write_stdout_line;

/// The caveat printed when a command writes an install script (spec §
/// Environment operations, "Install script").
pub const INSTALL_SCRIPT_CAVEAT: &str = "note: Codex stores the install script but runs it only in \
     the web app's onboarding thread, not in threads started on this configuration";

/// `ah cloud codex` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum CodexCommands {
    /// Codex Cloud environment configurations: list, show, create, update
    Env {
        #[command(subcommand)]
        command: EnvCommands,
    },
    /// Start a Codex Cloud task in an environment `ah cloud env apply`
    /// bound (`codex exec --cloud --env`); prints the thread id, which
    /// `ah cloud status|send|land --service codex` take
    Launch(LaunchArgs),
}

/// `ah cloud codex launch`.
#[derive(Args, Clone, Debug)]
pub struct LaunchArgs {
    /// The declared environment (`.agents/cloud-environments.toml`)
    pub environment: String,
    /// The task's prompt
    #[arg(long, value_name = "TEXT")]
    pub prompt: String,
    /// The account label the environment was applied for (default: the
    /// environment's one Codex binding)
    #[arg(long, value_name = "LABEL")]
    pub account: Option<String>,
    /// The batch id recorded on the thread's registry record
    #[arg(long, value_name = "ID", default_value = "")]
    pub batch: String,
    /// The task key recorded on the thread's registry record
    #[arg(long, value_name = "KEY", default_value = "")]
    pub task_key: String,
    #[command(flatten)]
    pub login: LoginArgs,
}

/// `ah cloud codex env` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum EnvCommands {
    /// The account's configurations, its own and those shared with the
    /// workspace
    List(LoginArgs),
    /// One configuration with its published settings and any pending draft
    Show {
        /// The configuration id (`<uuid>~asenvcfg_<hex>`)
        id: String,
        #[command(flatten)]
        login: LoginArgs,
    },
    /// Create a configuration and publish it so `codex exec --cloud --env`
    /// can select it (CODEX-AREQ1)
    Create {
        /// The configuration's name
        #[arg(long)]
        name: String,
        #[command(flatten)]
        settings: SettingsArgs,
        #[command(flatten)]
        login: LoginArgs,
    },
    /// Change a configuration's settings and publish them; settings left out
    /// keep their values (CODEX-AREQ2)
    Update {
        /// The configuration id (`<uuid>~asenvcfg_<hex>`)
        id: String,
        /// A new name
        #[arg(long)]
        name: Option<String>,
        #[command(flatten)]
        settings: SettingsArgs,
        #[command(flatten)]
        login: LoginArgs,
    },
}

/// Where the Codex login is read from.
#[derive(Args, Clone, Debug, Default)]
pub struct LoginArgs {
    /// The Codex home whose `auth.json` holds the ChatGPT login (default
    /// `$CODEX_HOME`, else `~/.codex`)
    #[arg(long)]
    pub codex_home: Option<PathBuf>,
}

/// The network policy flag.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkArg {
    /// No egress
    Disabled,
    /// Any host
    Unrestricted,
    /// Only the `--allow-host` hosts
    Restricted,
}

/// The sharing flag.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareArg {
    /// Only the owner
    Private,
    /// Everyone in the ChatGPT workspace
    Workspace,
}

impl From<ShareArg> for ShareSettings {
    fn from(value: ShareArg) -> Self {
        match value {
            ShareArg::Private => Self::Private,
            ShareArg::Workspace => Self::Workspace,
        }
    }
}

/// The settings flags shared by `create` and `update`. On `update` a flag
/// left out keeps the configuration's value.
#[derive(Args, Clone, Debug, Default)]
pub struct SettingsArgs {
    /// A description
    #[arg(long)]
    pub description: Option<String>,
    /// A repository as `<id>=<ref>[:<mount path>]`, e.g.
    /// `github-1615365=master:pprb` (repeatable; on `update` it replaces the
    /// list)
    #[arg(long = "repository", value_name = "ID=REF[:MOUNT]")]
    pub repositories: Vec<String>,
    /// A file holding the install script
    #[arg(long)]
    pub install_script_file: Option<PathBuf>,
    /// The agent's working directory (absolute)
    #[arg(long)]
    pub cwd: Option<String>,
    /// The network policy
    #[arg(long, value_enum)]
    pub network: Option<NetworkArg>,
    /// A host a restricted network policy allows (repeatable)
    #[arg(long = "allow-host", value_name = "HOST")]
    pub allow_hosts: Vec<String>,
    /// Who can use the configuration
    #[arg(long, value_enum)]
    pub share: Option<ShareArg>,
}

/// Parses `<id>=<ref>[:<mount path>]`.
pub fn parse_repository(spec: &str) -> Result<Repository, String> {
    let (id, rest) = spec
        .split_once('=')
        .ok_or_else(|| format!("--repository {spec:?}: expected <id>=<ref>[:<mount path>]"))?;
    let (git_ref, mount) = match rest.split_once(':') {
        Some((r, m)) => (r, Some(m)),
        None => (rest, None),
    };
    if id.is_empty() || git_ref.is_empty() || mount.is_some_and(str::is_empty) {
        return Err(format!(
            "--repository {spec:?}: the id, the ref and a given mount path must not be empty"
        ));
    }
    Ok(Repository {
        repository_id: id.to_owned(),
        git_ref: git_ref.to_owned(),
        mount_path: mount.map(str::to_owned),
        github_link_id: None,
    })
}

/// The network policy the flags name, if any. `--allow-host` needs
/// `--network restricted`, and `restricted` needs at least one host.
pub fn network_policy(args: &SettingsArgs) -> Result<Option<NetworkPolicy>, String> {
    let rules: Vec<EgressRule> =
        args.allow_hosts.iter().map(|h| EgressRule { host: h.clone() }).collect();
    match (args.network, rules.is_empty()) {
        (None, true) => Ok(None),
        (Some(NetworkArg::Restricted), false) => Ok(Some(NetworkPolicy::Restricted {
            presets: vec![],
            egress_rules: rules,
        })),
        (Some(NetworkArg::Restricted), true) => {
            Err("--network restricted needs at least one --allow-host".into())
        }
        (_, false) => Err("--allow-host is used only with --network restricted".into()),
        (Some(NetworkArg::Disabled), true) => Ok(Some(NetworkPolicy::Disabled)),
        (Some(NetworkArg::Unrestricted), true) => Ok(Some(NetworkPolicy::Unrestricted)),
    }
}

fn read_script(path: Option<&Path>) -> Result<Option<String>, String> {
    path.map(|p| {
        std::fs::read_to_string(p)
            .map_err(|e| format!("cannot read --install-script-file {}: {e}", p.display()))
    })
    .transpose()
}

/// The versioned settings change the flags name.
pub fn settings_change(args: &SettingsArgs) -> Result<SettingsChange, String> {
    let repositories = if args.repositories.is_empty() {
        None
    } else {
        Some(
            args.repositories
                .iter()
                .map(|r| parse_repository(r))
                .collect::<Result<Vec<_>, _>>()?,
        )
    };
    Ok(SettingsChange {
        repositories,
        install_script: read_script(args.install_script_file.as_deref())?,
        cwd: args.cwd.clone(),
        network_policy: network_policy(args)?,
    })
}

/// What `create` writes. Unset flags take Codex's defaults for a new
/// configuration: no repositories, an unrestricted network, private.
pub fn create_settings(name: &str, args: &SettingsArgs) -> Result<EnvironmentSettings, String> {
    let change = settings_change(args)?;
    Ok(EnvironmentSettings {
        name: name.to_owned(),
        description: args.description.clone(),
        repositories: change.repositories.unwrap_or_default(),
        install_script: change.install_script,
        cwd: change.cwd,
        network_policy: change.network_policy.unwrap_or(NetworkPolicy::Unrestricted),
        share_settings: args.share.map(Into::into).unwrap_or(ShareSettings::Private),
    })
}

/// What `update` changes.
pub fn update_request(
    name: Option<&str>,
    args: &SettingsArgs,
) -> Result<EnvironmentUpdate, String> {
    Ok(EnvironmentUpdate {
        metadata: MetadataChange {
            name: name.map(str::to_owned),
            description: args.description.clone(),
            share_settings: args.share.map(Into::into),
        },
        settings: settings_change(args)?,
    })
}

fn fail(error: &CodexCloudError, json: bool) -> CloudCommandFailed {
    CloudCommandFailed::new(error.code(), error.to_string(), json)
}

fn client(login: &LoginArgs, json: bool) -> Result<EnvironmentClient, CloudCommandFailed> {
    let env = CodexEnv::from_process();
    let base = resolve_base_url(&env).map_err(|e| fail(&e, json))?;
    let path = env.auth_file(login.codex_home.as_deref()).ok_or_else(|| {
        fail(
            &CodexCloudError::LoginMissing {
                detail: "no --codex-home, CODEX_HOME or home directory".into(),
            },
            json,
        )
    })?;
    let codex_login = CodexLogin::read(&path, now_unix()).map_err(|e| fail(&e, json))?;
    EnvironmentClient::new(base, codex_login).map_err(|e| fail(&e, json))
}

/// The one-line or JSON rendering of a configuration.
pub fn render_config(config: &EnvironmentConfig, json: bool) -> String {
    if json {
        return json!({
            "id": config.id,
            "name": config.name,
            "version_id": config.version_id,
            "version_revision": config.version_revision,
            "status": config.status,
            "selectable": config.is_selectable(),
            "repositories": config.repositories,
            "install_script": config.install_script,
            "cwd": config.cwd,
            "network_policy": config.network_policy,
            "share_settings": config.share_settings,
            "draft": config.draft.as_ref().map(|d| json!({
                "id": d.id, "revision": d.revision, "base_version_id": d.base_version_id,
            })),
        })
        .to_string();
    }
    let revision = config.version_revision.map_or_else(|| "?".to_owned(), |r| r.to_string());
    let mut line = format!(
        "{}  {}  revision {}  {}",
        config.id, config.name, revision, config.status
    );
    if !config.is_selectable() {
        line.push_str("  (not selectable yet)");
    }
    if let Some(draft) = &config.draft {
        line.push_str(&format!("  draft revision {}", draft.revision));
    }
    line
}

fn print(text: String, json: bool) -> Result<(), CloudCommandFailed> {
    write_stdout_line(text).map_err(|e| CloudCommandFailed::new("output", format!("{e:#}"), json))
}

fn caveat_if_script(settings_written: bool) {
    if settings_written {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "{INSTALL_SCRIPT_CAVEAT}");
    }
}

/// Runs `ah cloud codex …`.
pub(super) async fn run(ctx: &Ctx, command: CodexCommands) -> Result<(), CloudCommandFailed> {
    let json = ctx.json;
    let usage = |m: String| CloudCommandFailed::new("usage", m, json);
    let command = match command {
        CodexCommands::Env { command } => command,
        CodexCommands::Launch(args) => return launch(ctx, &args).await,
    };
    match command {
        EnvCommands::List(login) => {
            let c = client(&login, json)?;
            let mut all = c.list(ListScope::User).await.map_err(|e| fail(&e, json))?;
            for entry in c.list(ListScope::Workspace).await.map_err(|e| fail(&e, json))? {
                if !all.iter().any(|e| e.id == entry.id) {
                    all.push(entry);
                }
            }
            let text = if json {
                serde_json::to_string(&all)
                    .map_err(|e| CloudCommandFailed::new("output", e.to_string(), json))?
            } else {
                all.iter()
                    .map(|e| {
                        let revision =
                            e.version_revision.map_or_else(|| "?".to_owned(), |r| r.to_string());
                        format!("{}  {}  revision {revision}", e.id, e.name)
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            print(text, json)
        }
        EnvCommands::Show { id, login } => {
            let config = client(&login, json)?.get(&id).await.map_err(|e| fail(&e, json))?;
            print(render_config(&config, json), json)
        }
        EnvCommands::Create {
            name,
            settings,
            login,
        } => {
            let request = create_settings(&name, &settings).map_err(usage)?;
            let config = client(&login, json)?
                .create_and_publish(&request)
                .await
                .map_err(|e| fail(&e, json))?;
            caveat_if_script(request.install_script.is_some());
            print(render_config(&config, json), json)
        }
        EnvCommands::Update {
            id,
            name,
            settings,
            login,
        } => {
            let request = update_request(name.as_deref(), &settings).map_err(usage)?;
            if request.metadata.is_empty() && request.settings.is_empty() {
                return Err(usage("update names no change".into()));
            }
            let config = client(&login, json)?
                .update_and_publish(&id, &request)
                .await
                .map_err(|e| fail(&e, json))?;
            caveat_if_script(request.settings.install_script.is_some());
            print(render_config(&config, json), json)
        }
    }
}

// ---------------------------------------------------------------------------
// Tasks (CENV-M7)

/// Why `ah cloud <name> --service codex` has no Codex route.
pub fn unsupported_command(name: &str) -> String {
    let why = match name {
        "launch" => "a Codex task starts in a bound environment: use `ah cloud codex launch <env>`",
        "approve" => "Codex Cloud approvals are answered in the Codex app",
        "log" | "watch" => "follow a Codex thread with `ah cloud status --service codex <thread>`",
        _ => "Codex Cloud has no route for it",
    };
    format!("`ah cloud {name}` does not run on codex: {why}")
}

/// The Codex [`CloudService`](ah_cloud_sessions::CloudService) of this
/// host's Codex login (`--codex-home`, else `CODEX_HOME`, else `~/.codex`).
/// `AH_CODEX_CLOUD_BASE_URL` and `AH_CODEX_CLOUD_GRPC_URL` override the API
/// origins (tests), `AH_CODEX_BIN` the Codex CLI. Exec logs and patches are
/// kept under Agent Harbor's state directory, in `cloud-codex/`.
pub fn codex_service(codex_home: Option<&Path>, json: bool) -> CmdResult<CodexService> {
    let env = CodexEnv::from_process();
    let base = resolve_base_url(&env).map_err(|e| fail(&e, json))?;
    let path = env.auth_file(codex_home).ok_or_else(|| {
        fail(
            &CodexCloudError::LoginMissing {
                detail: "no --codex-home, CODEX_HOME or home directory".into(),
            },
            json,
        )
    })?;
    let login = CodexLogin::read(&path, now_unix()).map_err(|e| fail(&e, json))?;
    let environments = EnvironmentClient::new(base, login.clone()).map_err(|e| fail(&e, json))?;
    let grpc = std::env::var(GRPC_ORIGIN_ENV).ok().filter(|v| !v.is_empty());
    let thread_error = |e: ah_codex_cloud::threads::ThreadError| {
        CloudCommandFailed::new(e.code(), e.to_string(), json)
    };
    let origin = resolve_grpc_origin(grpc.as_deref()).map_err(thread_error)?;
    let threads = ThreadClient::new(&origin, login).map_err(thread_error)?;
    let state = ah_local_db::Database::default_base_dir()
        .map_err(|e| {
            CloudCommandFailed::new(
                "registry",
                format!("Agent Harbor's state directory: {e}"),
                json,
            )
        })?
        .join("cloud-codex");
    let program = std::env::var_os(PROGRAM_ENV)
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from(DEFAULT_PROGRAM), PathBuf::from);
    let home = codex_home.map(Path::to_path_buf).or(env.codex_home);
    let launcher = ExecLauncher::new(program, home, state.join("exec-logs"));
    Ok(CodexService::new(
        environments,
        Arc::new(threads),
        launcher,
        Arc::new(GhRepoResolver::default()),
        state.join("patches"),
    ))
}

fn fail_service(error: &ServiceError, json: bool) -> CloudCommandFailed {
    CloudCommandFailed::new(error.code(), error.to_string(), json)
}

fn validate_thread(ctx: &Ctx, id: &str) -> CmdResult<()> {
    if is_thread_id(id) {
        Ok(())
    } else {
        Err(CloudCommandFailed::new(
            "invalid_session_id",
            format!("{id:?} is not a Codex thread id"),
            ctx.json,
        ))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Records what is known of a Codex thread (service `codex`).
async fn record(ctx: &Ctx, record: CloudSessionRecord) -> CmdResult<Sharing> {
    let registry = ctx.registry().await?;
    let written = registry
        .record(&record)
        .await
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?;
    warn_unshared(&written.sharing);
    Ok(written.sharing)
}

fn thread_record(account: &str, thread_id: &str) -> CloudSessionRecord {
    CloudSessionRecord {
        session_id: thread_id.to_owned(),
        service: ServiceId::Codex.as_str().to_owned(),
        account: account.to_owned(),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    }
}

fn registry_state(state: CloudState) -> CloudSessionState {
    CloudSessionState::parse(state.as_str()).unwrap_or(CloudSessionState::Unknown)
}

fn caveat(text: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// `ah cloud codex launch`.
async fn launch(ctx: &Ctx, args: &LaunchArgs) -> CmdResult<()> {
    let json = ctx.json;
    let store = super::env::binding_store(json)?;
    let bindings: Vec<_> = store
        .load()
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), json))?
        .into_iter()
        .filter(|b| {
            b.service == ServiceId::Codex
                && b.environment == args.environment
                && args.account.as_ref().is_none_or(|a| &b.account == a)
        })
        .collect();
    let binding = match bindings.as_slice() {
        [one] => one.clone(),
        [] => {
            return Err(CloudCommandFailed::new(
                "not_applied",
                format!(
                    "environment {} has no Codex binding{} on this device; run `ah cloud env \
                     apply {} --service codex` first",
                    args.environment,
                    args.account.as_deref().map(|a| format!(" for {a}")).unwrap_or_default(),
                    args.environment
                ),
                json,
            ));
        }
        many => {
            return Err(CloudCommandFailed::new(
                "usage",
                format!(
                    "environment {} is bound for several Codex accounts ({}); name one with \
                     --account",
                    args.environment,
                    many.iter().map(|b| b.account.as_str()).collect::<Vec<_>>().join(", ")
                ),
                json,
            ));
        }
    };
    let service = codex_service(args.login.codex_home.as_deref(), json)?;
    caveat(LAUNCH_CAVEAT);
    let task = TaskSpec {
        prompt: args.prompt.clone(),
        repos: Vec::new(),
        batch_id: args.batch.clone(),
        task_key: args.task_key.clone(),
    };
    let account = Account(binding.account.clone());
    let session = service
        .launch(&account, &binding, &task)
        .await
        .map_err(|e| fail_service(&e, json))?;
    let sharing = record(
        ctx,
        CloudSessionRecord {
            batch_id: args.batch.clone(),
            task_key: args.task_key.clone(),
            launch_host: gethostname::gethostname().to_string_lossy().trim().to_owned(),
            state: CloudSessionState::Running,
            state_detail: "launched".into(),
            ..thread_record(&binding.account, &session.session_id)
        },
    )
    .await?;
    if json {
        ctx.print_json(&json!({
            "service": "codex",
            "account": binding.account,
            "session_id": session.session_id,
            "environment": binding.environment,
            "environment_id": binding.environment_id,
            "registry": sharing,
        }))
    } else {
        ctx.print_line(&session.session_id)
    }
}

/// The thread as a session: the account is `--account`, else the label
/// already recorded for the thread in the local registry (its launch), else
/// [`super::env::DEFAULT_ACCOUNT`], as for Claude Code's session commands.
async fn session_of(ctx: &Ctx, args_account: Option<&String>, id: &str) -> CmdResult<SessionRef> {
    let account = match args_account {
        Some(a) => a.clone(),
        None => ctx
            .registry()
            .await?
            .get_local(id)
            .await
            .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?
            .map(|r| r.account)
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| super::env::DEFAULT_ACCOUNT.to_owned()),
    };
    Ok(SessionRef {
        service: ServiceId::Codex,
        account,
        session_id: id.to_owned(),
    })
}

/// The thread's current state: one poll from the start.
async fn current_state(
    service: &CodexService,
    session: &SessionRef,
    json: bool,
) -> CmdResult<(CloudState, String)> {
    let (events, _) = service
        .poll(session, Cursor::default())
        .await
        .map_err(|e| fail_service(&e, json))?;
    let event = events.into_iter().last().ok_or_else(|| {
        CloudCommandFailed::new("decode_error", "the thread answered no state", json)
    })?;
    Ok((event.state, event.detail))
}

/// `ah cloud status --service codex <thread>`.
pub(super) async fn status(ctx: &Ctx, args: &StatusArgs) -> CmdResult<()> {
    validate_thread(ctx, &args.id)?;
    let service = codex_service(None, ctx.json)?;
    let session = session_of(ctx, args.common.account.as_ref(), &args.id).await?;
    let (state, detail) = current_state(&service, &session, ctx.json).await?;
    let sharing = record(
        ctx,
        CloudSessionRecord {
            state: registry_state(state),
            state_detail: super::commands::fit_text(
                &detail,
                ah_domain_types::cloud_session::MAX_STATE_DETAIL_CHARS,
            ),
            ..thread_record(&session.account, &args.id)
        },
    )
    .await?;
    if ctx.json {
        ctx.print_json(&json!({
            "service": "codex", "session_id": args.id, "state": state,
            "state_detail": detail, "registry": sharing,
        }))
    } else {
        ctx.print_line(format!("{}  {state}  {detail}", args.id))
    }
}

/// `ah cloud send --service codex <thread> <text>`.
pub(super) async fn send(ctx: &Ctx, args: &SendArgs) -> CmdResult<()> {
    validate_thread(ctx, &args.id)?;
    let service = codex_service(None, ctx.json)?;
    let session = session_of(ctx, args.common.account.as_ref(), &args.id).await?;
    service
        .send(&session, &UserMessage(args.text.clone()))
        .await
        .map_err(|e| fail_service(&e, ctx.json))?;
    if ctx.json {
        ctx.print_json(&json!({"service": "codex", "session_id": args.id, "sent": true}))
    } else {
        ctx.print_line(format!("sent to {}", args.id))
    }
}

/// The states a Codex thread is landed from.
const LANDABLE: [CloudState; 3] = [CloudState::Finished, CloudState::Idle, CloudState::Archived];

/// `ah cloud land --service codex <thread> --checkout DIR`: the thread's
/// completed file changes, as a patch bundle, through the one lander
/// (`git am --3way`, the checkout's pre-push gates, never forced).
pub(super) async fn land(ctx: &Ctx, args: &LandArgs) -> CmdResult<()> {
    use super::land::{LandRequest, LandSource};
    let json = ctx.json;
    validate_thread(ctx, &args.id)?;
    if args.bundle.is_some() || args.bundle_from_session.is_some() || args.branch.is_some() {
        return Err(CloudCommandFailed::new(
            "usage",
            "a Codex thread is landed from its own changes; --bundle, --bundle-from-session and \
             --branch do not apply",
            json,
        ));
    }
    let service = codex_service(None, json)?;
    let session = session_of(ctx, args.common.account.as_ref(), &args.id).await?;
    let (state, detail) = current_state(&service, &session, json).await?;
    if !LANDABLE.contains(&state) {
        return Err(CloudCommandFailed::new(
            "land_refused",
            format!(
                "session_not_stopped: Codex thread {} is {state} ({detail}); only a finished or \
                 idle thread is landed",
                args.id
            ),
            json,
        ));
    }
    let path = match service.result(&session).await.map_err(|e| fail_service(&e, json))? {
        TaskResult::Patch { path } => PathBuf::from(path),
        _ => {
            return Err(CloudCommandFailed::new(
                "land_refused",
                format!("no_changes: Codex thread {} changed no file", args.id),
                json,
            ));
        }
    };
    let request = LandRequest {
        session_id: args.id.clone(),
        checkout: args.checkout.clone(),
        remote: args.remote.clone(),
        to: args.to.clone(),
        source: LandSource::BundleFile(path),
        session_repo: None,
        session_branches: Vec::new(),
        host: gethostname::gethostname().to_string_lossy().trim().to_owned(),
        echo_push_output: !json,
    };
    super::land::validate_request(&request)
        .map_err(|e| CloudCommandFailed::new("usage", e.to_string(), json))?;
    let registry = ctx.registry().await?;
    // The thread's record must exist before a land entry merges into it.
    registry
        .record(&CloudSessionRecord {
            state: registry_state(state),
            ..thread_record(&session.account, &args.id)
        })
        .await
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), json))?;
    let mut recorder = RegistryLandRecorder {
        registry: &registry,
        session_id: args.id.clone(),
        service: ServiceId::Codex.as_str().to_owned(),
        sharing: None,
    };
    let report = super::land::land(&request, &mut recorder)
        .await
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), json))?;
    let sharing = recorder.sharing.clone().unwrap_or(Sharing::LocalOnly);
    print_land_report(ctx, &report, &sharing)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_spec_parses_with_and_without_a_mount() {
        assert_eq!(
            parse_repository("github-1=main:canary").unwrap(),
            Repository {
                repository_id: "github-1".into(),
                git_ref: "main".into(),
                mount_path: Some("canary".into()),
                github_link_id: None
            }
        );
        assert_eq!(parse_repository("github-1=main").unwrap().mount_path, None);
        for bad in ["github-1", "=main", "github-1=", "github-1=main:"] {
            assert!(parse_repository(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn network_flags_must_agree() {
        let args = |network, hosts: &[&str]| SettingsArgs {
            network,
            allow_hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            ..SettingsArgs::default()
        };
        assert_eq!(network_policy(&args(None, &[])).unwrap(), None);
        assert_eq!(
            network_policy(&args(Some(NetworkArg::Disabled), &[])).unwrap(),
            Some(NetworkPolicy::Disabled)
        );
        assert!(network_policy(&args(Some(NetworkArg::Restricted), &[])).is_err());
        assert!(network_policy(&args(None, &["a.b"])).is_err());
        assert!(network_policy(&args(Some(NetworkArg::Unrestricted), &["a.b"])).is_err());
        assert!(matches!(
            network_policy(&args(Some(NetworkArg::Restricted), &["a.b"])).unwrap(),
            Some(NetworkPolicy::Restricted { .. })
        ));
    }

    #[test]
    fn an_update_with_only_a_script_changes_only_the_script() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("setup.sh");
        std::fs::write(&script, "echo hi\n").unwrap();
        let args = SettingsArgs {
            install_script_file: Some(script),
            ..SettingsArgs::default()
        };
        let update = update_request(None, &args).unwrap();
        assert!(update.metadata.is_empty());
        assert_eq!(
            update.settings,
            SettingsChange {
                install_script: Some("echo hi\n".into()),
                ..SettingsChange::default()
            }
        );
    }

    #[test]
    fn create_defaults_to_private_and_unrestricted() {
        let s = create_settings("n", &SettingsArgs::default()).unwrap();
        assert_eq!(s.share_settings, ShareSettings::Private);
        assert_eq!(s.network_policy, NetworkPolicy::Unrestricted);
        assert!(s.repositories.is_empty());
    }
}
