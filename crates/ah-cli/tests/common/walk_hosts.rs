// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The two machines of the Fleet-Connect M13 acceptance walk.
//!
//! Every milestone below M13 verifies one seam on one machine. The gate exists
//! to verify the seams' composition, and composition is only observable when
//! the second machine is genuinely a second machine.
//!
//! That constraint is not decorative. [`ah_device_id::DeviceId::derive`] hashes
//! the platform machine id together with the OS user id, and
//! `platform_machine_id()` reads `/usr/sbin/ioreg` on macOS and
//! `/etc/machine-id` on Linux by ABSOLUTE path, with no override. Two daemons
//! under two `AH_HOME`s on one machine therefore resolve to the SAME device id,
//! and the self-enroll route — idempotent per `(tenant, device_id)` — treats the
//! second as the first already enrolled. One fleet member, not two. Adding an
//! override so they could differ was considered and rejected: it would let the
//! gate pass while the very thing it certifies was faked, which is precisely
//! the failure `fleet_connect_e2e::AcceptancePath` was written to refuse.
//!
//! So host B is a real, separate operating system. [`RemoteHost`] drives it over
//! SSH and is deliberately told nothing about how that OS is hosted — a local
//! VM, a container, or a machine across the room are all the same to it. What it
//! needs is supplied by the environment (see [`RemoteHostConfig::from_env`]), and
//! when that is missing the walk FAILS rather than skipping: a gate that
//! quietly passed with one machine would be worse than one that is known not
//! to have run.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

// Both this module and the harness are pulled into a test binary with
// `#[path = "common/..."]`, which makes them siblings at the crate root rather
// than nesting one inside the other.
use crate::fleet_connect_harness::{TestLog, UserHost};

/// What a command produced, on either kind of host.
///
/// Not [`std::process::Output`]: over SSH the payload is already lossy-decoded
/// text, and synthesizing an `ExitStatus` for a remote exit code is not portable.
#[derive(Clone, Debug)]
pub struct HostOutput {
    /// The exit code, or `None` if the process was signalled.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl HostOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// One machine participating in the acceptance walk.
///
/// The walk is written once against this trait so that the sequence it asserts —
/// which is the thing under test — cannot drift between the two hosts. Only the
/// mechanics of reaching a machine differ, and those live in the implementations.
pub trait WalkHost {
    /// How this host is named in assertion messages, e.g. `"A"` or `"B"`.
    fn label(&self) -> &str;

    /// Run `ah` with these arguments on this host, recording it to the log.
    fn run_ah(&self, args: &[&str], log: &mut TestLog) -> Result<HostOutput>;

    /// Every `ah` invocation this host has made, including the daemon's own
    /// children. Backs the walk's "nothing enrolled by hand" assertion.
    fn invocations(&self) -> Result<Vec<String>>;

    /// The per-user daemon's PID, if it is running.
    fn daemon_pid(&self) -> Result<Option<u32>>;

    /// Stop this host's daemon the way a reboot would: without warning, and
    /// without letting it say Goodbye.
    ///
    /// The walk uses this for the "reboot-equivalent restart of B" step, where
    /// the point is that B comes back as the SAME executor. A graceful shutdown
    /// would exercise the Goodbye path instead, which M3 already covers and
    /// which is not what a reboot does.
    fn kill_daemon(&self, log: &mut TestLog) -> Result<()>;

    /// Bring this host's daemon back after [`WalkHost::kill_daemon`], the way a
    /// machine's service manager does after a reboot, and wait until it has
    /// written its pid file.
    ///
    /// The walk's restart step needs this because killing a daemon is only half
    /// a reboot. Without it the step asserted that the gateway ROW count had not
    /// fallen -- and rows are never deleted, so it passed against a host that
    /// never came back, and left the following logout step running against a
    /// machine with no daemon to tear anything down.
    fn start_daemon(&self, log: &mut TestLog) -> Result<()>;
}

// =============================================================================
// Host A — this machine
// =============================================================================

/// The local machine, wrapping the harness's existing [`UserHost`].
///
/// A newtype rather than an `impl WalkHost for UserHost` so that the trait stays
/// owned by the walk: `UserHost` is shared with the M2/M3 suites, and growing its
/// public surface for M13's benefit would couple them to a gate they do not run.
pub struct LocalHost {
    pub inner: UserHost,
    label: String,
}

impl LocalHost {
    pub fn new(inner: UserHost, label: impl Into<String>) -> Self {
        Self {
            inner,
            label: label.into(),
        }
    }
}

impl WalkHost for LocalHost {
    fn label(&self) -> &str {
        &self.label
    }

    fn run_ah(&self, args: &[&str], log: &mut TestLog) -> Result<HostOutput> {
        let output = self.inner.run_ah(args, log)?;
        Ok(HostOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    fn invocations(&self) -> Result<Vec<String>> {
        Ok(self.inner.invocations())
    }

    fn daemon_pid(&self) -> Result<Option<u32>> {
        Ok(self.inner.daemon_pid())
    }

    fn kill_daemon(&self, log: &mut TestLog) -> Result<()> {
        let Some(pid) = self.inner.daemon_pid() else {
            bail!("host {} has no running daemon to kill", self.label);
        };
        // SIGKILL rather than SIGTERM: see `WalkHost::kill_daemon`.
        let status = Command::new("kill")
            .arg("-KILL")
            .arg(pid.to_string())
            .status()
            .context("kill the local daemon")?;
        log.record(format!(
            "host {} daemon pid {pid} killed (status={:?})",
            self.label,
            status.code()
        ));
        Ok(())
    }

    fn start_daemon(&self, log: &mut TestLog) -> Result<()> {
        // Host A is not restarted by the walk today, but leaving this
        // unimplemented would make the first walk that does restart it fail
        // somewhere unhelpful. Same command and same readiness signal as the
        // remote host: `ah server start` writes the pid file.
        let mut child = self
            .inner
            .command()
            .arg("server")
            .arg("start")
            .arg("--no-access-point-loop")
            .stdout(log.stdio()?)
            .stderr(log.stdio()?)
            .spawn()
            .context("spawn the local daemon")?;

        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            if let Some(pid) = self.inner.daemon_pid() {
                log.record(format!("host {} daemon restarted as pid {pid}", self.label));
                // Deliberately not reaped here: the daemon must outlive this
                // call, and the harness's own teardown kills it by pid file.
                std::mem::forget(child);
                return Ok(());
            }
            if let Some(status) = child.try_wait().context("poll the local daemon")? {
                bail!(
                    "host {} daemon exited during restart: {status:?}",
                    self.label
                );
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = child.kill();
        bail!(
            "host {} daemon did not write a pid file within 90s of restart",
            self.label
        )
    }
}

// =============================================================================
// Host B — a real second operating system, reached over SSH
// =============================================================================

/// How to reach host B, and how host B reaches back.
///
/// Every field is supplied by the environment rather than discovered, because
/// the walk must not be in the business of guessing which of several plausible
/// VMs on a developer's machine is the one it may write to.
#[derive(Clone, Debug)]
pub struct RemoteHostConfig {
    /// The full SSH command prefix, already including user, host, port and any
    /// identity or `sudo`. Split on whitespace.
    ///
    /// Example:
    /// `sudo -n ssh -o ProxyCommand=none -p 31022 -i /etc/nix/builder_ed25519 builder@localhost`
    pub ssh: Vec<String>,
    /// Absolute path to the Linux `ah` binary ON host B.
    pub ah_bin: String,
    /// The directory on host B the walk may create and write under.
    pub root: String,
    /// The address host B uses to reach THIS machine's server — and which this
    /// machine can also reach, because both hosts dial the same advertised
    /// gateway.
    ///
    /// Use the host's **LAN address**. The `10.0.2.2` gateway that a
    /// qemu/vfkit guest sees looks like the host and is not: measured against
    /// the nix-darwin `linux-builder` VM, a connection to `10.0.2.2` on an
    /// arbitrary port is REFUSED, while the host's LAN address connects and
    /// arrives at the host bearing that same address as its source. Only the
    /// LAN address satisfies both hosts at once, which is what the single
    /// advertised gateway URL requires.
    pub host_addr: String,
}

/// Names of the variables [`RemoteHost::from_env`] reads.
///
/// # Staging the binary for `AH_WALK_REMOTE_AH`
///
/// Host B must run the same `ah` as host A -- the walk asserts it, because a
/// gate comparing a new client against an old one proves nothing about either.
/// Getting a matching binary onto host B is where this gate is expensive, and
/// the cost is entirely a function of host B's architecture:
///
/// - **x86_64-linux**: `nix build .#packages.x86_64-linux.ah` needs **9**
///   derivations built and 1721 paths fetched (771 MiB). Minutes. CI runs on
///   `[self-hosted, linux, x64]`, so the cache is populated for this system.
/// - **aarch64-linux**: the same build needs **709** derivations and fetches
///   nothing, because no CI job populates that system's cache. Hours, and it
///   wants a machine that is not also serving a CI runner.
///
/// There is no prebuilt aarch64 Linux `ah` to download either: the GitHub
/// release assets are x86_64 Linux, Windows, and macOS arm64 only.
///
/// So prefer an x86_64 host B. On an Apple Silicon workstation the
/// nix-darwin `linux-builder` is aarch64, which makes it the expensive choice
/// despite being the convenient one -- and a stale binary left on it is what
/// the version assertion in the walk exists to catch.
///
/// The durable home for this gate is a two-node NixOS test on the
/// `[self-hosted, linux, x64, kvm]` runners, next to
/// `nix/nixos-modules/tests/ah-access-point-test.nix` and run the same way
/// (`nix build .#checks.x86_64-linux.<test>`): multi-machine is native there,
/// and both nodes get their `ah` from the cache rather than from whatever a
/// developer last staged by hand.
pub const ENV_SSH: &str = "AH_WALK_REMOTE_SSH";
pub const ENV_AH_BIN: &str = "AH_WALK_REMOTE_AH";
pub const ENV_ROOT: &str = "AH_WALK_REMOTE_ROOT";
pub const ENV_HOST_ADDR: &str = "AH_WALK_HOST_ADDR";

impl RemoteHostConfig {
    /// Read the configuration, or explain precisely what is missing.
    ///
    /// Returns `Err` — never `None` and never a skip. The caller is expected to
    /// fail the test with this message, so it is written for someone who has
    /// just watched the gate refuse to run and needs to know what to set.
    pub fn from_env() -> Result<Self> {
        let mut missing = Vec::new();
        let get = |key: &str, missing: &mut Vec<String>| -> String {
            match std::env::var(key) {
                Ok(value) if !value.trim().is_empty() => value,
                _ => {
                    missing.push(key.to_string());
                    String::new()
                }
            }
        };

        let ssh = get(ENV_SSH, &mut missing);
        let ah_bin = get(ENV_AH_BIN, &mut missing);
        // These two have defensible defaults; the first two do not.
        let root =
            std::env::var(ENV_ROOT).unwrap_or_else(|_| "/tmp/ah-fleet-connect-walk".to_string());
        let host_addr = match std::env::var(ENV_HOST_ADDR) {
            Ok(value) if !value.trim().is_empty() => value,
            _ => match detect_lan_addr() {
                Some(addr) => addr,
                None => {
                    missing.push(ENV_HOST_ADDR.to_string());
                    String::new()
                }
            },
        };

        if !missing.is_empty() {
            bail!(
                "the M13 acceptance walk needs a SECOND REAL MACHINE and none was configured: \
                 {} unset.\n\
                 \n\
                 This is a hard failure on purpose. A gate that skipped when its second machine \
                 was missing would report success for a one-machine run, which is exactly the \
                 composition it exists to disprove.\n\
                 \n\
                 Set:\n  \
                 {ENV_SSH}   the full ssh command prefix reaching host B\n  \
                 {ENV_AH_BIN}    absolute path to the Linux `ah` binary on host B\n  \
                 {ENV_ROOT}  (optional) writable dir on host B, default {root}\n  \
                 {ENV_HOST_ADDR}    this machine's LAN address, as host B must dial it \
                 (auto-detected when omitted; NOT 10.0.2.2, which a guest cannot reach)\n\
                 \n\
                 Host B must be a different operating system with a different \
                 /etc/machine-id: a second AH_HOME on this machine derives the SAME device id \
                 and joins as one fleet member, not two.",
                missing.join(", ")
            );
        }

        Ok(Self {
            ssh: ssh.split_whitespace().map(str::to_string).collect(),
            ah_bin,
            root,
            host_addr,
        })
    }
}

/// A real second machine, driven over SSH.
pub struct RemoteHost {
    config: RemoteHostConfig,
    label: String,
    /// Paths on host B, all under `config.root`.
    ah_home: String,
    home: String,
    state: String,
    runtime: String,
    pid_file: String,
    control_sock: String,
    db_path: String,
    shim: String,
    invocations: String,
    /// The REST API key, when the server required one to bind non-loopback.
    api_key: Option<String>,
}

impl RemoteHost {
    /// Prepare host B: create the walk's directories and install the recording
    /// shim, leaving the machine ready for a `ah login` that has not run yet.
    pub fn prepare(config: RemoteHostConfig, label: impl Into<String>) -> Result<Self> {
        let label = label.into();
        let root = config.root.clone();
        let host = Self {
            ah_home: format!("{root}/ah-home"),
            home: format!("{root}/home"),
            state: format!("{root}/state"),
            runtime: format!("{root}/run"),
            pid_file: format!("{root}/client.pid"),
            control_sock: format!("{root}/c.sock"),
            db_path: format!("{root}/client.sqlite"),
            shim: format!("{root}/ah-shim"),
            invocations: format!("{root}/ah-invocations.log"),
            api_key: None,
            config,
            label,
        };

        // A fresh root every run: the walk's first step is "fresh install", and
        // a leftover enrollment from a previous run would make that a lie.
        //
        // The shim is written through a QUOTED heredoc rather than `printf`.
        // With `printf` the shim's own `%s` is consumed by the outer format
        // string and substituted away, leaving `printf "\n" "$*"` — a recorder
        // that silently writes blank lines. The walk's "nothing
        // enrolled by hand" assertion is a negative, so it would then pass no matter
        // what host B actually did, which is the one way a gate can be worse
        // than absent. A quoted heredoc expands nothing and arrives verbatim.
        let shim_body = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$AH_INVOCATION_LOG\"\nexec {} \"$@\"\n",
            host.config.ah_bin
        );
        host.sh(&format!(
            "set -eu\n\
             rm -rf {root}\n\
             mkdir -p {ah_home} {home} {state} {runtime}\n\
             cat > {shim} <<'AH_WALK_SHIM_EOF'\n\
             {shim_body}AH_WALK_SHIM_EOF\n\
             chmod 755 {shim}\n\
             : > {invocations}\n",
            root = shell_quote(&host.config.root),
            ah_home = shell_quote(&host.ah_home),
            home = shell_quote(&host.home),
            state = shell_quote(&host.state),
            runtime = shell_quote(&host.runtime),
            shim = shell_quote(&host.shim),
            invocations = shell_quote(&host.invocations),
        ))
        .context("prepare the remote walk root")?;

        Ok(host)
    }

    /// Present this REST API key on every `ah` host B runs.
    ///
    /// Host B reaches the server over a non-loopback address by definition,
    /// which is exactly the case where `ah server start` requires a credential,
    /// so without this every request from B is unauthenticated.
    pub fn with_api_key(mut self, key: Option<String>) -> Self {
        self.api_key = key;
        self
    }

    /// The address host B should be pointed at to reach this machine's server.
    pub fn server_url(&self, host_port: u16) -> String {
        format!("http://{}:{host_port}", self.config.host_addr)
    }

    /// Run a shell command on host B, failing on a non-zero exit.
    fn sh(&self, script: &str) -> Result<String> {
        let out = self.sh_raw(script)?;
        if !out.success() {
            bail!(
                "remote command failed on host {} (code={:?}): {script}\n--- stderr ---\n{}",
                self.label,
                out.code,
                out.stderr
            );
        }
        Ok(out.stdout)
    }

    /// Run a shell command on host B, returning its result whatever it is.
    fn sh_raw(&self, script: &str) -> Result<HostOutput> {
        let (program, args) =
            self.config.ssh.split_first().context("the remote ssh command is empty")?;
        let output = Command::new(program)
            .args(args)
            // One argument, so the remote login shell sees exactly this script
            // and local word-splitting cannot reinterpret it.
            .arg(script)
            .stdin(Stdio::null())
            .reliable_output()
            .with_context(|| format!("ssh to host {}", self.label))?;
        Ok(HostOutput {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    /// The environment every `ah` on host B runs under, mirroring [`UserHost::command`].
    fn env_prefix(&self, server_url: Option<&str>) -> String {
        let mut prefix = format!(
            "HOME={home} AH_HOME={ah_home} XDG_STATE_HOME={state} XDG_RUNTIME_DIR={runtime} \
             AH_DAEMON_PID_FILE={pid} AH_DAEMON_CONTROL_SOCK={sock} AH_DAEMON_DB_PATH={db} \
             AH_REST_PORT=0 AH_PREWARM_ENABLED=false AH_BIN={shim} AH_INVOCATION_LOG={log} \
             AH_INSECURE_TLS=1",
            home = self.home,
            ah_home = self.ah_home,
            state = self.state,
            runtime = self.runtime,
            pid = self.pid_file,
            sock = self.control_sock,
            db = self.db_path,
            shim = self.shim,
            log = self.invocations,
        );
        if let Some(url) = server_url {
            // Host B is told the server's address the way a user would be: as the
            // origin they sign in to. It is NOT told an executor id, a bootstrap
            // token or a QUIC URL — M6's anti-requirements apply to the walk too.
            prefix.push_str(&format!(" AH_REST_BASE_URL={url}"));
        }
        if let Some(key) = &self.api_key {
            // A credential is not an enrollment shortcut: it authenticates the
            // request, and host B still has to sign in and be admitted on its
            // own. M6's anti-requirements are about skipping the JOIN, not about
            // reaching the server unauthenticated.
            prefix.push_str(&format!(" AH_API_KEY={}", shell_quote(key)));
        }
        prefix
    }

    /// Run `ah` on host B with the server origin in scope.
    pub fn run_ah_against(
        &self,
        server_url: &str,
        args: &[&str],
        log: &mut TestLog,
    ) -> Result<HostOutput> {
        self.run_ah_inner(Some(server_url), args, log)
    }

    fn run_ah_inner(
        &self,
        server_url: Option<&str>,
        args: &[&str],
        log: &mut TestLog,
    ) -> Result<HostOutput> {
        // Each argument is quoted separately: the remote login shell would
        // otherwise re-split one containing a space, so the command reaching
        // host B would not be the command the walk asked for.
        let quoted: Vec<String> = args.iter().map(|arg| shell_quote(arg)).collect();
        let script = format!(
            "{} {} {}",
            self.env_prefix(server_url),
            shell_quote(&self.shim),
            quoted.join(" ")
        );
        let out = self.sh_raw(&script)?;
        log.record(format!(
            "[host {}] $ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}\n",
            self.label,
            args.join(" "),
            out.code,
            out.stdout,
            out.stderr
        ));
        Ok(out)
    }

    /// The device id host B derived, as the daemon sees it.
    ///
    /// Read from host B rather than computed here: the whole point of the second
    /// machine is that its identity comes from ITS kernel, and a locally computed
    /// expectation would be the same fiction the override would have been.
    pub fn machine_id(&self) -> Result<String> {
        Ok(self.sh("cat /etc/machine-id")?.trim().to_string())
    }

    /// Remove every trace of the walk from host B.
    pub fn cleanup(&self, log: &mut TestLog) -> Result<()> {
        let _ = self.kill_daemon(log);
        self.sh(&format!("rm -rf {}", self.config.root))?;
        log.record(format!("host {} cleaned up", self.label));
        Ok(())
    }
}

impl WalkHost for RemoteHost {
    fn label(&self) -> &str {
        &self.label
    }

    fn run_ah(&self, args: &[&str], log: &mut TestLog) -> Result<HostOutput> {
        self.run_ah_inner(None, args, log)
    }

    fn invocations(&self) -> Result<Vec<String>> {
        // `cat` of a file that may not exist yet is not a failure: before the
        // first command there is legitimately nothing to report.
        let out = self.sh_raw(&format!("cat {} 2>/dev/null || true", self.invocations))?;
        Ok(out.stdout.lines().map(str::to_string).collect())
    }

    fn daemon_pid(&self) -> Result<Option<u32>> {
        let out = self.sh_raw(&format!("cat {} 2>/dev/null || true", self.pid_file))?;
        let raw = out.stdout.trim();
        if raw.is_empty() {
            return Ok(None);
        }
        let parsed: serde_json::Value =
            serde_json::from_str(raw).context("parse the remote daemon pid file")?;
        let Some(pid) = parsed.get("pid").and_then(serde_json::Value::as_u64) else {
            return Ok(None);
        };
        // Liveness is decided on host B, where the pid means something.
        let alive = self.sh_raw(&format!("kill -0 {pid} 2>/dev/null && echo alive || true"))?;
        Ok(alive.stdout.contains("alive").then_some(pid as u32))
    }

    fn kill_daemon(&self, log: &mut TestLog) -> Result<()> {
        let Some(pid) = self.daemon_pid()? else {
            bail!("host {} has no running daemon to kill", self.label);
        };
        // SIGKILL: see `WalkHost::kill_daemon`.
        self.sh_raw(&format!("kill -KILL {pid} 2>/dev/null || true"))?;
        // The pid file outlives the process it named, and `daemon_pid` only
        // reports a pid it can signal -- so wait for the kill to land rather
        // than returning while the old daemon is still reaping.
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if self.daemon_pid()?.is_none() {
                log.record(format!("host {} daemon pid {pid} killed", self.label));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        bail!(
            "host {} daemon pid {pid} was still alive 30s after SIGKILL",
            self.label
        )
    }

    fn start_daemon(&self, log: &mut TestLog) -> Result<()> {
        // The same command the harness starts a per-user daemon with, detached
        // from this ssh session so it outlives the connection the way a
        // service manager's child does. `ah server start` is what writes the
        // pid file the rest of the walk reads.
        let script = format!(
            "{} nohup {} server start --no-access-point-loop >{} 2>&1 & echo started",
            self.env_prefix(None),
            shell_quote(&self.shim),
            shell_quote(&format!("{}/daemon-restart.log", self.config.root)),
        );
        self.sh_raw(&script)?;

        // Readiness is the pid file, not the ssh exit status: the command above
        // returns the moment the shell backgrounds it, which says nothing about
        // whether the daemon came up.
        let deadline = Instant::now() + Duration::from_secs(90);
        while Instant::now() < deadline {
            if let Some(pid) = self.daemon_pid()? {
                log.record(format!("host {} daemon restarted as pid {pid}", self.label));
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let tail = self
            .sh_raw(&format!(
                "tail -40 {}/daemon-restart.log 2>/dev/null || true",
                self.config.root
            ))
            .map(|out| out.stdout)
            .unwrap_or_default();
        bail!(
            "host {} daemon did not write a pid file within 90s of restart; log tail:\n{tail}",
            self.label
        )
    }
}

/// Where the walk's second host came from, for the run's own record.
pub fn describe_remote(config: &RemoteHostConfig) -> String {
    format!(
        "ssh={:?} ah={} root={} host_addr={}",
        config.ssh, config.ah_bin, config.root, config.host_addr
    )
}

/// The local `ah` binary, for callers that need to state it.
pub fn local_ah_bin() -> PathBuf {
    crate::fleet_connect_harness::ah_bin()
}

/// This machine's LAN address, as a second host would have to dial it.
///
/// Found by asking the routing table which local address is chosen to reach a
/// public address, which is the only portable way to pick one interface out of
/// several without sending anything: the UDP socket is never connected to a
/// peer that receives traffic.
fn detect_lan_addr() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("203.0.113.1:9").ok()?;
    let addr = socket.local_addr().ok()?.ip();
    (!addr.is_loopback() && !addr.is_unspecified()).then(|| addr.to_string())
}

/// Quote one value for a POSIX shell.
///
/// Single quotes make every character literal except `'` itself, which is
/// closed, escaped and reopened. Used rather than trusting that paths never
/// contain a space: they are built from a caller-supplied root, and a path that
/// re-split would send the walk's commands somewhere other than where it looks.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::shell_quote;

    #[test]
    fn quoting_survives_spaces_and_embedded_quotes() {
        assert_eq!(shell_quote("/tmp/plain"), "'/tmp/plain'");
        assert_eq!(shell_quote("/tmp/with space"), "'/tmp/with space'");
        // The awkward case: a literal single quote must not end the quoting.
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
