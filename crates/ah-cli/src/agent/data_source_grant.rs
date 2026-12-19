// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch's data-source grant and the directory sources it exposes (SDS7;
//! `specs/Sensitive-Data-Sources.md` § "Directory sources" and § "Session
//! availability").
//!
//! A directory source (`[data-sources."directory:<name>"] path = …`) is
//! served by the sandbox, not by the daemon:
//!
//! - every configured directory is **hidden** from a session that is not
//!   granted it, in every sandbox posture, the way Agent Harbor's own state
//!   is;
//! - a granted directory is exposed at its own path, **read-only** unless the
//!   source sets `writable = true` and the launch asks for write access
//!   (`--data-source-write`);
//! - a granted directory joins the session's **governing set** when the
//!   session starts, because nobody can observe which files the agent reads:
//!   only an LLM account the source allows can then run the session;
//! - a sandbox kind that cannot hide a path cannot be granted a directory:
//!   the launch fails with a diagnostic rather than exposing it unprotected.
//!
//! The grant reaches a launch from its execution contract through the daemon
//! (`AH_DATA_SOURCE_GRANT`, set next to the session capability token) or from
//! `ah agent start --data-source`; either way a source the configuration
//! does not offer to agents (`agent-access = "never"`) is refused.

use std::path::PathBuf;

use ah_config_types::data_sources::{DataAccessPolicy, DataSourceName};
use ah_domain_types::DataSourceGovernance;

/// The environment variable the daemon hands a launch its granted sources in:
/// a JSON array of source names (`["llm-chat-history","directory:finance"]`).
pub const DATA_SOURCE_GRANT_ENV: &str = "AH_DATA_SOURCE_GRANT";

/// What a launch's grant makes of the configured directory sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectoryExposure {
    /// Directories hidden from the session (configured, not granted).
    pub hidden: Vec<PathBuf>,
    /// Granted directories exposed read-only.
    pub read_only: Vec<PathBuf>,
    /// Granted directories exposed read-write.
    pub read_write: Vec<PathBuf>,
    /// The governance each granted directory imposes on the session's LLM
    /// account; it joins the governing set at launch.
    pub governance: Vec<DataSourceGovernance>,
}

impl DirectoryExposure {
    /// Whether the launch is granted any directory.
    pub fn grants_any(&self) -> bool {
        !self.read_only.is_empty() || !self.read_write.is_empty()
    }
}

/// The sources a launch is granted: the daemon's `AH_DATA_SOURCE_GRANT`
/// (`env`) and the `--data-source` flags together, validated and
/// deduplicated.
///
/// # Errors
///
/// When the environment value is not a JSON array of strings, or a name is
/// not a data source ([`DataSourceName::parse`]).
pub fn launch_grant(flags: &[String], env: Option<&str>) -> anyhow::Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    if let Some(raw) = env.filter(|raw| !raw.trim().is_empty()) {
        let parsed: Vec<String> = serde_json::from_str(raw).map_err(|error| {
            anyhow::anyhow!("{DATA_SOURCE_GRANT_ENV} is not a JSON array of source names: {error}")
        })?;
        names.extend(parsed);
    }
    names.extend(flags.iter().cloned());
    let mut grant: Vec<String> = Vec::new();
    for name in names {
        let canonical = DataSourceName::parse(&name)
            .map_err(|error| anyhow::anyhow!("--data-source {name:?}: {error}"))?
            .as_string();
        if !grant.contains(&canonical) {
            grant.push(canonical);
        }
    }
    Ok(grant)
}

/// The directory exposure of a launch granted `grant`, asking for write
/// access to `write` (each also in `grant`).
///
/// # Errors
///
/// A granted directory the configuration does not define with a path, or
/// does not offer to agents; write access to a directory that is not
/// granted or whose source is not `writable = true`; a granted directory
/// that does not exist (exposing a path the sandbox would create is not
/// exposing the user's directory).
pub fn directory_exposure(
    policy: &DataAccessPolicy,
    grant: &[String],
    write: &[String],
) -> anyhow::Result<DirectoryExposure> {
    for name in write {
        if !grant.contains(name) {
            anyhow::bail!(
                "--data-source-write {name}: write access needs the source to be granted too \
                 (--data-source {name})"
            );
        }
    }
    let mut exposure = DirectoryExposure::default();
    for name in grant.iter().filter(|name| name.starts_with("directory:")) {
        let Some(directory) = policy.directory(name) else {
            anyhow::bail!(
                "the launch is granted {name}, but the configuration defines no such directory \
                 source (with a path, set outside the repository and workspace configuration)"
            );
        };
        if !policy.offers_to_agents(name) {
            anyhow::bail!(
                "the launch is granted {name}, but its agent-access is \"never\"; the user's \
                 configuration must set agent-access = \"granted\" to offer it to sessions"
            );
        }
        if !directory.path.is_dir() {
            anyhow::bail!(
                "the launch is granted {name}, whose path {} is not a directory",
                directory.path.display()
            );
        }
        if write.contains(name) {
            if !directory.writable {
                anyhow::bail!(
                    "--data-source-write {name}: the source is not writable = true, so it is \
                     exposed read-only"
                );
            }
            exposure.read_write.push(directory.path.clone());
        } else {
            exposure.read_only.push(directory.path.clone());
        }
        exposure.governance.push(directory.agent.governance(name));
    }
    for directory in policy.directories() {
        if !grant.contains(&directory.source) && !exposure.hidden.contains(&directory.path) {
            exposure.hidden.push(directory.path.clone());
        }
    }
    // SDS9: the exports and local stores the history adapters read hold the
    // same history the daemon serves through the governed path; no grant
    // exposes them, so every session has them hidden.
    for path in policy.history_accounts().local_paths() {
        let path = path.to_path_buf();
        if !exposure.hidden.contains(&path) {
            exposure.hidden.push(path);
        }
    }
    Ok(exposure)
}

/// Refuse a launch that grants a directory on an execution target that
/// cannot hide or expose host paths: no sandbox (every path is visible, so
/// there is nothing to grant), or a container or VM, which sees only what is
/// shared into it.
///
/// # Errors
///
/// Naming the target and the granted directories.
pub fn require_path_hiding_sandbox(
    exposure: &DirectoryExposure,
    kind: ah_domain_types::sandbox::SandboxKind,
) -> anyhow::Result<()> {
    use ah_domain_types::sandbox::SandboxKind;
    if !exposure.grants_any() {
        return Ok(());
    }
    let local = kind == SandboxKind::Local;
    // The Windows local sandbox leaves filesystem isolation to the workspace
    // provider and does not hide directory sources yet, so a grant there
    // would expose a directory next to others it cannot hide.
    if local && !cfg!(target_os = "windows") {
        return Ok(());
    }
    if local {
        anyhow::bail!(
            "refusing to launch: the session is granted a directory data source, and the \
             Windows sandbox cannot hide the other directory sources yet"
        );
    }
    let target = if kind == SandboxKind::Disabled {
        "an unsandboxed launch".to_string()
    } else {
        format!("the {kind} sandbox")
    };
    anyhow::bail!(
        "refusing to launch: the session is granted a directory data source, which only the \
         local sandbox can expose while hiding the others, and {target} cannot; launch with \
         the local sandbox profile or without the directory grant"
    )
}

#[cfg(test)]
mod tests {
    //! Pure functions over a real temporary directory tree; nothing to mock.
    use super::*;
    use ah_config_types::data_sources::{AgentAccess, DirectorySource, SourceAgentPolicy};

    fn directory(
        source: &str,
        path: PathBuf,
        writable: bool,
        access: AgentAccess,
    ) -> DirectorySource {
        DirectorySource {
            source: source.to_string(),
            path,
            writable,
            agent: SourceAgentPolicy {
                agent_access: access,
                allowed_providers: None,
                allowed_accounts: Some(vec!["custom:home-llm".to_string()]),
            },
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn grants_hide_expose_and_govern_directories() {
        let root = tempfile::tempdir().expect("tempdir");
        let finance = root.path().join("finance");
        let notes = root.path().join("notes");
        let mail = root.path().join("mail-export");
        for dir in [&finance, &notes, &mail] {
            std::fs::create_dir_all(dir).expect("mkdir");
        }
        let policy = DataAccessPolicy::default()
            .with_directory(directory(
                "directory:finance",
                finance.clone(),
                false,
                AgentAccess::Granted,
            ))
            .with_directory(directory(
                "directory:notes",
                notes.clone(),
                true,
                AgentAccess::Granted,
            ))
            .with_directory(directory(
                "directory:mail",
                mail.clone(),
                false,
                AgentAccess::Never,
            ));

        // No grant: every directory is hidden, nothing joins the governing set.
        let none = directory_exposure(&policy, &[], &[]).expect("no grant");
        assert_eq!(none.hidden.len(), 3);
        assert!(!none.grants_any());
        assert!(none.governance.is_empty());
        require_path_hiding_sandbox(&none, ah_domain_types::sandbox::SandboxKind::Disabled)
            .expect("nothing granted, nothing to refuse");

        let grant = launch_grant(
            &["directory:notes".to_string()],
            Some(r#"["directory:finance","llm-chat-history","directory:finance"]"#),
        )
        .expect("grant");
        assert_eq!(
            grant,
            vec!["directory:finance", "llm-chat-history", "directory:notes"]
        );
        let exposure = directory_exposure(&policy, &grant, &["directory:notes".to_string()])
            .expect("exposure");
        assert_eq!(exposure.read_only, vec![finance.clone()]);
        assert_eq!(exposure.read_write, vec![notes.clone()]);
        assert_eq!(
            exposure.hidden,
            vec![mail.clone()],
            "only the ungranted one"
        );
        assert_eq!(
            exposure.governance.iter().map(|g| g.source.as_str()).collect::<Vec<_>>(),
            vec!["directory:finance", "directory:notes"]
        );
        assert_eq!(
            exposure.governance[0].allowed_accounts.as_deref(),
            Some(&["custom:home-llm".to_string()][..])
        );

        // The launch targets that cannot hide paths are refused.
        use ah_domain_types::sandbox::SandboxKind;
        for kind in [
            SandboxKind::Disabled,
            SandboxKind::Vm,
            SandboxKind::Devcontainer,
        ] {
            assert!(
                require_path_hiding_sandbox(&exposure, kind).is_err(),
                "{kind}"
            );
        }
        assert_eq!(
            require_path_hiding_sandbox(&exposure, SandboxKind::Local).is_ok(),
            !cfg!(target_os = "windows"),
            "the local sandbox hides directories on Linux and macOS"
        );

        // Refusals.
        for (grant, write) in [
            (vec!["directory:mail"], vec![]),
            (vec!["directory:unknown"], vec![]),
            (vec!["directory:finance"], vec!["directory:finance"]),
            (vec!["directory:notes"], vec!["directory:finance"]),
        ] {
            let grant: Vec<String> = grant.into_iter().map(String::from).collect();
            let write: Vec<String> = write.into_iter().map(String::from).collect();
            assert!(
                directory_exposure(&policy, &grant, &write).is_err(),
                "{grant:?} {write:?}"
            );
        }
        std::fs::remove_dir(&finance).expect("rmdir");
        assert!(
            directory_exposure(&policy, &["directory:finance".to_string()], &[]).is_err(),
            "a missing directory is not exposed"
        );
        for bad in [
            Some("not json"),
            Some(r#"["endpoint:Db"]"#),
            Some(r#"["mail"]"#),
        ] {
            assert!(launch_grant(&[], bad).is_err(), "{bad:?}");
        }
        assert!(launch_grant(&["email:".to_string()], None).is_err());
    }

    /// SDS9: the exports and local stores the history adapters read are
    /// hidden from every session, granted or not; an API account has no
    /// path to hide.
    #[test]
    #[serial_test::parallel(env)]
    fn history_account_paths_are_always_hidden() {
        let root = tempfile::tempdir().expect("tempdir");
        let export = root.path().join("wa-export");
        let store = root.path().join("chat.db");
        let layer = serde_json::json!({"history-accounts": {
            "family": {"platform": "whatsapp-export", "path": export.to_string_lossy(),
                       "account": "fixture-phone"},
            "texts": {"platform": "apple-messages", "path": store.to_string_lossy(),
                      "account": "fixture-phone"},
            "work": {"platform": "slack", "credential": "vault:work-slack"}
        }});
        let policy = DataAccessPolicy::from_resolved(&layer).expect("policy");
        for grant in [Vec::new(), vec!["messages".to_string()]] {
            let exposure = directory_exposure(&policy, &grant, &[]).expect("exposure");
            assert_eq!(
                exposure.hidden,
                vec![export.clone(), store.clone()],
                "{grant:?}"
            );
            assert!(!exposure.grants_any());
        }
    }
}
