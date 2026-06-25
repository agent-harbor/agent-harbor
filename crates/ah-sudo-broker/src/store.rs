// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Decision persistence for dynamic sudo approvals (M2).
//!
//! Two stores layer on top of the static allowlist, consulted *before* the
//! decider is asked so a persisted approval/denial short-circuits the prompt:
//!
//! - [`SessionStore`] — in-memory, keyed by canonical command. Holds
//!   `AllowPersist{Session}` (auto-approve) and `DenyPersist{Session}`
//!   (auto-deny) for the rest of the broker's lifetime.
//! - [`UserStore`] — JSON-persisted at `~/.config/agent-harbor/sudo-allowlist.json`,
//!   keyed by canonical command, holding `AllowPersist{User}` entries that
//!   survive across sessions.
//!
//! ## Why a dedicated file (open question 1)
//!
//! The spec's open question 1 asked whether to reuse the sandbox `PolicyStore`
//! JSON or a dedicated file. The sandbox `PolicyStore` lives in
//! `ah-sandbox-windows`, is keyed by *filesystem path patterns* with
//! directory-prefix matching, and carries the four-layer
//! session/user/project/org map. Sudo approvals are keyed by *canonical command
//! strings* (exact-match, no prefix semantics) and only ever persist at User
//! scope here. Reusing the path-oriented store would force a semantic mismatch
//! (commands shoehorned into a path map) and a dependency on a Windows sandbox
//! crate. We therefore use a dedicated, command-keyed
//! `~/.config/agent-harbor/sudo-allowlist.json`, which keeps the same simple
//! JSON-object shape (`{command: Decision}`) the sandbox store uses for its
//! per-user layer, so the two remain conceptually aligned without coupling.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::{Decision, PolicyScope};

/// In-memory, session-scoped persisted decisions, keyed by canonical command.
///
/// Records `AllowPersist{Session}` and `DenyPersist{Session}` so an identical
/// later invocation is resolved without re-consulting the decider.
#[derive(Debug, Default)]
pub struct SessionStore {
    entries: Mutex<HashMap<String, Decision>>,
}

impl SessionStore {
    /// An empty session store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a session-scoped decision for `command`.
    pub fn record(&self, command: &str, decision: Decision) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(command.to_string(), decision);
    }

    /// Look up a session-scoped decision for `command`, if any.
    pub fn lookup(&self, command: &str) -> Option<Decision> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).get(command).cloned()
    }
}

/// User-scoped persisted allowlist, keyed by canonical command, backed by a JSON
/// file. Reads are cached in memory; writes update both the cache and the file.
#[derive(Debug)]
pub struct UserStore {
    path: PathBuf,
    entries: Mutex<HashMap<String, Decision>>,
}

impl UserStore {
    /// Open (or lazily create) the user store at the default location:
    /// `~/.config/agent-harbor/sudo-allowlist.json` (honoring `XDG_CONFIG_HOME`).
    /// Loads any existing entries; a missing file is an empty store.
    pub fn open_default() -> std::io::Result<Self> {
        Self::open(default_user_store_path()?)
    }

    /// Open the user store at an explicit `path` (used by tests).
    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        let entries = match std::fs::read_to_string(&path) {
            Ok(content) if !content.trim().is_empty() => serde_json::from_str(&content)
                .map_err(|e| std::io::Error::other(format!("invalid sudo-allowlist.json: {e}")))?,
            Ok(_) => HashMap::new(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => return Err(e),
        };
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    /// Look up a user-scoped decision for `command`, if any.
    pub fn lookup(&self, command: &str) -> Option<Decision> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).get(command).cloned()
    }

    /// Persist an `AllowPersist{User}` decision for `command` to disk. Other
    /// scopes are ignored (this store only holds user-scoped entries).
    pub fn record(&self, command: &str, decision: Decision) -> std::io::Result<()> {
        if !matches!(
            decision,
            Decision::AllowPersist {
                scope: PolicyScope::User
            } | Decision::DenyPersist {
                scope: PolicyScope::User
            }
        ) {
            return Ok(());
        }
        let snapshot = {
            let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            guard.insert(command.to_string(), decision);
            guard.clone()
        };
        self.flush(&snapshot)
    }

    /// The on-disk path backing this store.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn flush(&self, entries: &HashMap<String, Decision>) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(entries)
            .map_err(|e| std::io::Error::other(format!("serialize sudo-allowlist: {e}")))?;
        // Write atomically: write to a temp sibling then rename.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// Resolve the default user-store path: `$XDG_CONFIG_HOME/agent-harbor/...` or
/// `~/.config/agent-harbor/sudo-allowlist.json`.
pub fn default_user_store_path() -> std::io::Result<PathBuf> {
    let base = if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        let p = PathBuf::from(xdg);
        if p.is_absolute() {
            p
        } else {
            config_home_fallback()?
        }
    } else {
        config_home_fallback()?
    };
    Ok(base.join("agent-harbor").join("sudo-allowlist.json"))
}

fn config_home_fallback() -> std::io::Result<PathBuf> {
    dirs::config_dir().ok_or_else(|| std::io::Error::other("could not resolve user config dir"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_store_records_and_looks_up() {
        let store = SessionStore::new();
        assert!(store.lookup("apt-get update").is_none());
        store.record(
            "apt-get update",
            Decision::AllowPersist {
                scope: PolicyScope::Session,
            },
        );
        assert_eq!(
            store.lookup("apt-get update"),
            Some(Decision::AllowPersist {
                scope: PolicyScope::Session
            })
        );
        // Distinct command is unaffected.
        assert!(store.lookup("apt-get upgrade").is_none());
    }

    #[test]
    fn session_store_records_deny() {
        let store = SessionStore::new();
        store.record(
            "rm -rf /tmp/x",
            Decision::DenyPersist {
                scope: PolicyScope::Session,
            },
        );
        assert_eq!(
            store.lookup("rm -rf /tmp/x"),
            Some(Decision::DenyPersist {
                scope: PolicyScope::Session
            })
        );
    }

    #[test]
    fn user_store_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-harbor").join("sudo-allowlist.json");

        let store = UserStore::open(path.clone()).unwrap();
        store
            .record(
                "systemctl restart docker",
                Decision::AllowPersist {
                    scope: PolicyScope::User,
                },
            )
            .unwrap();
        assert!(path.exists(), "record must write the JSON file");

        // Reopen and confirm the entry survived.
        let reopened = UserStore::open(path).unwrap();
        assert_eq!(
            reopened.lookup("systemctl restart docker"),
            Some(Decision::AllowPersist {
                scope: PolicyScope::User
            })
        );
    }

    #[test]
    fn user_store_ignores_non_user_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sudo-allowlist.json");
        let store = UserStore::open(path.clone()).unwrap();
        // Session-scoped allow must NOT be written to the user file.
        store
            .record(
                "echo hi",
                Decision::AllowPersist {
                    scope: PolicyScope::Session,
                },
            )
            .unwrap();
        assert!(store.lookup("echo hi").is_none());
        // A bare Allow is likewise ignored.
        store.record("echo hi", Decision::Allow).unwrap();
        assert!(store.lookup("echo hi").is_none());
    }

    #[test]
    fn user_store_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.json");
        let store = UserStore::open(path).unwrap();
        assert!(store.lookup("anything").is_none());
    }
}
