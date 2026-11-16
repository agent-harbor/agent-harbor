// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where a launch's capture directory is: the directory its capture wrapper
//! writes artifacts and its synthesized-turn ledger to
//! (`specs/Remote-LLM-Proxy-Launch.md` § "The relay's tunnel log (decision
//! Q104)"). Here rather than in `llm-api-proxy`, which also makes the
//! directories (`llm_api_proxy::capture_dir`), so that the REST server can
//! find a session's ledger without depending on the proxy.

use std::path::PathBuf;

/// The default root of every launch's directory:
/// `$TMPDIR/agent-harbor/request-capture`.
pub fn default_capture_root() -> PathBuf {
    std::env::temp_dir().join("agent-harbor").join("request-capture")
}

/// The default directory of `agent`'s session `session_id`, under
/// [`default_capture_root`].
pub fn default_out_dir(agent: &str, session_id: &str) -> PathBuf {
    default_capture_root().join(agent).join(session_id)
}

/// The directory a launch of `agent`'s session `session_id` captures to:
/// `AH_REQUEST_CAPTURE_OUT_DIR` when it is set, else [`default_out_dir`].
/// The launcher passes it to the capture wrapper as `--out-dir`, and the
/// session's synthesized-turn ledger is in it, so whatever reads that
/// ledger back (the Manager's proxy-fed baseline host) finds it here.
pub fn session_out_dir(agent: &str, session_id: &str) -> PathBuf {
    std::env::var_os("AH_REQUEST_CAPTURE_OUT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| default_out_dir(agent, session_id))
}
