// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hidden `ah agent static-hybrid` subcommand (SBI-H4).
//!
//! This is the launch-time wiring of the SBI-Hybrid engine
//! ([`ah_static_inject::run_hybrid_launch`]) into `ah`'s native agent launch —
//! the PARALLEL of [`crate::agent::static_supervise`] (the SHIPPED, DEFAULT
//! external ptrace execve-supervisor). It is selected only when the resolved
//! `static-syscall-interception-method` config knob is `hybrid`
//! (`AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid`); otherwise the supervisor
//! stays the default.
//!
//! ## What it does (vs. the supervisor)
//!
//! The supervisor stays attached as a persistent `PTRACE_SYSCALL` tracer and
//! rewrites each `execve` at its syscall-entry stop. The hybrid instead:
//!
//! 1. `spawn_and_inject` the freestanding hybrid shim `.so` (H1 installer +
//!    H2 exec-route policy + H3 seccomp backstop) into the agent at its entry
//!    stop;
//! 2. scan the agent's `.text` and **body-patch** its execve/execveat sites so
//!    the agent's OWN tool-exec is rewritten IN-PROCESS to the byte-identical
//!    `ah agent record --passthrough … -- <realprog> <args>` route (the
//!    in-tracee H2 policy reads the SAME `AH_CMDTRACE_*` env the supervisor
//!    renders from);
//! 3. arm the seccomp PC-range backstop with a USER_NOTIF listener exported to
//!    a thin notifier this process owns (for the rare scan-missed exec);
//! 4. **`PTRACE_DETACH`** — the agent runs patched + armed with NO persistent
//!    tracer, so there are no per-syscall stops on the common path.
//!
//! ## Process model
//!
//! Identical to static-supervise: this subcommand IS the PTY child; the agent
//! is its traced child inheriting fds 0/1/2. With `--pty-slave-fd <fd>` (the
//! `PtyRunningAgent::spawn` seam) it performs the SAME controlling-terminal
//! setup (`setsid` + `TIOCSCTTY` + `dup2`) so it is the session leader exactly
//! as the agent would have been. WITHOUT it (the `llm-api-proxy` seam, where
//! this process already inherited the recorder PTY as its stdio) it leaves the
//! terminal untouched.
//!
//! ## Fallback
//!
//! Loud fallback: if the hybrid shim is unavailable, ptrace is denied, or the
//! backstop cannot arm with no exec site patched, this bails with a distinct,
//! greppable error so the caller can fall back to the supervisor / ACP — never
//! runs the static agent un-intercepted.

use clap::Args;

/// `ah agent static-hybrid -- <agent-binary> <args…>` (hidden/internal).
#[derive(Args, Clone, Debug)]
pub struct StaticHybridArgs {
    /// When set, `dup2` this already-open PTY slave fd onto stdin/stdout/stderr
    /// and become its session leader (`setsid` + `TIOCSCTTY`) BEFORE spawning
    /// the traced agent — the same setup the direct PTY spawn does in its
    /// `pre_exec`. Omitted when this process already inherited the PTY as its
    /// stdio (the `llm-api-proxy` seam), so job control is left untouched.
    #[arg(long)]
    pub pty_slave_fd: Option<i32>,

    /// The agent binary followed by its argv (after `--`). `agent_argv[0]` is
    /// the binary path; the rest are its arguments.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 1..)]
    pub agent_argv: Vec<String>,
}

impl StaticHybridArgs {
    /// Run the hybrid launch to completion and exit with the agent's exit code.
    /// Never returns on success (calls `std::process::exit`).
    pub fn run(self) -> anyhow::Result<()> {
        #[cfg(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ))]
        {
            self.run_linux()
        }
        #[cfg(not(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )))]
        {
            anyhow::bail!(
                "ah agent static-hybrid is only supported on linux/x86_64 and linux/aarch64 \
                 (the ptrace inject+patch hybrid engine is Linux-only)"
            )
        }
    }

    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn run_linux(self) -> anyhow::Result<()> {
        use std::ffi::CString;
        use std::path::PathBuf;

        if self.agent_argv.is_empty() {
            anyhow::bail!("ah agent static-hybrid: missing agent binary after `--`");
        }

        // Establish the controlling terminal on THIS process when handed a fresh
        // PTY slave — mirroring `static-supervise` and `PtyRunningAgent::spawn`.
        if let Some(fd) = self.pty_slave_fd {
            // SAFETY: `fd` is an inherited-open PTY slave; runs once, before any
            // threads are spawned (the notifier thread is spawned later).
            unsafe {
                ah_recorder::setup_controlling_terminal(fd).map_err(|e| {
                    anyhow::anyhow!("static-hybrid: controlling-terminal setup failed: {e}")
                })?;
            }
        }

        // Locate the injectable hybrid shim `.so` (built by ah-static-inject's
        // build.rs, overridable via AH_HYBRID_SHIM_SO). Missing ⇒ LOUD fallback
        // to the shipped supervisor (which needs no injectable shim).
        let Some(shim) = ah_static_inject::hybrid_shim_path() else {
            // x86_64: LOUD fallback to the shipped ptrace supervisor (no shim
            // needed). aarch64: the supervisor engine is NOT ported, so there is
            // no fallback — FAIL LOUD so the caller falls back to ACP, never runs
            // the static agent un-intercepted.
            #[cfg(target_arch = "x86_64")]
            {
                tracing::warn!(
                    "static-hybrid: injectable hybrid shim `.so` unavailable (no AH_HYBRID_SHIM_SO \
                     and no build-time artifact) — falling back to the ptrace supervisor"
                );
                return self.fall_back_to_supervisor("hybrid shim `.so` unavailable");
            }
            #[cfg(target_arch = "aarch64")]
            {
                anyhow::bail!(
                    "static-hybrid: injectable hybrid shim `.so` unavailable (no AH_HYBRID_SHIM_SO \
                     and no build-time artifact) — cannot inject into a static (LD_PRELOAD-immune) \
                     agent on aarch64 (no ptrace-supervisor fallback ported); fall back to ACP"
                );
            }
        };

        let target = PathBuf::from(&self.agent_argv[0]);
        let argv: Vec<CString> = self
            .agent_argv
            .iter()
            .map(|a| CString::new(a.as_bytes()))
            .collect::<Result<_, _>>()
            .map_err(|e| anyhow::anyhow!("static-hybrid: NUL byte in agent argv: {e}"))?;
        use std::os::unix::ffi::OsStringExt as _;
        let envp: Vec<CString> = std::env::vars_os()
            .filter_map(|(k, v)| {
                let mut kv = k.into_vec();
                kv.push(b'=');
                kv.extend_from_slice(&v.into_vec());
                CString::new(kv).ok()
            })
            .collect();

        // A short, unique notifier socket path (under sun_path) for the
        // USER_NOTIF listener-fd handoff.
        let notify_sock =
            std::env::temp_dir().join(format!("ah-sbi-hybrid-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&notify_sock);

        let outcome =
            match ah_static_inject::run_hybrid_launch(&target, &argv, &envp, &shim, &notify_sock) {
                Ok(o) => o,
                Err(e) if e.is_permission_denied() => {
                    // ptrace is denied for BOTH the hybrid and the supervisor
                    // (they share the same PTRACE_TRACEME suspended start), so a
                    // supervisor fallback would fail identically — bail loudly so
                    // the caller falls back to ACP, never runs grok un-intercepted.
                    let _ = std::fs::remove_file(&notify_sock);
                    anyhow::bail!(
                        "static-hybrid: ptrace permission denied — cannot inject into a static \
                         (LD_PRELOAD-immune) agent on this host; fall back to ACP. Detail: {e}"
                    );
                }
                Err(e) => {
                    // Hybrid-specific failure (inject/scan/arm) — e.g. the agent
                    // wraps its static binary in a bwrap sandbox (grok), so the
                    // first exec is the wrapper, not the terminal static binary,
                    // and the hybrid's single-process inject cannot reach it. The
                    // shipped ptrace supervisor DOES follow the wrapper chain
                    // (PTRACE_O_TRACEEXEC over the whole tree), so fall back to it
                    // transparently: grok stays intercepted + green even under
                    // `AH_STATIC_SYSCALL_INTERCEPTION_METHOD=hybrid`. NEVER run the agent
                    // un-intercepted.
                    let _ = std::fs::remove_file(&notify_sock);
                    // x86_64: fall back to the ptrace supervisor (it follows the
                    // agent's wrapper chain). aarch64: no supervisor engine is
                    // ported, so FAIL LOUD — the caller falls back to ACP, never
                    // runs the static agent un-intercepted.
                    #[cfg(target_arch = "x86_64")]
                    {
                        tracing::warn!(
                            error = %e,
                            "static-hybrid: hybrid arming failed — falling back to the ptrace \
                             supervisor (which follows the agent's wrapper chain)"
                        );
                        return self.fall_back_to_supervisor(&format!("hybrid arming failed: {e}"));
                    }
                    #[cfg(target_arch = "aarch64")]
                    {
                        anyhow::bail!(
                            "static-hybrid: hybrid arming failed on aarch64 (no ptrace-supervisor \
                             fallback ported) — fail loud so the caller falls back to ACP, never \
                             run the static agent un-intercepted. Detail: {e}"
                        );
                    }
                }
            };
        let _ = std::fs::remove_file(&notify_sock);

        tracing::info!(
            sites_scanned = outcome.sites_scanned,
            exec_sites = outcome.exec_sites,
            patched = outcome.patched,
            backstop_armed = outcome.backstop_armed,
            missed_execs_observed = outcome.missed_execs_observed,
            missed_execs_routed = outcome.missed_execs_routed,
            exit_code = outcome.exit_code,
            "static-hybrid: agent completed"
        );
        // SBI-H4c mechanism breadcrumb (opt-in via AH_SBI_MECHANISM_LOG): record
        // that the PURE INJECT path ran (no supervisor fallback) with the patched
        // + armed facts, so a test can prove the mechanism, not just the marker.
        Self::mechanism_log(&format!(
            "INJECT sites_scanned={} exec_sites={} patched={} backstop_armed={} \
             missed_observed={} missed_routed={} exit_code={}",
            outcome.sites_scanned,
            outcome.exec_sites,
            outcome.patched,
            outcome.backstop_armed,
            outcome.missed_execs_observed,
            outcome.missed_execs_routed,
            outcome.exit_code,
        ));
        std::process::exit(outcome.exit_code);
    }

    /// LOUD fallback: run the SHIPPED ptrace execve-supervisor for this agent
    /// instead of the hybrid. Used when the hybrid cannot arm on this host/agent
    /// (e.g. a bwrap-sandboxed static binary like grok, whose first exec is the
    /// wrapper) — the supervisor follows the wrapper chain and keeps the agent
    /// intercepted, so the agent is NEVER run un-intercepted.
    ///
    /// `pty_slave_fd` is `None`: this process ALREADY established the controlling
    /// terminal (above), so the in-process supervisor must not redo `setsid` /
    /// `TIOCSCTTY` — it inherits our stdio exactly as the agent would have.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    fn fall_back_to_supervisor(self, reason: &str) -> anyhow::Result<()> {
        tracing::warn!(reason, "static-hybrid → static-supervise fallback engaged");
        Self::mechanism_log(&format!("FALLBACK reason={reason}"));
        let supervise = super::static_supervise::StaticSuperviseArgs {
            pty_slave_fd: None,
            agent_argv: self.agent_argv,
        };
        supervise.run()
    }

    /// Append a one-line mechanism breadcrumb to the file named by
    /// `AH_SBI_MECHANISM_LOG`, if set. This is an out-of-band proof channel (the
    /// inner static-hybrid process's tracing goes to the recorder PTY, not the
    /// parent test harness) so a test can assert the PURE INJECT path ran rather
    /// than the supervisor fallback. No-op when the env var is absent.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    fn mechanism_log(line: &str) {
        if let Ok(path) = std::env::var("AH_SBI_MECHANISM_LOG") {
            use std::io::Write as _;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}
