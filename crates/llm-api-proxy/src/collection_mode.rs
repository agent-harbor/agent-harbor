// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Collection mode (`specs/Account-Limits-Dashboard.md` § Collectors, "Rank
//! 3, active: the agents' own usage screens", "No model quota"; AL-AREQ11;
//! milestone AL19).
//!
//! `raw-tls-mitm-launch --collection-mode <agent>` runs the agent the
//! account-limits agent-screen collector starts. The MITM then forwards only
//! the requests on that agent's allow-list
//! ([`ah_account_limits::screens::collection_allow_list`]: its usage call and
//! nothing else) and answers every other request locally with `403`, without
//! contacting the provider: an inference request, a WebSocket upgrade, a
//! token refresh, telemetry, and a `CONNECT` to a host the MITM does not
//! intercept (which outside collection mode is tunnelled). The guarantee that
//! a collection spends no model quota is therefore structural rather than a
//! property of what the agent happens to send.
//!
//! Each refusal is counted by host and path template
//! ([`ah_account_limits::screens::request_path_template`]: no query string),
//! never with a body or a header, and the counts are rewritten to the report
//! file after every refusal (`<out-dir>/collection-refused.json`), so the
//! collector reads them even when it ends the run by killing the process
//! group.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_account_limits::RefusedRequest;
use ah_account_limits::screens::{collection_allow_list, collection_allows, request_path_template};
use ah_domain_types::AgentSoftware;

/// The report file's name under `--out-dir`.
pub const COLLECTION_REFUSED_FILE: &str = "collection-refused.json";

/// The path template a refused `CONNECT` is counted under (it has no path).
pub const CONNECT_TEMPLATE: &str = "CONNECT";

/// The most distinct `(host, template)` pairs counted; further ones are
/// counted under the host with the template `…` so a misbehaving agent
/// cannot grow the report without bound.
const MAX_DISTINCT: usize = 64;

/// The body of a refused request's `403`: fixed text, no request data.
pub const REFUSAL_BODY: &str =
    "{\"error\":{\"type\":\"forbidden\",\"message\":\"refused by Agent Harbor collection mode\"}}";

/// The collection-mode policy of one launch.
#[derive(Debug)]
pub struct CollectionGuard {
    agent: AgentSoftware,
    report_path: Option<PathBuf>,
    refused: Mutex<BTreeMap<(String, String), u64>>,
}

impl CollectionGuard {
    /// The guard for `agent` (the `--collection-mode` value: `claude`,
    /// `codex` or `gemini`), reporting to `report_path`. Fails for an agent
    /// with no allow-list: collection mode never falls back to forwarding.
    pub fn new(agent: &str, report_path: Option<PathBuf>) -> anyhow::Result<Self> {
        let agent = agent
            .parse::<AgentSoftware>()
            .ok()
            .filter(|agent| collection_allow_list(*agent).is_some())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "--collection-mode {agent:?}: no collection allow-list for this agent \
                     (claude, codex and gemini have one)"
                )
            })?;
        Ok(Self {
            agent,
            report_path,
            refused: Mutex::new(BTreeMap::new()),
        })
    }

    /// The agent whose allow-list applies.
    pub fn agent(&self) -> AgentSoftware {
        self.agent
    }

    /// Whether a `method` request for `target` on `host` is forwarded.
    pub fn allows(&self, host: &str, method: &str, target: &str) -> bool {
        collection_allows(self.agent, host, method, target)
    }

    /// Count a refused request for `target` on `host`.
    pub fn refuse_request(&self, host: &str, target: &str) {
        self.count(host, request_path_template(target));
    }

    /// Count a refused `CONNECT` to `host`.
    pub fn refuse_connect(&self, host: &str) {
        self.count(host, CONNECT_TEMPLATE.to_string());
    }

    fn count(&self, host: &str, template: String) {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        let snapshot = {
            let mut refused = self.refused.lock().unwrap_or_else(|poison| poison.into_inner());
            let key = if refused.len() >= MAX_DISTINCT
                && !refused.contains_key(&(host.clone(), template.clone()))
            {
                (host.clone(), "…".to_string())
            } else {
                (host.clone(), template)
            };
            *refused.entry(key).or_insert(0) += 1;
            Self::list(&refused)
        };
        tracing::info!(
            host = %host,
            refused = snapshot.iter().map(|entry| entry.count).sum::<u64>(),
            "collection mode refused a request"
        );
        if let Some(path) = &self.report_path {
            if let Err(error) = write_report(path, &snapshot) {
                tracing::warn!(%error, "collection mode: the refusal report could not be written");
            }
        }
    }

    fn list(refused: &BTreeMap<(String, String), u64>) -> Vec<RefusedRequest> {
        refused
            .iter()
            .map(|((host, path), count)| RefusedRequest {
                host: host.clone(),
                path: path.clone(),
                count: *count,
            })
            .collect()
    }

    /// The refusals so far.
    pub fn refused(&self) -> Vec<RefusedRequest> {
        Self::list(&self.refused.lock().unwrap_or_else(|poison| poison.into_inner()))
    }
}

/// Replace the report at `path` with `refused` (written beside it, then
/// renamed, so a reader never sees half a file).
fn write_report(path: &Path, refused: &[RefusedRequest]) -> anyhow::Result<()> {
    let body = serde_json::to_vec(refused)?;
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, body)?;
    std::fs::rename(&partial, path)?;
    Ok(())
}

/// Read a report written by a collection-mode launch: `Ok(empty)` when there
/// is none (nothing was refused).
pub fn read_report(path: &Path) -> anyhow::Result<Vec<RefusedRequest>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_mode_needs_an_agent_with_an_allow_list() {
        assert!(CollectionGuard::new("claude", None).is_ok());
        assert!(CollectionGuard::new("codex", None).is_ok());
        assert!(CollectionGuard::new("gemini", None).is_ok());
        assert!(CollectionGuard::new("grok", None).is_err());
        assert!(CollectionGuard::new("nonsense", None).is_err());
    }

    #[test]
    fn refusals_are_counted_by_host_and_template_and_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let report = dir.path().join(COLLECTION_REFUSED_FILE);
        let guard = CollectionGuard::new("claude", Some(report.clone())).expect("guard");
        assert!(guard.allows("api.anthropic.com", "GET", "/api/oauth/usage?at_wall=1"));
        assert!(!guard.allows("api.anthropic.com", "POST", "/v1/messages?beta=true"));
        guard.refuse_request("API.anthropic.com", "/v1/messages?beta=true&key=secret-ish");
        guard.refuse_request("api.anthropic.com", "/v1/messages");
        guard.refuse_connect("statsig.anthropic.com");
        let expected = vec![
            RefusedRequest {
                host: "api.anthropic.com".into(),
                path: "/v1/messages".into(),
                count: 2,
            },
            RefusedRequest {
                host: "statsig.anthropic.com".into(),
                path: "CONNECT".into(),
                count: 1,
            },
        ];
        assert_eq!(guard.refused(), expected);
        assert_eq!(read_report(&report).expect("report"), expected);
        let text = std::fs::read_to_string(&report).expect("report text");
        assert!(!text.contains("secret-ish"), "no query string is kept");
        assert_eq!(
            read_report(&dir.path().join("absent.json")).expect("absent"),
            Vec::new()
        );
    }

    #[test]
    fn distinct_templates_are_bounded() {
        let guard = CollectionGuard::new("codex", None).expect("guard");
        for index in 0..(MAX_DISTINCT + 10) {
            guard.refuse_request("chatgpt.com", &format!("/p{index}"));
        }
        let refused = guard.refused();
        assert!(refused.len() <= MAX_DISTINCT + 1);
        assert_eq!(
            refused.iter().map(|entry| entry.count).sum::<u64>(),
            (MAX_DISTINCT + 10) as u64
        );
    }
}
