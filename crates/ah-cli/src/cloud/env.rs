// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud env …`: cloud environments declared once in
//! `.agents/cloud-environments.toml` and rendered into each service's own
//! configuration (`specs/Cloud-Environments.md` § Commands, CENV-AREQ1).
//!
//! The commands are thin: `ah-cloud-sessions` owns the declaration, the
//! access fragment and the renderers. `render` writes nothing remote.

use std::path::{Path, PathBuf};

use ah_cloud_sessions::binding::{self, BINDINGS_FILE};
use ah_cloud_sessions::cloud_service::{Account, PlannedService};
use ah_cloud_sessions::{
    AccessError, ApplyOutcome, BindingStore, CloudService, Declaration, DeclarationError, Drift,
    RenderedEnvironment, ServiceId, render, resolve_access,
};
use clap::{Args, Subcommand};
use serde_json::json;

use super::commands::CloudCommandFailed;
use super::fit::{FitSourceArgs, UNFIT, assessment_json, check_tier_service, warn};
use crate::rest_cli::write_stdout_line;
use ah_cloud_sessions::fit::{self as fit_rule, Assessment};

/// `ah cloud env` subcommands.
#[derive(Subcommand, Clone, Debug)]
pub enum EnvCommands {
    /// Render one declared environment into one service's artifacts (setup
    /// text, committed files, service settings); writes nothing remote
    ///
    /// Without `--out` the artifacts are printed; with it they are written
    /// under the directory, beside `render.json` (the manifest, with the
    /// rendered digest). A declaration that holds a secret value is refused
    /// naming the key (exit 2).
    Render(RenderArgs),
    /// Write a declared environment into each service and account it names,
    /// only where the rendered digest differs from the binding's
    ///
    /// `--service` limits it to one service; `--account` to one account
    /// (default: the declared accounts, `default` for `"all"`). `--dry-run`
    /// reports what would be written and writes nothing. A service that
    /// cannot write environments yet is refused naming its milestone (exit
    /// 18); its other services still run. The bindings are kept on this
    /// device (`cloud-env-bindings.json` in Agent Harbor's state directory).
    ///
    /// Before anything is written, the bundle selection is checked against
    /// each service's plan tier with the fit baseline (CENV-AREQ5): one that
    /// does not fit with 10% headroom is refused naming the resource and both
    /// figures (code `unfit`, exit 19) unless `--allow-unfit` is given; an
    /// unmeasured or partly measured one is applied with a warning.
    Apply(ApplyArgs),
    /// Each binding of a declared environment against a fresh rendering:
    /// in-sync, drifted or not-applied (no service is contacted)
    Status(StatusArgs),
}

/// `ah cloud env apply`.
#[derive(Args, Clone, Debug)]
pub struct ApplyArgs {
    /// The environment (`[environment.<name>]`)
    pub environment: String,
    /// Only this account (default: the accounts the declaration names)
    #[arg(long, value_name = "LABEL")]
    pub account: Option<String>,
    /// Report what would be written; write nothing
    #[arg(long)]
    pub dry_run: bool,
    /// Apply a selection that does not fit the service's hardware, and record
    /// that this was given on the binding (CENV-D7)
    #[arg(long)]
    pub allow_unfit: bool,
    #[command(flatten)]
    pub fit: FitSourceArgs,
    #[command(flatten)]
    pub declaration: DeclarationArgs,
}

/// `ah cloud env status`.
#[derive(Args, Clone, Debug)]
pub struct StatusArgs {
    /// The environment (default: every declared environment)
    pub environment: Option<String>,
    #[command(flatten)]
    pub fit: FitSourceArgs,
    #[command(flatten)]
    pub declaration: DeclarationArgs,
}

/// Where the declaration is read from.
#[derive(Args, Clone, Debug, Default)]
pub struct DeclarationArgs {
    /// The declaration file (default: `.agents/cloud-environments.toml` in
    /// the current directory or its nearest parent that has one)
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

/// `ah cloud env render`.
#[derive(Args, Clone, Debug)]
pub struct RenderArgs {
    /// The environment (`[environment.<name>]`); the service is the global
    /// `--service` of `ah cloud` (default claude)
    pub environment: String,
    /// Write the artifacts and `render.json` under this directory instead
    /// of printing them
    #[arg(long, value_name = "DIR")]
    pub out: Option<PathBuf>,
    #[command(flatten)]
    pub declaration: DeclarationArgs,
}

/// The stable error code of a refused declaration (exit 2, a usage error).
pub const INVALID_DECLARATION: &str = "invalid_declaration";

fn fail_declaration(error: &DeclarationError, json: bool) -> CloudCommandFailed {
    let code = match error {
        DeclarationError::Read { .. } | DeclarationError::NotFound { .. } => "not_found",
        _ => INVALID_DECLARATION,
    };
    CloudCommandFailed::new(code, error.to_string(), json)
}

fn fail_access(error: &AccessError, json: bool) -> CloudCommandFailed {
    let code = match error {
        AccessError::Command { .. } => "access_failed",
        AccessError::UnknownImplementation { .. } | AccessError::Invalid { .. } => {
            INVALID_DECLARATION
        }
    };
    CloudCommandFailed::new(code, error.to_string(), json)
}

/// The declaration `args` names, with the workspace root its commands run
/// in (the directory holding `.agents/`).
fn load_declaration(
    args: &DeclarationArgs,
    json: bool,
) -> Result<(PathBuf, Declaration), CloudCommandFailed> {
    let (path, declaration) = match &args.file {
        Some(file) => (file.clone(), Declaration::load(file)),
        None => {
            let cwd = std::env::current_dir().map_err(|e| {
                CloudCommandFailed::new(
                    "usage",
                    format!("cannot read the current directory: {e}"),
                    json,
                )
            })?;
            match Declaration::discover(&cwd) {
                Ok((path, declaration)) => (path, Ok(declaration)),
                Err(e) => return Err(fail_declaration(&e, json)),
            }
        }
    };
    let declaration = declaration.map_err(|e| fail_declaration(&e, json))?;
    Ok((workspace_root(&path), declaration))
}

/// `<root>/.agents/cloud-environments.toml` → `<root>`; any other file's
/// own directory.
pub(crate) fn workspace_root(declaration: &Path) -> PathBuf {
    let dir = declaration.parent().unwrap_or(Path::new("."));
    if dir.file_name().is_some_and(|n| n == ".agents") {
        dir.parent().unwrap_or(Path::new(".")).to_path_buf()
    } else {
        dir.to_path_buf()
    }
}

/// Render `environment` for `service` from the loaded declaration.
pub fn render_environment(
    declaration: &Declaration,
    root: &Path,
    environment: &str,
    service: ServiceId,
    json: bool,
) -> Result<RenderedEnvironment, CloudCommandFailed> {
    let env = declaration.environment(environment).map_err(|e| fail_declaration(&e, json))?;
    let family = declaration.family_of(env);
    let access = resolve_access(env, family, service, root).map_err(|e| fail_access(&e, json))?;
    render(service, env, &access).map_err(|e| fail_declaration(&e, json))
}

fn print(text: impl AsRef<str>, json: bool) -> Result<(), CloudCommandFailed> {
    write_stdout_line(text).map_err(|e| CloudCommandFailed::new("output", format!("{e:#}"), json))
}

/// Run `ah cloud env <subcommand>`.
pub async fn run(
    command: EnvCommands,
    service: Option<ServiceId>,
    json: bool,
) -> Result<(), CloudCommandFailed> {
    match command {
        EnvCommands::Apply(args) => apply(args, service, json).await,
        EnvCommands::Status(args) => status(args, service, json),
        EnvCommands::Render(args) => {
            let service = service.unwrap_or(ServiceId::Claude);
            let (root, declaration) = load_declaration(&args.declaration, json)?;
            let rendered =
                render_environment(&declaration, &root, &args.environment, service, json)?;
            if let Some(out) = &args.out {
                rendered.write_to_dir(out).map_err(|e| {
                    CloudCommandFailed::new(
                        "output",
                        format!("cannot write the rendering under {}: {e}", out.display()),
                        json,
                    )
                })?;
            }
            if json {
                let mut manifest = rendered.manifest_json();
                if args.out.is_none() {
                    manifest["contents"] = json!(
                        rendered
                            .artifacts
                            .iter()
                            .map(|(path, a)| (path.clone(), a.content.clone()))
                            .collect::<std::collections::BTreeMap<_, _>>()
                    );
                }
                let text = serde_json::to_string_pretty(&manifest)
                    .map_err(|e| CloudCommandFailed::new("output", e.to_string(), json))?;
                return print(text, json);
            }
            match &args.out {
                Some(out) => {
                    print(
                        format!(
                            "rendered {} for {} into {} ({})",
                            rendered.environment,
                            rendered.service,
                            out.display(),
                            rendered.digest()
                        ),
                        json,
                    )?;
                    for (path, artifact) in &rendered.artifacts {
                        print(
                            format!("  {path}  ({})", describe(&artifact.destination)),
                            json,
                        )?;
                    }
                    Ok(())
                }
                None => {
                    print(
                        format!(
                            "# {} for {} ({})",
                            rendered.environment,
                            rendered.service,
                            rendered.digest()
                        ),
                        json,
                    )?;
                    for (path, artifact) in &rendered.artifacts {
                        print(
                            format!("\n==> {path} ({}) <==", describe(&artifact.destination)),
                            json,
                        )?;
                        print(artifact.content.trim_end(), json)?;
                    }
                    Ok(())
                }
            }
        }
    }
}

fn describe(destination: &ah_cloud_sessions::Destination) -> String {
    match destination {
        ah_cloud_sessions::Destination::Commit => "commit".to_string(),
        ah_cloud_sessions::Destination::Setting(name) => format!("service setting: {name}"),
    }
}

/// The device's binding store (`<state dir>/cloud-env-bindings.json`).
pub(super) fn binding_store(json: bool) -> Result<BindingStore, CloudCommandFailed> {
    Ok(BindingStore::at(state_dir(json)?.join(BINDINGS_FILE)))
}

/// Agent Harbor's state directory (`AH_HOME`, else the platform default).
fn state_dir(json: bool) -> Result<PathBuf, CloudCommandFailed> {
    ah_local_db::Database::default_base_dir().map_err(|e| {
        CloudCommandFailed::new(
            "registry",
            format!("Agent Harbor's state directory: {e}"),
            json,
        )
    })
}

/// The agy program Antigravity's calls run (else `agy` on `PATH`).
pub const ANTIGRAVITY_AGY_ENV: &str = "AH_ANTIGRAVITY_AGY";

/// Where Antigravity's pushed branches are read (else GitHub): a base URL
/// that `<owner>/<name>.git` is appended to.
pub const ANTIGRAVITY_GIT_BASE_ENV: &str = "AH_ANTIGRAVITY_GIT_BASE";

/// Antigravity's `CloudService` over this device's agy login (`$HOME`'s
/// `.gemini`), with its state in Agent Harbor's state directory.
pub fn antigravity_service(
    json: bool,
) -> Result<ah_cloud_sessions::antigravity::AntigravityService, CloudCommandFailed> {
    use ah_cloud_sessions::antigravity::{AgyConfig, AntigravityService, GITHUB_BASE, Timeouts};
    let nonempty = |name: &str| std::env::var(name).ok().filter(|v| !v.trim().is_empty());
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).ok_or_else(|| {
        CloudCommandFailed::new(
            "usage",
            "HOME is not set: agy's login is found under it",
            json,
        )
    })?;
    Ok(AntigravityService::new(AgyConfig {
        program: PathBuf::from(nonempty(ANTIGRAVITY_AGY_ENV).unwrap_or_else(|| "agy".into())),
        env: Vec::new(),
        agy_home: PathBuf::from(home),
        state_dir: state_dir(json)?,
        git_base: nonempty(ANTIGRAVITY_GIT_BASE_ENV).unwrap_or_else(|| GITHUB_BASE.into()),
        timeouts: Timeouts::default(),
    }))
}

/// The services `env` is applied to: `--service`, else every service it
/// declares.
fn services_of(
    env: &ah_cloud_sessions::DeclaredEnvironment,
    service: Option<ServiceId>,
    json: bool,
) -> Result<Vec<ServiceId>, CloudCommandFailed> {
    match service {
        Some(id) if env.services.names(id) => Ok(vec![id]),
        Some(id) => Err(fail_declaration(
            &DeclarationError::ServiceNotDeclared {
                environment: env.name.clone(),
                service: id,
            },
            json,
        )),
        None => Ok(env.declared_services()),
    }
}

/// The accounts of `service` in `env`: `--account`, else the declared
/// labels, else (`"all"`) [`DEFAULT_ACCOUNT`]. Services whose environment
/// belongs to a repository or a project (Copilot, Antigravity) have the one
/// account [`DEFAULT_ACCOUNT`].
fn accounts_of(
    env: &ah_cloud_sessions::DeclaredEnvironment,
    service: ServiceId,
    explicit: Option<&str>,
) -> Vec<String> {
    use ah_cloud_sessions::declaration::Accounts;
    if let Some(label) = explicit {
        return vec![label.to_string()];
    }
    let declared = match service {
        ServiceId::Claude => env.services.claude.as_ref(),
        ServiceId::Codex => env.services.codex.as_ref(),
        ServiceId::Cursor => env.services.cursor.as_ref(),
        ServiceId::Copilot | ServiceId::Antigravity => None,
    };
    match declared.map(|s| &s.accounts) {
        Some(Accounts::Named(labels)) => labels.clone(),
        Some(Accounts::All) | None => vec![DEFAULT_ACCOUNT.to_string()],
    }
}

/// The account a service with no account of its own is bound under, and
/// what `"all"` resolves to until each service lists its accounts.
pub const DEFAULT_ACCOUNT: &str = "default";

/// The `CloudService` that writes `service`'s environments. Claude Code's
/// needs its login, Codex's its Codex login (CENV-M7), Cursor's its API key
/// (`CURSOR_API_KEY`, CENV-M5), Copilot's runs `gh` (CENV-M6), Antigravity's
/// drives agy (CENV-M8).
fn cloud_service(
    service: ServiceId,
    json: bool,
) -> Result<Box<dyn CloudService>, CloudCommandFailed> {
    match service {
        ServiceId::Claude => {
            let client = ah_claude_cloud::CloudClient::from_env(
                None,
                &ah_claude_cloud::CloudEnv::from_process(),
            )
            .map_err(|e| CloudCommandFailed::new(e.code(), e.to_string(), json))?;
            Ok(Box::new(ah_claude_cloud::ClaudeService::new(client, None)))
        }
        ServiceId::Codex => Ok(Box::new(super::codex::codex_service(None, json)?)),
        // `gh` on PATH; secret values from `AH_CLOUD_SECRET_<NAME>`
        // (spec § The Copilot cloud agent route).
        ServiceId::Copilot => Ok(Box::new(ah_cloud_sessions::copilot::CopilotService::new(
            Box::new(ah_cloud_sessions::copilot::gh::GhCli::default()),
            Box::new(ah_cloud_sessions::copilot::EnvSecretSource),
        ))),
        ServiceId::Cursor => Ok(Box::new(super::cursor::service(None))),
        ServiceId::Antigravity => Ok(Box::new(antigravity_service(json)?)),
    }
}

/// `ah cloud env apply`.
async fn apply(
    args: ApplyArgs,
    service: Option<ServiceId>,
    json: bool,
) -> Result<(), CloudCommandFailed> {
    let (root, declaration) = load_declaration(&args.declaration, json)?;
    let env = declaration
        .environment(&args.environment)
        .map_err(|e| fail_declaration(&e, json))?;
    let services = services_of(env, service, json)?;
    let explicit_tier = args.fit.tier(json)?;
    check_tier_service(explicit_tier, &services, json)?;
    let baseline = args.fit.load(&root, json)?;
    let store = binding_store(json)?;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    let mut rows = Vec::new();
    let mut first_failure: Option<CloudCommandFailed> = None;
    for id in services {
        // The fit gate (CENV-AREQ5) runs before anything is rendered or
        // written: a refused selection contacts no service and binds nothing.
        let assessment = Assessment::new(
            &env.bundle.selector,
            fit_rule::tier_for(id, explicit_tier),
            baseline.as_ref(),
        );
        let fit = assessment_json(&assessment);
        if let Some(refusal) = assessment.refusal() {
            if !args.allow_unfit {
                for account in accounts_of(env, id, args.account.as_deref()) {
                    rows.push(json!({
                        "service": id, "account": account, "environment": env.name,
                        "fit": fit,
                        "result": {"outcome": "failed", "code": UNFIT, "message": refusal},
                    }));
                }
                if first_failure.is_none() {
                    first_failure = Some(CloudCommandFailed::new(UNFIT, refusal, json));
                }
                continue;
            }
            warn(
                &format!("{id}: applying with --allow-unfit: {refusal}"),
                json,
            )?;
        } else if let Some(warning) = assessment.warning() {
            warn(&format!("{id}: {warning}"), json)?;
        }
        let rendered = render_environment(&declaration, &root, &env.name, id, json)?;
        // What the service will not do with the rendering, said before it is
        // applied (Codex: the install script never runs, CENV-M7).
        for caveat in ah_codex_cloud::apply_caveats(&rendered) {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "note: {caveat}");
        }
        for account in accounts_of(env, id, args.account.as_deref()) {
            let acct = Account(account.clone());
            let current = store
                .get(id, &account, &env.name)
                .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), json))?;
            // An unchanged digest and a dry run never call the service
            // (`binding::apply` decides that before any call), so neither
            // needs its login: they run against the planned stand-in.
            let in_sync = binding::drift(&rendered, current.as_ref()) == Drift::InSync;
            let outcome: Result<ApplyOutcome, (String, String)> = if args.dry_run || in_sync {
                binding::apply(
                    &PlannedService(id),
                    &store,
                    &acct,
                    &rendered,
                    args.dry_run,
                    args.allow_unfit,
                    now_ms,
                )
                .await
                .map_err(|e| apply_error(&e))
            } else {
                match cloud_service(id, json) {
                    Ok(svc) => binding::apply(
                        svc.as_ref(),
                        &store,
                        &acct,
                        &rendered,
                        false,
                        args.allow_unfit,
                        now_ms,
                    )
                    .await
                    .map_err(|e| apply_error(&e)),
                    Err(e) => Err((e.code, e.message)),
                }
            };
            match outcome {
                Ok(outcome) => rows.push(json!({
                    "service": id, "account": account, "environment": env.name,
                    "digest": rendered.digest(), "fit": fit, "result": outcome,
                })),
                Err((code, message)) => {
                    rows.push(json!({
                        "service": id, "account": account, "environment": env.name,
                        "digest": rendered.digest(), "fit": fit,
                        "result": {"outcome": "failed", "code": code, "message": message},
                    }));
                    if first_failure.is_none() {
                        first_failure = Some(CloudCommandFailed::new(&code, message, json));
                    }
                }
            }
        }
    }
    if json {
        print(
            serde_json::to_string_pretty(&json!({ "applied": rows }))
                .map_err(|e| CloudCommandFailed::new("output", e.to_string(), json))?,
            json,
        )?;
    } else {
        for row in &rows {
            let result = &row["result"];
            let detail = result["message"].as_str().unwrap_or("");
            print(
                format!(
                    "{} {} {}: {} {}",
                    row["environment"].as_str().unwrap_or(""),
                    row["service"].as_str().unwrap_or(""),
                    row["account"].as_str().unwrap_or(""),
                    result["outcome"].as_str().unwrap_or(""),
                    detail
                )
                .trim_end(),
                json,
            )?;
        }
    }
    match first_failure {
        Some(mut failure) => {
            failure.answered = true;
            Err(failure)
        }
        None => Ok(()),
    }
}

/// An apply failure as its stable code and message.
fn apply_error(error: &ah_cloud_sessions::ApplyError) -> (String, String) {
    match error {
        ah_cloud_sessions::ApplyError::Service(e) => (e.code().to_string(), e.to_string()),
        ah_cloud_sessions::ApplyError::Store(e) => ("registry".to_string(), e.to_string()),
    }
}

/// `ah cloud env status`.
fn status(
    args: StatusArgs,
    service: Option<ServiceId>,
    json: bool,
) -> Result<(), CloudCommandFailed> {
    let (root, declaration) = load_declaration(&args.declaration, json)?;
    let names: Vec<String> = match &args.environment {
        Some(name) => {
            declaration.environment(name).map_err(|e| fail_declaration(&e, json))?;
            vec![name.clone()]
        }
        None => declaration.environments.keys().cloned().collect(),
    };
    let explicit_tier = args.fit.tier(json)?;
    let baseline = args.fit.load(&root, json)?;
    let store = binding_store(json)?;
    let bindings = store
        .load()
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), json))?;
    let mut rows = Vec::new();
    for name in names {
        let env = declaration.environment(&name).map_err(|e| fail_declaration(&e, json))?;
        let services = match service {
            Some(id) if !env.services.names(id) => continue,
            Some(id) => vec![id],
            None => env.declared_services(),
        };
        for id in services {
            let rendered = render_environment(&declaration, &root, &name, id, json)?;
            let digest = rendered.digest();
            let fit = assessment_json(&Assessment::new(
                &env.bundle.selector,
                fit_rule::tier_for(id, explicit_tier),
                baseline.as_ref(),
            ));
            let mut accounts = accounts_of(env, id, None);
            for b in bindings.iter().filter(|b| b.service == id && b.environment == name) {
                if !accounts.contains(&b.account) {
                    accounts.push(b.account.clone());
                }
            }
            for account in accounts {
                let bound = bindings
                    .iter()
                    .find(|b| b.service == id && b.environment == name && b.account == account);
                rows.push(json!({
                    "environment": name, "service": id, "account": account,
                    "drift": binding::drift(&rendered, bound),
                    "rendered_digest": digest,
                    "fit": fit,
                    "binding": bound,
                }));
            }
        }
    }
    if json {
        return print(
            serde_json::to_string_pretty(&json!({ "environments": rows }))
                .map_err(|e| CloudCommandFailed::new("output", e.to_string(), json))?,
            json,
        );
    }
    for row in &rows {
        print(
            format!(
                "{} {} {}: {}, fit {} on {}",
                row["environment"].as_str().unwrap_or(""),
                row["service"].as_str().unwrap_or(""),
                row["account"].as_str().unwrap_or(""),
                row["drift"].as_str().unwrap_or(""),
                row["fit"]["verdict"].as_str().unwrap_or(""),
                row["fit"]["tier"].as_str().unwrap_or(""),
            ),
            json,
        )?;
    }
    Ok(())
}
