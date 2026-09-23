// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: where `ah session attach <ID>` looks, and in what order.
//!
//! The user types one id and expects it to work wherever the session is. The
//! order below is what makes that true without them saying where — and it is
//! an order rather than a search because the steps are not equivalent: the
//! first is free and offline, the second costs a round trip, the third is a
//! different authorization model entirely.

/// Where an attach was resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachRoute {
    /// A session this machine is running. Attaches over the local session
    /// socket with NO network call at all — which is the point of trying it
    /// first: the common case must not depend on a server being reachable.
    Local { session_id: String },
    /// A session somewhere in the caller's fleet, reached through the server
    /// they are signed in to.
    Fleet { session_id: String, server: String },
    /// A shared session reached with a capability token. A different
    /// authorization model — the token, not the caller's identity, is what
    /// grants access — so it is tried last and never silently preferred.
    Share {
        session_id: String,
        token: String,
        base_url: Option<String>,
    },
}

/// What the caller knows before any network call.
#[derive(Clone, Debug, Default)]
pub struct ResolutionInputs {
    /// Session ids this machine is running right now.
    pub local_session_ids: Vec<String>,
    /// The server to ask about fleet sessions, when signed in.
    pub server: Option<String>,
    /// A token supplied via `--token` or embedded in a permalink.
    pub token: Option<String>,
    /// The origin a permalink named, when it named one.
    pub base_url: Option<String>,
}

/// Why an attach could not be resolved.
///
/// Four distinct causes, because "attach failed" sends a user looking in the
/// wrong place. Each names what is actually wrong and what would fix it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttachResolutionError {
    /// Not local, not in the fleet, not a share link.
    NoSuchSessionAnywhere { session_id: String },
    /// Found, but it has finished.
    SessionEnded { session_id: String },
    /// Found, on a machine that is not reachable.
    MachineOffline {
        session_id: String,
        device_name: String,
        last_seen_ms: Option<u64>,
    },
    /// Found and reachable, but the caller may only watch.
    ReadOnlyOnly { session_id: String },
}

impl AttachResolutionError {
    /// The message the user reads. Each names the cause and the next step,
    /// because a diagnostic that does not suggest an action is just a refusal.
    pub fn message(&self) -> String {
        match self {
            Self::NoSuchSessionAnywhere { session_id } => format!(
                "No session {session_id} here or in your fleet. \
                 Check the id with `ah session list`, or sign in if it belongs to another machine."
            ),
            Self::SessionEnded { session_id } => format!(
                "Session {session_id} has ended. \
                 Its recording is still available with `ah session view {session_id}`."
            ),
            Self::MachineOffline {
                session_id,
                device_name,
                last_seen_ms,
            } => match last_seen_ms {
                Some(ms) => format!(
                    "Session {session_id} is on {device_name}, which is offline \
                     (last seen {ms} ms ago). It will be reachable when that machine is."
                ),
                None => format!(
                    "Session {session_id} is on {device_name}, which is offline. \
                     It will be reachable when that machine is."
                ),
            },
            Self::ReadOnlyOnly { session_id } => format!(
                "You can watch session {session_id} but not type into it. \
                 Re-run with `--read-only` to attach as a viewer."
            ),
        }
    }

    /// A stable slug for logs and tests.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NoSuchSessionAnywhere { .. } => "no_such_session_anywhere",
            Self::SessionEnded { .. } => "session_ended",
            Self::MachineOffline { .. } => "machine_offline",
            Self::ReadOnlyOnly { .. } => "read_only_only",
        }
    }
}

/// Decide where to attach.
///
/// Local first, then fleet, then share. The order is deliberate in both
/// directions:
///
/// - Local wins over fleet so that attaching to a session on THIS machine
///   never needs a network call. A user offline on a plane must still be able
///   to attach to what they are running.
/// - Share is last, and never preferred over an id the caller can reach on
///   their own identity, so a stale token cannot silently shadow the ordinary
///   path.
///
/// `fleet_has` is a callback rather than a list because asking the server
/// costs a round trip that the local hit must not pay.
pub fn resolve_attach<F>(
    target: &str,
    inputs: &ResolutionInputs,
    fleet_has: F,
) -> Result<AttachRoute, AttachResolutionError>
where
    F: FnOnce(&str) -> bool,
{
    // A permalink carries its own routing and its own credential; it is not an
    // id to look up.
    if let Some(share) = parse_share_link(target) {
        return Ok(share);
    }

    if inputs.local_session_ids.iter().any(|id| id == target) {
        return Ok(AttachRoute::Local {
            session_id: target.to_string(),
        });
    }

    if let Some(server) = &inputs.server {
        if fleet_has(target) {
            return Ok(AttachRoute::Fleet {
                session_id: target.to_string(),
                server: server.clone(),
            });
        }
    }

    // A bare id plus a token is a share the user pasted in two pieces.
    if let Some(token) = &inputs.token {
        return Ok(AttachRoute::Share {
            session_id: target.to_string(),
            token: token.clone(),
            base_url: inputs.base_url.clone(),
        });
    }

    Err(AttachResolutionError::NoSuchSessionAnywhere {
        session_id: target.to_string(),
    })
}

/// Recognise a share permalink and pull its parts out.
fn parse_share_link(target: &str) -> Option<AttachRoute> {
    let rest = target.strip_prefix("agent-harbor://shared/")?;
    let (session_id, query) = rest.split_once('?')?;
    let mut token = None;
    let mut host = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("st", value)) => token = Some(value.to_string()),
            Some(("host", value)) => host = Some(value.to_string()),
            _ => {}
        }
    }
    Some(AttachRoute::Share {
        session_id: session_id.to_string(),
        token: token?,
        base_url: host,
    })
}
