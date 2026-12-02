// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A launch narrows its session's browser network
//! (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox",
//! "The session's network, no wider than its sandbox's").
//!
//! The daemon gives a stored session's browser the network its stored
//! `sandbox` request allows (`crate::browser_hosts::session_browser_network`).
//! The `ah agent start` the executor launches can narrow the sandbox further
//! than the request says: a third-party Extra set clamps the network off
//! (`ExtensionsSandboxPosture::clamp_network`), or, on Linux, restricts it to a
//! host allowlist (EX8b), which the browser's `public`-or-`none` network
//! cannot express, so it is `none` for the browser. Neither is written back
//! to the stored request, so without this the browser of such a session
//! would reach the public network while its agent reaches none
//! (`issues/2026-11-14-an-executor-launched-sessions-browser-network-ignores-the-extras-network-clamp.org`,
//! closed).
//!
//! Before its agent starts, such a launch reports the narrowing here with the
//! session's capability token (`POST /api/v1/browser-network`,
//! `{"network":"none"}`), and fails rather than start the agent when the
//! report is not recorded. The route only narrows: the token is also the
//! agent's, so a widening request is refused (`400`); a session has no way
//! to give its browser more than its stored request. A recorded narrowing is
//! kept for the session's lifetime, also across a restart of the daemon
//! (a ledger beside the database, [`NarrowedNetworks::persist_at`]). The
//! instances the session kept from an earlier turn (a resumed session) were
//! started with the public network, so they are stopped before the route
//! answers (`crate::browser_hosts::stop_kept_instances`); a route that cannot
//! stop them fails, and the launch does not start its agent.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};

use axum::{Json, extract::State};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::browser_handoffs::session_of;
use crate::data_auth::DataPrincipal;
use crate::error::ServerError;
use crate::state::AppState;

/// How many narrowed sessions the ledger holds at once. A session adds only
/// itself, once, and the daemon's session reaper drops the sessions that
/// have ended ([`NarrowedNetworks::forget`]); past the bound a narrowing is
/// refused, so the launch fails rather than start its agent un-narrowed.
pub const MAX_NARROWED_SESSIONS: usize = 100_000;

/// The sessions whose launch narrowed the browser's network to none.
#[derive(Debug, Default)]
pub struct NarrowedNetworks {
    sessions: Mutex<BTreeSet<String>>,
    ledger: OnceLock<PathBuf>,
}

/// The ledger's file format.
#[derive(Debug, Default, serde::Serialize, Deserialize)]
struct Ledger {
    #[serde(default)]
    narrowed: BTreeSet<String>,
}

impl NarrowedNetworks {
    /// Keep the narrowings in `path` (JSON, owner-only), loading the ones a
    /// previous run of the daemon recorded. Called once, at startup; a
    /// second call is ignored. A ledger that exists but cannot be read is an
    /// error: starting without it would widen the sessions it names.
    pub fn persist_at(&self, path: PathBuf) -> std::io::Result<()> {
        match std::fs::read(&path) {
            Ok(bytes) => {
                let ledger: Ledger = serde_json::from_slice(&bytes).map_err(|error| {
                    std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("{}: {error}", path.display()),
                    )
                })?;
                self.lock().extend(ledger.narrowed);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let _ = self.ledger.set(path);
        Ok(())
    }

    /// Whether session `session_id`'s launch narrowed its browser network.
    pub fn is_narrowed(&self, session_id: &str) -> bool {
        self.lock().contains(session_id)
    }

    /// Record that `session_id`'s browser has no network, and persist it
    /// before answering: a narrowing the daemon would forget on restart is
    /// not recorded.
    pub fn narrow(&self, session_id: &str) -> std::io::Result<()> {
        let mut sessions = self.lock();
        if sessions.contains(session_id) {
            return Ok(());
        }
        if sessions.len() >= MAX_NARROWED_SESSIONS {
            return Err(std::io::Error::other(format!(
                "this daemon already records {MAX_NARROWED_SESSIONS} narrowed browser networks"
            )));
        }
        sessions.insert(session_id.to_string());
        if let Err(error) = self.write(&sessions) {
            sessions.remove(session_id);
            return Err(error);
        }
        Ok(())
    }

    /// Drop the narrowings of sessions that have ended (`ended` says which),
    /// so the ledger does not grow with every session the daemon ever ran.
    pub fn forget(&self, ended: impl Fn(&str) -> bool) {
        let mut sessions = self.lock();
        let before = sessions.len();
        sessions.retain(|session| !ended(session));
        if sessions.len() != before {
            if let Err(error) = self.write(&sessions) {
                tracing::warn!(%error, "could not rewrite the narrowed browser network ledger");
            }
        }
    }

    /// The sessions recorded, for the reaper.
    pub fn sessions(&self) -> Vec<String> {
        self.lock().iter().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Write `sessions` to the ledger, if there is one: a temporary file in
    /// the same directory, renamed over it, so a crash never leaves half a
    /// ledger.
    fn write(&self, sessions: &BTreeSet<String>) -> std::io::Result<()> {
        let Some(path) = self.ledger.get() else {
            return Ok(());
        };
        write_ledger(path, sessions)
    }
}

fn write_ledger(path: &Path, sessions: &BTreeSet<String>) -> std::io::Result<()> {
    let bytes = serde_json::to_vec_pretty(&Ledger {
        narrowed: sessions.clone(),
    })
    .map_err(std::io::Error::other)?;
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        std::io::Write::write_all(&mut file, &bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// Body of `POST /api/v1/browser-network`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NarrowRequest {
    network: String,
}

/// `POST /api/v1/browser-network` (module docs).
pub async fn narrow(
    State(state): State<AppState>,
    principal: Option<axum::Extension<DataPrincipal>>,
    Json(request): Json<NarrowRequest>,
) -> Result<Json<Value>, ServerError> {
    let (session_id, _) = session_of(principal)?;
    if request.network != "none" {
        tracing::warn!(
            target: "ah_audit",
            event = "browser_network_widen_refused",
            session_id = %session_id,
            requested = %request.network,
            "refused a session's request to widen its browser network"
        );
        return Err(ServerError::BadRequest(format!(
            "a session can only narrow its browser's network (\"none\"), not ask for {:?}",
            request.network
        )));
    }
    state.direct_sessions.narrowed_networks().narrow(&session_id).map_err(|error| {
        ServerError::Internal(format!(
            "could not record the narrowed browser network: {error}"
        ))
    })?;
    tracing::info!(
        target: "ah_audit",
        event = "browser_network_narrowed",
        session_id = %session_id,
        "a session's launch narrowed its browser network to none"
    );
    // An instance the session kept from an earlier turn was started with
    // the public network and keeps it for its life: it is stopped before
    // the narrowing is answered. When it cannot be, the report fails, so the
    // launch does not start its agent; the narrowing stays recorded and the
    // reaper keeps stopping the instance.
    crate::browser_hosts::stop_kept_instances(&state, &session_id).await?;
    Ok(Json(json!({ "network": "none" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_narrowing_survives_a_restart_and_is_forgotten_when_its_session_ends() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("browser-session-networks.json");
        let first = NarrowedNetworks::default();
        first.persist_at(path.clone()).expect("no ledger yet");
        first.narrow("s1").expect("narrow");
        first.narrow("s1").expect("idempotent");
        first.narrow("s2").expect("narrow");
        assert!(first.is_narrowed("s1"));
        assert!(!first.is_narrowed("s3"));

        let restarted = NarrowedNetworks::default();
        restarted.persist_at(path.clone()).expect("load");
        assert!(restarted.is_narrowed("s1") && restarted.is_narrowed("s2"));
        restarted.forget(|session| session == "s1");
        assert!(!restarted.is_narrowed("s1") && restarted.is_narrowed("s2"));

        let again = NarrowedNetworks::default();
        again.persist_at(path.clone()).expect("load");
        assert_eq!(again.sessions(), vec!["s2".to_string()]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("ledger").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the ledger is the owner's only");
        }
    }

    #[test]
    fn an_unreadable_ledger_is_an_error_not_an_empty_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("browser-session-networks.json");
        std::fs::write(&path, b"not json").expect("write");
        assert!(NarrowedNetworks::default().persist_at(path).is_err());
    }

    #[test]
    fn a_narrowing_the_ledger_cannot_keep_is_not_recorded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let sub = dir.path().join("sub");
        std::fs::create_dir(&sub).expect("sub");
        let networks = NarrowedNetworks::default();
        networks.persist_at(sub.join("ledger.json")).expect("nothing to load");
        // A file where the ledger's directory was: the write fails.
        std::fs::remove_dir(&sub).expect("remove sub");
        std::fs::write(&sub, b"").expect("blocker");
        assert!(networks.narrow("s1").is_err());
        assert!(!networks.is_narrowed("s1"));
    }
}
