// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A loaded configuration holds the value that `ah config --explain-security`
//! reports for every security-critical key that a repository's file can set
//! (`specs/Configuration.md` § Monotonic evaluation: "The constrained value
//! reaches the consumers").
//!
//! The files are the user's and a repository's, in a home of the test's. The
//! report is the real `ah` binary's, and the configuration is loaded as a
//! launch loads it.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;

use ah_config_types::account_policy::AccountPolicyResolution;
use ah_config_types::agent_config::{NoConsent, Sourced, resolve_agent_config};
use ah_config_types::extensions::UnsignedTrustPolicy;
use ah_config_types::key_scopes::{LayerClass, admits};
use ah_config_types::policy_floor::{
    Monotonicity, SecurityCriticalKey, SessionPolicy, at_least_default,
};
use ah_config_types::secret_shielding::SecretShieldMode;
use ah_process_output::ReliableOutput;
use config_core::Scope;
use config_core::applied_floor::decided_elsewhere;
use serde_json::{Value as J, json};

#[path = "common/env_snapshot.rs"]
mod env_snapshot;

/// The values of `key` in the two files: the user's, and a repository's weaker
/// one. `None` for a key without an order. For a key that only the user's side
/// sets, two values that its table accepts.
fn users_and_repositorys(key: SecurityCriticalKey) -> Option<(J, J)> {
    let named = match key {
        SecurityCriticalKey::StepUpMethods => {
            Some((json!(["passkey"]), json!(["passkey", "history-passphrase"])))
        }
        SecurityCriticalKey::StepUpLifetime => Some((json!("5m"), json!("10m"))),
        SecurityCriticalKey::CredentialsPasskeyImportEnabled => Some((json!(false), json!(true))),
        SecurityCriticalKey::CredentialsMintingOnDemandAccounts
        | SecurityCriticalKey::RepoLlmPolicyTags => Some((json!(["own"]), json!(["other"]))),
        SecurityCriticalKey::TelemetryOtelPreset => Some((json!("langfuse"), json!("datadog"))),
        SecurityCriticalKey::TelemetryOtelProtocol => {
            Some((json!("otlp-http"), json!("otlp-grpc")))
        }
        SecurityCriticalKey::BreakageReportsSubsystems => Some((
            json!(["account-limits"]),
            json!(["account-limits", "other"]),
        )),
        SecurityCriticalKey::BreakageReportsEndpoint
        | SecurityCriticalKey::SemanticIndexEmbeddingEndpoint
        | SecurityCriticalKey::TelemetryOtelEndpoint => {
            Some((json!("https://own.example"), json!("https://other.example")))
        }
        SecurityCriticalKey::CredentialsStoragePath => {
            Some((json!("/nowhere/own"), json!("/nowhere/other")))
        }
        _ => None,
    };
    if named.is_some() {
        return named;
    }
    Some(match key.lattice() {
        Monotonicity::BoolSafe(safe) => (json!(safe), json!(!safe)),
        Monotonicity::Ladder(rungs) => (json!(rungs[rungs.len() - 1]), json!(rungs[0])),
        Monotonicity::GrowIsRelaxing | Monotonicity::Intersection { .. } => {
            (json!(["a"]), json!(["a", "b"]))
        }
        Monotonicity::GrowIsTightening => (json!(["a", "b"]), json!(["a"])),
        Monotonicity::AtLeast => {
            let default = at_least_default(key).expect("a default");
            (json!(default + 1), json!(default - 1))
        }
        Monotonicity::TrustedScopesOnly => (json!("own"), json!("other")),
        other @ Monotonicity::AtMost => panic!("{}: two values in {other:?}", key.dotted()),
        Monotonicity::Unordered => return None,
    })
}

/// The keys of the rows, each with its two values.
fn rows() -> BTreeMap<&'static str, (J, J)> {
    SecurityCriticalKey::ALL
        .iter()
        .copied()
        .filter(|key| decided_elsewhere(*key).is_none())
        .filter(|key| admits(key.dotted(), LayerClass::WorkspaceOrRepository))
        .filter_map(|key| Some((key.dotted(), users_and_repositorys(key)?)))
        .collect()
}

/// A configuration file with one line for each key.
fn file<'a>(values: impl Iterator<Item = (&'a str, &'a J)>) -> String {
    values.map(|(key, value)| format!("{key} = {value}\n")).collect()
}

struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    fn new(user: &str, repo: &str) -> Self {
        let dir = tempfile::tempdir().expect("a home");
        for (file, content) in [("ah/config.toml", user), ("repo/.agents/config.toml", repo)] {
            let file = dir.path().join(file);
            std::fs::create_dir_all(file.parent().expect("its directory")).expect("a directory");
            std::fs::write(file, content).expect("a file");
        }
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn variables(&self) -> Vec<(&'static str, PathBuf)> {
        vec![
            // Without it, `ah` reads the host's own system file here.
            ("AH_TEST_HARNESS", PathBuf::from("1")),
            ("AH_MANAGED_CONFIG", self.path("no-managed-file")),
            ("HOME", self.path("")),
            ("AH_HOME", self.path("ah")),
            ("XDG_CONFIG_HOME", self.path("config")),
            ("XDG_STATE_HOME", self.path("state")),
            ("XDG_DATA_HOME", self.path("data")),
            ("XDG_CACHE_HOME", self.path("cache")),
        ]
    }

    /// The configuration of the repository. The caller holds an `EnvSnapshot`.
    fn load(&self) -> ah_cli::config::ConfigResult {
        let names: Vec<_> = std::env::vars_os().map(|(name, _)| name).collect();
        for name in names {
            if name.to_string_lossy().starts_with("AH_") {
                std::env::remove_var(name);
            }
        }
        for (name, value) in self.variables() {
            std::env::set_var(name, value);
        }
        let repo = self.path("repo");
        ah_cli::config::load_config(repo.to_str(), None, None).expect("the configuration loads")
    }

    /// What `ah config` prints with `arguments`.
    fn ah_config(&self, arguments: &[&str]) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_ah"))
            .arg("--repo")
            .arg(self.path("repo"))
            .arg("config")
            .args(arguments)
            .current_dir(self.dir.path())
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .envs(self.variables())
            .env("RUST_LOG", "off")
            .reliable_output()
            .expect("run ah");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// The report of `ah config --explain-security`: the labels and values of
    /// each key's block.
    fn report(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        let text = self.ah_config(&["--explain-security"]);
        let mut report: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut key = String::new();
        for line in text.lines() {
            if let Some(line) = line.strip_prefix("  ") {
                if let Some((label, value)) = line.split_once(": ") {
                    let block = report.entry(key.clone()).or_default();
                    block.insert(label.to_string(), value.to_string());
                }
            } else {
                key = line.trim_end_matches(':').to_string();
            }
        }
        report
    }
}

fn value_of<'a>(document: &'a J, key: &str) -> Option<&'a J> {
    key.split('.').try_fold(document, |table, name| table.get(name))
}

/// The user's file and a repository's both set every key: the configuration and
/// the report give the user's values, and the report names the repository as the
/// layer that asked.
#[test]
#[serial_test::serial(env)]
fn a_loaded_configuration_holds_the_reported_values() {
    let _env = env_snapshot::EnvSnapshot::take();
    let rows = rows();
    let home = Home::new(
        &file(rows.iter().map(|(key, (user, _))| (*key, user))),
        &file(rows.iter().map(|(key, (_, repo))| (*key, repo))),
    );
    let report = home.report();
    let loaded = home.load();
    assert!(loaded.layer_errors.is_empty(), "{:?}", loaded.layer_errors);
    for (key, (user, repo)) in &rows {
        let block = &report[*key];
        let read = |label: &str| serde_json::from_str::<J>(&block[label]).ok();
        assert_eq!(
            read("requested value").as_ref(),
            Some(repo),
            "{key}: {block:?}"
        );
        assert_eq!(block["requesting scope"], "repo", "{key}");
        let permitted = &block["scope permitted to set it"];
        assert!(permitted.starts_with("UNTRUSTED"), "{key}: {permitted}");
        assert_eq!(
            read("constrained effective value").as_ref(),
            Some(user),
            "{key}: {block:?}"
        );
        assert_eq!(
            read("effective value").as_ref(),
            Some(user),
            "{key}: {block:?}"
        );
        assert_eq!(block["introducing scope"], "user", "{key}");
        assert_eq!(value_of(&loaded.resolved_json, key), Some(user), "{key}");
        let origin = loaded.provenance.winner.get(*key);
        assert_eq!(origin, Some(&Scope::User), "{key}");
    }

    // The sections that commands read are made of the same document.
    let config = &loaded.config;
    let network = config.network_access().expect("[network]");
    assert_eq!(network.allow_dynamic_domains, Some(false));
    let shielding = config.secret_shielding.as_ref().expect("[secret-shielding]");
    assert_eq!(shielding.mode, Some(SecretShieldMode::Strict));
    assert_eq!(shielding.patterns, Some(true));
    let trust = config.extensions.as_ref().and_then(|section| section.trust.as_ref());
    let trust = trust.expect("[extensions.trust]");
    assert_eq!(trust.unsigned, Some(UnsignedTrustPolicy::Refuse));
    assert_eq!(trust.require_signature, Some(true));
}

/// Only a repository's file sets the keys: the configuration holds what the
/// report gives, and no value where the report gives none.
#[test]
#[serial_test::serial(env)]
fn a_repositorys_lone_values_are_the_reported_ones() {
    let _env = env_snapshot::EnvSnapshot::take();
    let rows = rows();
    let home = Home::new("", &file(rows.iter().map(|(key, (_, repo))| (*key, repo))));
    let report = home.report();
    let loaded = home.load();
    assert!(loaded.layer_errors.is_empty(), "{:?}", loaded.layer_errors);
    for key in rows.keys() {
        let effective = &report[*key]["constrained effective value"];
        let expected = if effective.starts_with("(unset") {
            None
        } else {
            Some(serde_json::from_str::<J>(effective).expect("a value"))
        };
        assert_eq!(
            value_of(&loaded.resolved_json, key),
            expected.as_ref(),
            "{key}: {effective}"
        );
    }
    // `ah config <key> --explain` shows such a value, and that it is not used.
    let key = SecurityCriticalKey::RepoLlmPolicyClassification.dotted();
    assert_eq!(value_of(&loaded.resolved_json, key), None);
    let explained = home.ah_config(&[key, "--explain"]);
    assert!(
        explained.contains("(none — the policy floor decides the key)"),
        "{explained}"
    );
    assert!(explained.contains("repo: \"other\""), "{explained}");
}

/// A repository's file with a list in the place of a key's table gives nothing:
/// the sections that commands read and the report have the user's value, or none.
#[test]
#[serial_test::serial(env)]
fn a_repositorys_list_in_a_tables_place_gives_nothing() {
    type Read = fn(&ah_cli::config::Config) -> J;
    let _env = env_snapshot::EnvSnapshot::take();
    let rows: [(&str, J, &str, Read); 3] = [
        (
            "network.allow-dynamic-domains",
            json!(false),
            "network = [true]\n",
            |config| {
                json!(config.network_access().and_then(|network| network.allow_dynamic_domains))
            },
        ),
        (
            "secret-shielding.mode",
            json!("strict"),
            "secret-shielding = [\"off\"]\n",
            |config| json!(config.secret_shielding.as_ref().and_then(|section| section.mode)),
        ),
        (
            "extensions.trust.unsigned",
            json!("refuse"),
            "[extensions]\ntrust = [\"allow\"]\n",
            |config| {
                let trust = config.extensions.as_ref().and_then(|section| section.trust.as_ref());
                json!(trust.and_then(|trust| trust.unsigned))
            },
        ),
    ];
    for (key, value, repo, read) in rows {
        let home = Home::new(&format!("{key} = {value}\n"), repo);
        let block = home.report().remove(key).expect("the key's block");
        let loaded = home.load();
        assert_eq!(read(&loaded.config), value, "{repo}");
        assert_eq!(value_of(&loaded.resolved_json, key), Some(&value), "{repo}");
        let reported = &block["constrained effective value"];
        assert_eq!(*reported, value.to_string(), "{repo}");
        assert_eq!(block["requesting scope"], "user", "{repo}");

        let loaded = Home::new("", repo).load();
        assert_eq!(read(&loaded.config), J::Null, "{repo}");
        let refused: Vec<_> = loaded.layer_errors.iter().map(|error| error.scope).collect();
        assert_eq!(refused, [Scope::Repo], "{repo}");
    }
}

/// What the entries of the tables need beside the keys: only the user's file has
/// it.
const ENTRIES: &[(&str, &str)] = &[
    (
        r#"data-sources."directory:notes".path"#,
        r#""/nowhere/notes""#,
    ),
    (r#"data-sources."endpoint:db".protocol"#, r#""postgres""#),
    (
        r#"data-sources."endpoint:db".upstream"#,
        r#""postgres://ro@127.0.0.1:5432/app""#,
    ),
    (
        r#"data-sources."endpoint:db".credential"#,
        r#""vault:db-ro""#,
    ),
];

/// The keys of the tables whose entries the configuration names, those of
/// `[agent-config]` and `[extensions] default`: each with the user's value and a
/// repository's weaker one.
const TABLES: &[(&str, &str, &str)] = &[
    (
        "data-sources.session-history.agent-access",
        r#""never""#,
        r#""granted""#,
    ),
    (
        "data-sources.session-history.allowed-providers",
        r#"["anthropic"]"#,
        r#"["anthropic", "openai"]"#,
    ),
    (
        "data-sources.session-history.allowed-accounts",
        r#"["personal"]"#,
        r#"["personal", "work"]"#,
    ),
    (
        "data-sources.session-history.human-access",
        r#""step-up""#,
        r#""open""#,
    ),
    ("data-sources.session-history.masking", "true", "false"),
    (
        "data-sources.session-history.read-budget.sessions-per-hour",
        "5",
        "6",
    ),
    (
        "data-sources.session-history.read-budget.snippets-per-hour",
        "5",
        "6",
    ),
    (
        "data-sources.session-history.read-budget.bytes-per-hour",
        "5",
        "6",
    ),
    (
        r#"data-sources."directory:notes".writable"#,
        "false",
        "true",
    ),
    (r#"data-sources."endpoint:db".read-only"#, "true", "false"),
    (
        r#"data-sources."endpoint:db".allow-dynamic"#,
        "false",
        "true",
    ),
    (
        r#"data-sources."endpoint:db".allowed-operations"#,
        r#"["SELECT *"]"#,
        r#"["SELECT *", "EXPLAIN *"]"#,
    ),
    (
        r#"data-sources."endpoint:db".read-budget.rows-per-hour"#,
        "5",
        "6",
    ),
    (
        "credentials.account-policy.work.allowed-classifications",
        r#"["a"]"#,
        r#"["a", "b"]"#,
    ),
    (
        "credentials.account-policy.work.allowed-organizations",
        r#"["a"]"#,
        r#"["a", "b"]"#,
    ),
    (
        "credentials.account-policy.work.allowed-tags",
        r#"["a"]"#,
        r#"["a", "b"]"#,
    ),
    (
        "credentials.account-policy.work.allowed-repos",
        r#"["a"]"#,
        r#"["a", "b"]"#,
    ),
    (
        "credentials.account-policy.work.denied-repos",
        r#"["c", "d"]"#,
        r#"["c"]"#,
    ),
    ("credentials.passkey-unattended.chatgpt", "false", "true"),
    (
        "telemetry.otel.headers_env",
        r#"{ x-own = "OWN" }"#,
        r#"{ x-own = "OTHER", x-other = "OTHER" }"#,
    ),
    (
        "vcs-activity-metrics.authors.me",
        r#"{ display-name = "Me", emails = ["me@own.example"] }"#,
        r#"{ display-name = "Me", emails = ["me@other.example"] }"#,
    ),
    (
        "agent-config.hooks",
        r#"[{ id = "h", event = "stop", command = "own" }]"#,
        r#"[{ id = "h", event = "stop", command = "other" }]"#,
    ),
    (
        "agent-config.permissions.allow",
        r#"["read"]"#,
        r#"["read", "shell(git push*)"]"#,
    ),
    (
        "agent-config.permissions.ask",
        r#"["web-fetch", "shell(git tag*)"]"#,
        r#"["web-fetch"]"#,
    ),
    (
        "agent-config.permissions.deny",
        r#"["read(**/.env)", "shell(rm -rf*)"]"#,
        r#"["read(**/.env)"]"#,
    ),
    (
        "agent-config.permissions.approval-mode",
        r#""ask""#,
        r#""never-ask""#,
    ),
    ("agent-config.permissions.strict", "true", "false"),
    (
        "agent-config.env",
        r#"{ NOTE = "own" }"#,
        r#"{ NOTE = "other", MORE = "other" }"#,
    ),
    (
        "agent-config.mcp-servers.program",
        r#"{ type = "stdio", command = "own" }"#,
        r#"{ type = "stdio", command = "other" }"#,
    ),
    (
        "agent-config.mcp-servers.address",
        r#"{ type = "http", url = "https://own.example" }"#,
        r#"{ type = "http", url = "https://other.example" }"#,
    ),
    // A command is a whole definition in every layer: each layer is judged by
    // itself, and a definition needs a `description`.
    (
        "agent-config.commands.note",
        r#"{ description = "a note", prompt = "!{own}" }"#,
        r#"{ description = "a note", prompt = "!{other}" }"#,
    ),
    ("agent-config.agent-sandbox.network", r#""off""#, r#""on""#),
    (
        "agent-config.lsp.servers.rs",
        r#"{ command = ["own"], languages = { ".rs" = "rust" } }"#,
        r#"{ command = ["other"], languages = { ".rs" = "rust" } }"#,
    ),
    ("agent-config.shell", r#""/bin/own""#, r#""/bin/other""#),
    (
        "agent-config.tool-environment.inherit",
        r#""core""#,
        r#""all""#,
    ),
    (
        "agent-config.additional-directories",
        r#"["/nowhere/own"]"#,
        r#"["/nowhere/own", "/nowhere/other"]"#,
    ),
    (
        "agent-config.agents.amp.native.note",
        r#""own""#,
        r#""other""#,
    ),
    (
        "agent-config.agents.cursor-cli.worktree-setup",
        r#"{ all = ["own"] }"#,
        r#"{ all = ["other"] }"#,
    ),
    ("agent-config.dangerous-command-guard", "true", "false"),
    // No Extension has the name `b`, and a repository may not add such a name.
    ("extensions.default", r#"["a"]"#, r#"["a", "b"]"#),
];

/// The value of `key`, a key that is decided by a resolver of its own, that the
/// resolver gives in `loaded`: the same resolvers, with the same input, as the
/// commands and launches that use the table.
fn resolved_value(key: SecurityCriticalKey, loaded: &ah_cli::config::ConfigResult) -> J {
    use SecurityCriticalKey as Key;
    fn values<T: serde::Serialize>(items: &[Sourced<T>]) -> J {
        items.iter().map(|item| json!(item.value)).collect()
    }
    fn value<T: serde::Serialize>(item: &Option<Sourced<T>>) -> J {
        json!(item.as_ref().map(|item| &item.value))
    }

    let data = || ah_cli::data_access_cmd::data_access_policy_from(loaded);
    let human = || data().source("session-history");
    let agent = || data().agent_policy("session-history");
    let endpoint = || data().endpoint("endpoint:db").expect("the endpoint").clone();
    let account = || {
        let layers = loaded.effective.layers().iter();
        let resolution = AccountPolicyResolution::from_layers(
            layers.map(|layer| (layer.scope.tag.as_str(), layer.scope.tier, &layer.document)),
        );
        resolution.expect("the account policies").effective["work"].clone()
    };
    let agents = || {
        let layers = loaded.effective.layers();
        let resolution = resolve_agent_config(layers, SessionPolicy::UNRESTRICTED, &NoConsent);
        assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
        resolution
    };
    match key {
        Key::DataSourceAgentAccess => json!(agent().agent_access),
        Key::DataSourceAllowedProviders => json!(agent().allowed_providers),
        Key::DataSourceAllowedAccounts => json!(agent().allowed_accounts),
        Key::DataSourceHumanAccess => json!(human().human_access),
        Key::DataSourceMasking => json!(human().masking),
        Key::DataSourceReadBudgetSessions => json!(human().read_budget.sessions_per_hour),
        Key::DataSourceReadBudgetSnippets => json!(human().read_budget.snippets_per_hour),
        Key::DataSourceReadBudgetBytes => json!(human().read_budget.bytes_per_hour),
        Key::DataSourceWritable => {
            json!(data().directory("directory:notes").expect("the directory").writable)
        }
        Key::DataSourceReadOnly => json!(endpoint().read_only),
        Key::DataSourceAllowDynamic => json!(endpoint().allow_dynamic),
        Key::DataSourceAllowedOperations => endpoint()
            .allowed_operations
            .iter()
            .map(|operation| operation.as_str())
            .collect(),
        Key::DataSourceReadBudgetRows => json!(endpoint().budget.rows_per_hour),
        Key::CredentialsAccountPolicyAllowedClassifications => {
            json!(account().allowed_classifications)
        }
        Key::CredentialsAccountPolicyAllowedOrganizations => json!(account().allowed_organizations),
        Key::CredentialsAccountPolicyAllowedTags => json!(account().allowed_tags),
        Key::CredentialsAccountPolicyAllowedRepos => json!(account().allowed_repos),
        Key::CredentialsAccountPolicyDeniedRepos => json!(account().denied_repos),
        Key::CredentialsPasskeyUnattended => {
            let credentials = ah_credentials::CredentialsConfig::from_resolved_config(
                &loaded.resolved_json,
                &loaded.provenance,
                PathBuf::from("/nowhere"),
            );
            let policy = credentials.expect("[credentials]").passkey_policy();
            // A provider without an entry is not unattended.
            json!(policy.unattended.get("chatgpt").copied().unwrap_or(false))
        }
        Key::TelemetryOtelHeadersEnv => {
            json!(value_of(&loaded.resolved_json, key.dotted()))
        }
        Key::VcsActivityMetricsAuthors => {
            let settings = ah_cli::vcs_activity_config::settings(loaded).expect("the settings");
            json!(format!("{:?}", settings.authors))
        }
        Key::AgentConfigHooks => agents().hooks.iter().map(|hook| json!(hook.entry)).collect(),
        Key::AgentConfigPermissionsAllow => values(&agents().permissions.allow),
        Key::AgentConfigPermissionsAsk => values(&agents().permissions.ask),
        Key::AgentConfigPermissionsDeny => values(&agents().permissions.deny),
        Key::AgentConfigPermissionsApprovalMode => value(&agents().permissions.approval_mode),
        Key::AgentConfigPermissionsStrict => json!(agents().permissions.strict()),
        Key::AgentConfigEnv => agents()
            .env
            .iter()
            .map(|(name, variable)| json!([name, variable.value]))
            .collect(),
        Key::AgentConfigMcpServerCommand => json!(agents().mcp_servers["program"].entry.command),
        Key::AgentConfigMcpServerUrl => json!(agents().mcp_servers["address"].entry.url),
        Key::AgentConfigCommandShellTemplate => json!(agents().commands["note"].entry.prompt),
        Key::AgentConfigAgentSandbox => value(&agents().agent_sandbox.network),
        Key::AgentConfigLspServers => json!(agents().lsp.servers["rs"].entry.command),
        Key::AgentConfigShell => value(&agents().shell),
        Key::AgentConfigToolEnvironment => value(&agents().tool_environment.inherit),
        Key::AgentConfigAdditionalDirectories => values(&agents().additional_directories),
        Key::AgentConfigNative => agents().agents["amp"].native["native"]
            .iter()
            .map(|leaf| json!([leaf.path, leaf.value]))
            .collect(),
        Key::AgentConfigAgentSpecific => {
            json!(agents().agents["cursor-cli"].specific["worktree-setup"].value)
        }
        Key::AgentConfigDangerousCommandGuard => value(&agents().dangerous_command_guard),
        Key::ExtensionsDefault => {
            json!(ah_extensions::manage::effective_default(&loaded.provenance).effective)
        }
        other => panic!("{}: give it a value in TABLES and here", other.dotted()),
    }
}

/// The keys that a resolver of their own decides: with the user's file and a
/// repository's both setting every one, a resolver gives what it gives for the
/// user's file alone. The repository's values in the user's file give something
/// else, so each row reads its key.
#[test]
#[serial_test::serial(env)]
fn a_tables_resolver_gives_the_users_values() {
    let _env = env_snapshot::EnvSnapshot::take();
    let lines = |rows: &[(&str, &str)]| -> String {
        rows.iter().map(|(key, value)| format!("{key} = {value}\n")).collect()
    };
    let entries = lines(ENTRIES);
    let own: Vec<_> = TABLES.iter().map(|(key, own, _)| (*key, *own)).collect();
    let own = entries.clone() + &lines(&own);
    let other: Vec<_> = TABLES.iter().map(|(key, _, other)| (*key, *other)).collect();
    let other = lines(&other);

    let values = |user: &str, repo: &str| -> Vec<(&'static str, J)> {
        let loaded = Home::new(user, repo).load();
        assert!(loaded.layer_errors.is_empty(), "{:?}", loaded.layer_errors);
        SecurityCriticalKey::ALL
            .iter()
            .filter(|key| decided_elsewhere(**key).is_some())
            .map(|key| (key.dotted(), resolved_value(*key, &loaded)))
            .collect()
    };
    let alone = values(&own, "");
    let both = values(&own, &other);
    let weaker = values(&(entries + &other), "");
    assert_eq!(both, alone);
    for ((key, own), (_, other)) in alone.iter().zip(&weaker) {
        assert_ne!(own, other, "{key}: the row does not read the key");
    }
}

/// A repository's `[extensions] default` with an Extension that is not
/// privileged takes the place of the user's list, at a launch and in the
/// configuration.
#[test]
#[serial_test::serial(env)]
fn a_repositorys_list_of_extensions_is_the_launchs() {
    use ah_cli::agent::extensions_launch::resolve_launch_enablement;
    use ah_cli::extensions_resolve::{layered_default_contributions, resolution_store};

    let _env = env_snapshot::EnvSnapshot::take();
    let home = Home::new(
        "extensions.default = [\"floor-own\"]\n",
        "extensions.default = [\"floor-other\"]\n",
    );
    for name in ["floor-own", "floor-other"] {
        let extension = home.path("ah/extensions").join(name);
        std::fs::create_dir_all(extension.join("skills")).expect("a directory");
        let manifest = format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"a skill\"\n\n\
             [[skills]]\npath = \"skills/note.md\"\n"
        );
        std::fs::write(extension.join("extension.toml"), manifest).expect("a manifest");
        std::fs::write(extension.join("skills/note.md"), "# A note\n").expect("a skill");
    }

    let loaded = home.load();
    assert!(loaded.layer_errors.is_empty(), "{:?}", loaded.layer_errors);
    let launch = resolve_launch_enablement(
        &loaded.resolved_json,
        &layered_default_contributions(&loaded.provenance),
        &loaded.provenance,
        &[],
        &[],
        &resolution_store(&loaded),
        &ah_extensions::RevocationList::empty(),
        &ah_extensions::InMemoryEntitlementSource::new(),
        None,
        &|scope| format!("{scope:?}"),
    )
    .expect("the launch's Extensions");
    let started = launch.enablement.session_extras;
    assert!(
        started.iter().any(|name| name == "floor-other"),
        "{started:?}"
    );
    assert!(
        !started.iter().any(|name| name == "floor-own"),
        "{started:?}"
    );

    let key = SecurityCriticalKey::ExtensionsDefault.dotted();
    assert_eq!(
        value_of(&loaded.resolved_json, key),
        Some(&json!(["floor-other"]))
    );
    assert_eq!(loaded.provenance.winner.get(key), Some(&Scope::Repo));
}
