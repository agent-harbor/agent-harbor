// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **session hook snapshot**: the hook entries resolved for one session at
//! launch, after the consent gate, which `ah agent-hook run` reads
//! (`specs/Shared-Agent-Configuration/Hooks.md` § Visibility to the model).
//!
//! The launch writes the snapshot once into the session's own directory
//! (delivery rule 1, `<AH_HOME>/agent-config/sessions/<id>/hooks/session.json`)
//! and every native registration names it together with the SHA-256 of its
//! bytes. The shim refuses a snapshot whose digest differs, so an edit made
//! during the session — by the agent or anything else — cannot change what a
//! registered hook runs: the live configuration is never read again, and the
//! file the registration names is the one the launch wrote or nothing.

use std::path::Path;

use ah_config_types::agent_config::{HookEvent, HookOnFailure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Where the snapshot lives, relative to the session directory.
pub const SESSION_FILE: &str = "hooks/session.json";

/// The variable a launch sets in the agent's environment to the session's
/// id when a registration sits in a location the agent's other sessions
/// also read (a managed home shared by them). The shim skips such a hook
/// when the variable names another session, and runs it when the variable
/// names the snapshot's session or is missing, so an agent that drops it
/// fails closed (`Hooks.md` § Session-private registration).
pub const SESSION_ENV: &str = "AH_AGENT_HOOK_SESSION";

/// The snapshot format this build writes and reads.
pub const FORMAT: u32 = 1;

/// The snapshot of one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHooks {
    /// [`FORMAT`].
    pub format: u32,
    /// The session's id (the name of its session directory).
    pub session: String,
    /// The launched agent, as `--agent` spells it.
    pub agent: String,
    /// Its version as the launch probed it, when known.
    pub agent_version: Option<String>,
    /// The payload dialect (`HookDialect::id`).
    pub dialect: String,
    /// Whether the registration sits where other sessions of the agent can
    /// read it, so the shim checks [`SESSION_ENV`].
    pub shared_location: bool,
    /// The hooks, in registration order.
    pub hooks: Vec<SessionHook>,
}

/// One registered hook.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionHook {
    /// The hook's `id`, the only argument its registration carries.
    pub id: String,
    /// The report key it came from (`agent-config.hooks.<id>`,
    /// `extensions.<extension>.hooks.<id>`).
    pub key: String,
    /// The neutral event.
    pub event: HookEvent,
    /// The neutral matcher, for tool events.
    pub matcher: Option<String>,
    /// The program and its arguments; a command string is already wrapped in
    /// the command execution shell resolved at launch.
    pub argv: Vec<String>,
    /// The effective timeout written into the native entry, in seconds.
    pub timeout_secs: u32,
    /// How long the shim lets the command run, in milliseconds: a little
    /// under [`Self::timeout_secs`], so the shim, not the agent, decides what
    /// a timeout means (`Hooks.md` § Timeouts).
    pub deadline_ms: u64,
    /// What a crash or timeout means on a blocking event.
    pub on_failure: HookOnFailure,
}

/// Why a snapshot could not be used.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// The file could not be read.
    #[error("cannot read the session's hook snapshot {path}: {source}")]
    Read {
        /// The path.
        path: String,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// The bytes are not the ones registered at launch.
    #[error(
        "the session's hook snapshot {path} is not the one registered at launch (digest {actual}, \
         registered {expected})"
    )]
    Digest {
        /// The path.
        path: String,
        /// The registered digest.
        expected: String,
        /// The file's digest.
        actual: String,
    },
    /// The bytes do not parse, or name another format.
    #[error("the session's hook snapshot {path} is malformed: {problem}")]
    Malformed {
        /// The path.
        path: String,
        /// What is wrong.
        problem: String,
    },
}

impl SessionHooks {
    /// The bytes the launch writes.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = serde_json::to_vec_pretty(self).unwrap_or_default();
        bytes.push(b'\n');
        bytes
    }

    /// Read the snapshot at `path`, refusing it unless its bytes have the
    /// `expected` digest ([`digest`]).
    pub fn load(path: &Path, expected: &str) -> Result<Self, SnapshotError> {
        let shown = path.display().to_string();
        let bytes = std::fs::read(path).map_err(|source| SnapshotError::Read {
            path: shown.clone(),
            source,
        })?;
        let actual = digest(&bytes);
        if actual != expected {
            return Err(SnapshotError::Digest {
                path: shown,
                expected: expected.to_string(),
                actual,
            });
        }
        let snapshot: Self =
            serde_json::from_slice(&bytes).map_err(|error| SnapshotError::Malformed {
                path: shown.clone(),
                problem: error.to_string(),
            })?;
        if snapshot.format != FORMAT {
            return Err(SnapshotError::Malformed {
                path: shown,
                problem: format!(
                    "format {} (this Agent Harbor reads {FORMAT})",
                    snapshot.format
                ),
            });
        }
        Ok(snapshot)
    }

    /// The hook named `id`.
    pub fn hook(&self, id: &str) -> Option<&SessionHook> {
        self.hooks.iter().find(|hook| hook.id == id)
    }
}

/// `sha256:<hex>` of `bytes`, the form a registration carries.
pub fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(bytes)))
}

/// The shim's own deadline for a command whose native entry has
/// `timeout_secs`: a tenth less, at most one second less, so the shim
/// applies `on-failure` before the agent gives up on the hook.
pub fn deadline_ms(timeout_secs: u32) -> u64 {
    let total = u64::from(timeout_secs) * 1000;
    total - (total / 10).min(1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> SessionHooks {
        SessionHooks {
            format: FORMAT,
            session: "s-1".to_string(),
            agent: "claude".to_string(),
            agent_version: Some("2.1.322".to_string()),
            dialect: "claude".to_string(),
            shared_location: false,
            hooks: vec![SessionHook {
                id: "guard".to_string(),
                key: "agent-config.hooks.guard".to_string(),
                event: HookEvent::PreToolUse,
                matcher: Some("shell".to_string()),
                argv: vec!["sh".to_string(), "-c".to_string(), "exit 2".to_string()],
                timeout_secs: 60,
                deadline_ms: deadline_ms(60),
                on_failure: HookOnFailure::Allow,
            }],
        }
    }

    #[test]
    fn a_snapshot_loads_only_with_its_registered_digest() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.json");
        let bytes = sample().to_bytes();
        std::fs::write(&path, &bytes).unwrap();
        let loaded = SessionHooks::load(&path, &digest(&bytes)).unwrap();
        assert_eq!(loaded, sample());
        assert!(loaded.hook("guard").is_some() && loaded.hook("other").is_none());

        // An edit made after launch changes the digest: refused.
        let mut edited = sample();
        edited.hooks[0].argv = vec!["true".to_string()];
        std::fs::write(&path, edited.to_bytes()).unwrap();
        let error = SessionHooks::load(&path, &digest(&bytes)).unwrap_err();
        assert!(matches!(error, SnapshotError::Digest { .. }), "{error}");
    }

    #[test]
    fn the_deadline_leaves_the_shim_time_to_answer() {
        assert_eq!(deadline_ms(60), 59_000);
        assert_eq!(deadline_ms(3), 2_700);
        assert_eq!(deadline_ms(1), 900);
        assert_eq!(deadline_ms(0), 0);
    }
}
