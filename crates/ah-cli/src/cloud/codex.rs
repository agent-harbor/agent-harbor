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

use std::path::{Path, PathBuf};

use ah_codex_cloud::client::resolve_base_url;
use ah_codex_cloud::login::now_unix;
use ah_codex_cloud::{
    CodexCloudError, CodexEnv, CodexLogin, EgressRule, EnvironmentClient, EnvironmentConfig,
    EnvironmentSettings, EnvironmentUpdate, ListScope, MetadataChange, NetworkPolicy, Repository,
    SettingsChange, ShareSettings,
};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::json;

use super::commands::CloudCommandFailed;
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

/// Runs `ah cloud codex …`. `json` is the global `--json`.
pub async fn run(command: CodexCommands, json: bool) -> Result<(), CloudCommandFailed> {
    let usage = |m: String| CloudCommandFailed::new("usage", m, json);
    let CodexCommands::Env { command } = command;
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
