// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent TTFB (time-to-first-byte) tolerance validation.
//!
//! Validates that each LLM-agent CLI tolerates a multi-minute delay
//! between sending its request and receiving the first response byte.
//! This is the failure shape that produced "Please resume work" prompts
//! in production sessions before the `llm-api-proxy` overload-retry path
//! was added — the proxy now silently waits the upstream `Retry-After`
//! and retries, so the agent's HTTP client sees one slow round-trip
//! instead of an explicit error. Validating that each agent's HTTP
//! client *will* wait long enough is what protects that design.
//!
//! # Topology
//!
//! ```text
//!   real agent (e.g. `claude --print`)
//!         │  AGENT_BASE_URL=http://127.0.0.1:M
//!         ▼
//!   middle proxy (M): llm-api-proxy proxy — production retry path
//!         │  POST /v1/messages (or equivalent for the agent)
//!         ▼
//!   upstream proxy (U): llm-api-proxy test-server with a 2-event
//!         scenario:
//!           1. error: { statusCode: 429, retryAfterSeconds: N }
//!           2. assistant: "pong"
//! ```
//!
//! The middle proxy's overload-retry honors the upstream's
//! `Retry-After: N`. The agent sees N seconds of TTFB silence on one
//! request, then a normal SSE response. If the agent's HTTP client
//! tolerates that, the probe passes.
//!
//! # Cache
//!
//! See [`validated_versions`]. Most test runs are no-ops; only a new
//! agent version triggers the actual probe.

pub mod validated_versions;

use anyhow::{Context as _, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use validated_versions::{Entry, VALIDATED};

/// Per-agent registration. Each entry tells the probe how to interrogate
/// the binary's version and how to invoke it non-interactively against
/// the middle proxy.
#[derive(Debug, Clone, Copy)]
pub struct AgentSpec {
    /// Stable identifier; must match `Entry.agent` in the cache.
    pub name: &'static str,
    /// Binary name on PATH.
    pub binary: &'static str,
    /// Argv for the version detection invocation (e.g. `["--version"]`).
    pub version_args: &'static [&'static str],
    /// PCRE-style regex with **capture group 1** == the version string
    /// that goes into the cache. Matched against the binary's stdout (and
    /// stderr if stdout is empty).
    pub version_regex: &'static str,
    /// Env var to point the agent at the middle proxy
    /// (e.g. `"ANTHROPIC_BASE_URL"`).
    pub base_url_env: &'static str,
    /// Env var that carries the session API key the middle proxy is
    /// configured to recognize (e.g. `"ANTHROPIC_API_KEY"`).
    pub api_key_env: &'static str,
    /// Provider name passed via `--provider` to the middle proxy and
    /// in the `prepare-session` payload. Drives the proxy's per-format
    /// routing (e.g. Anthropic → `/v1/messages`).
    pub middle_provider: &'static str,
    /// Anthropic-version-style header to forward upstream. Set to empty
    /// for non-Anthropic agents.
    pub upstream_extra_headers: &'static [(&'static str, &'static str)],
    /// Extra environment to apply to the agent invocation
    /// (e.g. telemetry kill switches).
    pub extra_env: &'static [(&'static str, &'static str)],
    /// Argv to prepend before the prompt. The prompt is appended last as
    /// a single positional argument.
    pub print_args: &'static [&'static str],
    /// Source-pattern → model mapping that goes into `prepare-session`.
    /// Matches the agent's default model substring (e.g. "claude").
    pub model_source_pattern: &'static str,
    /// Model the middle proxy substitutes when forwarding upstream.
    pub upstream_model: &'static str,
}

/// Currently-supported agents. Extend this slice (and seed the cache in
/// [`validated_versions::VALIDATED`]) to bring a new agent under TTFB
/// validation.
pub const AGENT_REGISTRY: &[AgentSpec] = &[AgentSpec {
    name: "claude",
    binary: "claude",
    version_args: &["--version"],
    version_regex: r"(\d+\.\d+\.\d+)",
    base_url_env: "ANTHROPIC_BASE_URL",
    api_key_env: "ANTHROPIC_API_KEY",
    middle_provider: "anthropic",
    upstream_extra_headers: &[("anthropic-version", "2023-06-01")],
    extra_env: &[("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")],
    print_args: &["--print", "--bare"],
    model_source_pattern: "claude",
    upstream_model: "claude-3-5-sonnet-20241022",
}];

/// Result of consulting the cache for a single agent version.
#[derive(Debug)]
pub enum CacheLookup {
    /// `(agent, version)` is in the cache at `max_ttfb_seconds`.
    Hit { max_ttfb_seconds: u32 },
    /// Agent is in the registry but this version has never been probed.
    Miss,
}

/// Look up `(agent_name, version)` in the static cache.
pub fn cache_lookup(agent_name: &str, version: &str) -> CacheLookup {
    for entry in VALIDATED {
        if entry.agent == agent_name && entry.version == version {
            return CacheLookup::Hit {
                max_ttfb_seconds: entry.max_ttfb_seconds,
            };
        }
    }
    CacheLookup::Miss
}

/// Detect the running version of `spec.binary` by invoking it with
/// `spec.version_args` and matching `spec.version_regex` against the
/// combined stdout/stderr.
pub fn detect_version(spec: &AgentSpec) -> Result<String> {
    let output = std::process::Command::new(spec.binary)
        .args(spec.version_args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .with_context(|| {
            format!(
                "spawning `{} {:?}` for version detection",
                spec.binary, spec.version_args
            )
        })?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if text.trim().is_empty() {
        text = String::from_utf8_lossy(&output.stderr).into_owned();
    }
    let re = regex::Regex::new(spec.version_regex)
        .with_context(|| format!("compiling version_regex `{}`", spec.version_regex))?;
    let caps = re
        .captures(&text)
        .with_context(|| format!("no version match in {:?} output: {text:?}", spec.binary))?;
    let version = caps
        .get(1)
        .ok_or_else(|| anyhow::anyhow!("version_regex must have a capture group 1"))?
        .as_str()
        .to_string();
    Ok(version)
}

/// Outcome of running the chained-proxy probe at some Retry-After value.
#[derive(Debug)]
pub struct ProbeOutcome {
    /// Wall-clock duration of the full agent invocation.
    pub wall_clock: Duration,
    /// Agent process exit status code (None if signal-killed).
    pub exit_code: Option<i32>,
    /// First N bytes of agent stdout. Used for assertion that the
    /// expected reply (`"pong"`) showed up.
    pub stdout_head: String,
    /// First N bytes of agent stderr. Surfaced in probe-failure messages
    /// so diagnostics survive the test runner's stdout capture.
    pub stderr_head: String,
    /// `true` if the proxy's overload-retry warn line was observed in
    /// the middle proxy's stderr (i.e., the retry path actually fired).
    /// `false` means the test ran but bypassed the retry path entirely
    /// — possibly a regression in the proxy or a scenario mismatch.
    pub overload_retry_fired: bool,
}

impl ProbeOutcome {
    pub fn succeeded(&self, expected_reply: &str) -> bool {
        self.exit_code == Some(0)
            && self.stdout_head.to_lowercase().contains(&expected_reply.to_lowercase())
            && self.overload_retry_fired
    }
}

/// Run the chained-proxy probe at `retry_after_seconds` for `spec`.
///
/// Spawns the upstream and middle `llm-api-proxy` instances, posts a
/// session-routing configuration to the middle, invokes the agent, and
/// observes the result. Always cleans up child processes before
/// returning.
pub async fn run_probe(spec: &AgentSpec, retry_after_seconds: u32) -> Result<ProbeOutcome> {
    let tmpdir = tempfile::tempdir().context("creating tempdir for probe")?;
    let scenario_path = tmpdir.path().join("scenario.yaml");
    write_scenario(&scenario_path, retry_after_seconds)?;

    let upstream_port = pick_port()?;
    let middle_port = pick_port()?;
    let upstream_stderr = tmpdir.path().join("upstream.stderr");
    let middle_stderr = tmpdir.path().join("middle.stderr");

    let proxy_bin = locate_llm_api_proxy().context("locating llm-api-proxy binary")?;

    let upstream = std::process::Command::new(&proxy_bin)
        .arg("test-server")
        .arg("--port")
        .arg(upstream_port.to_string())
        .arg("--scenario-file")
        .arg(&scenario_path)
        .arg("--agent-type")
        .arg(spec.name)
        .stdout(Stdio::from(std::fs::File::create(&upstream_stderr)?))
        .stderr(Stdio::from(
            std::fs::OpenOptions::new().create(true).append(true).open(&upstream_stderr)?,
        ))
        .spawn()
        .context("spawning upstream test-server")?;

    let middle = std::process::Command::new(&proxy_bin)
        .arg("proxy")
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(middle_port.to_string())
        .arg("--provider")
        .arg(spec.middle_provider)
        .arg("--api-key")
        .arg("startup-placeholder")
        .stdout(Stdio::from(std::fs::File::create(&middle_stderr)?))
        .stderr(Stdio::from(
            std::fs::OpenOptions::new().create(true).append(true).open(&middle_stderr)?,
        ))
        .spawn()
        .context("spawning middle proxy")?;

    // Stash kill handles so we always cleanup even on early bail.
    struct KillOnDrop(Vec<std::process::Child>);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            for child in &mut self.0 {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    let _guard = KillOnDrop(vec![upstream, middle]);
    // Reborrow ports separately to avoid moving the children out of the guard.
    let upstream_port_ = upstream_port;
    let middle_port_ = middle_port;

    wait_for_health(middle_port_).await?;
    wait_for_health(upstream_port_).await?;

    // Register the session route on the middle proxy. auto_switch_enabled
    // must be true to engage the retry-loop wrapper.
    let upstream_headers: serde_json::Value = spec
        .upstream_extra_headers
        .iter()
        .copied()
        .chain(std::iter::once(("x-api-key", "upstream-stub")))
        .map(|(k, v)| (k.to_string(), serde_json::Value::String(v.to_string())))
        .collect::<serde_json::Map<_, _>>()
        .into();
    let prepare = serde_json::json!({
        "api_key": "test-session",
        "providers": [{
            "name": spec.middle_provider,
            "base_url": format!("http://127.0.0.1:{upstream_port_}"),
            "headers": upstream_headers,
        }],
        "model_mappings": [{
            "source_pattern": spec.model_source_pattern,
            "provider": spec.middle_provider,
            "model": spec.upstream_model,
        }],
        "default_provider": spec.middle_provider,
        "auto_switch_enabled": true,
    });
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build()?;
    let resp = client
        .post(format!("http://127.0.0.1:{middle_port_}/prepare-session"))
        .json(&prepare)
        .send()
        .await
        .context("POST /prepare-session")?;
    if !resp.status().is_success() {
        let body = resp.text().await.unwrap_or_default();
        bail!("prepare-session failed: {body}");
    }

    // Invoke the agent.
    let prompt = "say pong, please reply meaningfully so the scenario is matched as a real prompt";
    let mut cmd = std::process::Command::new(spec.binary);
    for arg in spec.print_args {
        cmd.arg(arg);
    }
    cmd.arg(prompt);
    cmd.env(
        spec.base_url_env,
        format!("http://127.0.0.1:{middle_port_}"),
    );
    cmd.env(spec.api_key_env, "test-session");
    for (k, v) in spec.extra_env {
        cmd.env(k, v);
    }

    let started = Instant::now();
    let output = tokio::task::spawn_blocking(move || cmd.output())
        .await
        .context("agent task join")?
        .context("running agent")?;
    let wall_clock = started.elapsed();

    drop(_guard);

    let stdout_head = head_bytes(&output.stdout, 1024);
    let stderr_head = head_bytes(&output.stderr, 2048);
    let middle_log = std::fs::read_to_string(&middle_stderr).unwrap_or_default();
    let overload_retry_fired = middle_log.contains("Honoring upstream capacity throttle");

    Ok(ProbeOutcome {
        wall_clock,
        exit_code: output.status.code(),
        stdout_head,
        stderr_head,
        overload_retry_fired,
    })
}

fn write_scenario(path: &Path, retry_after_seconds: u32) -> Result<()> {
    let yaml = format!(
        r#"name: agent-ttfb-tolerance-probe
description: Generated by tests/agent-ttfb-tolerance; do not edit by hand.
tags: [probe, retry-after]
timeline:
  - llmResponse:
      - error:
          errorType: rate_limit_exceeded
          statusCode: 429
          retryAfterSeconds: {retry_after_seconds}
          message: "Server is temporarily limiting requests"
  - llmResponse:
      - assistant:
          - [0, "pong"]
"#
    );
    std::fs::write(path, yaml).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}

fn pick_port() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

async fn wait_for_health(port: u16) -> Result<()> {
    let client = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(2)).build()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let url = format!("http://127.0.0.1:{port}/health");
    while Instant::now() < deadline {
        if let Ok(resp) = client.get(&url).send().await {
            if resp.status().is_success() {
                return Ok(());
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    bail!("health check timed out for port {port}");
}

fn head_bytes(b: &[u8], n: usize) -> String {
    let end = n.min(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn locate_llm_api_proxy() -> Result<PathBuf> {
    // Prefer the just-built workspace binary so the probe runs against
    // the local proxy changes, not a stale system install.
    if let Ok(repo_root) = std::env::var("CARGO_MANIFEST_DIR") {
        for profile in ["debug", "release"] {
            let candidate = PathBuf::from(&repo_root)
                .join("../..")
                .join("target")
                .join(profile)
                .join("llm-api-proxy");
            if candidate.exists() {
                return Ok(candidate);
            }
        }
    }
    if let Ok(path) = which::which("llm-api-proxy") {
        return Ok(path);
    }
    bail!("llm-api-proxy binary not found; build with `cargo build -p llm-api-proxy`")
}

/// Rewrite `validated_versions.rs` to append new entries inside the
/// `AGENT-TTFB-CACHE:BEGIN/END` markers, preserving everything outside
/// the markers verbatim. Idempotent: duplicate entries are skipped.
pub fn append_to_cache_file(cache_path: &Path, new_entries: &[Entry]) -> Result<()> {
    let original = std::fs::read_to_string(cache_path)
        .with_context(|| format!("reading {}", cache_path.display()))?;
    const BEGIN: &str = "// AGENT-TTFB-CACHE:BEGIN";
    const END: &str = "// AGENT-TTFB-CACHE:END";
    let begin = original
        .find(BEGIN)
        .ok_or_else(|| anyhow::anyhow!("missing {BEGIN} marker in {}", cache_path.display()))?;
    let end = original
        .find(END)
        .ok_or_else(|| anyhow::anyhow!("missing {END} marker in {}", cache_path.display()))?;
    if end <= begin {
        bail!(
            "end marker precedes begin marker in {}",
            cache_path.display()
        );
    }
    let head = &original[..begin];
    let tail = &original[end..];

    // Extract existing Entry blocks between markers to keep ordering and
    // skip duplicates.
    let block = &original[begin..end];
    let existing_keys: Vec<(String, String)> =
        VALIDATED.iter().map(|e| (e.agent.to_string(), e.version.to_string())).collect();

    let mut rendered_entries: Vec<String> = Vec::new();
    // Re-render existing entries to keep formatting consistent.
    for entry in VALIDATED {
        rendered_entries.push(format!(
            "    Entry {{\n        agent: {:?},\n        version: {:?},\n        max_ttfb_seconds: {},\n        validated_at: {:?},\n    }},",
            entry.agent, entry.version, entry.max_ttfb_seconds, entry.validated_at,
        ));
    }
    for new in new_entries {
        let key = (new.agent.to_string(), new.version.to_string());
        if existing_keys.iter().any(|k| k == &key) {
            continue;
        }
        rendered_entries.push(format!(
            "    Entry {{\n        agent: {:?},\n        version: {:?},\n        max_ttfb_seconds: {},\n        validated_at: {:?},\n    }},",
            new.agent, new.version, new.max_ttfb_seconds, new.validated_at,
        ));
    }

    let new_block = format!(
        "{BEGIN} — autogenerated; the test rewrites this block\n\
         // when a new (agent, version) pair passes its probe. Entries outside\n\
         // these markers will not be touched. Order is insertion order.\n\
         pub const VALIDATED: &[Entry] = &[\n\
         {}\n\
         ];\n\
         ",
        rendered_entries.join("\n"),
    );
    // Suppress unused-let warning when the explicit block prefix is the
    // BEGIN line (the head ends with a newline already; tail starts with
    // the END line).
    let _ = block;

    let combined = format!("{head}{new_block}{tail}");
    std::fs::write(cache_path, combined)
        .with_context(|| format!("writing {}", cache_path.display()))?;
    Ok(())
}
