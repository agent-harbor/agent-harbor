// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `.agents/cloud-environments.toml`: the workspace's one declaration of its
//! cloud environments and artifact families (`specs/Cloud-Environments.md` §
//! The declaration, CENV-D5; `specs/Cloud-Private-Artifact-Fetch.md` §
//! Declaring the operations in a workspace).
//!
//! The file names secrets and never holds one. [`Declaration::parse`] checks
//! that before it reads anything else: a value under a declared secret name,
//! a `secrets` entry that carries a value, or a value shaped like a
//! credential is refused naming its key ([`DeclarationError::SecretValue`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::service::ServiceId;

/// The declaration's path relative to the workspace (or repository) root.
pub const DECLARATION_PATH: &str = ".agents/cloud-environments.toml";

/// Why a declaration was refused. Never carries a secret value.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeclarationError {
    /// The file could not be read.
    #[error("cannot read {path}: {reason}")]
    Read {
        /// The file.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// No declaration was found from the starting directory upwards.
    #[error("no {DECLARATION_PATH} in {start} or any parent directory")]
    NotFound {
        /// Where the search started.
        start: PathBuf,
    },
    /// The file holds a value where only a secret's name may be.
    #[error(
        "`{key}` holds a secret value ({reason}); {DECLARATION_PATH} names secrets and never holds them"
    )]
    SecretValue {
        /// The dotted key of the value.
        key: String,
        /// What made it a secret (never the value itself).
        reason: String,
    },
    /// The file is not valid TOML or does not have the declaration's shape.
    #[error("{DECLARATION_PATH} is invalid: {0}")]
    Syntax(String),
    /// A value is out of its domain.
    #[error("`{key}` is invalid: {reason}")]
    Invalid {
        /// The dotted key.
        key: String,
        /// Why.
        reason: String,
    },
    /// An environment the caller named is not declared.
    #[error("no environment {name:?} is declared (declared: {declared})")]
    UnknownEnvironment {
        /// The name asked for.
        name: String,
        /// The declared names, comma-separated.
        declared: String,
    },
    /// The environment does not name the service.
    #[error("environment {environment:?} names no `services.{service}` table")]
    ServiceNotDeclared {
        /// The environment.
        environment: String,
        /// The service.
        service: ServiceId,
    },
}

/// A parsed and validated declaration.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Declaration {
    /// `[environment.<name>]`, by name.
    pub environments: BTreeMap<String, DeclaredEnvironment>,
    /// `[family.<name>]`, by name.
    pub families: BTreeMap<String, Family>,
}

/// One `[environment.<name>]`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct DeclaredEnvironment {
    /// The environment's name (the table key; filled in after parsing).
    #[serde(skip_deserializing)]
    pub name: String,
    /// The Reprobuild bundle selection the setup restores.
    pub bundle: BundleRef,
    /// Repositories attached to tasks, as `owner/name`.
    #[serde(default)]
    pub repos: Vec<String>,
    /// What a task may reach.
    #[serde(default)]
    pub network: Network,
    /// The names of the secrets the environment holds (never values).
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Commands run per session, after the restore.
    #[serde(default)]
    pub on_start: Vec<String>,
    /// The services (and their per-service settings) the environment is
    /// configured on.
    #[serde(default)]
    pub services: ServiceSettings,
}

impl DeclaredEnvironment {
    /// The services the environment names, in [`ServiceId::ALL`] order.
    pub fn declared_services(&self) -> Vec<ServiceId> {
        ServiceId::ALL.into_iter().filter(|id| self.services.names(*id)).collect()
    }
}

/// `bundle = { selector, family }`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleRef {
    /// The Reprobuild selection (a project, variant, repo-set or repository).
    pub selector: String,
    /// The CPAF artifact family (`[family.<name>]`) it is published in.
    pub family: String,
}

/// `network = { level, hosts }`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// How much a task may reach.
    #[serde(default)]
    pub level: NetworkLevel,
    /// Hosts a task may reach beyond the package registries.
    #[serde(default)]
    pub hosts: Vec<String>,
}

/// A task's network access.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetworkLevel {
    /// No egress.
    None,
    /// The package registries and the declared hosts.
    #[default]
    Limited,
    /// Any host.
    Full,
}

impl NetworkLevel {
    /// The level as the declaration spells it.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Limited => "limited",
            Self::Full => "full",
        }
    }
}

/// `[environment.<name>.services]`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceSettings {
    /// Claude Code cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude: Option<AccountService>,
    /// Codex cloud.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<AccountService>,
    /// Cursor cloud agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<AccountService>,
    /// GitHub Copilot cloud agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copilot: Option<CopilotService>,
    /// Antigravity remote agents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub antigravity: Option<AntigravityService>,
}

impl ServiceSettings {
    /// Whether the environment names `service`.
    pub fn names(&self, service: ServiceId) -> bool {
        match service {
            ServiceId::Claude => self.claude.is_some(),
            ServiceId::Codex => self.codex.is_some(),
            ServiceId::Cursor => self.cursor.is_some(),
            ServiceId::Copilot => self.copilot.is_some(),
            ServiceId::Antigravity => self.antigravity.is_some(),
        }
    }
}

/// The settings of a service whose environments belong to accounts
/// (Claude Code, Codex, Cursor).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountService {
    /// The accounts the environment is configured on.
    #[serde(default)]
    pub accounts: Accounts,
    /// The environment's name on the service (default `ah-<environment>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `accounts = "all"` or a list of account labels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Accounts {
    /// Every account the operator holds for the service (`"all"`).
    #[default]
    #[serde(with = "all_literal")]
    All,
    /// The named account labels.
    Named(Vec<String>),
}

/// `"all"`, and only that string, as a unit variant.
mod all_literal {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str("all")
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
        let text = String::deserialize(deserializer)?;
        if text == "all" {
            Ok(())
        } else {
            Err(serde::de::Error::custom(format!(
                "expected \"all\" or a list of account labels, found {text:?}"
            )))
        }
    }
}

/// `services.copilot`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct CopilotService {
    /// The repository the setup workflow is committed to (default: the
    /// first of `repos`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    /// The setup job's runner (default `ubuntu-latest`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
}

/// `services.antigravity`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AntigravityService {
    /// The Antigravity project (default: the environment's name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

/// One `[family.<name>]`: CPAF's create, upload and access operations.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Family {
    /// The family's name (the table key).
    pub name: String,
    /// The create operation.
    pub create: Operation,
    /// The upload operation.
    pub upload: Operation,
    /// The access operation.
    pub access: Operation,
}

/// One operation: a shipped implementation or a command of the workspace.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Operation {
    /// `{ shipped = "<implementation>", … }`; the other keys are the
    /// implementation's parameters.
    Shipped {
        /// The implementation's name.
        implementation: String,
        /// Its parameters.
        params: BTreeMap<String, toml::Value>,
    },
    /// `{ command = [argv…] }`: run with its inputs as JSON on standard input;
    /// it writes its outputs as JSON on standard output.
    Command {
        /// The program and its arguments.
        argv: Vec<String>,
    },
}

impl Operation {
    /// A string parameter of a shipped implementation.
    pub fn param_str(&self, key: &str) -> Option<&str> {
        match self {
            Self::Shipped { params, .. } => params.get(key).and_then(toml::Value::as_str),
            Self::Command { .. } => None,
        }
    }

    /// An integer parameter of a shipped implementation.
    pub fn param_int(&self, key: &str) -> Option<i64> {
        match self {
            Self::Shipped { params, .. } => params.get(key).and_then(toml::Value::as_integer),
            Self::Command { .. } => None,
        }
    }

    fn parse(key: &str, value: &toml::Value) -> Result<Self, DeclarationError> {
        let invalid = |reason: &str| DeclarationError::Invalid {
            key: key.to_string(),
            reason: reason.to_string(),
        };
        let table = value
            .as_table()
            .ok_or_else(|| invalid("expected `{ shipped = … }` or `{ command = [ … ] }`"))?;
        match (table.get("shipped"), table.get("command")) {
            (Some(_), Some(_)) => Err(invalid("names both `shipped` and `command`")),
            (Some(shipped), None) => {
                let implementation = shipped
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("`shipped` must name an implementation"))?;
                let params = table
                    .iter()
                    .filter(|(k, _)| k.as_str() != "shipped")
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                Ok(Self::Shipped {
                    implementation: implementation.to_string(),
                    params,
                })
            }
            (None, Some(command)) => {
                if table.len() != 1 {
                    return Err(invalid("a `command` operation takes no other key"));
                }
                let argv: Option<Vec<String>> = command.as_array().and_then(|items| {
                    items.iter().map(|item| item.as_str().map(str::to_string)).collect()
                });
                match argv {
                    Some(argv) if !argv.is_empty() && !argv[0].is_empty() => {
                        Ok(Self::Command { argv })
                    }
                    _ => Err(invalid("`command` must be a non-empty list of strings")),
                }
            }
            (None, None) => Err(invalid("expected `shipped` or `command`")),
        }
    }
}

impl Declaration {
    /// Find the declaration in `start` or the nearest parent directory that
    /// has one, and parse it. Answers the file's path too.
    pub fn discover(start: &Path) -> Result<(PathBuf, Self), DeclarationError> {
        let found = start
            .ancestors()
            .map(|dir| dir.join(DECLARATION_PATH))
            .find(|candidate| candidate.is_file())
            .ok_or_else(|| DeclarationError::NotFound {
                start: start.to_path_buf(),
            })?;
        let declaration = Self::load(&found)?;
        Ok((found, declaration))
    }

    /// Read and parse the declaration at `path`.
    pub fn load(path: &Path) -> Result<Self, DeclarationError> {
        let text = std::fs::read_to_string(path).map_err(|e| DeclarationError::Read {
            path: path.to_path_buf(),
            reason: e.to_string(),
        })?;
        Self::parse(&text)
    }

    /// Parse and validate a declaration's text.
    ///
    /// The secret check runs first, on the raw TOML, so a secret value is
    /// refused as such even where the typed shape would refuse it as an
    /// unknown key.
    pub fn parse(text: &str) -> Result<Self, DeclarationError> {
        let root: toml::Table =
            toml::from_str(text).map_err(|e| DeclarationError::Syntax(e.message().to_string()))?;
        refuse_secret_values(&root)?;

        for key in root.keys() {
            if key != "environment" && key != "family" {
                return Err(DeclarationError::Invalid {
                    key: key.clone(),
                    reason: "unknown top-level table; expected `environment` or `family`".into(),
                });
            }
        }

        let mut families = BTreeMap::new();
        for (name, value) in table_entries(&root, "family")? {
            let key = format!("family.{name}");
            validate_name(&key, name)?;
            let table = value.as_table().ok_or_else(|| DeclarationError::Invalid {
                key: key.clone(),
                reason: "expected a table".into(),
            })?;
            for k in table.keys() {
                if !matches!(k.as_str(), "create" | "upload" | "access") {
                    return Err(DeclarationError::Invalid {
                        key: format!("{key}.{k}"),
                        reason: "unknown operation; expected create, upload or access".into(),
                    });
                }
            }
            let operation = |op: &str| -> Result<Operation, DeclarationError> {
                let op_key = format!("{key}.{op}");
                let value = table.get(op).ok_or_else(|| DeclarationError::Invalid {
                    key: op_key.clone(),
                    reason: "missing".into(),
                })?;
                Operation::parse(&op_key, value)
            };
            families.insert(
                name.clone(),
                Family {
                    name: name.clone(),
                    create: operation("create")?,
                    upload: operation("upload")?,
                    access: operation("access")?,
                },
            );
        }

        let mut environments = BTreeMap::new();
        for (name, value) in table_entries(&root, "environment")? {
            let key = format!("environment.{name}");
            validate_name(&key, name)?;
            let mut env: DeclaredEnvironment =
                value.clone().try_into().map_err(|e: toml::de::Error| {
                    DeclarationError::Invalid {
                        key: key.clone(),
                        reason: e.message().to_string(),
                    }
                })?;
            env.name = name.clone();
            validate_environment(&key, &env, &families)?;
            environments.insert(name.clone(), env);
        }

        Ok(Self {
            environments,
            families,
        })
    }

    /// The environment `name`.
    pub fn environment(&self, name: &str) -> Result<&DeclaredEnvironment, DeclarationError> {
        self.environments.get(name).ok_or_else(|| DeclarationError::UnknownEnvironment {
            name: name.to_string(),
            declared: self.environments.keys().cloned().collect::<Vec<_>>().join(", "),
        })
    }

    /// The family `env`'s bundle is published in (validated to exist).
    pub fn family_of(&self, env: &DeclaredEnvironment) -> &Family {
        // `parse` refuses an environment whose family is not declared, and
        // a `Declaration` is only built by `parse`.
        &self.families[&env.bundle.family]
    }
}

fn table_entries<'a>(
    root: &'a toml::Table,
    key: &str,
) -> Result<Vec<(&'a String, &'a toml::Value)>, DeclarationError> {
    match root.get(key) {
        None => Ok(Vec::new()),
        Some(toml::Value::Table(table)) => Ok(table.iter().collect()),
        Some(_) => Err(DeclarationError::Invalid {
            key: key.to_string(),
            reason: "expected a table of named entries".into(),
        }),
    }
}

/// An environment or family name: what a path, an asset tag and a service
/// setting name can all carry unquoted.
fn validate_name(key: &str, name: &str) -> Result<(), DeclarationError> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if ok {
        Ok(())
    } else {
        Err(DeclarationError::Invalid {
            key: key.to_string(),
            reason: "a name is 1-64 characters of letters, digits, `-`, `_` and `.`, starting with a letter or digit".into(),
        })
    }
}

/// `owner/name` of a GitHub repository.
pub fn is_repo_slug(text: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p.len() <= 100
            && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            && p != "."
            && p != ".."
    };
    matches!(text.split_once('/'), Some((owner, name)) if part(owner) && part(name))
}

/// A host name (no scheme, port or path); a leading `*.` allows subdomains.
fn is_host(text: &str) -> bool {
    let host = text.strip_prefix("*.").unwrap_or(text);
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
}

/// An environment variable name, as every service's secret store takes it.
pub fn is_secret_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && text.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn validate_environment(
    key: &str,
    env: &DeclaredEnvironment,
    families: &BTreeMap<String, Family>,
) -> Result<(), DeclarationError> {
    let invalid = |sub: &str, reason: String| DeclarationError::Invalid {
        key: format!("{key}.{sub}"),
        reason,
    };
    if env.bundle.selector.trim().is_empty() || env.bundle.selector.contains(char::is_whitespace) {
        return Err(invalid(
            "bundle.selector",
            "must be a non-empty selection without spaces".into(),
        ));
    }
    if !families.contains_key(&env.bundle.family) {
        return Err(invalid(
            "bundle.family",
            format!("names no declared `[family.{}]` table", env.bundle.family),
        ));
    }
    let mut seen = BTreeSet::new();
    for repo in &env.repos {
        if !is_repo_slug(repo) {
            return Err(invalid("repos", format!("{repo:?} is not `owner/name`")));
        }
        if !seen.insert(repo) {
            return Err(invalid("repos", format!("{repo:?} is listed twice")));
        }
    }
    for host in &env.network.hosts {
        if !is_host(host) {
            return Err(invalid(
                "network.hosts",
                format!("{host:?} is not a host name (no scheme, port or path)"),
            ));
        }
    }
    if env.network.level != NetworkLevel::Limited && !env.network.hosts.is_empty() {
        return Err(invalid(
            "network.hosts",
            format!(
                "hosts apply only to level \"limited\", not {:?}",
                env.network.level.as_str()
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    for name in &env.secrets {
        if !is_secret_name(name) {
            return Err(invalid(
                "secrets",
                format!("{name:?} is not a secret name (upper case letters, digits and `_`)"),
            ));
        }
        if !seen.insert(name) {
            return Err(invalid("secrets", format!("{name:?} is listed twice")));
        }
    }
    for (i, command) in env.on_start.iter().enumerate() {
        if command.trim().is_empty() || command.contains(['\n', '\r', '\0']) {
            return Err(invalid(
                &format!("on-start[{i}]"),
                "must be one non-empty line".into(),
            ));
        }
    }
    for (service, settings) in [
        ("claude", &env.services.claude),
        ("codex", &env.services.codex),
        ("cursor", &env.services.cursor),
    ] {
        if let Some(settings) = settings {
            if let Accounts::Named(names) = &settings.accounts {
                if names.is_empty() || names.iter().any(|n| n.trim().is_empty()) {
                    return Err(invalid(
                        &format!("services.{service}.accounts"),
                        "must be \"all\" or a non-empty list of labels".into(),
                    ));
                }
            }
            if let Some(name) = &settings.name {
                validate_name(&format!("{key}.services.{service}.name"), name)?;
            }
        }
    }
    if let Some(copilot) = &env.services.copilot {
        match copilot.repo.as_ref().or(env.repos.first()) {
            Some(repo) if is_repo_slug(repo) => {}
            Some(repo) => {
                return Err(invalid(
                    "services.copilot.repo",
                    format!("{repo:?} is not `owner/name`"),
                ));
            }
            None => {
                return Err(invalid(
                    "services.copilot.repo",
                    "Copilot needs a repository: set `repo` or list one in `repos`".into(),
                ));
            }
        }
        if let Some(runner) = &copilot.runs_on {
            if runner.trim().is_empty() || runner.contains(['\n', '\r', ':', '#']) {
                return Err(invalid(
                    "services.copilot.runs-on",
                    "must be a runner label".into(),
                ));
            }
        }
    }
    if let Some(antigravity) = &env.services.antigravity {
        if let Some(project) = &antigravity.project {
            validate_name(&format!("{key}.services.antigravity.project"), project)?;
        }
    }
    Ok(())
}

/// Key names that hold a credential by their name alone, matched against
/// the key's last segment, case-insensitively.
const SECRET_KEY_WORDS: [&str; 7] = [
    "token",
    "password",
    "passwd",
    "secret",
    "private-key",
    "private_key",
    "api-key",
];

/// GitHub credential prefixes, which `ah_domain_types::secret_patterns`
/// does not detect (<https://github.blog/engineering/platform-security/behind-githubs-new-authentication-token-formats/>).
pub(crate) const GITHUB_TOKEN_PREFIXES: [&str; 6] =
    ["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"];

/// Refuse any value the file may not hold (spec § The declaration: "The
/// file never holds a credential").
///
/// * every `environment.*.secrets` entry must be a name (a string); a
///   `secrets` table (`{ NAME = "value" }`) carries values and is refused;
/// * a key equal to a declared secret name, anywhere in the file, is
///   refused whatever its value;
/// * a key whose name says it holds a credential (`token`, `password`, …)
///   is refused unless its value is a number or boolean;
/// * a string shaped like a credential is refused under any key.
fn refuse_secret_values(root: &toml::Table) -> Result<(), DeclarationError> {
    let mut declared = BTreeSet::new();
    if let Some(toml::Value::Table(envs)) = root.get("environment") {
        for (env_name, env) in envs {
            let Some(secrets) = env.get("secrets") else {
                continue;
            };
            let key = format!("environment.{env_name}.secrets");
            match secrets {
                toml::Value::Array(items) => {
                    for (i, item) in items.iter().enumerate() {
                        match item {
                            toml::Value::String(name) => {
                                declared.insert(name.clone());
                            }
                            _ => {
                                return Err(DeclarationError::SecretValue {
                                    key: format!("{key}[{i}]"),
                                    reason: "a `secrets` entry is a name, not a value".into(),
                                });
                            }
                        }
                    }
                }
                toml::Value::Table(table) => {
                    let first = table.keys().next().cloned().unwrap_or_default();
                    return Err(DeclarationError::SecretValue {
                        key: format!("{key}.{first}"),
                        reason: "`secrets` lists names; a table assigns them values".into(),
                    });
                }
                _ => {
                    return Err(DeclarationError::SecretValue {
                        key,
                        reason: "`secrets` lists names; it holds a value".into(),
                    });
                }
            }
        }
    }
    walk_values(
        &mut String::new(),
        &toml::Value::Table(root.clone()),
        &declared,
    )
}

fn walk_values(
    path: &mut String,
    value: &toml::Value,
    declared: &BTreeSet<String>,
) -> Result<(), DeclarationError> {
    match value {
        toml::Value::Table(table) => {
            for (k, v) in table {
                let len = path.len();
                if !path.is_empty() {
                    path.push('.');
                }
                path.push_str(k);
                if declared.contains(k) {
                    return Err(DeclarationError::SecretValue {
                        key: path.clone(),
                        reason: format!("{k} is a declared secret name"),
                    });
                }
                let lower = k.to_ascii_lowercase();
                let named_secret = SECRET_KEY_WORDS.iter().any(|w| lower.contains(w))
                    && !matches!(v, toml::Value::Integer(_) | toml::Value::Boolean(_));
                // `secrets = ["NAME"]` is the one key named after secrets that
                // is allowed: it holds names, checked above.
                let is_secret_list = lower == "secrets"
                    && v.as_array().is_some_and(|items| items.iter().all(toml::Value::is_str));
                if named_secret && !is_secret_list {
                    return Err(DeclarationError::SecretValue {
                        key: path.clone(),
                        reason: format!("the key {k:?} names a credential"),
                    });
                }
                walk_values(path, v, declared)?;
                path.truncate(len);
            }
            Ok(())
        }
        toml::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                let len = path.len();
                path.push_str(&format!("[{i}]"));
                walk_values(path, item, declared)?;
                path.truncate(len);
            }
            Ok(())
        }
        toml::Value::String(text) => {
            if let Some(found) = ah_domain_types::secret_patterns::find_secrets(text).first() {
                return Err(DeclarationError::SecretValue {
                    key: path.clone(),
                    reason: format!("the value looks like a {}", found.kind.label()),
                });
            }
            if let Some(prefix) = GITHUB_TOKEN_PREFIXES.iter().find(|p| {
                text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .any(|word| word.starts_with(**p) && word.len() >= p.len() + 20)
            }) {
                return Err(DeclarationError::SecretValue {
                    key: path.clone(),
                    reason: format!("the value looks like a GitHub token ({prefix}…)"),
                });
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = r#"
[family.f]
create = { shipped = "devshell-bundle", project = "p" }
upload = { shipped = "github-release", repository = "o/artifacts" }
access = { shipped = "github-release" }

[environment.e]
bundle = { selector = "p", family = "f" }
"#;

    #[test]
    fn minimal_declaration_parses_with_defaults() {
        let decl = Declaration::parse(MINIMAL).unwrap();
        let env = decl.environment("e").unwrap();
        assert_eq!(env.name, "e");
        assert_eq!(env.network.level, NetworkLevel::Limited);
        assert!(env.declared_services().is_empty());
        assert_eq!(decl.family_of(env).name, "f");
    }

    #[test]
    fn unknown_family_is_named() {
        let text = MINIMAL.replace("family = \"f\"", "family = \"g\"");
        let err = Declaration::parse(&text).unwrap_err();
        assert!(
            matches!(&err, DeclarationError::Invalid { key, .. } if key == "environment.e.bundle.family"),
            "{err}"
        );
    }

    #[test]
    fn unknown_environment_lists_declared() {
        let decl = Declaration::parse(MINIMAL).unwrap();
        let err = decl.environment("x").unwrap_err();
        assert_eq!(
            err.to_string(),
            "no environment \"x\" is declared (declared: e)"
        );
    }

    #[test]
    fn accounts_take_all_or_labels_only() {
        let ok = format!("{MINIMAL}[environment.e.services]\nclaude = {{ accounts = [\"a\"] }}\n");
        let decl = Declaration::parse(&ok).unwrap();
        assert_eq!(
            decl.environments["e"].services.claude.as_ref().unwrap().accounts,
            Accounts::Named(vec!["a".into()])
        );
        let bad =
            format!("{MINIMAL}[environment.e.services]\nclaude = {{ accounts = \"some\" }}\n");
        assert!(Declaration::parse(&bad).is_err());
    }

    #[test]
    fn hosts_outside_limited_are_refused() {
        let text = format!("{MINIMAL}network = {{ level = \"full\", hosts = [\"a.example\"] }}\n");
        let err = Declaration::parse(&text).unwrap_err();
        assert!(err.to_string().contains("network.hosts"), "{err}");
    }

    #[test]
    fn host_with_scheme_is_refused() {
        let text = format!("{MINIMAL}network = {{ hosts = [\"https://a.example\"] }}\n");
        assert!(Declaration::parse(&text).is_err());
    }

    #[test]
    fn copilot_needs_a_repository() {
        let text = format!("{MINIMAL}[environment.e.services]\ncopilot = {{}}\n");
        let err = Declaration::parse(&text).unwrap_err();
        assert!(err.to_string().contains("services.copilot.repo"), "{err}");
    }

    #[test]
    fn command_operation_parses() {
        let text = MINIMAL.replace(
            "access = { shipped = \"github-release\" }",
            "access = { command = [\"./fetch.sh\", \"--x\"] }",
        );
        let decl = Declaration::parse(&text).unwrap();
        assert_eq!(
            decl.families["f"].access,
            Operation::Command {
                argv: vec!["./fetch.sh".into(), "--x".into()]
            }
        );
    }

    #[test]
    fn integer_named_like_a_token_is_allowed() {
        // `token-ttl`-style numeric settings are not credentials.
        let text = MINIMAL.replace(
            "access = { shipped = \"github-release\" }",
            "access = { shipped = \"github-release\", token-minutes = 30 }",
        );
        assert!(Declaration::parse(&text).is_ok());
    }
}
