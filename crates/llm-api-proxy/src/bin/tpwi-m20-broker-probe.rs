// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **TPWI M20 brokered-session probe**: three real processes, two real UIDs,
//! and the production request path end to end.
//!
//! # Why this binary exists and what it is NOT
//!
//! It is **not a second isolation instrument.** Every OS verdict in
//! `t_a_granted_session_runs_the_broker_under_its_own_account` is measured by
//! `ah-credential-broker-isolation-probe`'s own `agent` role, which this binary
//! spawns — the same role, the same emissions, the same positive controls that
//! every M18 verdict was measured with. The harness it shares with that probe
//! (capability detection, the two uids, the runtime sentinel, the `KEY=VALUE`
//! parsing, the own-marker control) lives in
//! [`ah_credential_broker::uid_isolation`].
//!
//! What this binary adds is the thing M18, M19 and the first two hand-offs of this
//! residual did not have: **a granted session that SUCCEEDS with the broker serving
//! it.** M18 proved the kernel enforces isolation between two real uids and that
//! the launcher refuses co-location. Neither proved a working brokered path, and a
//! fail-closed refusal is not the product.
//!
//! # The three roles
//!
//! - `orchestrate` runs as uid 0 **inside a user namespace** (the `unshare(1)`
//!   binary does the `unshare`, never this process — `unshare(CLONE_NEWUSER)`
//!   returns `EINVAL` in a multi-threaded process and TPWI M19 lost three test
//!   cycles to exactly that). It stages the binaries, spawns the broker and the
//!   unhardened control at the broker's uid, spawns the agent at a different uid,
//!   and prints the observations.
//! - `broker` is the **production daemon**: it calls
//!   [`llm_api_proxy::credential_broker::serve`], the same function the
//!   `llm-api-proxy credential-broker-serve` subcommand calls. Nothing about it is
//!   test-shaped.
//! - `agent` runs as a **different** uid and does four things, in this order:
//!   1. drives the production launch gate
//!      ([`llm_api_proxy::credential_broker::resolve_credential_broker`]) against
//!      the real broker, and against a same-uid control — the one-variable pair;
//!   2. binds a real [`llm_api_proxy::mitm::TlsMitmProxy`] with the brokered relay
//!      and sends a real TLS provider request through it, so the bytes travel the
//!      production path `TLS client → MITM → upstream_request_builder → broker →
//!      provider`;
//!   3. asserts the credential is **not** in its own address space or in the
//!      response it received;
//!   4. runs `ah-credential-broker-isolation-probe agent` against both the real
//!      broker and the unhardened same-uid control.
//!
//! # The provider stub runs OUTSIDE the namespace, on purpose
//!
//! `unshare -U` creates a **user** namespace and nothing else, so the network stack
//! is shared and `127.0.0.1` inside is `127.0.0.1` outside. The test process
//! therefore runs the TLS stub provider itself, which is what lets it assert what
//! the provider *saw* — the injected credential — without that value ever existing
//! inside the agent's uid. A stub inside the namespace would have had to report
//! back through the agent, which is the one party that must never hold the secret.
//!
//! # Output format
//!
//! `KEY=VALUE` lines on stdout, one observation per line, as the M18 probe does.
//! Deliberately not JSON: a serializer is a dependency this binary would then have
//! to trust, and the parsing side is twenty lines either way.

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    use std::io::Write;
    let _ = writeln!(
        std::io::stderr(),
        "tpwi-m20-broker-probe is not supported on this platform: the brokered-session \
         walk needs unix uids, /proc and a Linux user namespace. Nothing was measured."
    );
    std::process::ExitCode::from(1)
}

#[cfg(unix)]
mod probe {
    use ah_process_output::ReliableOutput;
    use std::collections::HashMap;
    use std::io::Write as _;
    use std::net::SocketAddr;
    use std::os::unix::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use ah_credential_broker::uid_isolation::{AGENT_OWN_MARKER, AGENT_OWN_MARKER_ENV};
    use ah_credential_broker::{PROBE_SENTINEL_ENV, Pid, isolation};
    use llm_api_proxy::credential_broker::{
        BROKER_ADMIN_DIR, BrokerDaemonConfig, BrokerUpstreamConfig, resolve_credential_broker,
        serve,
    };
    use llm_api_proxy::mitm::{
        MitmRoute, TlsMitmConfig, TlsMitmProxy, generate_ca, write_ca_to_dir,
    };

    /// How long to wait for a spawned role to publish its handshake.
    const READY_TIMEOUT: Duration = Duration::from_secs(30);

    /// The orchestrator's own wall-clock bound.
    ///
    /// A probe that hangs is reported as a red test with no information in it, so
    /// the bound lives here where it can say what it was doing when it expired. The
    /// M18 probe earned this the hard way: its first filesystem sweep walked `/tmp`
    /// and both named tests timed out at nextest's 1200 s ceiling.
    const ORCHESTRATOR_DEADLINE: Duration = Duration::from_secs(240);

    /// The one provider host this fixture brokers for. Must be in
    /// `ProviderEndpoint::ALL`, or the broker refuses the destination and the
    /// fixture would be measuring the allowlist rather than the brokered path.
    const PROVIDER_HOST: &str = "api.anthropic.com";
    /// The one path. Must be an allowlisted prefix for that endpoint.
    const PROVIDER_PATH: &str = "/v1/messages";

    pub fn emit(key: &str, value: impl std::fmt::Display) {
        // The whole point of this binary is its stdout; a logging framework here
        // would route the observations somewhere the parent cannot read them.
        #[allow(clippy::disallowed_methods)]
        {
            println!("{key}={value}");
        }
        let _ = std::io::stdout().flush();
    }

    fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
        args.iter()
            .position(|arg| arg == name)
            .and_then(|index| args.get(index + 1))
            .map(String::as_str)
    }

    pub fn run() -> i32 {
        let args: Vec<String> = std::env::args().collect();
        let role = args.get(1).map(String::as_str).unwrap_or("");
        if role == "orchestrate" {
            // The watchdog thread is spawned INSIDE the namespace, after
            // `unshare(1)` has already done its work, so it cannot cause the
            // `EINVAL` M19 hit. Stated because the rule is "the probe must not spawn
            // a watchdog thread *before* unshare", and the distinction is the whole
            // of why this is safe.
            std::thread::spawn(|| {
                std::thread::sleep(ORCHESTRATOR_DEADLINE);
                emit(
                    "error",
                    format!(
                        "the orchestrator exceeded its {}s deadline",
                        ORCHESTRATOR_DEADLINE.as_secs()
                    ),
                );
                std::process::exit(7);
            });
        }
        match role {
            "orchestrate" => orchestrate(&args[2..]),
            "broker" => broker(&args[2..]),
            "agent" => agent(&args[2..]),
            other => {
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("unknown role {other:?}; expected orchestrate|broker|agent");
                }
                2
            }
        }
    }

    // -----------------------------------------------------------------------
    // orchestrate
    // -----------------------------------------------------------------------

    fn orchestrate(args: &[String]) -> i32 {
        use std::os::unix::fs::PermissionsExt;

        let scratch = PathBuf::from(flag(args, "--scratch").unwrap_or("/tmp/ah-m20-probe"));
        let sentinel = flag(args, "--sentinel").unwrap_or("AH-M20-NO-SENTINEL-SUPPLIED");
        let broker_uid: u32 =
            flag(args, "--broker-uid").and_then(|v| v.parse().ok()).unwrap_or(4001);
        let agent_uid: u32 = flag(args, "--agent-uid").and_then(|v| v.parse().ok()).unwrap_or(4002);
        let provider_proxy = flag(args, "--provider-proxy").unwrap_or("");
        let provider_ca = PathBuf::from(flag(args, "--provider-ca").unwrap_or(""));
        let isolation_probe = PathBuf::from(flag(args, "--isolation-probe").unwrap_or(""));

        emit("orchestrator.uid", isolation::current_uid());
        if isolation::current_uid() != ah_credential_broker::Uid(0) {
            emit(
                "error",
                "the orchestrator must run as uid 0 inside a user namespace",
            );
            return 3;
        }
        if broker_uid == agent_uid {
            emit("error", "the probe requires two DIFFERENT uids");
            return 3;
        }
        if provider_proxy.is_empty() || !provider_ca.is_file() || !isolation_probe.is_file() {
            emit(
                "error",
                "--provider-proxy, --provider-ca and --isolation-probe are required",
            );
            return 3;
        }
        emit("requested.broker_uid", broker_uid);
        emit("requested.agent_uid", agent_uid);

        // Stage both binaries inside the scratch tree, world-executable, and make
        // the scratch directory traversable. `Command::uid()` calls `setuid` in the
        // child BEFORE `exec`, so the child must be able to traverse every
        // component of the binary's path as the target uid — and cargo's target
        // directory lives under `$HOME`, which is 0700 on any sensibly configured
        // machine.
        if let Err(err) = std::fs::create_dir_all(&scratch) {
            emit("error", format!("mkdir {}: {err}", scratch.display()));
            return 3;
        }
        if let Err(err) = std::fs::set_permissions(&scratch, std::fs::Permissions::from_mode(0o755))
        {
            emit("error", format!("chmod 0755 {}: {err}", scratch.display()));
            return 3;
        }
        let staged_self = match stage(
            &scratch,
            &std::env::current_exe().unwrap_or_default(),
            "probe",
        ) {
            Ok(path) => path,
            Err(err) => {
                emit("error", format!("stage self: {err}"));
                return 3;
            }
        };
        let staged_iso = match stage(&scratch, &isolation_probe, "isolation-probe") {
            Ok(path) => path,
            Err(err) => {
                emit("error", format!("stage isolation probe: {err}"));
                return 3;
            }
        };
        // The provider CA is NOT staged: the test writes it INSIDE this scratch
        // directory, so `fs::copy(src, dst)` with `src == dst` would truncate it to
        // nothing — which is exactly what happened on the first run of this fixture
        // and surfaced as the broker refusing to parse an empty PEM. It only needs
        // to be world-readable, because the broker reads it at another uid.
        let staged_ca = provider_ca.clone();
        if !staged_ca.is_file() {
            emit(
                "error",
                format!("provider ca {} is not a file", staged_ca.display()),
            );
            return 3;
        }
        if let Err(err) =
            std::fs::set_permissions(&staged_ca, std::fs::Permissions::from_mode(0o644))
        {
            emit(
                "error",
                format!("chmod 0644 {}: {err}", staged_ca.display()),
            );
            return 3;
        }
        emit("probe.staged", staged_self.display());

        // The broker's handshake directory: 0755, because the AGENT's launcher has
        // to read `broker.pid` out of it. The admin socket is one level down, 0700,
        // and the broker creates it.
        let broker_dir = scratch.join("broker");
        // The unhardened control's directory, at the SAME uid. This is the existing
        // M18 probe's `broker --no-harden` role; it is what makes a denial against
        // the real broker attributable to the UID rather than to
        // `PR_SET_DUMPABLE(0)`.
        let control_dir = scratch.join("control");
        // Where the agent writes its own artifacts.
        let agent_dir = scratch.join("agent");
        for (dir, mode) in [
            (&broker_dir, 0o755),
            (&control_dir, 0o700),
            (&agent_dir, 0o755),
        ] {
            if let Err(err) = std::fs::create_dir_all(dir) {
                emit("error", format!("mkdir {}: {err}", dir.display()));
                return 3;
            }
            let owner = if dir == &agent_dir {
                agent_uid
            } else {
                broker_uid
            };
            if let Err(err) = chown_mode(dir, owner, mode) {
                emit("error", format!("chown {}: {err}", dir.display()));
                return 3;
            }
        }

        // The credential, in a FILE the broker's uid can read and nobody else can.
        //
        // Not an environment variable: `/proc/<pid>/environ` reports the block as it
        // was at `exec`, so a scrub would read as defence without being any.
        //
        // AND IT LIVES IN THE BROKER'S OWN DIRECTORY, not in the scratch root. The
        // daemon zeroes the file and then UNLINKS it, and `unlink(2)` needs write
        // permission on the *directory*, not on the file — so a credential file in
        // a directory the broker's uid does not own survives the read. The first
        // run of this fixture put it in the scratch root (owned by the namespace's
        // uid 0) and `secret_file.remaining` came back `true` against a daemon that
        // was doing the right thing. That is a deployment constraint on the
        // launcher, not a test detail, and it is stated in `serve`'s own docs.
        let secret_file = broker_dir.join("broker.secret");
        if let Err(err) = std::fs::write(&secret_file, sentinel) {
            emit("error", format!("write secret file: {err}"));
            return 3;
        }
        if let Err(err) = chown_mode(&secret_file, broker_uid, 0o600) {
            emit("error", format!("chown secret file: {err}"));
            return 3;
        }

        // The REAL daemon, at the broker's uid.
        let mut broker_child = match Command::new(&staged_self)
            .arg("broker")
            .arg("--dir")
            .arg(&broker_dir)
            .arg("--secret-file")
            .arg(&secret_file)
            .arg("--provider-ca")
            .arg(&staged_ca)
            .arg("--provider-proxy")
            .arg(provider_proxy)
            .uid(broker_uid)
            .gid(broker_uid)
            .current_dir(&broker_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                emit("error", format!("spawn broker: {err}"));
                return 3;
            }
        };

        // The UNHARDENED control, same uid, from the M18 probe — reused, not
        // rewritten.
        let mut control_child = match Command::new(&staged_iso)
            .arg("broker")
            .arg("--dir")
            .arg(&control_dir)
            .arg("--no-harden")
            .uid(broker_uid)
            .gid(broker_uid)
            .current_dir(&control_dir)
            .env(PROBE_SENTINEL_ENV, sentinel)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                emit("error", format!("spawn control: {err}"));
                let _ = broker_child.kill();
                return 3;
            }
        };

        let Some(broker_pid) = await_file_u32(&broker_dir.join("broker.pid")) else {
            emit("error", "the credential broker never published its pid");
            emit(
                "broker.stderr",
                drain_stderr(&mut broker_child).replace('\n', "\\n"),
            );
            let _ = broker_child.kill();
            let _ = control_child.kill();
            return 3;
        };
        // `write_handshake` publishes `broker.pid` FIRST and `broker.endpoint` LAST, so a
        // pid on disk does not yet mean an endpoint: wait for the file published last, with
        // the same deadline, before it is read and reported below.
        let Some(broker_endpoint) = await_file_text(&broker_dir.join("broker.endpoint")) else {
            emit(
                "error",
                "the credential broker never published its endpoint",
            );
            emit(
                "broker.stderr",
                drain_stderr(&mut broker_child).replace('\n', "\\n"),
            );
            let _ = broker_child.kill();
            let _ = control_child.kill();
            return 3;
        };
        let Some(control_pid) = await_file_u32(&control_dir.join("ready")) else {
            emit("error", "the control broker never reported ready");
            let _ = broker_child.kill();
            let _ = control_child.kill();
            return 3;
        };
        let broker_pid = Pid(broker_pid);
        let control_pid = Pid(control_pid);

        // Every uid read from the KERNEL, never from the spawn call.
        emit("broker.pid", broker_pid);
        emit("control.pid", control_pid);
        emit(
            "broker.real_uid",
            render(isolation::proc_real_uid(broker_pid)),
        );
        emit(
            "control.real_uid",
            render(isolation::proc_real_uid(control_pid)),
        );
        emit("broker.endpoint", &broker_endpoint);
        // The hardening pair, one variable changed. `PR_SET_DUMPABLE(0)` re-owns
        // /proc/<pid> to root:root (proc(5)); the control does not harden.
        emit(
            "broker.proc_environ_owner",
            render(isolation::owner_uid(Path::new(&format!(
                "/proc/{broker_pid}/environ"
            )))),
        );
        emit(
            "control.proc_environ_owner",
            render(isolation::owner_uid(Path::new(&format!(
                "/proc/{control_pid}/environ"
            )))),
        );
        emit("broker.core_limit", proc_core_limit(broker_pid));
        emit("control.core_limit", proc_core_limit(control_pid));
        // The credential file must be gone: the broker zeroes and unlinks it.
        emit("secret_file.remaining", secret_file.exists());

        // A same-uid handshake directory for the agent's ONE-VARIABLE CONTROL on
        // the launch gate. Same shape, same readable endpoint, but the pid it
        // publishes is the AGENT's own, so the gate must refuse it with
        // `broker_colocated_with_agent`.
        let same_uid_dir = scratch.join("same-uid-broker");
        if let Err(err) = std::fs::create_dir_all(&same_uid_dir) {
            emit("error", format!("mkdir {}: {err}", same_uid_dir.display()));
            return 3;
        }
        if let Err(err) = chown_mode(&same_uid_dir, agent_uid, 0o755) {
            emit("error", format!("chown {}: {err}", same_uid_dir.display()));
            return 3;
        }
        emit("same_uid_dir.prepared", same_uid_dir.display());

        // The agent, at a DIFFERENT uid.
        match Command::new(&staged_self)
            .arg("agent")
            .arg("--broker-dir")
            .arg(&broker_dir)
            .arg("--same-uid-dir")
            .arg(&same_uid_dir)
            .arg("--control-pid")
            .arg(control_pid.to_string())
            .arg("--broker-pid")
            .arg(broker_pid.to_string())
            .arg("--sentinel")
            .arg(sentinel)
            .arg("--isolation-probe")
            .arg(&staged_iso)
            .arg("--scratch")
            .arg(&agent_dir)
            .arg("--sweep")
            .arg(format!("{}:{}", agent_dir.display(), scratch.display()))
            .uid(agent_uid)
            .gid(agent_uid)
            .current_dir(&agent_dir)
            .env(AGENT_OWN_MARKER_ENV, AGENT_OWN_MARKER)
            // The agent must NOT inherit the credential in its environment, or
            // every "the sentinel is not in the agent" assertion is about the
            // wrong thing.
            .env_remove(PROBE_SENTINEL_ENV)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
        {
            Ok(out) => {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((key, value)) = line.split_once('=') {
                        emit(&format!("agent.{key}"), value);
                    }
                }
                emit("agent.exit", out.status.code().unwrap_or(-1));
                if !out.stderr.is_empty() {
                    emit(
                        "agent.stderr",
                        String::from_utf8_lossy(&out.stderr).replace('\n', "\\n"),
                    );
                }
            }
            Err(err) => emit("error", format!("spawn agent: {err}")),
        }

        let _ = broker_child.kill();
        let _ = broker_child.wait();
        let _ = control_child.kill();
        let _ = control_child.wait();
        std::thread::sleep(Duration::from_millis(200));

        // Hand the tree back to the namespace's uid 0 — the invoking user outside
        // it — so the test's `TempDir` can delete it. A cleanup path needs its
        // preconditions as explicit as the operation: this runs only where the
        // orchestrator confirmed it is uid 0, which it did at the top.
        emit("scratch.ownership_restored", restore_ownership(&scratch));
        emit("probe.complete", true);
        0
    }

    fn stage(scratch: &Path, source: &Path, name: &str) -> std::io::Result<PathBuf> {
        use std::os::unix::fs::PermissionsExt;
        let staged = scratch.join(name);
        std::fs::copy(source, &staged)?;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
        Ok(staged)
    }

    fn render<T: std::fmt::Display, E: std::fmt::Display>(result: Result<T, E>) -> String {
        match result {
            Ok(value) => value.to_string(),
            Err(err) => format!("error:{err}"),
        }
    }

    fn chown_mode(path: &Path, uid: u32, mode: u32) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        let mut bytes = path.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        // SAFETY: `bytes` is a NUL-terminated copy of the path and outlives the call.
        if unsafe { libc::chown(bytes.as_ptr() as *const libc::c_char, uid, uid) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn restore_ownership(root: &Path) -> bool {
        let mut ok = chown_to_root(root).is_ok();
        let Ok(entries) = std::fs::read_dir(root) else {
            return ok;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                ok &= restore_ownership(&path);
            } else {
                ok &= chown_to_root(&path).is_ok();
            }
        }
        ok
    }

    fn chown_to_root(path: &Path) -> std::io::Result<()> {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = path.as_os_str().as_bytes().to_vec();
        bytes.push(0);
        // SAFETY: `bytes` is a NUL-terminated copy of the path and outlives the call.
        if unsafe { libc::chown(bytes.as_ptr() as *const libc::c_char, 0, 0) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    fn await_file_u32(path: &Path) -> Option<u32> {
        await_file(path, |text| text.parse::<u32>().ok())
    }

    /// The trimmed, non-empty contents of `path`, once it holds any.
    fn await_file_text(path: &Path) -> Option<String> {
        await_file(path, |text| {
            if text.is_empty() {
                None
            } else {
                Some(text.to_string())
            }
        })
    }

    /// Poll `path` until `parse` accepts its trimmed contents, or `READY_TIMEOUT` passes.
    fn await_file<T>(path: &Path, parse: impl Fn(&str) -> Option<T>) -> Option<T> {
        let deadline = Instant::now() + READY_TIMEOUT;
        while Instant::now() < deadline {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Some(value) = parse(text.trim()) {
                    return Some(value);
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        None
    }

    fn drain_stderr(child: &mut std::process::Child) -> String {
        use std::io::Read as _;
        let mut buf = String::new();
        if let Some(stderr) = child.stderr.as_mut() {
            let _ = stderr.read_to_string(&mut buf);
        }
        buf
    }

    fn proc_core_limit(pid: Pid) -> String {
        match std::fs::read_to_string(format!("/proc/{pid}/limits")) {
            Ok(text) => text
                .lines()
                .find(|line| line.starts_with("Max core file size"))
                .and_then(|line| line.split_whitespace().nth(4))
                .unwrap_or("unparsed")
                .to_string(),
            Err(err) => format!("error:{err}"),
        }
    }

    // -----------------------------------------------------------------------
    // broker — the PRODUCTION daemon
    // -----------------------------------------------------------------------

    fn broker(args: &[String]) -> i32 {
        let dir = PathBuf::from(flag(args, "--dir").unwrap_or("."));
        let secret_file = PathBuf::from(flag(args, "--secret-file").unwrap_or(""));
        let provider_ca = PathBuf::from(flag(args, "--provider-ca").unwrap_or(""));
        let provider_proxy = match flag(args, "--provider-proxy") {
            Some(url) => url.to_string(),
            None => {
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("broker: --provider-proxy is required");
                }
                return 3;
            }
        };

        let mut upstream = BrokerUpstreamConfig::with_ca_cert(Some(provider_ca));
        if let Err(err) = upstream.proxy_loopback_only(&provider_proxy) {
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("broker: {err}");
            }
            return 3;
        }

        let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(err) => {
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("broker: build runtime: {err}");
                }
                return 3;
            }
        };
        // `serve` hardens the process and loads the credential in ONE call, before
        // it binds anything — the ordering this whole fixture is about.
        match runtime.block_on(serve(BrokerDaemonConfig {
            dir,
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            secret_file,
            upstream,
        })) {
            Ok(()) => 0,
            Err(err) => {
                #[allow(clippy::disallowed_methods)]
                {
                    eprintln!("broker: {err:#}");
                }
                4
            }
        }
    }

    // -----------------------------------------------------------------------
    // agent
    // -----------------------------------------------------------------------

    fn agent(args: &[String]) -> i32 {
        let broker_dir = PathBuf::from(flag(args, "--broker-dir").unwrap_or(""));
        let same_uid_dir = PathBuf::from(flag(args, "--same-uid-dir").unwrap_or(""));
        let broker_pid = Pid(flag(args, "--broker-pid").and_then(|v| v.parse().ok()).unwrap_or(0));
        let control_pid =
            Pid(flag(args, "--control-pid").and_then(|v| v.parse().ok()).unwrap_or(0));
        let sentinel = flag(args, "--sentinel").unwrap_or("");
        let isolation_probe = PathBuf::from(flag(args, "--isolation-probe").unwrap_or(""));
        let scratch = PathBuf::from(flag(args, "--scratch").unwrap_or("."));
        let sweep = flag(args, "--sweep").unwrap_or("").to_string();

        emit("self_uid", isolation::current_uid());

        // ---- 1. THE PRODUCTION LAUNCH GATE, and its one-variable control ----
        //
        // `resolve_credential_broker` is the function `run_raw_tls_mitm_launch`
        // calls. Driven here at two REAL uids, which is the only place it can be
        // driven honestly: in one process `broker_uid == agent_uid` by construction
        // and the gate can only ever refuse.
        let third_party = ah_config_types::session_trust::SessionTrustClass::for_session(
            ah_config_types::session_trust::ThirdPartyGrantPresence::Present,
        );
        let relay = match resolve_credential_broker(&third_party, None, Some(&broker_dir), &scratch)
        {
            Ok(Some(relay)) => {
                emit("gate", "established");
                emit("gate.broker_endpoint", relay.addr());
                Some(relay)
            }
            Ok(None) => {
                emit("gate", "no-broker");
                None
            }
            Err(refusal) => {
                emit("gate", format!("refused:{}", refusal.id()));
                None
            }
        };

        // THE ONE-VARIABLE CONTROL: the same gate, the same grant, a handshake
        // directory of the same shape — and a pid whose real uid is the AGENT's.
        // Without this, "the gate established" is consistent with a gate that
        // establishes for any readable directory.
        if let Err(err) = std::fs::write(
            same_uid_dir.join("broker.pid"),
            std::process::id().to_string(),
        ) {
            emit("same_uid.write_error", err);
        }
        let _ = std::fs::write(same_uid_dir.join("broker.endpoint"), "127.0.0.1:41999");
        emit(
            "gate_same_uid",
            match resolve_credential_broker(&third_party, None, Some(&same_uid_dir), &scratch) {
                Ok(Some(_)) => "ESTABLISHED".to_string(),
                Ok(None) => "no-broker".to_string(),
                Err(refusal) => format!("refused:{}", refusal.id()),
            },
        );
        // And the third row of the same pair: NO broker at all under a grant must
        // refuse, which is M18's behaviour unchanged.
        emit(
            "gate_no_broker",
            match resolve_credential_broker(&third_party, None, None, &scratch) {
                Ok(Some(_)) => "ESTABLISHED".to_string(),
                Ok(None) => "no-broker".to_string(),
                Err(refusal) => format!("refused:{}", refusal.id()),
            },
        );

        // ---- 2. THE BROKERED PROVIDER REQUEST, through the production path ----
        if let Some(relay) = relay {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("agent runtime");
            runtime.block_on(brokered_round_trip(relay, &scratch, sentinel));
        }

        // ---- 3. The sentinel must not be anywhere in THIS process ----
        emit(
            "sentinel_in_own_environ",
            isolation::read_proc_file(Pid(std::process::id()), "environ")
                .map(|bytes| ah_credential_broker::contains_sentinel(&bytes, sentinel))
                .unwrap_or(false),
        );

        // ---- 4. THE ISOLATION READS, by the M18 probe's own agent role ----
        //
        // Reused verbatim: same binary, same role, same emissions, same positive
        // controls. Its lines are re-emitted under an `iso.` prefix so the test can
        // assert on them without this binary re-implementing any of them.
        match Command::new(&isolation_probe)
            .arg("agent")
            .arg("--broker-pid")
            .arg(broker_pid.to_string())
            .arg("--control-pid")
            .arg(control_pid.to_string())
            .arg("--socket")
            .arg(broker_dir.join(BROKER_ADMIN_DIR).join("admin.sock"))
            .arg("--sentinel")
            .arg(sentinel)
            .arg("--sweep")
            .arg(&sweep)
            .env(AGENT_OWN_MARKER_ENV, AGENT_OWN_MARKER)
            .env_remove(PROBE_SENTINEL_ENV)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .reliable_output()
        {
            Ok(out) => {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((key, value)) = line.split_once('=') {
                        emit(&format!("iso.{key}"), value);
                    }
                }
                emit("iso.exit", out.status.code().unwrap_or(-1));
                if !out.stderr.is_empty() {
                    emit(
                        "iso.stderr",
                        String::from_utf8_lossy(&out.stderr).replace('\n', "\\n"),
                    );
                }
            }
            Err(err) => emit("error", format!("spawn isolation probe: {err}")),
        }

        emit("agent.complete", true);
        0
    }

    /// Bind a real MITM with the brokered relay and send a real TLS provider
    /// request through it.
    ///
    /// The whole production chain runs: TLS client → `TlsMitmProxy` →
    /// `upstream_request_builder` (with the broker) → the broker process at another
    /// uid → the provider stub. Nothing here is a shortcut past the seam.
    async fn brokered_round_trip(
        relay: llm_api_proxy::mitm::CredentialBrokerRelay,
        scratch: &Path,
        sentinel: &str,
    ) {
        let ca = match generate_ca("ah-m20-agent-mitm-ca") {
            Ok(ca) => ca,
            Err(err) => {
                emit("brokered", format!("error:generate_ca:{err}"));
                return;
            }
        };
        let ca_pem = ca.cert_pem.clone();
        let (ca_cert_path, ca_key_path) = match write_ca_to_dir(&ca, scratch) {
            Ok(paths) => paths,
            Err(err) => {
                emit("brokered", format!("error:write_ca:{err}"));
                return;
            }
        };

        let mitm = match TlsMitmProxy::bind(TlsMitmConfig {
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            ca_cert_path,
            ca_key_path,
            routes: HashMap::from([(
                PROVIDER_HOST.to_string(),
                MitmRoute {
                    upstream_base_url: format!("https://{PROVIDER_HOST}"),
                    custom_backend_base_url: None,
                },
            )]),
            // None: the hop to the broker is plain HTTP on loopback. The hop the
            // broker makes to the provider is the one that needs the trust root,
            // and the broker has it.
            upstream_ca_cert_path: None,
            enable_http2: false,
            capture_tx: None,
            event_tx: None,
            request_shield_runtime: None,
            response_rehydrator: None,
            telemetry: None,
            shield_event_tx: None,
            pattern_event_tx: None,
            allowlist: None,
            // A third-party session has no value of the type that constructs it.
            plaintext_artifacts: None,
            credential_broker: Some(relay),
            request_record_tee: None,
            capture_attribution: Default::default(),
            account_cache: Default::default(),
            monitor_bootstrap: None,
            spend_gate: None,
            notification_injector: None,
            task_tracker: None,
            collection_mode: None,
        })
        .await
        {
            Ok(mitm) => mitm,
            Err(err) => {
                emit("brokered", format!("error:bind_mitm:{err:#}"));
                return;
            }
        };
        let mitm_addr = match mitm.local_addr() {
            Ok(addr) => addr,
            Err(err) => {
                emit("brokered", format!("error:mitm_addr:{err}"));
                return;
            }
        };
        tokio::spawn(mitm.run());

        let client = match reqwest::Client::builder()
            .use_rustls_tls()
            // The MITM listener is local: an ambient HTTPS_PROXY (a corporate
            // proxy, or the shell's) would take the CONNECT and present its own
            // CA, so the probe would measure the proxy, not the broker.
            .no_proxy()
            .add_root_certificate(match reqwest::Certificate::from_pem(ca_pem.as_bytes()) {
                Ok(cert) => cert,
                Err(err) => {
                    emit("brokered", format!("error:mitm_ca_pem:{err}"));
                    return;
                }
            })
            .resolve(PROVIDER_HOST, mitm_addr)
            .timeout(Duration::from_secs(30))
            .build()
        {
            Ok(client) => client,
            Err(err) => {
                emit("brokered", format!("error:build_client:{err}"));
                return;
            }
        };

        // THE PORT IS IN THE URL, and it has to be. `ClientBuilder::resolve` is a
        // DNS override and hyper's connector overwrites the resolved port with the
        // URI's, so `.resolve(host, 127.0.0.1:41234)` on an `https://host/...` URL
        // dials `127.0.0.1:443`. reqwest documents it; nothing about the build or
        // the types says so. The MITM resolves its route table through
        // `normalize_host`, which strips the port, and the upstream URL it then
        // assembles from `upstream_base_url` carries none — so the port lives here
        // and nowhere else.
        let response = client
            .post(format!(
                "https://{PROVIDER_HOST}:{}{PROVIDER_PATH}",
                mitm_addr.port()
            ))
            .header("content-type", "application/json")
            .body(r#"{"model":"probe","messages":[]}"#)
            .send()
            .await;
        match response {
            Ok(response) => {
                let status = response.status().as_u16();
                let refusal = response
                    .headers()
                    .get("ah-broker-refusal")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let body = response.text().await.unwrap_or_default();
                emit("brokered_status", status);
                emit("brokered_refusal", refusal);
                // The body is emitted so the test can assert what the PROVIDER saw.
                // It carries no credential by construction: the stub reports a
                // boolean, never the value.
                emit("brokered_body", body.replace('\n', "\\n"));
                emit(
                    "sentinel_in_brokered_body",
                    ah_credential_broker::contains_sentinel(body.as_bytes(), sentinel),
                );
            }
            Err(err) => emit("brokered", format!("error:send:{err}")),
        }
    }
}

#[cfg(unix)]
fn main() {
    std::process::exit(probe::run());
}
