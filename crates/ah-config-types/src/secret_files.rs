// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The settings that name a **secret file**: one file holding a key, a token,
//! a passphrase or a credential, for a sandbox to hide from its workload
//! (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.2,
//! `specs/Sensitive-Data-Sources.md` SDS-REQ1 and SDS-REQ11).
//!
//! A setting may name any file the person chose, anywhere, so the set is a
//! **rule**, not a list of paths: every configuration key whose name says it
//! names a secret file ([`is_secret_file_key`]: a `…_file` or `…_path` whose
//! words include `key`, `token`, `secret`, `passphrase`, `password` or
//! `credential(s)`), wherever it appears in the configuration it is given
//! ([`secret_file_settings_in_config`]), plus the variables of
//! [`OUTSIDE_SECRET_FILE_ENV`] and [`PASSED_TO_AGENT_SECRET_FILE_ENV`]
//! ([`secret_file_settings_in_env`]). Tests hold the rule against the
//! configuration types and the variables the code reads, so a new setting is
//! either matched or classified on purpose.
//!
//! This module says which settings name secret files and how each reader
//! expands its value ([`ExpansionRule`]). Resolving a value to the file it
//! reaches (links included) is the shared path resolver's job; this module
//! then adds what the hiding needs about that file (on Unix): its identity
//! and link count ([`file_identity`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// How a setting's reader turns the value into a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpansionRule {
    /// Used as written.
    Verbatim,
    /// `~` alone and a leading `~/` are the home directory
    /// (`shellexpand::tilde`, as the server catalog, the LLM provider
    /// presets and the forge import read theirs).
    Tilde,
    /// Only a leading `~/` is the home directory (the semantic index's
    /// reader).
    HomeSlash,
}

/// Where a setting comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingSource {
    /// A key of the configuration.
    Configuration,
    /// A key of the enrollment registry `ah login` writes
    /// (`enrollment-daemon/enrollments.toml`), which is not part of the
    /// configuration.
    EnrollmentRegistry,
    /// An environment variable.
    Environment,
}

/// Who reads the file a setting names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadBy {
    /// The daemon, a server or the launcher, outside every sandbox. Hiding
    /// the file takes nothing from the session.
    Outside,
    /// The agent or a tool it runs, inside the sandbox: the variable is
    /// passed to the agent on purpose and gives the session that key. Hiding
    /// the file alone would break the login the person passed.
    PassedToAgent,
}

/// One setting that names a secret file, as found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretFileSetting {
    /// The setting's name: a dotted configuration key
    /// (`servers.prod.api-key-file`, `llm-provider[0].api-key-file`) or a
    /// variable name. Safe to print; the value is a path, never the secret.
    pub setting: String,
    /// The value as written.
    pub value: String,
    /// Where it comes from.
    pub source: SettingSource,
    /// Who reads the file.
    pub read_by: ReadBy,
    /// How its reader expands the value.
    pub expansion: ExpansionRule,
}

/// A setting's value after its reader's expansion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpandedPath {
    /// An absolute path.
    Absolute(PathBuf),
    /// A relative path: its reader resolves it against its own working
    /// directory, which the launch may not know.
    Relative(PathBuf),
}

impl SecretFileSetting {
    /// The value expanded as its reader expands it, with `home` the home
    /// directory of the person (not the agent's managed home). `None` for an
    /// empty value.
    pub fn expand(&self, home: Option<&Path>) -> Option<ExpandedPath> {
        let value = self.value.as_str();
        if value.is_empty() {
            return None;
        }
        let home_relative = match self.expansion {
            ExpansionRule::Verbatim => None,
            ExpansionRule::Tilde if value == "~" => Some(""),
            ExpansionRule::Tilde | ExpansionRule::HomeSlash => value.strip_prefix("~/"),
        };
        let path = match (home_relative, home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(value),
        };
        Some(if path.is_absolute() {
            ExpandedPath::Absolute(path)
        } else {
            ExpandedPath::Relative(path)
        })
    }
}

/// The words that make a `…_file` or `…_path` setting a secret file.
const SECRET_WORDS: &[&str] = &[
    "key",
    "token",
    "secret",
    "passphrase",
    "password",
    "credential",
    "credentials",
];

/// Whether a configuration key (or a field of a configuration type) names a
/// secret file: it ends in `file` or `path` and one of its other words is
/// `key`, `token`, `secret`, `passphrase`, `password`, `credential` or
/// `credentials`. Case and `-`/`_` are ignored: `api-key-file`,
/// `api_key_file` and `token_file` match; `ca-cert-file`, `db-path` and
/// `storage-path` do not.
pub fn is_secret_file_key(name: &str) -> bool {
    let normalized = name.to_ascii_lowercase().replace('-', "_");
    let mut words: Vec<&str> = normalized.split('_').filter(|w| !w.is_empty()).collect();
    let Some(last) = words.pop() else {
        return false;
    };
    (last == "file" || last == "path") && words.iter().any(|word| SECRET_WORDS.contains(word))
}

/// Configuration keys that name a secret file without saying so in their
/// name, as dotted paths of the configuration.
pub const SECRET_FILE_KEYS_BY_PATH: &[&str] = &[
    // `[remote] key`: the SSH private key `ah task --remote` uses.
    "remote.key",
];

/// Key names that name a secret file without saying so, wherever they
/// appear: an enrollment's `identity-key`, the private key of its client
/// certificate.
pub const SECRET_FILE_KEY_NAMES: &[&str] = &["identity-key"];

/// The expansion rule of a configuration key, by its top-level section.
fn expansion_rule_of(section: &str) -> ExpansionRule {
    match section {
        "servers" | "llm-provider" | "vcs-activity-metrics" => ExpansionRule::Tilde,
        "semantic-index" => ExpansionRule::HomeSlash,
        _ => ExpansionRule::Verbatim,
    }
}

/// Every setting of the configuration document `resolved`, as its caller
/// gives it, that names a secret file, in document order.
pub fn secret_file_settings_in_config(resolved: &serde_json::Value) -> Vec<SecretFileSetting> {
    let mut out = Vec::new();
    walk(
        resolved,
        &mut Vec::new(),
        SettingSource::Configuration,
        &mut out,
    );
    out
}

/// Every setting of the enrollment registry `registry` (its TOML as JSON)
/// that names a secret file, named `enrollments.<dotted key>`. Its reader
/// expands nothing.
pub fn secret_file_settings_in_enrollment_registry(
    registry: &serde_json::Value,
) -> Vec<SecretFileSetting> {
    let mut out = Vec::new();
    let mut path = vec!["enrollments".to_string()];
    walk(
        registry,
        &mut path,
        SettingSource::EnrollmentRegistry,
        &mut out,
    );
    out
}

fn walk(
    value: &serde_json::Value,
    path: &mut Vec<String>,
    source: SettingSource,
    out: &mut Vec<SecretFileSetting>,
) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                path.push(key.clone());
                if let serde_json::Value::String(text) = child {
                    let dotted = path.join(".");
                    let named = is_secret_file_key(key)
                        || SECRET_FILE_KEY_NAMES.contains(&key.as_str())
                        || (source == SettingSource::Configuration
                            && SECRET_FILE_KEYS_BY_PATH.contains(&dotted.as_str()));
                    if named && !text.is_empty() {
                        // `llm-provider[1]` is in the `llm-provider` section.
                        let first = path.first().map(String::as_str).unwrap_or_default();
                        let section = first.split('[').next().unwrap_or_default();
                        let expansion = match source {
                            SettingSource::Configuration => expansion_rule_of(section),
                            _ => ExpansionRule::Verbatim,
                        };
                        out.push(SecretFileSetting {
                            setting: dotted,
                            value: text.clone(),
                            source,
                            read_by: ReadBy::Outside,
                            expansion,
                        });
                    }
                } else {
                    walk(child, path, source, out);
                }
                path.pop();
            }
        }
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let Some(last) = path.last_mut() else {
                    continue;
                };
                let saved = last.clone();
                last.push_str(&format!("[{index}]"));
                walk(item, path, source, out);
                if let Some(last) = path.last_mut() {
                    *last = saved;
                }
            }
        }
        _ => {}
    }
}

/// Variables naming a secret file that the daemon, a server or the launcher
/// reads outside every sandbox. `AH_VM_HARNESS_TOKEN_FILE`,
/// `AWS_SHARED_CREDENTIALS_FILE` and `AWS_WEB_IDENTITY_TOKEN_FILE` are among
/// the names a server leaves to its children
/// (`ah_proc_contain::server_secrets::CHILD_NEEDS_ENV_VARS`), for `ah vm`,
/// which provisions with them; they are not the agent's, and a session's
/// own `ah vm` does not reach the files they name.
pub const OUTSIDE_SECRET_FILE_ENV: &[&str] = &[
    "AH_API_KEY_FILE",
    "AH_CHAT_HISTORY_KEY_FILE",
    "AH_EXECUTOR_SVID_CA_KEY_FILE",
    "AH_FLEET_CONNECT_TOKEN_FILE",
    "AH_PLATFORM_BOT_TOKEN_FILE",
    "AH_PLUGIN_FORGE_GITHUB_TOKEN_FILE",
    "AH_SELECTED_CUSTOM_KEY_FILE",
    "AH_TLS_CUSTOM_KEY_FILE",
    "AH_TOKEN_ENCRYPTION_KEY_PATH",
    "AH_VAULT_PASSPHRASE_FILE",
    "AH_VM_HARNESS_TOKEN_FILE",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_WEB_IDENTITY_TOKEN_FILE",
];

/// Variables naming a secret file that the launch passes to the agent on
/// purpose: the names of `ah_proc_contain::server_secrets::CHILD_NEEDS_ENV_VARS`
/// left to the agent itself, its provider credential and its forge token.
/// The agent's own CLI, or a tool it runs, reads the file inside the
/// sandbox.
pub const PASSED_TO_AGENT_SECRET_FILE_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY_FILE",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "CLAUDE_SESSION_INGRESS_TOKEN_FILE",
    "GH_TOKEN_FILE",
    "GITHUB_TOKEN_FILE",
    "OPENAI_API_KEY_FILE",
    "ZCODE_CREDENTIALS_FILE",
    "ZCODE_CREDENTIAL_SECRET_FILE",
    // An Application Default Credentials file (Gemini CLI tries it).
    "GOOGLE_APPLICATION_CREDENTIALS",
];

/// Variables that name a secret file without saying so in their name, so
/// that the rule of [`is_secret_file_key`] misses them. Each is in
/// [`OUTSIDE_SECRET_FILE_ENV`] or [`PASSED_TO_AGENT_SECRET_FILE_ENV`].
pub const SECRET_FILE_ENV_NOT_NAMED_SO: &[&str] = &["GOOGLE_APPLICATION_CREDENTIALS"];

/// Variables whose names look like a secret-file setting and are not one,
/// each with the reason.
pub const NOT_SECRET_FILE_ENV: &[(&str, &str)] = &[
    (
        "AH_CLAUDE_CREDENTIALS_JSON_FILE",
        "set by the launcher itself to the session's own projected credential",
    ),
    (
        "AH_CLAUDE_AUTH_HELPER_TOKEN_FILE",
        "named only by a test that asserts it is absent",
    ),
    (
        "AH_TEST_PROXY_CA_KEY_IN_FILE",
        "a debug-build switch, not a path",
    ),
    (
        "_AH_INTERNAL_CREDENTIALS_STORAGE_PATH",
        "the credential store's directory, a folder hidden whole with Agent Harbor's state",
    ),
];

/// Every variable of [`OUTSIDE_SECRET_FILE_ENV`] and
/// [`PASSED_TO_AGENT_SECRET_FILE_ENV`] that `env` sets to a non-empty value.
/// Their readers expand nothing.
pub fn secret_file_settings_in_env(
    env: &dyn Fn(&str) -> Option<OsString>,
) -> Vec<SecretFileSetting> {
    let lists = [
        (OUTSIDE_SECRET_FILE_ENV, ReadBy::Outside),
        (PASSED_TO_AGENT_SECRET_FILE_ENV, ReadBy::PassedToAgent),
    ];
    let mut out = Vec::new();
    for (names, read_by) in lists {
        for name in names {
            let Some(value) = env(name) else {
                continue;
            };
            let value = value.to_string_lossy().into_owned();
            if value.is_empty() {
                continue;
            }
            out.push(SecretFileSetting {
                setting: (*name).to_string(),
                value,
                source: SettingSource::Environment,
                read_by,
                expansion: ExpansionRule::Verbatim,
            });
        }
    }
    out
}

/// What identifies a file for hiding: its device and inode, and how many
/// names (hard links) it has.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    /// The device holding the file.
    pub dev: u64,
    /// The file's inode on that device.
    pub ino: u64,
    /// Its number of names (hard links).
    pub nlink: u64,
}

/// The identity of the regular file at `path`, following links. Reads the
/// file's metadata only, never its content. Refuses anything but a regular
/// file (`InvalidInput`).
#[cfg(unix)]
pub fn file_identity(path: &Path) -> std::io::Result<FileIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{} is not a regular file", path.display()),
        ));
    }
    Ok(FileIdentity {
        dev: meta.dev(),
        ino: meta.ino(),
        nlink: meta.nlink(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_matches_secret_files_and_not_other_files() {
        for secret in [
            "api-key-file",
            "api_key_file",
            "embedding-api-key-file",
            "forge-import-github-token-file",
            "public_key_file",
            "secret_key_file",
            "token-file",
            "token_encryption_key_path",
            "vault-passphrase-file",
            "password-file",
            "credentials-file",
        ] {
            assert!(is_secret_file_key(secret), "{secret}");
        }
        for other in [
            "ca-cert-file",
            "db-path",
            "storage-path",
            "prompt-file",
            "workspace-index-path",
            "key",
            "api-key",
            "keys-dir",
            "file",
            "",
        ] {
            assert!(!is_secret_file_key(other), "{other}");
        }
    }

    #[test]
    fn the_merged_configuration_is_searched_everywhere() {
        let resolved = serde_json::json!({
            "servers": {"prod": {"url": "https://x", "api-key-file": "~/k/prod.key"}},
            "llm-provider": [
                {"name": "a", "api-key-env": "A_KEY"},
                {"name": "b", "api-key-file": "~/.config/agent-harbor/keys/b.key"}
            ],
            "semantic-index": {"db-path": "/d.db", "embedding-api-key-file": "~/e.key"},
            "telemetry": {"otel": {"secret_key_file": "/etc/lf.key", "public_key_file": ""}},
            "remote": {"key": "/home/u/.ssh/id", "target": "u@h"},
            "custom": {"deep": {"nested": {"auth-token-file": "rel/t"}}},
            "server-tls": {"ca-cert-file": "/etc/ca.pem"}
        });
        // The order of keys in a JSON object depends on serde_json's features,
        // so the settings are compared as a sorted list.
        let mut found: Vec<(String, String, ExpansionRule)> =
            secret_file_settings_in_config(&resolved)
                .into_iter()
                .map(|s| (s.setting, s.value, s.expansion))
                .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        let tilde = ExpansionRule::Tilde;
        let verbatim = ExpansionRule::Verbatim;
        let mut wanted: Vec<(String, String, ExpansionRule)> = [
            ("servers.prod.api-key-file", "~/k/prod.key", tilde),
            (
                "llm-provider[1].api-key-file",
                "~/.config/agent-harbor/keys/b.key",
                tilde,
            ),
            (
                "semantic-index.embedding-api-key-file",
                "~/e.key",
                ExpansionRule::HomeSlash,
            ),
            ("telemetry.otel.secret_key_file", "/etc/lf.key", verbatim),
            ("remote.key", "/home/u/.ssh/id", verbatim),
            ("custom.deep.nested.auth-token-file", "rel/t", verbatim),
        ]
        .into_iter()
        .map(|(setting, value, rule)| (setting.to_string(), value.to_string(), rule))
        .collect();
        wanted.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(found, wanted);
    }

    #[test]
    fn an_enrollments_identity_key_is_a_secret_file() {
        let registry = serde_json::json!({
            "version": 1,
            "enrollment": [
                {"name": "corp", "identity-cert": "/k/c.pem", "identity-key": "/k/c.key"},
                {"name": "home"}
            ],
            "remote": {"key": "not-the-remote-setting"}
        });
        let found: Vec<(String, SettingSource)> =
            secret_file_settings_in_enrollment_registry(&registry)
                .into_iter()
                .map(|s| (s.setting, s.source))
                .collect();
        assert_eq!(
            found,
            vec![(
                "enrollments.enrollment[0].identity-key".to_string(),
                SettingSource::EnrollmentRegistry
            )]
        );
    }

    // `/home/u` is not an absolute path on Windows.
    #[cfg(unix)]
    #[test]
    fn each_reader_expands_its_value_its_own_way() {
        let home = Path::new("/home/u");
        let expand = |value: &str, expansion| {
            SecretFileSetting {
                setting: "s".into(),
                value: value.into(),
                source: SettingSource::Configuration,
                read_by: ReadBy::Outside,
                expansion,
            }
            .expand(Some(home))
        };
        let abs = |p: &str| Some(ExpandedPath::Absolute(PathBuf::from(p)));
        let rel = |p: &str| Some(ExpandedPath::Relative(PathBuf::from(p)));
        assert_eq!(expand("~/k", ExpansionRule::Tilde), abs("/home/u/k"));
        assert_eq!(expand("~", ExpansionRule::Tilde), abs("/home/u"));
        assert_eq!(expand("~other/k", ExpansionRule::Tilde), rel("~other/k"));
        assert_eq!(expand("~/k", ExpansionRule::HomeSlash), abs("/home/u/k"));
        assert_eq!(expand("~", ExpansionRule::HomeSlash), rel("~"));
        assert_eq!(expand("~/k", ExpansionRule::Verbatim), rel("~/k"));
        assert_eq!(expand("/etc/k", ExpansionRule::Verbatim), abs("/etc/k"));
        assert_eq!(expand("k", ExpansionRule::Tilde), rel("k"));
        assert_eq!(expand("", ExpansionRule::Tilde), None);
    }

    #[test]
    fn variables_are_found_with_who_reads_them() {
        let env = |name: &str| match name {
            "AH_API_KEY_FILE" => Some(OsString::from("/run/secrets/ah-api")),
            "GH_TOKEN_FILE" => Some(OsString::from("/home/u/.gh-token")),
            "OPENAI_API_KEY_FILE" => Some(OsString::new()),
            _ => None,
        };
        let found: Vec<(String, ReadBy)> = secret_file_settings_in_env(&env)
            .into_iter()
            .map(|s| (s.setting, s.read_by))
            .collect();
        assert_eq!(
            found,
            vec![
                ("AH_API_KEY_FILE".to_string(), ReadBy::Outside),
                ("GH_TOKEN_FILE".to_string(), ReadBy::PassedToAgent),
            ]
        );
    }

    /// Every `…_file` / `…_path` field of the configuration types is either a
    /// secret file by [`is_secret_file_key`] or listed here with the reason
    /// it is not, so a new field cannot name a secret file unnoticed.
    const NOT_SECRET_FILE_FIELDS: &[(&str, &str)] = &[
        ("about_file", "an organization's description"),
        ("autonomy_doc_path", "a manager's prompt document"),
        ("ca_cert_file", "a public CA certificate"),
        ("db_path", "the semantic index database, not a credential"),
        ("overlay_path", "a filesystem overlay location"),
        ("prompt_file", "a prompt"),
        (
            "storage_path",
            "the credentials directory, hidden as a whole elsewhere",
        ),
        ("system_prompt_path", "a prompt"),
        ("workspace_index_path", "an index of the workspace"),
        ("workspace_path", "a workspace"),
    ];

    /// Where the configuration types are declared, relative to `crates/`.
    const CONFIGURATION_SOURCES: &[&str] = &[
        "ah-config-types/src",
        "ah-cli/src/config.rs",
        "ah-voice/src/config.rs",
        "ah-cloud-vm/src/aws_session.rs",
    ];

    fn crates_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
    }

    fn rust_files(root: &Path, out: &mut Vec<PathBuf>) {
        if root.is_file() {
            out.push(root.to_path_buf());
            return;
        }
        let Ok(entries) = std::fs::read_dir(root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == "target" || name.to_string_lossy().starts_with('.') {
                continue;
            }
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
    }

    #[test]
    fn every_file_field_of_the_configuration_types_is_classified() {
        let mut files = Vec::new();
        for source in CONFIGURATION_SOURCES {
            rust_files(&crates_dir().join(source), &mut files);
        }
        assert!(files.len() > 10, "configuration sources not found");
        let mut unclassified = Vec::new();
        for file in &files {
            let text = std::fs::read_to_string(file).unwrap();
            for line in text.lines() {
                let Some(field) = line.trim().strip_prefix("pub ") else {
                    continue;
                };
                let Some((name, ty)) = field.split_once(':') else {
                    continue;
                };
                let is_path_type = ty.contains("PathBuf") || ty.contains("String");
                let is_file_name = name.ends_with("_file") || name.ends_with("_path");
                if !is_path_type || !is_file_name || name.contains(' ') {
                    continue;
                }
                let excluded = NOT_SECRET_FILE_FIELDS.iter().any(|(n, _)| *n == name);
                if !is_secret_file_key(name) && !excluded {
                    unclassified.push(format!("{}: {name}", file.display()));
                }
            }
        }
        assert!(
            unclassified.is_empty(),
            "classify these fields: {unclassified:#?}"
        );
    }

    /// The upper-case string literals of `text` that look like a variable
    /// naming a secret file: `…_FILE` or `…_PATH` with a `SECRET_WORDS`
    /// word.
    fn secret_file_variable_literals(text: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (index, piece) in text.split('"').enumerate() {
            if index % 2 == 0 || piece.len() < 6 {
                continue;
            }
            let shaped =
                piece.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_');
            if shaped && is_secret_file_key(piece) {
                out.push(piece.to_string());
            }
        }
        out
    }

    #[test]
    fn every_secret_file_variable_the_code_names_is_classified() {
        let mut files = Vec::new();
        rust_files(&crates_dir(), &mut files);
        assert!(files.len() > 1000, "crates not found");
        let known = |name: &str| {
            OUTSIDE_SECRET_FILE_ENV.contains(&name)
                || PASSED_TO_AGENT_SECRET_FILE_ENV.contains(&name)
                || NOT_SECRET_FILE_ENV.iter().any(|(n, _)| *n == name)
        };
        let mut unclassified = std::collections::BTreeSet::new();
        for file in &files {
            let Ok(text) = std::fs::read_to_string(file) else {
                continue;
            };
            for name in secret_file_variable_literals(&text) {
                if !known(&name) {
                    unclassified.insert(name);
                }
            }
        }
        assert!(
            unclassified.is_empty(),
            "classify these variables: {unclassified:#?}"
        );
    }

    /// The names a server leaves to its children that name a secret file and
    /// are read outside every sandbox, each with the reason.
    const LEFT_TO_CHILDREN_READ_OUTSIDE: &[(&str, &str)] = &[
        (
            "AH_CHAT_HISTORY_KEY_FILE",
            "read by `ah` to know which file its sandboxes hide, not by the agent",
        ),
        (
            "AH_VM_HARNESS_TOKEN_FILE",
            "read by `ah vm`, not by the agent",
        ),
        (
            "AWS_SHARED_CREDENTIALS_FILE",
            "read by `ah vm`, not by the agent",
        ),
        (
            "AWS_WEB_IDENTITY_TOKEN_FILE",
            "read by `ah vm`, not by the agent",
        ),
    ];

    /// The `(name, reason)` pairs of `CHILD_NEEDS_ENV_VARS`, read from the
    /// text of that slice alone.
    fn child_needs_env_vars() -> Vec<(String, String)> {
        let source = crates_dir().join("ah-proc-contain/src/server_secrets.rs");
        let text = std::fs::read_to_string(source).unwrap();
        let start = text
            .find("pub const CHILD_NEEDS_ENV_VARS: &[(&str, &str)] = &[")
            .expect("CHILD_NEEDS_ENV_VARS not found");
        let body = &text[start..];
        let body = &body[..body.find("\n];").expect("end of CHILD_NEEDS_ENV_VARS")];
        // Comments quote section titles: leave them out.
        let code: String = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let literals: Vec<&str> = code
            .split('"')
            .enumerate()
            .filter(|(index, _)| index % 2 == 1)
            .map(|(_, piece)| piece)
            .collect();
        assert!(
            literals.len() > 20 && literals.len().is_multiple_of(2),
            "{literals:?}"
        );
        literals
            .chunks(2)
            .map(|pair| (pair[0].to_string(), pair[1].to_string()))
            .collect()
    }

    /// Every variable passed to the agent is one the launch leaves to its
    /// children, and every name left to them that looks like a secret file is
    /// either passed to the agent, or read outside or not a secret file, with
    /// the reason.
    #[test]
    fn the_variables_passed_to_the_agent_match_what_the_launch_leaves() {
        let left = child_needs_env_vars();
        let names: Vec<&str> = left.iter().map(|(name, _)| name.as_str()).collect();
        for name in PASSED_TO_AGENT_SECRET_FILE_ENV {
            assert!(names.contains(name), "{name} is not left to the agent");
        }
        for (name, _) in LEFT_TO_CHILDREN_READ_OUTSIDE {
            assert!(names.contains(name), "{name} is not left to the children");
            assert!(OUTSIDE_SECRET_FILE_ENV.contains(name), "{name}");
        }
        for name in names {
            if !is_secret_file_key(name) && !SECRET_FILE_ENV_NOT_NAMED_SO.contains(&name) {
                continue;
            }
            let passed = PASSED_TO_AGENT_SECRET_FILE_ENV.contains(&name);
            let not_the_agents = LEFT_TO_CHILDREN_READ_OUTSIDE
                .iter()
                .chain(NOT_SECRET_FILE_ENV)
                .any(|(known, _)| *known == name);
            assert!(passed != not_the_agents, "classify {name}");
        }
        for name in SECRET_FILE_ENV_NOT_NAMED_SO {
            assert!(
                OUTSIDE_SECRET_FILE_ENV.contains(name)
                    || PASSED_TO_AGENT_SECRET_FILE_ENV.contains(name),
                "{name}"
            );
        }
    }
}
