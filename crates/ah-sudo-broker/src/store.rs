// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Decision persistence for dynamic sudo approvals (M2).
//!
//! Two stores layer on top of the static allowlist, consulted *before* the
//! decider is asked so a persisted approval/denial short-circuits the prompt:
//!
//! - [`SessionStore`] — in-memory, keyed by [`ApprovalKey`]. Holds
//!   `AllowPersist{Session}` (auto-approve) and `DenyPersist{Session}`
//!   (auto-deny) for the rest of the broker's lifetime.
//! - [`UserStore`] — JSON-persisted at `~/.config/agent-harbor/sudo-allowlist.json`,
//!   keyed by [`ApprovalKey`], holding `AllowPersist{User}` and
//!   `DenyPersist{User}` entries that survive across sessions.
//!
//! ## The key: run-as identity and canonical command
//!
//! Every persisted decision is keyed by the pair (run-as identity, canonical
//! command), never by the command alone. The spec persists a decision for
//! *identical invocations* (`specs/Sandboxing/Sudo-Broker.md`, § Decision
//! values), and the identity a command runs as is part of the invocation
//! ([`SudoInvocation::run_as`]): approving `sudo -u nobody cat /etc/shadow`
//! must not auto-approve `sudo cat /etc/shadow`, which runs the same command
//! as root. Because the user store spans sessions, a command-only key there
//! would carry such an approval into every later session as well.
//!
//! The key compares identities exactly, as the parser produced them, so two
//! spellings of one identity (`sudo cmd` is [`RunAsIdentity::Root`],
//! `sudo -u root cmd` is `RunAsIdentity::User("root")`) are distinct keys. An
//! alias can therefore only cost an extra prompt; it can never let a decision
//! answer for an identity the human did not see in the prompt.
//!
//! ## On-disk format, and the migration from command-only keys
//!
//! The user-store file is a versioned object; the current version is 2:
//!
//! ```json
//! {
//!   "version": 2,
//!   "entries": [
//!     {
//!       "run_as": { "User": "postgres" },
//!       "command": "/usr/bin/psql -c 'select 1'",
//!       "decision": { "AllowPersist": { "scope": "User" } }
//!     }
//!   ]
//! }
//! ```
//!
//! `run_as` is `"Root"` or `{"User": "<name>"}`, and `decision` is a
//! [`Decision`], both in their serde form.
//!
//! Version 1 had no version field: it was a flat `{command: decision}` object,
//! keyed by the command alone. Its entries do not record which identity the
//! human approved, so they cannot be keyed correctly: [`UserStore::open`]
//! drops every one of them (it never maps one to root, nor to any other
//! identity) and rewrites the file at version 2. A decision made before the
//! change is asked for again. A file this code does not recognize (an unknown
//! version, or a shape that is neither format) is refused and left untouched;
//! a caller that then runs without a user store only ever prompts more.
//!
//! ## Why a dedicated file (open question 1)
//!
//! The spec's open question 1 asked whether to reuse the sandbox `PolicyStore`
//! JSON or a dedicated file. The sandbox `PolicyStore` lives in
//! `ah-sandbox-windows`, is keyed by *filesystem path patterns* with
//! directory-prefix matching, and carries the four-layer
//! session/user/project/org map. Sudo approvals are keyed by *run-as identity
//! and canonical command string* (exact-match, no prefix semantics) and only
//! ever persist at User scope here. Reusing the path-oriented store would force
//! a semantic mismatch (commands shoehorned into a path map) and a dependency
//! on a Windows sandbox crate. We therefore use a dedicated
//! `~/.config/agent-harbor/sudo-allowlist.json` holding a plain JSON list of
//! persisted decisions, which keeps it as simple to read and edit as the
//! sandbox store's per-user layer without coupling the two.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::{Decision, PolicyScope, RunAsIdentity, SudoInvocation};

/// What a persisted decision is keyed by: the identity a command runs as and
/// the canonical command string.
///
/// A decision persists for *identical invocations*, and the run-as identity is
/// part of the invocation: an approval of `sudo -u nobody cat /etc/shadow` must
/// never answer for `sudo cat /etc/shadow`, which runs the same command as
/// root. Identities compare exactly as the parser produced them, so `sudo cmd`
/// ([`RunAsIdentity::Root`]) and `sudo -u root cmd`
/// (`RunAsIdentity::User("root")`) are distinct keys: an alias costs an extra
/// prompt, never a decision for an identity the human was not shown.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApprovalKey {
    run_as: RunAsIdentity,
    command: String,
}

impl ApprovalKey {
    /// The key for running `command`, a canonical command string (see
    /// [`SudoInvocation::canonical_command`]), as `run_as`.
    pub fn new(run_as: RunAsIdentity, command: impl Into<String>) -> Self {
        Self {
            run_as,
            command: command.into(),
        }
    }

    /// The key a decision about `inv` is persisted and looked up under: its
    /// run-as identity and its canonical command.
    pub fn for_invocation(inv: &SudoInvocation) -> Self {
        Self::new(inv.run_as.clone(), inv.canonical_command())
    }

    /// The identity the command runs as.
    pub fn run_as(&self) -> &RunAsIdentity {
        &self.run_as
    }

    /// The canonical command string.
    pub fn command(&self) -> &str {
        &self.command
    }
}

/// In-memory, session-scoped persisted decisions, keyed by [`ApprovalKey`].
///
/// Records `AllowPersist{Session}` and `DenyPersist{Session}` so an identical
/// later invocation (same run-as identity, same canonical command) is resolved
/// without re-consulting the decider.
#[derive(Debug, Default)]
pub struct SessionStore {
    entries: Mutex<BTreeMap<ApprovalKey, Decision>>,
}

impl SessionStore {
    /// An empty session store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a session-scoped decision under `key`.
    pub fn record(&self, key: &ApprovalKey, decision: Decision) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.clone(), decision);
    }

    /// Look up the session-scoped decision recorded under `key`, if any.
    pub fn lookup(&self, key: &ApprovalKey) -> Option<Decision> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned()
    }
}

/// User-scoped persisted decisions, keyed by [`ApprovalKey`], backed by a
/// versioned JSON file. Reads are cached in memory; writes update both the
/// cache and the file. [`UserStore::open`] describes what happens to a file
/// written before decisions were keyed by run-as identity.
#[derive(Debug)]
pub struct UserStore {
    path: PathBuf,
    entries: Mutex<BTreeMap<ApprovalKey, Decision>>,
}

impl UserStore {
    /// Open (or lazily create) the user store at the default location:
    /// `~/.config/agent-harbor/sudo-allowlist.json` (honoring `XDG_CONFIG_HOME`).
    /// Loads any existing entries; a missing file is an empty store.
    pub fn open_default() -> std::io::Result<Self> {
        Self::open(default_user_store_path()?)
    }

    /// Open the user store at an explicit `path` (used by tests).
    ///
    /// A missing or empty file is an empty store. A version-1 file, keyed by
    /// command alone, loads as an empty store: its entries are dropped, never
    /// re-keyed, and the file is rewritten at the current version. Fails —
    /// leaving the file untouched — on a file it does not recognize, and fails
    /// when a version-1 file cannot be rewritten.
    pub fn open(path: PathBuf) -> std::io::Result<Self> {
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let entries = if content.trim().is_empty() {
            BTreeMap::new()
        } else {
            match parse_user_store(&content)? {
                StoredEntries::Current(entries) => entries,
                StoredEntries::CommandKeyed => {
                    // Rewrite now, not at the next `record`, so the dropped
                    // command-only approvals stop existing on disk.
                    let entries = BTreeMap::new();
                    write_user_store(&path, &entries).map_err(|e| {
                        std::io::Error::new(
                            e.kind(),
                            format!("could not rewrite command-keyed sudo-allowlist.json: {e}"),
                        )
                    })?;
                    entries
                }
            }
        };
        Ok(Self {
            path,
            entries: Mutex::new(entries),
        })
    }

    /// Look up the user-scoped decision recorded under `key`, if any.
    pub fn lookup(&self, key: &ApprovalKey) -> Option<Decision> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).get(key).cloned()
    }

    /// Persist an `AllowPersist{User}` or `DenyPersist{User}` decision under
    /// `key` to disk. Other decisions are ignored (this store only holds
    /// user-scoped entries).
    pub fn record(&self, key: &ApprovalKey, decision: Decision) -> std::io::Result<()> {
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
            guard.insert(key.clone(), decision);
            guard.clone()
        };
        write_user_store(&self.path, &snapshot)
    }

    /// The on-disk path backing this store.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// The user-store file format version [`UserStore`] writes. Version 1 was the
/// unversioned, command-keyed `{command: decision}` object.
const USER_STORE_FORMAT_VERSION: u64 = 2;

/// The user-store file, current version.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserStoreFile {
    version: u64,
    entries: Vec<UserStoreEntry>,
}

/// One persisted decision in the user-store file.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserStoreEntry {
    run_as: RunAsIdentity,
    command: String,
    decision: Decision,
}

/// What a non-empty user-store file holds.
#[derive(Debug)]
enum StoredEntries {
    /// A current-version file's decisions.
    Current(BTreeMap<ApprovalKey, Decision>),
    /// A version-1 file: its entries are keyed by command alone, so none of
    /// them is kept.
    CommandKeyed,
}

/// Classify and parse user-store file `content`. A file is the current version
/// when its top-level `version` is a number (a version-1 file maps commands to
/// decisions, and no decision is a number), and version 1 when it has no
/// numeric `version` and parses as a `{command: decision}` map. Anything else
/// is an error.
fn parse_user_store(content: &str) -> std::io::Result<StoredEntries> {
    fn invalid(detail: impl std::fmt::Display) -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid sudo-allowlist.json: {detail}"),
        )
    }

    let value: serde_json::Value = serde_json::from_str(content).map_err(invalid)?;
    match value.get("version") {
        Some(serde_json::Value::Number(version)) => {
            if version.as_u64() != Some(USER_STORE_FORMAT_VERSION) {
                return Err(invalid(format!("unsupported format version {version}")));
            }
            let file: UserStoreFile = serde_json::from_value(value).map_err(invalid)?;
            Ok(StoredEntries::Current(
                file.entries
                    .into_iter()
                    .map(|entry| {
                        (
                            ApprovalKey::new(entry.run_as, entry.command),
                            entry.decision,
                        )
                    })
                    .collect(),
            ))
        }
        _ => {
            // Parse it, rather than trust the missing field, so a file that is
            // neither format is refused instead of being wiped as version 1.
            serde_json::from_value::<HashMap<String, Decision>>(value).map_err(invalid)?;
            Ok(StoredEntries::CommandKeyed)
        }
    }
}

/// Write `entries` to the user-store file at `path`, at the current version.
fn write_user_store(path: &Path, entries: &BTreeMap<ApprovalKey, Decision>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file = UserStoreFile {
        version: USER_STORE_FORMAT_VERSION,
        entries: entries
            .iter()
            .map(|(key, decision)| UserStoreEntry {
                run_as: key.run_as.clone(),
                command: key.command.clone(),
                decision: decision.clone(),
            })
            .collect(),
    };
    let json = serde_json::to_string_pretty(&file)
        .map_err(|e| std::io::Error::other(format!("serialize sudo-allowlist: {e}")))?;
    // Write atomically: write to a temp sibling then rename.
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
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

    /// The key for `command` run as root.
    fn as_root(command: &str) -> ApprovalKey {
        ApprovalKey::new(RunAsIdentity::Root, command)
    }

    /// The key for `command` run as the named user.
    fn as_user(name: &str, command: &str) -> ApprovalKey {
        ApprovalKey::new(RunAsIdentity::User(name.to_string()), command)
    }

    const ALLOW_SESSION: Decision = Decision::AllowPersist {
        scope: PolicyScope::Session,
    };
    const ALLOW_USER: Decision = Decision::AllowPersist {
        scope: PolicyScope::User,
    };
    const DENY_USER: Decision = Decision::DenyPersist {
        scope: PolicyScope::User,
    };

    #[test]
    fn session_store_records_and_looks_up() {
        let store = SessionStore::new();
        assert!(store.lookup(&as_root("apt-get update")).is_none());
        store.record(&as_root("apt-get update"), ALLOW_SESSION);
        assert_eq!(
            store.lookup(&as_root("apt-get update")),
            Some(ALLOW_SESSION)
        );
        // Distinct command is unaffected.
        assert!(store.lookup(&as_root("apt-get upgrade")).is_none());
    }

    #[test]
    fn session_store_records_deny() {
        let store = SessionStore::new();
        let deny = Decision::DenyPersist {
            scope: PolicyScope::Session,
        };
        store.record(&as_root("rm -rf /tmp/x"), deny.clone());
        assert_eq!(store.lookup(&as_root("rm -rf /tmp/x")), Some(deny));
    }

    // A decision recorded for one run-as identity answers for that identity
    // only: never for root, another user, or another spelling of an identity.
    #[test]
    fn session_store_keys_by_run_as_identity() {
        let store = SessionStore::new();
        store.record(
            &as_user("nobody", "/usr/bin/cat /etc/shadow"),
            ALLOW_SESSION,
        );

        assert_eq!(
            store.lookup(&as_user("nobody", "/usr/bin/cat /etc/shadow")),
            Some(ALLOW_SESSION),
            "the same identity and command must hit"
        );
        assert!(
            store.lookup(&as_root("/usr/bin/cat /etc/shadow")).is_none(),
            "an approval as nobody must not answer for root"
        );
        assert!(
            store.lookup(&as_user("postgres", "/usr/bin/cat /etc/shadow")).is_none(),
            "an approval as nobody must not answer for another user"
        );

        // Identities compare exactly: `sudo cmd` and `sudo -u root cmd` are
        // distinct keys, so an alias costs a prompt instead of granting one.
        store.record(&as_root("/usr/bin/id"), ALLOW_SESSION);
        assert!(store.lookup(&as_user("root", "/usr/bin/id")).is_none());
    }

    #[test]
    fn session_store_key_for_invocation_carries_run_as() {
        let inv = SudoInvocation {
            front_end: crate::ElevationKind::Sudo,
            program: PathBuf::from("/usr/bin/cat"),
            argv: vec!["cat".to_string(), "/etc/shadow".to_string()],
            run_as: RunAsIdentity::User("nobody".to_string()),
            cwd: PathBuf::from("/tmp"),
            peer: crate::PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
        };
        let key = ApprovalKey::for_invocation(&inv);
        assert_eq!(key.run_as(), &RunAsIdentity::User("nobody".to_string()));
        assert_eq!(key.command(), inv.canonical_command());

        let store = SessionStore::new();
        store.record(&key, ALLOW_SESSION);
        let as_root_inv = SudoInvocation {
            run_as: RunAsIdentity::Root,
            ..inv
        };
        assert!(
            store.lookup(&ApprovalKey::for_invocation(&as_root_inv)).is_none(),
            "the same invocation as root must not hit"
        );
    }

    #[test]
    fn user_store_persists_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agent-harbor").join("sudo-allowlist.json");

        let store = UserStore::open(path.clone()).unwrap();
        store.record(&as_root("systemctl restart docker"), ALLOW_USER).unwrap();
        assert!(path.exists(), "record must write the JSON file");

        // Reopen and confirm the entry survived.
        let reopened = UserStore::open(path).unwrap();
        assert_eq!(
            reopened.lookup(&as_root("systemctl restart docker")),
            Some(ALLOW_USER)
        );
    }

    // The run-as identity is part of the persisted key: it survives a reopen,
    // and the file states it next to the command.
    #[test]
    fn user_store_keys_by_run_as_identity_across_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sudo-allowlist.json");

        let store = UserStore::open(path.clone()).unwrap();
        store
            .record(&as_user("nobody", "/usr/bin/cat /etc/shadow"), ALLOW_USER)
            .unwrap();
        store.record(&as_root("/usr/bin/rm -rf /"), DENY_USER).unwrap();

        let reopened = UserStore::open(path.clone()).unwrap();
        assert_eq!(
            reopened.lookup(&as_user("nobody", "/usr/bin/cat /etc/shadow")),
            Some(ALLOW_USER)
        );
        assert!(
            reopened.lookup(&as_root("/usr/bin/cat /etc/shadow")).is_none(),
            "an approval as nobody must not answer for root after a reopen"
        );
        assert_eq!(
            reopened.lookup(&as_root("/usr/bin/rm -rf /")),
            Some(DENY_USER)
        );
        assert!(reopened.lookup(&as_user("nobody", "/usr/bin/rm -rf /")).is_none());

        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            on_disk,
            serde_json::json!({
                "version": 2,
                "entries": [
                    {
                        "run_as": "Root",
                        "command": "/usr/bin/rm -rf /",
                        "decision": { "DenyPersist": { "scope": "User" } }
                    },
                    {
                        "run_as": { "User": "nobody" },
                        "command": "/usr/bin/cat /etc/shadow",
                        "decision": { "AllowPersist": { "scope": "User" } }
                    }
                ]
            })
        );
    }

    #[test]
    fn user_store_ignores_non_user_scope() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sudo-allowlist.json");
        let store = UserStore::open(path.clone()).unwrap();
        // Session-scoped allow must NOT be written to the user file.
        store.record(&as_root("echo hi"), ALLOW_SESSION).unwrap();
        assert!(store.lookup(&as_root("echo hi")).is_none());
        // A bare Allow is likewise ignored.
        store.record(&as_root("echo hi"), Decision::Allow).unwrap();
        assert!(store.lookup(&as_root("echo hi")).is_none());
        assert!(!path.exists(), "ignored decisions must not create the file");
    }

    #[test]
    fn user_store_missing_file_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.json");
        let store = UserStore::open(path).unwrap();
        assert!(store.lookup(&as_root("anything")).is_none());
    }

    // A version-1 file (written before approvals carried an identity) maps
    // commands to decisions. Opening it must drop every entry — an approval is
    // never re-keyed to root, nor to any other identity — and rewrite the file
    // at the current version, after which it keeps working normally.
    #[test]
    fn user_store_migration_drops_command_only_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sudo-allowlist.json");
        // The version-1 shape, written literally (as the old `flush` did).
        std::fs::write(
            &path,
            r#"{
  "/usr/bin/cat /etc/shadow": { "AllowPersist": { "scope": "User" } },
  "/usr/bin/rm -rf /": { "DenyPersist": { "scope": "User" } }
}"#,
        )
        .unwrap();

        let store = UserStore::open(path.clone()).expect("a version-1 file must load");
        for command in ["/usr/bin/cat /etc/shadow", "/usr/bin/rm -rf /"] {
            assert!(
                store.lookup(&as_root(command)).is_none(),
                "a command-only entry must never be read as a root decision: {command}"
            );
            assert!(
                store.lookup(&as_user("nobody", command)).is_none(),
                "a command-only entry must not be re-keyed to any identity: {command}"
            );
            assert!(store.lookup(&as_user("root", command)).is_none());
        }

        // The drop is durable: the file now holds the current version, empty.
        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk, serde_json::json!({ "version": 2, "entries": [] }));

        // The migrated store records and reloads keyed decisions as usual.
        store
            .record(&as_user("nobody", "/usr/bin/cat /etc/shadow"), ALLOW_USER)
            .unwrap();
        let reopened = UserStore::open(path).unwrap();
        assert_eq!(
            reopened.lookup(&as_user("nobody", "/usr/bin/cat /etc/shadow")),
            Some(ALLOW_USER)
        );
        assert!(reopened.lookup(&as_root("/usr/bin/cat /etc/shadow")).is_none());
    }

    // An empty version-1 object is still version 1: it is upgraded in place.
    #[test]
    fn user_store_migration_upgrades_empty_command_keyed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sudo-allowlist.json");
        std::fs::write(&path, "{}").unwrap();

        let store = UserStore::open(path.clone()).unwrap();
        assert!(store.lookup(&as_root("anything")).is_none());
        let on_disk: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(on_disk, serde_json::json!({ "version": 2, "entries": [] }));
    }

    // A file that is neither format — a future version, a malformed current
    // file, a non-object — is refused and never rewritten, so nothing this
    // code does not understand is wiped as if it were version 1.
    #[test]
    fn user_store_refuses_unrecognized_file_untouched() {
        let cases = [
            r#"{ "version": 3, "entries": [] }"#,
            r#"{ "version": 2, "entries": [ { "command": "/usr/bin/id", "decision": "Allow" } ] }"#,
            r#"{ "version": 2, "entries": [], "extra": true }"#,
            r#"{ "version": "2", "entries": [] }"#,
            r#"[ "/usr/bin/id" ]"#,
            r#"{ "/usr/bin/id": "Sometimes" }"#,
            "not json",
        ];
        for content in cases {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("sudo-allowlist.json");
            std::fs::write(&path, content).unwrap();

            let Err(err) = UserStore::open(path.clone()) else {
                panic!("an unrecognized file must be refused: {content}");
            };
            assert_eq!(
                err.kind(),
                std::io::ErrorKind::InvalidData,
                "{content}: {err}"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                content,
                "an unrecognized file must be left untouched"
            );
        }
    }
}
