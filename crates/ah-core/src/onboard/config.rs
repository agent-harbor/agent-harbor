// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration persistence for onboarding selections.
//!
//! Writes user's multiplexer and agent selections to the user-scoped
//! configuration file (`~/.config/agent-harbor/config.toml`). Preserves
//! existing configuration keys via read-modify-write.
//!
//! A selection a pin covers is **not written** (`specs/Configuration.md`
//! §"Admin-enforced values"): a pin bound below the user scope — a system pin,
//! say — masks the user value out of the merge, so writing it would report
//! success for a value that never takes effect. Each such key is returned as a
//! [`PinnedWrite`] for the caller to show, and the admin-enforced value stays in
//! effect.

use super::types::{OnboardingSessionImportConfig, UserSelections};
use config_core::Scope;
use config_core::provenance::{PinnedWrite, Provenance};
use std::io;
use std::path::{Path, PathBuf};
use tracing::{debug, info};

/// Read existing selections from the user config if available.
///
/// Returns `None` values when no existing config or when keys are absent.
/// Allows wizard to pre-select previously configured values when re-running.
pub fn read_existing_selections() -> (Option<String>, Vec<String>) {
    let config_path = user_config_path();

    if !config_path.exists() {
        debug!(path = %config_path.display(), "No existing user config found");
        return (None, Vec::new());
    }

    let content = match std::fs::read_to_string(&config_path) {
        Ok(c) => c,
        Err(e) => {
            debug!(error = %e, "Failed to read existing user config");
            return (None, Vec::new());
        }
    };

    let table: toml::Table = match content.parse() {
        Ok(t) => t,
        Err(e) => {
            debug!(error = %e, "Failed to parse existing user config as TOML");
            return (None, Vec::new());
        }
    };

    // Look for [general] section where onboard writes its keys
    let general = table.get("general").and_then(|v| v.as_table());

    let multiplexer = general
        .and_then(|g| g.get("multiplexer"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    let agents = general
        .and_then(|g| g.get("agents"))
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect::<Vec<_>>())
        .unwrap_or_default();

    debug!(
        multiplexer = ?multiplexer,
        agents = ?agents,
        "Read existing onboard selections from config"
    );

    (multiplexer, agents)
}

/// The header a new user config file starts with.
const NEW_FILE_HEADER: &str =
    "# Agent Harbor Configuration\n# Updated by `ah onboard` — feel free to edit manually\n\n";

/// The `[onboarding].version` a completion record carries: the release that
/// recorded it (`specs/User-Onboarding.md`, First-Use Detection Rule).
pub const ONBOARDING_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Create the directory `config_path` lives in, if it does not exist.
fn create_parent_dir(config_path: &Path) -> Result<(), OnboardConfigError> {
    match config_path.parent() {
        Some(parent) => std::fs::create_dir_all(parent).map_err(|e| OnboardConfigError::Io {
            path: parent.to_path_buf(),
            source: e,
        }),
        None => Ok(()),
    }
}

/// Set the `[onboarding]` completion record on `document`: `completed = true`,
/// the time it was completed, and the release that recorded it.
fn set_completion_record(
    document: &mut config_core::writer::toml_edit::Document,
    completed_at: &str,
) -> anyhow::Result<()> {
    config_core::writer::set_dotted_item(
        document,
        "onboarding.completed",
        &toml::Value::Boolean(true),
    )?;
    config_core::writer::set_dotted_item(
        document,
        "onboarding.completed_at",
        &toml::Value::String(completed_at.to_owned()),
    )?;
    config_core::writer::set_dotted_item(
        document,
        "onboarding.version",
        &toml::Value::String(ONBOARDING_VERSION.to_owned()),
    )
}

/// Set `[onboarding.session_import]` on `document`: whether third-party
/// sessions are imported on onboarding completion and which canonical agents
/// were selected.
fn set_session_import_record(
    document: &mut config_core::writer::toml_edit::Document,
    session_import: &OnboardingSessionImportConfig,
) -> anyhow::Result<()> {
    config_core::writer::set_dotted_item(
        document,
        "onboarding.session_import.enabled",
        &toml::Value::Boolean(session_import.enabled),
    )?;
    let agents = toml::Value::Array(
        session_import.agents.iter().map(|id| toml::Value::String(id.clone())).collect(),
    );
    config_core::writer::set_dotted_item(document, "onboarding.session_import.agents", &agents)
}

/// Record that onboarding is complete in the user configuration file, leaving
/// the selections as they are, and return the `completed_at` it wrote.
///
/// This is the write `POST /api/onboard/complete` makes. It goes through the
/// same compare-and-swap writer as the selections, so an edit another writer
/// makes meanwhile is kept.
pub fn mark_onboarding_completed() -> Result<String, OnboardConfigError> {
    let config_path = user_config_path();
    create_parent_dir(&config_path)?;
    let completed_at = chrono::Utc::now().to_rfc3339();
    let edit = |document: &mut config_core::writer::toml_edit::Document| {
        set_completion_record(document, &completed_at)
    };
    config_core::writer::edit_config_cas(
        &config_path,
        &edit,
        &config_core::writer::CasOptions::default(),
    )
    .map_err(|err| OnboardConfigError::Io {
        path: config_path.clone(),
        source: io::Error::other(format!("{err:#}")),
    })?;
    info!(path = %config_path.display(), "Recorded onboarding completion");
    Ok(completed_at)
}

/// Record onboarding completion together with the user's third-party session
/// import preference (`[onboarding.session_import]`) in one atomic CAS edit.
pub fn mark_onboarding_completed_with_session_import(
    session_import: &OnboardingSessionImportConfig,
) -> Result<String, OnboardConfigError> {
    let config_path = user_config_path();
    create_parent_dir(&config_path)?;
    let completed_at = chrono::Utc::now().to_rfc3339();
    let edit = |document: &mut config_core::writer::toml_edit::Document| {
        set_completion_record(document, &completed_at)?;
        set_session_import_record(document, session_import)
    };
    config_core::writer::edit_config_cas(
        &config_path,
        &edit,
        &config_core::writer::CasOptions::default(),
    )
    .map_err(|err| OnboardConfigError::Io {
        path: config_path.clone(),
        source: io::Error::other(format!("{err:#}")),
    })?;
    info!(
        path = %config_path.display(),
        session_import_enabled = session_import.enabled,
        session_import_agents = session_import.agents.len(),
        "Recorded onboarding completion with session import preference"
    );
    Ok(completed_at)
}

/// Read the persisted `[onboarding.session_import]` preference from the user
/// configuration file, defaulting to `"Import all"` when absent or unreadable.
pub fn read_session_import_preference() -> OnboardingSessionImportConfig {
    let config_path = user_config_path();
    let content = match std::fs::read_to_string(&config_path) {
        Ok(content) => content,
        Err(_) => return OnboardingSessionImportConfig::import_all(),
    };
    let table: toml::Table = match content.parse() {
        Ok(table) => table,
        Err(_) => return OnboardingSessionImportConfig::import_all(),
    };
    let Some(section) = table
        .get("onboarding")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("session_import"))
        .and_then(|v| v.as_table())
    else {
        return OnboardingSessionImportConfig::import_all();
    };
    let enabled = section.get("enabled").and_then(|v| v.as_bool()).unwrap_or(true);
    let agents = section.get("agents").and_then(|v| v.as_array()).map(|arr| {
        arr.iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .filter(|id| super::types::is_supported_session_import_agent(id))
            .collect::<Vec<_>>()
    });
    OnboardingSessionImportConfig::resolve(enabled, agents)
        .unwrap_or_else(|_| OnboardingSessionImportConfig::import_all())
}

/// Whether onboarding has been completed, read from the user configuration
/// file (`[onboarding].completed == true`).
///
/// A missing or unreadable file counts as not completed, so the wizard runs.
/// The read failure is logged at debug level only: the loader that runs before
/// any caller reaches this already reports a malformed file.
pub fn is_onboarding_completed() -> bool {
    let config_path = user_config_path();
    let content = match std::fs::read_to_string(&config_path) {
        Ok(content) => content,
        Err(e) => {
            debug!(path = %config_path.display(), error = %e, "No readable user config; onboarding is not complete");
            return false;
        }
    };
    match content.parse::<toml::Table>() {
        Ok(table) => onboarding_completed_in(&table),
        Err(e) => {
            debug!(path = %config_path.display(), error = %e, "User config does not parse; onboarding is not complete");
            false
        }
    }
}

/// The completion rule over a parsed user config.
///
/// An explicit `[onboarding].completed` decides by itself: only boolean `true`
/// completes. When the key is absent, a config that already has
/// `[general].agents` set is treated as onboarded, because it was written by
/// an onboarding run from before the completion record existed, and upgrading
/// users must not be prompted again. Fresh installs have neither and enter the
/// wizard.
fn onboarding_completed_in(table: &toml::Table) -> bool {
    if let Some(completed) = table
        .get("onboarding")
        .and_then(|onboarding| onboarding.as_table())
        .and_then(|onboarding| onboarding.get("completed"))
    {
        return completed.as_bool() == Some(true);
    }
    table
        .get("general")
        .and_then(|general| general.as_table())
        .and_then(|general| general.get("agents"))
        .and_then(|agents| agents.as_array())
        .is_some_and(|agents| !agents.is_empty())
}

/// Persist onboarding selections to the user-scoped config file.
/// The keys onboarding selections are written as, by the name the loader reads
/// them (`[general]` is hoisted to the root): `general.multiplexer` is the key
/// `multiplexer`.
pub const SELECTION_KEYS: [&str; 2] = ["multiplexer", "agents"];

/// What [`persist_selections`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedSelections {
    /// The user configuration file.
    pub path: PathBuf,
    /// The keys written ([`SELECTION_KEYS`] spelling). Empty when every key was
    /// pinned; the file is then touched only for a completion record it was
    /// asked to hold, and otherwise not at all.
    pub written: Vec<&'static str>,
    /// The keys **not** written because a pin bound below the user scope covers
    /// them: the admin-enforced value is used. Each names the key, the pinning
    /// scope and the pinned path, never a value.
    pub enforced: Vec<PinnedWrite>,
}

/// The pins a user-scope write is checked against, for a writer with no
/// configuration resolution of its own: the discovered system and user files
/// (`config_core::load_all`). A caller that holds a fuller resolution (the CLI,
/// with the workspace file and database layers) passes its own provenance to
/// [`persist_selections_at`] instead.
pub fn user_scope_pins() -> Result<Provenance, OnboardConfigError> {
    let paths = config_core::paths::discover_paths(None);
    config_core::load_all(&paths, None)
        .map(|resolved| resolved.provenance)
        .map_err(|error| OnboardConfigError::Pins {
            detail: format!("{error:#}"),
        })
}

/// The selection keys a pin keeps out of the user scope, as the refusals a
/// writer reports.
pub fn enforced_selection_keys(pins: &Provenance) -> Vec<PinnedWrite> {
    SELECTION_KEYS
        .iter()
        .filter_map(|key| pins.refuse_pinned_write("save", key, Scope::User).err())
        .collect()
}

/// Persist onboarding selections and the `[onboarding]` completion record to
/// the user-scoped config file, skipping a key a pin covers
/// ([`persist_selections_at`] with [`user_scope_pins`]).
pub fn persist_selections(
    selections: &UserSelections,
) -> Result<PersistedSelections, OnboardConfigError> {
    let pins = user_scope_pins()?;
    persist_selections_at(&user_config_path(), selections, &pins, true)
}

/// Persist onboarding selections to `config_path`, the user-scope file,
/// checked against `pins`.
///
/// A **patch** of `[general].multiplexer` and `[general].agents`, committed
/// through the shared compare-and-swap writer (`specs/Configuration.md`,
/// "Writing configuration files"):
/// 1. the existing file is read as a format-preserving document, so every other
///    key, comment and blank line survives;
/// 2. only the onboarding keys no pin bound below the user scope covers are set
///    (a new file also gets a header comment);
/// 3. the result is swapped into place atomically, and re-applied on top of a
///    change another writer made in the meantime instead of overwriting it.
///
/// A pinned key is left as the file had it and reported in
/// [`PersistedSelections::enforced`]; when both are pinned and nothing else is
/// asked for, the file is not written at all. The keys to write are decided
/// once, before the commit, so the patch a conflict re-applies cannot write a
/// pinned one.
///
/// With `mark_completed`, the same patch records the completion
/// (`[onboarding].completed = true`, `completed_at`, `version`), so the
/// selections and the record cannot disagree on disk. Only the wizard's final
/// write passes `true`: a save made mid-wizard (the GUI's `select-tools` call)
/// must not mark the run complete, or an abandoned wizard would never be
/// offered again (`specs/User-Onboarding.md`, Error Handling).
pub fn persist_selections_at(
    config_path: &Path,
    selections: &UserSelections,
    pins: &Provenance,
    mark_completed: bool,
) -> Result<PersistedSelections, OnboardConfigError> {
    let config_path = config_path.to_path_buf();
    let enforced = enforced_selection_keys(pins);
    let written: Vec<&'static str> = SELECTION_KEYS
        .into_iter()
        .filter(|key| !enforced.iter().any(|refusal| refusal.key == *key))
        .collect();
    if written.is_empty() && !mark_completed {
        info!(
            path = %config_path.display(),
            "Every onboarding selection is admin-enforced; the user config is not written"
        );
        return Ok(PersistedSelections {
            path: config_path,
            written,
            enforced,
        });
    }

    info!(
        path = %config_path.display(),
        multiplexer = %selections.multiplexer,
        agents = ?selections.agents,
        "Persisting onboard selections to user config"
    );

    create_parent_dir(&config_path)?;

    let agents = toml::Value::Array(
        selections.agents.iter().map(|a| toml::Value::String(a.clone())).collect(),
    );
    let multiplexer = toml::Value::String(selections.multiplexer.clone());
    // Stamped once, before the commit: a conflict re-applies this same patch,
    // and a retry must not move the completion time.
    let completed_at = chrono::Utc::now().to_rfc3339();
    // Set by the patch when `[general]` is not a table, to report it as such.
    let general_not_a_table = std::cell::Cell::new(false);
    let patch = |base: &str| -> anyhow::Result<String> {
        let mut document = config_core::writer::parse_config_document(base, &config_path)?;
        if document.get("general").is_some_and(|general| general.as_table_like().is_none()) {
            general_not_a_table.set(true);
            anyhow::bail!("[general] key exists but is not a table");
        }
        // Only the selections no pin covers (decided above, once).
        if written.contains(&"multiplexer") {
            config_core::writer::set_dotted_item(
                &mut document,
                "general.multiplexer",
                &multiplexer,
            )?;
        }
        if written.contains(&"agents") {
            config_core::writer::set_dotted_item(&mut document, "general.agents", &agents)?;
        }
        if mark_completed {
            set_completion_record(&mut document, &completed_at)?;
        } else if document
            .get("onboarding")
            .and_then(|onboarding| onboarding.as_table_like())
            .is_none_or(|onboarding| onboarding.get("completed").is_none())
        {
            // This save must not change whether the run counts as complete. Without
            // a record, the legacy rule would read the agents this save writes as a
            // finished run, so an abandoned wizard would never be offered again.
            // Record the state the file had before the save: `false` for a run that
            // was not complete, and nothing when the legacy rule already held.
            let before: toml::Table = base.parse()?;
            if !onboarding_completed_in(&before) {
                config_core::writer::set_dotted_item(
                    &mut document,
                    "onboarding.completed",
                    &toml::Value::Boolean(false),
                )?;
            }
        }
        let rendered = document.to_string();
        Ok(if base.trim().is_empty() {
            format!("{NEW_FILE_HEADER}{rendered}")
        } else {
            rendered
        })
    };
    config_core::writer::commit_patch_cas(
        &config_path,
        &patch,
        &config_core::writer::CasOptions::default(),
    )
    .map_err(|err| {
        if general_not_a_table.get() {
            OnboardConfigError::InvalidStructure {
                detail: "[general] key exists but is not a table".to_string(),
            }
        } else {
            OnboardConfigError::Io {
                path: config_path.clone(),
                source: io::Error::other(format!("{err:#}")),
            }
        }
    })?;

    info!("Onboard selections persisted successfully");
    Ok(PersistedSelections {
        path: config_path,
        written,
        enforced,
    })
}

/// Return user-scoped configuration file path.
///
/// The resolved location when `user-config-location` moves the user file
/// (config-core's resolver), otherwise `$AH_HOME/config.toml` or the
/// per-platform default.
pub fn user_config_path() -> PathBuf {
    // This is the `$AH_HOME` → `<effective config dir>/agent-harbor` rule, and
    // [`crate::user_home::ah_base_config_dir`] is its single definition. This
    // function used to be a sixth open-coded copy, and it carried both defects
    // that copy came with:
    //
    // * `std::env::var("AH_HOME")` accepts an EMPTY value, which rooted the
    //   config at the process cwd instead of a home;
    // * the `dirs::config_dir()` fallback went through `dirs::home_dir()`, which
    //   on Windows is `SHGetKnownFolderPath(FOLDERID_Profile)` and ignores
    //   `HOME`/`USERPROFILE` — so an isolated caller wrote `config.toml` into the
    //   developer's real profile. `config_dir()` returns `None` exactly when the
    //   home IS isolated (a fresh temp home has no `AppData\Roaming`), so that
    //   fallback was not a rare path, it was the isolated path.
    //
    // A `None` here means the process has no resolvable home at all. The
    // signature cannot report that, so keep the historical relative last resort
    // rather than inventing an absolute one — but it is now reachable only in
    // that genuinely broken case, not on every isolated run.
    //
    // Self-Hosted-Fleet M8: when `user-config-location` (the system key or
    // `AH_USER_CONFIG_LOCATION`) moves the user file, onboarding writes where
    // the loader reads — the resolved location — like every other user-scope
    // writer (specs/Configuration.md, "Choosing the user configuration
    // location"). `AH_HOME` and the platform default keep the rule above.
    let (resolved, reason) = config_core::paths::resolve_user_config_path_with_reason(
        &config_core::paths::system_config_path(),
    );
    if reason.is_location_switch() {
        return resolved;
    }
    crate::user_home::ah_base_config_dir()
        .unwrap_or_else(|| PathBuf::from(".").join("agent-harbor"))
        .join("config.toml")
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

/// Errors that can occur while persisting onboard configuration.
#[derive(Debug, thiserror::Error)]
pub enum OnboardConfigError {
    #[error("I/O error at {path}: {source}")]
    Io { path: PathBuf, source: io::Error },

    #[error("Failed to parse existing TOML config at {path}: {source}")]
    TomlParse {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },

    #[error("Failed to serialize TOML: {source}")]
    TomlSerialize { source: Box<toml::ser::Error> },

    #[error("Invalid config structure: {detail}")]
    InvalidStructure { detail: String },

    /// The configuration could not be resolved to check the write against
    /// its pins. Nothing was written.
    #[error("could not read the configuration's pins: {detail}")]
    Pins { detail: String },
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    #[serial_test::serial(env)]
    fn test_persist_creates_new_config() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        let selections = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["codex".to_string(), "claude-code".to_string()],
        };

        persist_selections(&selections).expect("persist should succeed");

        let config_path = user_config_path();
        assert!(config_path.exists(), "config file should be created");

        let content = std::fs::read_to_string(&config_path).unwrap();
        assert!(content.contains("[general]"));
        assert!(content.contains("multiplexer = \"tmux\""));
        assert!(content.contains("\"codex\""));
        assert!(content.contains("\"claude-code\""));

        std::env::remove_var("AH_HOME");
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_persist_preserves_existing_keys() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        let config_path = user_config_path();
        std::fs::write(
            &config_path,
            "ui = \"tui\"\n\n[general]\ntheme = \"dark\"\n",
        )
        .unwrap();

        let selections = UserSelections {
            multiplexer: "zellij".to_string(),
            agents: vec!["gemini".to_string()],
        };

        persist_selections(&selections).expect("persist should succeed");

        let content = std::fs::read_to_string(&config_path).unwrap();
        assert!(
            content.contains("ui = \"tui\""),
            "existing top-level key should be preserved"
        );
        assert!(
            content.contains("theme = \"dark\""),
            "existing [general] key should be preserved"
        );
        assert!(content.contains("multiplexer = \"zellij\""));
        assert!(content.contains("\"gemini\""));

        std::env::remove_var("AH_HOME");
    }

    /// Self-Hosted-Fleet M9: persisting the selections is a patch committed
    /// through the compare-and-swap writer. Comments and unrelated keys survive
    /// (also inside `[general]`), the header is not added to an existing file,
    /// and an edit an editor makes inside the race window is kept.
    #[test]
    #[serial_test::serial(env)]
    fn test_persist_keeps_comments_and_a_concurrent_edit() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());
        let config_path = user_config_path();
        std::fs::write(
            &config_path,
            "# my settings\nui = \"tui\" # keep\n\n[general]\n# dark is easier\ntheme = \"dark\"\n",
        )
        .unwrap();

        let selections = UserSelections {
            multiplexer: "zellij".to_string(),
            agents: vec!["gemini".to_string()],
        };
        config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || persist_selections(&selections),
        )
        .expect("persist");

        let content = std::fs::read_to_string(&config_path).unwrap();
        for kept in [
            "# my settings",
            "ui = \"tui\" # keep",
            "# dark is easier",
            "theme = \"dark\"",
            "# from an editor",
            "theirs = true",
        ] {
            assert!(content.contains(kept), "lost `{kept}`:\n{content}");
        }
        assert!(!content.contains("Updated by `ah onboard`"), "{content}");
        let parsed: toml::Value = content.parse().unwrap();
        assert_eq!(parsed["general"]["multiplexer"].as_str(), Some("zellij"));
        std::env::remove_var("AH_HOME");
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_read_existing_selections() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        let config_path = user_config_path();
        std::fs::write(
            &config_path,
            "[general]\nmultiplexer = \"zellij\"\nagents = [\"codex\", \"gemini\"]\n",
        )
        .unwrap();

        let (mux, agents) = read_existing_selections();
        assert_eq!(mux.as_deref(), Some("zellij"));
        assert_eq!(agents, vec!["codex", "gemini"]);

        std::env::remove_var("AH_HOME");
    }

    #[test]
    #[serial_test::serial(env)]
    fn test_read_existing_selections_no_config() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());

        // No config file exists
        let (mux, agents) = read_existing_selections();
        assert!(mux.is_none());
        assert!(agents.is_empty());

        std::env::remove_var("AH_HOME");
    }

    /// Regression: an EMPTY `$AH_HOME` is not a home.
    ///
    /// The old body was `std::env::var("AH_HOME")` → `PathBuf::from(ah_home)`,
    /// and `PathBuf::from("").join("config.toml")` is the *relative* path
    /// `config.toml`. Every read and every atomic write of the user config
    /// therefore targeted the process cwd — for the CLI, whatever repository the
    /// user happened to be standing in. `ah_base_config_dir` treats an empty
    /// value as unset, which is the rule this function now shares with the
    /// credential vault and the Extras store instead of re-deriving it.
    #[test]
    #[serial_test::serial(env)]
    fn user_config_path_rejects_an_empty_ah_home() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = TempDir::new().unwrap();
        std::env::set_var("HOME", isolated.path());
        std::env::set_var("USERPROFILE", isolated.path());
        std::env::set_var("AH_HOME", "");

        let path = user_config_path();

        assert!(
            path.is_absolute(),
            "an empty $AH_HOME must not produce a cwd-relative config path, got {}",
            path.display()
        );
        assert!(
            path.ends_with("config.toml"),
            "the file name must survive the fallthrough, got {}",
            path.display()
        );

        std::env::remove_var("AH_HOME");
    }

    /// Regression: with no `$AH_HOME`, the config must land inside the home this
    /// process was told to use.
    ///
    /// This is the Windows half of the defect and it is invisible on Linux.
    /// `dirs::config_dir()` returns `None` when `AppData\Roaming` does not exist
    /// beneath the resolved profile — which is exactly what a freshly created
    /// isolated home looks like — and the old fallback then went through
    /// `dirs::home_dir()`, i.e. `SHGetKnownFolderPath(FOLDERID_Profile)`, which
    /// ignores `HOME`/`USERPROFILE` entirely. So on Windows the fallback fired
    /// precisely when isolation was in effect and wrote `config.toml` into the
    /// developer's real profile. On Linux `config_dir()` already composed on
    /// `$HOME`, so the old code passed there.
    #[test]
    #[serial_test::serial(env)]
    fn user_config_path_stays_inside_an_isolated_home() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = TempDir::new().unwrap();
        std::env::remove_var("AH_HOME");
        std::env::remove_var("XDG_CONFIG_HOME");
        std::env::set_var("HOME", isolated.path());
        std::env::set_var("USERPROFILE", isolated.path());
        std::env::set_var(crate::user_home::AH_TEST_HOME_ENV, isolated.path());

        let path = user_config_path();

        assert!(
            path.starts_with(isolated.path()),
            "the user config resolved to {} — outside the isolated home {}",
            path.display(),
            isolated.path().display()
        );
        assert!(
            path.ends_with(PathBuf::from("agent-harbor").join("config.toml")),
            "the config must keep its agent-harbor/config.toml tail, got {}",
            path.display()
        );

        std::env::remove_var(crate::user_home::AH_TEST_HOME_ENV);
    }

    /// Onboarding writes through a dotfiles-managed symlink instead of
    /// replacing it with a regular file.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_persist_writes_through_a_symlinked_config() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("dotfiles-config.toml");
        std::fs::write(&source, "ui = \"tui\"\n").unwrap();
        let ah_home = dir.path().join("ah-home");
        std::fs::create_dir_all(&ah_home).unwrap();
        std::os::unix::fs::symlink(&source, ah_home.join("config.toml")).unwrap();
        std::env::set_var("AH_HOME", &ah_home);

        let selections = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["codex".to_string()],
        };
        persist_selections(&selections).expect("persist should succeed");

        let link = user_config_path();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        let content = std::fs::read_to_string(&source).unwrap();
        assert!(content.contains("ui = \"tui\""));
        assert!(content.contains("multiplexer = \"tmux\""));

        std::env::remove_var("AH_HOME");
    }

    /// Self-Hosted-Fleet M8 regression: onboarding writes the RESOLVED user
    /// file when `user-config-location` moves it (here through
    /// `AH_USER_CONFIG_LOCATION`), not the per-platform default the loader no
    /// longer reads. Before the fix, the wizard's selections landed in
    /// `<config dir>/agent-harbor/config.toml` while every other onboarding
    /// key (and the loader) used the resolved file.
    #[test]
    #[serial_test::serial(env)]
    fn user_config_path_follows_user_config_location() {
        let _env = crate::test_env::EnvRestore::home();
        let isolated = TempDir::new().unwrap();
        let resolved = isolated.path().join("dotfiles").join("ah").join("config.toml");
        std::env::remove_var("AH_HOME");
        std::env::set_var("HOME", isolated.path());
        std::env::set_var("USERPROFILE", isolated.path());
        std::env::set_var("XDG_CONFIG_HOME", isolated.path().join("xdg"));
        std::env::set_var("AH_USER_CONFIG_LOCATION", &resolved);

        assert_eq!(user_config_path(), resolved);

        let selections = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["codex".to_string()],
        };
        persist_selections(&selections).expect("persist should succeed");
        let content = std::fs::read_to_string(&resolved)
            .expect("onboarding must create the resolved user config");
        assert!(content.contains("multiplexer = \"tmux\""), "{content}");
        assert!(
            !isolated.path().join("xdg").join("agent-harbor").join("config.toml").exists(),
            "the per-platform default must not be written"
        );

        std::env::remove_var("AH_USER_CONFIG_LOCATION");
        std::env::remove_var("XDG_CONFIG_HOME");
    }

    /// The pins of a system file holding `system` (and no other layer).
    fn system_pins(dir: &Path, system: &str) -> Provenance {
        let paths = config_core::paths::Paths {
            system: dir.join("system.toml"),
            user: dir.join("absent-user.toml"),
            repo: None,
            repo_user: None,
            cli_config: None,
        };
        std::fs::write(&paths.system, system).unwrap();
        config_core::load_all(&paths, None).expect("resolve").provenance
    }

    /// THE DEFECT: onboarding wrote `[general] multiplexer`/`agents` with no pin
    /// check, so a system-pinned multiplexer was silently discarded by the merge
    /// after `ah onboard` reported it saved. A pinned key is not written and is
    /// reported (scope and pinned path); an unpinned one still is.
    #[test]
    #[serial_test::parallel(env)]
    fn a_pinned_selection_is_not_written_and_is_reported() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general]\nmultiplexer = \"screen\"\n").unwrap();
        let pins = system_pins(
            dir.path(),
            "enforced = [\"multiplexer\"]\nmultiplexer = \"tmux\"\n",
        );
        let selections = UserSelections {
            multiplexer: "zellij".to_string(),
            agents: vec!["codex".to_string()],
        };

        let persisted = persist_selections_at(&path, &selections, &pins, false).expect("persist");

        assert_eq!(persisted.written, vec!["agents"]);
        assert_eq!(persisted.enforced.len(), 1);
        assert_eq!(
            persisted.enforced[0].to_string(),
            "Cannot save 'multiplexer' in user scope: it is enforced by the system scope's pin \
             on 'multiplexer', which a user value cannot override"
        );
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            !content.contains("zellij"),
            "the pinned key was written:\n{content}"
        );
        assert!(content.contains("multiplexer = \"screen\""), "{content}");
        assert!(
            content.contains("\"codex\""),
            "the unpinned key was not written:\n{content}"
        );
    }

    /// A pin on a table covering both keys, or on each key: nothing is written
    /// and the file is not touched.
    #[test]
    #[serial_test::parallel(env)]
    fn when_every_selection_is_pinned_the_file_is_not_written() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        let pins = system_pins(dir.path(), "enforced = [\"multiplexer\", \"agents\"]\n");
        let selections = UserSelections {
            multiplexer: "zellij".to_string(),
            agents: vec!["codex".to_string()],
        };

        let persisted = persist_selections_at(&path, &selections, &pins, false).expect("persist");

        assert!(persisted.written.is_empty());
        let mut keys: Vec<&str> = persisted.enforced.iter().map(|e| e.key.as_str()).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["agents", "multiplexer"]);
        assert!(
            !path.exists(),
            "the user file was created although nothing was saved"
        );
    }

    /// With no pin, both selections are written, as before.
    #[test]
    #[serial_test::parallel(env)]
    fn with_no_pin_both_selections_are_written() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        let pins = system_pins(dir.path(), "");
        let selections = UserSelections {
            multiplexer: "zellij".to_string(),
            agents: vec!["codex".to_string()],
        };

        let persisted = persist_selections_at(&path, &selections, &pins, false).expect("persist");

        assert_eq!(persisted.written, SELECTION_KEYS.to_vec());
        assert!(persisted.enforced.is_empty());
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("multiplexer = \"zellij\""), "{content}");
        assert!(content.contains("\"codex\""), "{content}");
    }

    /// The completion record is written by the wizard's final save, together
    /// with the selections, and by `mark_onboarding_completed` on its own. A
    /// save made mid-wizard does not complete the run.
    #[test]
    #[serial_test::serial(env)]
    fn test_persist_selections_writes_onboarding_completed_metadata() {
        let _env = crate::test_env::EnvRestore::home();
        let dir = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", dir.path());
        assert!(
            !is_onboarding_completed(),
            "a fresh install is not onboarded"
        );

        let selections = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["codex".to_string()],
        };
        let pins = system_pins(dir.path(), "");
        persist_selections_at(&user_config_path(), &selections, &pins, false).expect("persist");
        assert!(
            !is_onboarding_completed(),
            "a save made mid-wizard must not complete onboarding"
        );
        let content = std::fs::read_to_string(user_config_path()).unwrap();
        assert!(
            content.contains("completed = false"),
            "the agents of an unfinished run must not read as a finished one: {content}"
        );

        persist_selections(&selections).expect("persist should succeed");
        let content = std::fs::read_to_string(user_config_path()).unwrap();
        let table: toml::Table = content.parse().unwrap();
        let onboarding = table["onboarding"].as_table().expect("[onboarding] table");
        assert_eq!(onboarding["completed"].as_bool(), Some(true), "{content}");
        assert_eq!(onboarding["version"].as_str(), Some(ONBOARDING_VERSION));
        let completed_at = onboarding["completed_at"].as_str().expect("completed_at string");
        chrono::DateTime::parse_from_rfc3339(completed_at).expect("RFC 3339 timestamp");
        assert_eq!(table["general"]["multiplexer"].as_str(), Some("tmux"));
        assert!(is_onboarding_completed());

        // A later save made mid-wizard (a settings change through select-tools)
        // leaves the completed record as it is.
        let changed = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["gemini".to_string()],
        };
        persist_selections_at(&user_config_path(), &changed, &pins, false).expect("persist");
        assert!(
            is_onboarding_completed(),
            "a later save must not reopen the wizard"
        );
        let content = std::fs::read_to_string(user_config_path()).unwrap();
        assert!(content.contains("completed = true"), "{content}");

        // On its own, in a fresh home, the record is written and the time it
        // wrote is the one returned.
        let other = TempDir::new().unwrap();
        std::env::set_var("AH_HOME", other.path());
        let marked = mark_onboarding_completed().expect("mark");
        let content = std::fs::read_to_string(user_config_path()).unwrap();
        assert!(
            content.contains(&format!("completed_at = \"{marked}\"")),
            "{content}"
        );
        assert!(content.contains("completed = true"), "{content}");
        assert!(is_onboarding_completed());

        std::env::remove_var("AH_HOME");
    }

    /// The completion rule: an explicit `completed` decides by itself, and a
    /// config with agents from before the record existed counts as onboarded.
    #[test]
    fn test_is_onboarding_completed_honours_explicit_flag_and_legacy_agents() {
        let parse = |text: &str| text.parse::<toml::Table>().unwrap();
        assert!(!onboarding_completed_in(&parse("")), "a fresh install");
        assert!(
            onboarding_completed_in(&parse("[general]\nagents = [\"codex\"]\n")),
            "a config from before the record keeps its onboarding"
        );
        assert!(
            !onboarding_completed_in(&parse("[general]\nagents = []\n")),
            "an empty agent list is not a selection"
        );
        assert!(onboarding_completed_in(&parse(
            "[onboarding]\ncompleted = true\n"
        )));
        assert!(
            !onboarding_completed_in(&parse(
                "[general]\nagents = [\"codex\"]\n[onboarding]\ncompleted = false\n"
            )),
            "an explicit false wins over legacy agents"
        );
        assert!(
            !onboarding_completed_in(&parse("[onboarding]\ncompleted = \"true\"\n")),
            "only a boolean completes"
        );
    }

    /// The select-tools rule on a config an earlier onboarding wrote before
    /// the completion record existed: the legacy rule already counts it as
    /// onboarded, so a mid-wizard save adds no record and the user is not
    /// sent back into the wizard. The file on disk is the evidence.
    #[test]
    #[serial_test::parallel(env)]
    fn a_mid_wizard_save_on_a_legacy_onboarded_config_writes_no_record() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general]\nagents = [\"codex\"]\n").unwrap();
        let pins = system_pins(dir.path(), "");
        let selections = UserSelections {
            multiplexer: "tmux".to_string(),
            agents: vec!["gemini".to_string()],
        };

        persist_selections_at(&path, &selections, &pins, false).expect("persist");

        let content = std::fs::read_to_string(&path).unwrap();
        let table: toml::Table = content.parse().unwrap();
        assert!(
            table.get("onboarding").is_none(),
            "a legacy onboarded config must not gain a record:\n{content}"
        );
        assert!(content.contains("\"gemini\""), "{content}");
        assert!(
            onboarding_completed_in(&table),
            "the save must leave the config onboarded:\n{content}"
        );
    }
}
