// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The browser sessions of directly launched sandboxed agents
//! (`specs/Browser-Automation/Browser-Command.md` § "From inside a sandbox").
//!
//! A session the daemon's executor launches gets its capability token from
//! the executor (`crate::data_auth::SessionCapabilities`). A sandboxed agent
//! launched directly (`ah claude`, `ah agent start` with the local sandbox)
//! has no executor: before its agent starts, the launcher, which runs
//! outside the sandbox, asks the daemon over the control socket
//! (`MintBrowserSession`, answered only for a peer the daemon attests as
//! unsandboxed) to start a **direct session** for the launch's granted
//! `browser-profile:<name>` sources. The daemon records it here, in memory,
//! and answers the agent's environment: a session capability token listing
//! the granted profiles the configuration offers to agents, the session
//! listener's URL, the grant and the session id.
//!
//! A direct session is live exactly while its [`DirectSessionLease`] is: the
//! control socket holds the lease for the launcher's connection, which the
//! launcher keeps open until its agent exits, so the session ends when the
//! launch ends (or its launcher dies, or the daemon restarts). It is never a
//! row of the session store: nothing launches, resumes or lists it, and the
//! only things it reaches are the session listener's routes its token admits
//! (`crate::data_auth::authorize_session_token` admits a live direct session
//! as it admits a non-terminal stored one).
//!
//! The launch's `--allow-network` is recorded with it: the session's browser
//! gets no network when its sandbox has none (`crate::browser_hosts`).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use ah_config_types::data_sources::DataSourceName;

use crate::data_auth::{DATA_SOURCE_GRANT_ENV, SESSION_TOKEN_ENV, SESSION_URL_ENV};
use crate::state::AppState;

/// The variable naming the session's id to the agent.
pub const SESSION_ID_ENV: &str = "AH_SESSION_ID";
/// How many direct sessions may be live at once. Each is a launch of this
/// user's own; the bound keeps a misbehaving launcher from growing the map
/// without limit.
pub const MAX_LIVE_DIRECT_SESSIONS: usize = 256;

/// One live direct session.
#[derive(Debug, Clone)]
struct DirectSession {
    /// Which lease owns it (a session id is never reused while live, but a
    /// stale lease must not end a later session of the same id).
    generation: u64,
    allow_network: bool,
}

/// The live direct sessions of this daemon (module docs).
#[derive(Debug, Default)]
pub struct DirectSessions {
    sessions: Mutex<HashMap<String, DirectSession>>,
    next_generation: std::sync::atomic::AtomicU64,
    /// The sessions, stored or direct, whose launch narrowed the browser's
    /// network to none (`crate::browser_network`). Kept here, beside the
    /// direct sessions' own network, so every session's browser network is
    /// read from one place.
    narrowed_networks: crate::browser_network::NarrowedNetworks,
}

/// Keeps a direct session live; dropping it ends the session.
#[derive(Debug)]
pub struct DirectSessionLease {
    sessions: Arc<DirectSessions>,
    session_id: String,
    generation: u64,
}

impl Drop for DirectSessionLease {
    fn drop(&mut self) {
        let mut sessions = self.sessions.sessions.lock().unwrap_or_else(PoisonError::into_inner);
        if sessions.get(&self.session_id).is_some_and(|s| s.generation == self.generation) {
            sessions.remove(&self.session_id);
            tracing::info!(
                target: "ah_audit",
                event = "browser_session_ended",
                session_id = %self.session_id,
                "a direct launch's browser session ended with its launcher's connection"
            );
        }
    }
}

/// A started direct session: its id, the agent's environment (it carries the
/// token) and its lease.
pub struct StartedDirectSession {
    pub session_id: String,
    pub env: Vec<(String, String)>,
    pub lease: DirectSessionLease,
}

impl std::fmt::Debug for StartedDirectSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartedDirectSession")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl DirectSessions {
    /// Whether `session_id` is a live direct session.
    pub fn is_live(&self, session_id: &str) -> bool {
        self.lock().contains_key(session_id)
    }

    /// The sessions whose launch narrowed their browser network
    /// (`crate::browser_network`).
    pub fn narrowed_networks(&self) -> &crate::browser_network::NarrowedNetworks {
        &self.narrowed_networks
    }

    /// The `--allow-network` of live direct session `session_id`.
    pub fn allow_network(&self, session_id: &str) -> Option<bool> {
        self.lock().get(session_id).map(|session| session.allow_network)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, DirectSession>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Start a direct session for a launch granted `sources` (module docs).
    ///
    /// `requested_id` is the launch's own session id, or empty for a fresh
    /// one. Refused: a source that is not a `browser-profile:` source, a grant
    /// the configuration offers none of to agents, an id the session store or
    /// this registry already holds (a launch never takes over another
    /// session), and more than [`MAX_LIVE_DIRECT_SESSIONS`] at once.
    /// `session_url` is the session listener's URL (`http://<addr>/api/v1`).
    pub async fn start(
        self: &Arc<Self>,
        state: &AppState,
        session_url: &str,
        requested_id: &str,
        sources: &[String],
        allow_network: bool,
    ) -> Result<StartedDirectSession, String> {
        let mut granted: Vec<String> = Vec::new();
        for source in sources {
            match DataSourceName::parse(source) {
                Ok(name) if name.is_browser_profile() => {}
                _ => {
                    return Err(format!(
                        "{source:?} is not a browser-profile source; a direct launch's browser \
                         session grants browser profiles only"
                    ));
                }
            }
            if state.data_access.policy().offers_to_agents(source) && !granted.contains(source) {
                granted.push(source.clone());
            }
        }
        if granted.is_empty() {
            return Err(format!(
                "the configuration offers none of {sources:?} to agents (`[data-sources.\"<source>\"] \
                 agent-access = \"granted\"` in the user or organization configuration)"
            ));
        }
        let session_id = match requested_id.trim() {
            "" => uuid::Uuid::new_v4().to_string(),
            id => id.to_string(),
        };
        let stored = state
            .session_store
            .get_session(&session_id)
            .await
            .map_err(|error| format!("look up session {session_id}: {error:#}"))?;
        if stored.is_some() {
            return Err(format!(
                "session {session_id} is already a session of this daemon; its launch carries its \
                 own capability token"
            ));
        }
        let token = state
            .sdk_tokens
            .mint_session_capability_token(&session_id, &granted)
            .map_err(|error| format!("mint the session capability token: {error}"))?;
        let grant = serde_json::to_string(&granted)
            .map_err(|error| format!("encode the data-source grant: {error}"))?;
        let generation =
            self.next_generation.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        {
            let mut sessions = self.lock();
            if sessions.contains_key(&session_id) {
                return Err(format!(
                    "session {session_id} already has a browser session"
                ));
            }
            if sessions.len() >= MAX_LIVE_DIRECT_SESSIONS {
                return Err(format!(
                    "this daemon already has {MAX_LIVE_DIRECT_SESSIONS} live direct browser \
                     sessions"
                ));
            }
            sessions.insert(
                session_id.clone(),
                DirectSession {
                    generation,
                    allow_network,
                },
            );
        }
        Ok(StartedDirectSession {
            env: vec![
                (SESSION_TOKEN_ENV.to_string(), token),
                (SESSION_URL_ENV.to_string(), session_url.to_string()),
                (DATA_SOURCE_GRANT_ENV.to_string(), grant),
                (SESSION_ID_ENV.to_string(), session_id.clone()),
            ],
            lease: DirectSessionLease {
                sessions: Arc::clone(self),
                session_id: session_id.clone(),
                generation,
            },
            session_id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lease_ends_only_its_own_session() {
        let sessions = Arc::new(DirectSessions::default());
        sessions.lock().insert(
            "s".to_string(),
            DirectSession {
                generation: 2,
                allow_network: true,
            },
        );
        // A stale lease (an earlier generation) leaves the live one alone.
        drop(DirectSessionLease {
            sessions: Arc::clone(&sessions),
            session_id: "s".to_string(),
            generation: 1,
        });
        assert!(sessions.is_live("s"));
        assert_eq!(sessions.allow_network("s"), Some(true));
        drop(DirectSessionLease {
            sessions: Arc::clone(&sessions),
            session_id: "s".to_string(),
            generation: 2,
        });
        assert!(!sessions.is_live("s"));
        assert_eq!(sessions.allow_network("s"), None);
    }
}
