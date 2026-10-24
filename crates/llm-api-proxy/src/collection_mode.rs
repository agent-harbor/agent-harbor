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

// ---------------------------------------------------------------------------
// Egress confinement of the collected agent
// ---------------------------------------------------------------------------
//
// The allow-list above judges every request that reaches the listener. An
// agent reaches it through `HTTPS_PROXY` and the connect redirector, but
// neither binds the agent: a client library that ignores the proxy
// variables, a host whose address is not among the redirector's origins (a
// CDN answering with another address than the one resolved at launch), or a
// statically linked binary the preload never loads into would connect to the
// provider directly, past the gate, and an inference request there spends
// model quota. So in collection mode the agent itself is confined: on Linux a
// Landlock ruleset (ABI 4, `LANDLOCK_ACCESS_NET_CONNECT_TCP`;
// https://docs.kernel.org/userspace-api/landlock.html#network-flags) allows
// it, and every process it starts, a TCP `connect(2)` to the listener's port
// only. A direct connection to anything else is refused by the kernel with
// `EACCES`, so the listener is the only TCP egress the agent has and the gate
// is default-deny on every path. Landlock governs TCP only: UDP (QUIC,
// HTTP/3) is not covered, and none of the three agents speaks it.
//
// Where the confinement cannot be put in force (another operating system, or
// a kernel without Landlock's network rights) collection mode is refused
// rather than run unconfined: the guarantee that a collection spends no
// model quota must not depend on what the agent chooses to honour.

/// Whether this host can confine a collected agent's TCP egress to the
/// listener (module notes above): Linux with Landlock ABI 4 or later.
pub fn egress_confinement_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        sandbox_landlock::LandlockAbi::detect().is_some_and(|abi| abi.can_restrict_tcp())
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Refuse collection mode on a host that cannot confine the agent's egress.
/// Called before any side effect of the launch.
pub fn require_egress_confinement() -> anyhow::Result<()> {
    if egress_confinement_available() {
        Ok(())
    } else {
        Err(anyhow::anyhow!(
            "--collection-mode: this host cannot confine the agent's TCP egress to the \
             collection listener (Linux with Landlock network rights, kernel 6.7 or later, \
             is required), so the collection is refused rather than run unconfined"
        ))
    }
}

/// Confine the agent `command` will start, and everything it starts, to TCP
/// connections to `listener_port` (module notes above). The ruleset is built
/// here, in the parent, and put in force between `fork` and `exec`.
#[cfg(target_os = "linux")]
pub fn confine_agent_egress(
    command: &mut tokio::process::Command,
    listener_port: u16,
) -> anyhow::Result<()> {
    use sandbox_landlock::{LandlockAbi, LandlockRuleset, access_net};

    require_egress_confinement()?;
    let abi = LandlockAbi::detect().ok_or_else(|| anyhow::anyhow!("Landlock is unavailable"))?;
    let mut ruleset = LandlockRuleset::new(abi, 0, access_net::CONNECT_TCP, 0)
        .map_err(|error| anyhow::anyhow!("Landlock ruleset: {error:?}"))?;
    ruleset
        .allow_tcp_port(listener_port, access_net::CONNECT_TCP)
        .map_err(|error| anyhow::anyhow!("Landlock port rule: {error:?}"))?;
    if ruleset.handled_net() & access_net::CONNECT_TCP == 0 {
        anyhow::bail!("Landlock ruleset does not govern TCP connect");
    }
    let mut ruleset = Some(ruleset);
    // SAFETY: the closure runs in the forked child before `exec`. It only
    // takes the prepared ruleset and makes the two syscalls of
    // `restrict_self` (`prctl(PR_SET_NO_NEW_PRIVS)` and
    // `landlock_restrict_self`); it allocates nothing, and the values it
    // would otherwise drop (the witness, an error) are forgotten so no
    // deallocation runs between `fork` and `exec` either.
    unsafe {
        command.pre_exec(move || {
            let Some(ruleset) = ruleset.take() else {
                return Err(std::io::Error::from_raw_os_error(libc::EINVAL));
            };
            match ruleset.restrict_self() {
                Ok(enforced) => {
                    std::mem::forget(enforced);
                    Ok(())
                }
                Err(error) => {
                    std::mem::forget(error);
                    Err(std::io::Error::from_raw_os_error(libc::EPERM))
                }
            }
        });
    }
    Ok(())
}

/// Elsewhere the confinement cannot be put in force, so collection mode is
/// refused (module notes above).
#[cfg(not(target_os = "linux"))]
pub fn confine_agent_egress(
    _command: &mut tokio::process::Command,
    _listener_port: u16,
) -> anyhow::Result<()> {
    require_egress_confinement()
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
