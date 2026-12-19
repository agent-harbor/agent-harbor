// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AH2 gate `t_ah_rest_direct_launch` and the AH4 part (3) isolation checks
//! driven through the direct-launch endpoints.
//!
//! Spec: `specs/REST-Service/Direct-Sandbox-Launch.md`.
//!
//! No test doubles: every test runs the real `ah` binary, lets
//! `ah sandbox --via-daemon` auto-start a real, isolated per-user daemon
//! (its own pid file, control socket, DB and ledger under a temp dir), and
//! launches jobs into real `ah sandbox` sandboxes. The raw REST calls go
//! to that same daemon.
//!
//! The harness fails closed on the host's own state. Every `ah` it runs gets a
//! fixture `HOME` (with `XDG_DATA_HOME` and `XDG_CONFIG_HOME` inside it), so a
//! default path resolves inside the test, and the snapshot daemon socket of
//! this checkout's own daemon (never the machine-wide `/run/agentharborfsd`,
//! whose daemon would snapshot the host's datasets). It refuses to run when it
//! cannot pin that socket, and every test ends with [`Harness::assert_no_leak`]:
//! nothing may appear under the fixture home's default daemon state, and no new
//! `ah_snapshot_branch` snapshot may appear on the host.
//!
//! Each test writes its full diagnostic trail to a unique log file under
//! `target/test-logs/sandbox_jobs_rest/`; on failure the path is printed.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use ah_process_output::ReliableWaitWithOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_rest_api_contract::sandbox_jobs::{
    CreateSandboxJobRequest, SandboxJob, SandboxJobList, SandboxJobOptions, SandboxJobState,
    SandboxSubstrate, SignedCapabilityManifest,
};
use ah_rest_server::sandbox_jobs::{CapabilitySigner, verify_signed_manifest};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// Per-test isolated daemon environment + log.
struct Harness {
    _tmp: tempfile::TempDir,
    /// Daemon state (DB, ledger, job workspaces), outside `/tmp` like a real
    /// daemon's `~/.local/state`.
    state: tempfile::TempDir,
    root: PathBuf,
    log_path: PathBuf,
    log: std::fs::File,
    client: reqwest::Client,
    base: Option<String>,
    /// The snapshot daemon socket every `ah` here is pinned to.
    snapshots_socket: String,
    /// The host's `ah_snapshot_branch` snapshots when the test started.
    snapshots_before: Option<Vec<String>>,
}

impl Harness {
    fn new(test: &str) -> Self {
        // Short /tmp path: the daemon's Unix sockets live under it.
        let tmp = tempfile::Builder::new().prefix("ah-sbj-").tempdir_in("/tmp").unwrap();
        let root = tmp.path().to_path_buf();
        for d in ["ah-home", "work", "home/.local/share", "home/.config"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_jobs_rest");
        std::fs::create_dir_all(&log_dir).unwrap();
        let log_path = log_dir.join(format!("{test}-{}.log", std::process::id()));
        let log = std::fs::File::create(&log_path).unwrap();
        let state = tempfile::Builder::new()
            .prefix("ah-sbj-state-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let snapshots_socket = isolated_snapshots_socket();
        Self {
            _tmp: tmp,
            state,
            root,
            log_path,
            log,
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            base: None,
            snapshots_socket,
            snapshots_before: host_branch_snapshots(),
        }
    }

    fn note(&mut self, msg: impl AsRef<str>) {
        let _ = writeln!(self.log, "{}", msg.as_ref());
    }

    fn fail(&mut self, msg: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", msg.as_ref()));
        let size = std::fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
        panic!(
            "{}\nfull log: {} ({} bytes)",
            msg.as_ref(),
            self.log_path.display(),
            size
        );
    }

    fn pid_file(&self) -> PathBuf {
        self.root.join("daemon.pid")
    }

    fn db_path(&self) -> PathBuf {
        self.state.path().join("daemon.sqlite")
    }

    /// The fixture `HOME` every `ah` here runs with.
    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    /// Fail if the run reached the host's own state: a daemon database (or
    /// anything else) under the fixture home's default Agent Harbor data
    /// directory, which only a launcher that fell back to defaults writes, or
    /// a new `ah_snapshot_branch` snapshot on the host.
    fn assert_no_leak(&mut self) {
        // Nothing at all: the daemon `--via-daemon` auto-starts logs inside its
        // AH_HOME (`ah_logging::daemon_log_path`), and before it did, it wrote
        // `daemon.log` here, the fake user's own log directory, which the
        // test-harness guard rightly refused (issues/2026-10-25-the-daemon-
        // log-ignores-the-daemons-isolated-state.org).
        let default_state = self.home().join(".local/share/agent-harbor");
        let listing = Command::new("find")
            .arg(&default_state)
            .args(["-type", "f"])
            .reliable_output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default();
        let unexpected: Vec<&str> = listing.lines().collect();
        if !unexpected.is_empty() {
            self.fail(format!(
                "a process fell back to the default daemon state under {}: {unexpected:?}",
                default_state.display()
            ));
        }
        if let (Some(before), Some(after)) = (&self.snapshots_before, host_branch_snapshots()) {
            let new: Vec<_> = after.iter().filter(|s| !before.contains(s)).cloned().collect();
            if !new.is_empty() {
                self.fail(format!("the run created host snapshots: {new:?}"));
            }
        }
    }

    /// `ah` with the isolated-daemon environment.
    fn ah(&self) -> Command {
        let mut cmd = Command::new(AH);
        cmd.current_dir(self.root.join("work"))
            .env("HOME", self.home())
            .env("XDG_DATA_HOME", self.home().join(".local/share"))
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &self.snapshots_socket)
            .env("AH_HOME", self.root.join("ah-home"))
            .env("XDG_STATE_HOME", self.state.path())
            .env("AH_DAEMON_PID_FILE", self.pid_file())
            .env("AH_DAEMON_CONTROL_SOCK", self.root.join("d.sock"))
            .env("AH_DAEMON_DB_PATH", self.db_path())
            .env("AH_REST_PORT", "0")
            .env("AH_PREWARM_ENABLED", "false")
            // The startup filesystem-resource reconcile walks the host's whole
            // ZFS inventory; on large hosts that alone exceeds the daemon
            // readiness budget and it is unrelated to sandbox jobs.
            .env("AH_FS_RECONCILE_ENABLED", "0")
            .env("AH_CMDTRACE_LOG", "0")
            .env("STACKABLE_HOOKS_LOG", "0")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .env_remove("AH_SANDBOX_VIA_DAEMON");
        cmd
    }

    /// Run `ah <args>` with `stdin`, returning (exit code, stdout).
    fn run_ah(&mut self, args: &[&str], stdin: &str) -> (i32, String) {
        let mut child = self
            .ah()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let out = child.reliable_wait_with_output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        self.note(format!(
            "$ ah {}\n-- exit {:?}\n-- stdout:\n{}\n-- stderr:\n{}",
            args.join(" "),
            out.status.code(),
            stdout,
            String::from_utf8_lossy(&out.stderr)
        ));
        (out.status.code().unwrap_or(-1), stdout)
    }

    /// REST base URL of the daemon `--via-daemon` auto-started.
    fn base(&mut self) -> String {
        if let Some(b) = &self.base {
            return b.clone();
        }
        let raw = std::fs::read_to_string(self.pid_file())
            .unwrap_or_else(|e| self.fail(format!("daemon pid file missing: {e}")));
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let host = v["rest"]["host"].as_str().unwrap_or("127.0.0.1").to_string();
        let port = v["rest"]["port"]
            .as_u64()
            .unwrap_or_else(|| self.fail("pid file has no REST port"));
        let base = format!("http://{host}:{port}");
        self.note(format!("daemon REST base: {base}"));
        self.base = Some(base.clone());
        base
    }

    async fn post_job(
        &mut self,
        req: &CreateSandboxJobRequest,
        idem: Option<&str>,
    ) -> (u16, serde_json::Value) {
        let url = format!("{}/api/v1/sandbox-jobs", self.base());
        let mut rb = self.client.post(url).json(req);
        if let Some(k) = idem {
            rb = rb.header("Idempotency-Key", k);
        }
        let resp = rb.send().await.unwrap();
        let status = resp.status().as_u16();
        let body: serde_json::Value = resp.json().await.unwrap_or_default();
        self.note(format!("POST {} -> {status} {body}", req.name));
        (status, body)
    }

    async fn get_json(&mut self, path: &str) -> (u16, serde_json::Value) {
        let url = format!("{}{path}", self.base());
        let resp = self.client.get(url).send().await.unwrap();
        let status = resp.status().as_u16();
        (status, resp.json().await.unwrap_or_default())
    }

    async fn delete(&mut self, key: &str) -> (u16, serde_json::Value) {
        let url = format!("{}/api/v1/sandbox-jobs/{key}", self.base());
        let resp = self.client.delete(url).send().await.unwrap();
        let status = resp.status().as_u16();
        let body = resp.json().await.unwrap_or_default();
        self.note(format!("DELETE {key} -> {status} {body}"));
        (status, body)
    }

    async fn logs(&mut self, id: &str, stream: &str) -> String {
        let url = format!(
            "{}/api/v1/sandbox-jobs/{id}/logs?stream={stream}",
            self.base()
        );
        self.client.get(url).send().await.unwrap().text().await.unwrap()
    }

    async fn wait_terminal(&mut self, id: &str, timeout: Duration) -> SandboxJob {
        let deadline = Instant::now() + timeout;
        loop {
            let (status, body) = self.get_json(&format!("/api/v1/sandbox-jobs/{id}")).await;
            if status != 200 {
                self.fail(format!("GET {id} -> {status} {body}"));
            }
            let job: SandboxJob = serde_json::from_value(body).unwrap();
            if job.state.is_terminal() {
                self.note(format!("job {id} terminal: {job:?}"));
                return job;
            }
            if Instant::now() > deadline {
                self.fail(format!("job {id} did not finish in {timeout:?}: {job:?}"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn stop_daemon(&mut self) {
        if let Ok(raw) = std::fs::read_to_string(self.pid_file()) {
            if let Some(pid) = serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|v| v["pid"].as_u64())
            {
                // SAFETY: plain syscall on the daemon this test started.
                unsafe { libc::kill(pid as i32, libc::SIGTERM) };
                let deadline = Instant::now() + Duration::from_secs(20);
                while Path::new(&format!("/proc/{pid}")).exists() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stop_daemon();
    }
}

/// The snapshot daemon socket the tests may use: the one this checkout's dev
/// environment names (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`, or the worktree's own
/// socket in dev mode). The machine-wide socket is refused: its daemon would
/// snapshot the host's datasets, `/home` among them.
fn isolated_snapshots_socket() -> String {
    ah_domain_types::test_harness::isolated_snapshots_socket()
        .unwrap_or_else(|refusal| panic!("{refusal}"))
        .to_string_lossy()
        .into_owned()
}

/// The host's `ah_snapshot_branch` ZFS snapshots, or `None` without `zfs`.
fn host_branch_snapshots() -> Option<Vec<String>> {
    let out = Command::new("zfs")
        .args(["list", "-H", "-t", "snapshot", "-o", "name"])
        .stderr(Stdio::null())
        .reliable_output()
        .ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains("ah_snapshot_branch"))
            .map(str::to_string)
            .collect()
    })
}

/// Same-user processes whose environment carries the job's owner tag.
fn tagged_processes(job_id: &str) -> Vec<u32> {
    let needle = format!("AH_SANDBOX_JOB_ID={job_id}");
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .map(|env| env.split(|b| *b == 0).any(|v| v == needle.as_bytes()))
                .unwrap_or(false)
        })
        .collect()
}

fn job_request(name: &str, argv: &[&str]) -> CreateSandboxJobRequest {
    CreateSandboxJobRequest {
        name: name.into(),
        substrate: SandboxSubstrate::LocalSandbox,
        command: argv.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

/// The probe every launch path runs: it reports what the sandbox lets it see
/// of a marker process on the host, whether it can signal it, echoes stdin,
/// and exits 3. (`ah sandbox` reports any failing command as exit 1 —
/// its stable CLI contract — so every path must observe 1, with the probe's
/// own code in the launcher's stderr.)
const PROBE: &str = r#"
marker="$1"; hostpid="$2"
vis=no
for f in /proc/[0-9]*/cmdline; do
  # Exact match: the probe's own argv also contains the marker string.
  if [ "$(tr '\0' ' ' < "$f" 2>/dev/null)" = "sleep $marker " ]; then vis=yes; fi
done
if kill -0 "$hostpid" 2>/dev/null; then sig=allowed; else sig=denied; fi
echo "marker_visible=$vis signal_host=$sig"
cat
exit 3
"#;

#[tokio::test(flavor = "multi_thread")]
async fn t_ah_rest_direct_launch() {
    let mut h = Harness::new("t_ah_rest_direct_launch");

    // A host process the sandboxes must neither see nor signal.
    let marker = format!("3600.{}", std::process::id());
    let mut host_marker = Command::new("sleep").arg(&marker).spawn().unwrap();
    let host_pid = host_marker.id().to_string();
    let probe_argv = [
        "sh",
        "-c",
        PROBE,
        "probe",
        marker.as_str(),
        host_pid.as_str(),
    ];

    // ---- 1. direct (in-process) CLI path ------------------------------------
    let direct_status_file = h.root.join("direct-command-status.json");
    let direct_status_arg = direct_status_file.to_string_lossy().into_owned();
    let mut direct_args = vec![
        "sandbox",
        "--mode",
        "static",
        "--no-escape",
        "--command-status-file",
        direct_status_arg.as_str(),
        "--",
    ];
    direct_args.extend_from_slice(&probe_argv);
    let direct = h.run_ah(&direct_args, "stdin-line\n");
    let direct_status: serde_json::Value = std::fs::read(&direct_status_file)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_else(|| h.fail("direct path wrote no --command-status-file record"));
    if direct_status != serde_json::json!({ "exitCode": 3 }) {
        h.fail(format!("direct command status: {direct_status}"));
    }

    // ---- 2. CLI via the (auto-started) daemon -------------------------------
    let mut via_args = vec!["sandbox", "--via-daemon", "--job-name", "cli-probe", "--"];
    via_args.extend_from_slice(&probe_argv);
    let via = h.run_ah(&via_args, "stdin-line\n");
    if !h.pid_file().exists() {
        h.fail("--via-daemon did not auto-start the daemon");
    }

    // ---- 3. raw REST -----------------------------------------------------------
    let mut req = job_request("rest-probe", &probe_argv);
    req.stdin = Some("stdin-line\n".into());
    req.working_directory = Some(h.root.join("work").to_string_lossy().into_owned());
    let (status, body) = h.post_job(&req, None).await;
    if status != 201 {
        h.fail(format!("REST launch -> {status} {body}"));
    }
    let id = body["id"].as_str().unwrap().to_string();
    let job = h.wait_terminal(&id, Duration::from_secs(120)).await;
    let rest = (job.exit_code.unwrap_or(-1), h.logs(&id, "stdout").await);
    // The launcher keeps its 0/1 contract in `exitCode`; the command's own
    // status is reported separately (spec § Exit codes).
    if (job.command_exit_code, job.command_signal) != (Some(3), None) {
        h.fail(format!(
            "REST command status: expected (Some(3), None), got ({:?}, {:?})",
            job.command_exit_code, job.command_signal
        ));
    }

    // ---- CLI-path ≡ REST-path ---------------------------------------------
    let expected = (
        1,
        "marker_visible=no signal_host=denied\nstdin-line\n".to_string(),
    );
    for (path, got) in [
        ("direct", &direct),
        ("cli --via-daemon", &via),
        ("raw REST", &rest),
    ] {
        if *got != expected {
            h.fail(format!("{path} path: expected {expected:?}, got {got:?}"));
        }
    }
    let _ = host_marker.kill();
    let _ = host_marker.wait();

    // A clean command is told apart from a failing one. (A signal death is
    // covered at the manager level, ah-rest-server sandbox_jobs tests: the
    // command runs as its PID namespace's init, which no signal from inside
    // the sandbox can kill, so it cannot be provoked from the probe itself.)
    for (name, argv, expected) in [
        ("rest-clean", &["true"][..], (Some(0), Some(0), None)),
        (
            "rest-fails",
            &["sh", "-c", "exit 7"][..],
            (Some(1), Some(7), None),
        ),
    ] {
        let mut r = job_request(name, argv);
        r.working_directory = Some(h.root.join("work").to_string_lossy().into_owned());
        let (status, body) = h.post_job(&r, None).await;
        if status != 201 {
            h.fail(format!("{name}: REST launch -> {status} {body}"));
        }
        let id = body["id"].as_str().unwrap().to_string();
        let job = h.wait_terminal(&id, Duration::from_secs(120)).await;
        let got = (job.exit_code, job.command_exit_code, job.command_signal);
        if job.state != SandboxJobState::Exited || got != expected {
            h.fail(format!(
                "{name}: expected exited {expected:?}, got {:?} {got:?}",
                job.state
            ));
        }
    }

    // ---- REST lifecycle -------------------------------------------------------
    // Signed capability manifest, verified against the daemon's own key file.
    let (status, body) = h.get_json("/api/v1/sandbox/capabilities").await;
    assert_eq!(status, 200, "{body}");
    let signed: SignedCapabilityManifest = serde_json::from_value(body).unwrap();
    let key = CapabilitySigner::load_or_generate(
        &h.db_path().parent().unwrap().join("sandbox-capability.key"),
    )
    .unwrap();
    let manifest = verify_signed_manifest(&signed, &key.verifying_key(), chrono::Utc::now())
        .unwrap_or_else(|e| h.fail(format!("manifest does not verify: {e:#}")));
    for label in ["ah-sandbox", "ah-substrate-local-sandbox", "linux"] {
        if !manifest.labels.iter().any(|l| l == label) {
            h.fail(format!(
                "manifest labels {:?} lack {label}",
                manifest.labels
            ));
        }
    }
    if manifest
        .labels
        .iter()
        .any(|l| l == "ah-substrate-vm" || l == "ah-substrate-cloud-vm")
    {
        h.fail("manifest advertises an unavailable substrate");
    }

    // vm / cloud-vm are explicitly unavailable until AH1/AH6.
    for substrate in [SandboxSubstrate::Vm, SandboxSubstrate::CloudVm] {
        let mut r = job_request("vm-job", &["true"]);
        r.substrate = substrate;
        let (status, body) = h.post_job(&r, None).await;
        if status != 501 || body["code"] != "substrate-unavailable" {
            h.fail(format!(
                "{substrate}: expected 501 substrate-unavailable, got {status} {body}"
            ));
        }
    }

    // A long-running labelled job: list, idempotency, name conflict, destroy.
    let mut long = job_request("runner-a", &["sh", "-c", "sleep 300 & sleep 300"]);
    long.labels.insert("garm-pool-id".into(), "pool-1".into());
    let (status, body) = h.post_job(&long, Some("idem-a")).await;
    assert_eq!(status, 201, "{body}");
    let long_id = body["id"].as_str().unwrap().to_string();
    let (status, replay) = h.post_job(&long, Some("idem-a")).await;
    assert_eq!(
        (status, replay["id"].as_str()),
        (200, Some(long_id.as_str())),
        "idempotent replay"
    );
    let (status, conflict) = h.post_job(&long, None).await;
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["existingJobId"], long_id.as_str());

    let (_, list) = h.get_json("/api/v1/sandbox-jobs?label=garm-pool-id%3Dpool-1").await;
    let list: SandboxJobList = serde_json::from_value(list).unwrap();
    assert_eq!(
        list.items.iter().map(|j| j.id.as_str()).collect::<Vec<_>>(),
        [long_id.as_str()]
    );
    assert_eq!(list.items[0].state, SandboxJobState::Running);
    let (status, by_name) = h.get_json("/api/v1/sandbox-jobs/runner-a").await;
    assert_eq!(
        (status, by_name["id"].as_str()),
        (200, Some(long_id.as_str()))
    );
    if tagged_processes(&long_id).is_empty() {
        h.fail("running job has no tagged processes on the host");
    }

    let (status, destroyed) = h.delete(&long_id).await;
    assert_eq!(
        (status, destroyed["state"].as_str()),
        (200, Some("destroyed")),
        "{destroyed}"
    );
    let leftovers = tagged_processes(&long_id);
    if !leftovers.is_empty() {
        h.fail(format!("residue after destroy: pids {leftovers:?}"));
    }
    let (status, again) = h.delete(&long_id).await;
    assert_eq!(
        (status, again["state"].as_str()),
        (200, Some("destroyed")),
        "idempotent destroy"
    );
    let token = destroyed["cleanupToken"].as_str().unwrap().to_string();
    let cleanup_url = format!("{}/api/v1/sandbox-jobs/cleanup", h.base());
    let resp: serde_json::Value = h
        .client
        .post(cleanup_url)
        .json(&serde_json::json!({ "cleanupToken": token }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resp["outcome"], "alreadyFreed");

    // `--detach` shares the path and returns the job immediately.
    let (code, out) = h.run_ah(
        &[
            "sandbox",
            "--detach",
            "--job-name",
            "detached",
            "--label",
            "k=v",
            "--",
            "sleep",
            "300",
        ],
        "",
    );
    assert_eq!(code, 0, "{out}");
    let detached: SandboxJob = serde_json::from_str(&out)
        .unwrap_or_else(|e| h.fail(format!("--detach output not a job: {e}")));
    assert_eq!(detached.state, SandboxJobState::Running);
    assert_eq!(detached.labels.get("k").map(String::as_str), Some("v"));
    let (status, _) = h.delete("detached").await;
    assert_eq!(status, 200);
    assert!(
        tagged_processes(&detached.id).is_empty(),
        "detached job left residue"
    );

    h.stop_daemon();
    h.assert_no_leak();
    h.note("PASS");
}

/// AH4 part (3): the isolation invariants, exercised through the direct-launch
/// endpoints the way the GARM provider launches jobs.
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_rest_direct_launch_isolation() {
    let mut h = Harness::new("t_ah_rest_direct_launch_isolation");
    // Bring the daemon up through the CLI path (auto-daemonize).
    let (code, _) = h.run_ah(&["sandbox", "--via-daemon", "--", "true"], "");
    assert_eq!(code, 0);

    // Same-port illusion: two concurrent jobs bind the same TCP and UDP port,
    // both succeed, and each reaches its own listener.
    let same_port = r#"
import socket, sys, time
tok = sys.argv[1]
t = socket.socket(); t.bind(("127.0.0.1", 47123)); t.listen(1)
u = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u.bind(("127.0.0.1", 47123))
print("bound", flush=True)
time.sleep(4)
c = socket.create_connection(("127.0.0.1", 47123)); s, _ = t.accept()
c.sendall(tok.encode()); tcp = s.recv(64).decode()
u2 = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); u2.sendto(tok.encode(), ("127.0.0.1", 47123))
udp = u.recv(64).decode()
print(f"tcp={tcp} udp={udp}", flush=True)
"#;
    let mut ids = Vec::new();
    for tok in ["job-one", "job-two"] {
        let r = job_request(&format!("port-{tok}"), &["python3", "-c", same_port, tok]);
        let (status, body) = h.post_job(&r, None).await;
        assert_eq!(status, 201, "{body}");
        ids.push((tok, body["id"].as_str().unwrap().to_string()));
    }
    // While both jobs hold the port, the host can still bind it too.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let host_tcp = std::net::TcpListener::bind("127.0.0.1:47123");
    let host_udp = std::net::UdpSocket::bind("127.0.0.1:47123");
    h.note(format!(
        "host bind while jobs run: tcp={:?} udp={:?}",
        host_tcp.is_ok(),
        host_udp.is_ok()
    ));
    for (tok, id) in &ids {
        let job = h.wait_terminal(id, Duration::from_secs(120)).await;
        let out = h.logs(id, "stdout").await;
        let err = h.logs(id, "stderr").await;
        if job.exit_code != Some(0) || out != format!("bound\ntcp={tok} udp={tok}\n") {
            h.fail(format!(
                "same-port job {tok}: exit {:?} stdout {out:?} stderr {err:?}",
                job.exit_code
            ));
        }
    }
    if host_tcp.is_err() || host_udp.is_err() {
        h.fail("jobs' port bindings leaked into the host network namespace");
    }
    drop((host_tcp, host_udp));

    // Job-vs-job process isolation: job B can neither see nor signal job A,
    // and A survives B's attempt.
    let marker_a = format!("3601.{}", std::process::id());
    let (status, body) = h.post_job(&job_request("victim", &["sleep", &marker_a]), None).await;
    assert_eq!(status, 201, "{body}");
    let victim_id = body["id"].as_str().unwrap().to_string();
    let victim_pids = tagged_processes(&victim_id);
    // The launcher chain plus the sleeper; the probe gets all of them.
    let victim_pid_list = victim_pids.iter().map(u32::to_string).collect::<Vec<_>>().join(" ");
    let attacker = format!(
        "vis=no; for f in /proc/[0-9]*/cmdline; do            [ \"$(tr '\\0' ' ' < \"$f\" 2>/dev/null)\" = \"sleep {marker_a} \" ] && vis=yes;          done; sig=denied; for p in {victim_pid_list}; do kill -KILL $p 2>/dev/null && sig=allowed; done;          echo \"victim_visible=$vis kill_victim=$sig\""
    );
    let (status, body) = h.post_job(&job_request("attacker", &["sh", "-c", &attacker]), None).await;
    assert_eq!(status, 201, "{body}");
    let attacker_id = body["id"].as_str().unwrap().to_string();
    h.wait_terminal(&attacker_id, Duration::from_secs(120)).await;
    let out = h.logs(&attacker_id, "stdout").await;
    if out != "victim_visible=no kill_victim=denied\n" {
        h.fail(format!(
            "job-vs-job isolation broken: {out:?} (victim pids {victim_pid_list})"
        ));
    }
    let (_, victim) = h.get_json(&format!("/api/v1/sandbox-jobs/{victim_id}")).await;
    if victim["state"] != "running" {
        h.fail(format!("victim job did not survive the attacker: {victim}"));
    }
    h.delete(&victim_id).await;
    if !tagged_processes(&victim_id).is_empty() {
        h.fail("victim left residue after destroy");
    }

    // Filesystem isolation (the parts the Linux sandbox enforces today) + no
    // residue: the job writes its workspace and a private /tmp, cannot write
    // the sealed system dirs, cannot reach the host's /tmp, its owned
    // workspace is removed, and no tagged process survives it. Writes to
    // `$HOME` and other host paths are covered by
    // `t_ah_rest_direct_launch_fs_isolation`.
    let host_tmp_dir = h.root.clone();
    let tmp_probe = format!("/tmp/ah-sbj-tmp-probe-{}", std::process::id());
    let fs_script = format!(
        "echo w > \"$PWD/inside\" && echo ok-workspace; \
         echo t > {tmp_probe} && echo ok-tmp; \
         if echo x > {host}/host-tmp-probe 2>/dev/null; then echo host-tmp-allowed; else echo host-tmp-denied; fi; \
         if echo x > /etc/ah-sbj-probe 2>/dev/null; then echo etc-write-allowed; else echo etc-write-denied; fi; \
         if echo x > /usr/ah-sbj-probe 2>/dev/null; then echo usr-write-allowed; else echo usr-write-denied; fi",
        host = host_tmp_dir.display(),
    );
    let (status, body) =
        h.post_job(&job_request("fs-probe", &["sh", "-c", &fs_script]), None).await;
    assert_eq!(status, 201, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    let job = h.wait_terminal(&id, Duration::from_secs(120)).await;
    let out = h.logs(&id, "stdout").await;
    h.note(format!("fs probe stdout: {out}"));
    assert_eq!(job.exit_code, Some(0), "{out}");
    for expect in [
        "ok-workspace",
        "ok-tmp",
        "host-tmp-denied",
        "etc-write-denied",
        "usr-write-denied",
    ] {
        if !out.contains(expect) {
            h.fail(format!("fs probe lacks {expect}: {out}"));
        }
    }
    for escaped in [
        host_tmp_dir.join("host-tmp-probe"),
        PathBuf::from(&tmp_probe),
        PathBuf::from("/etc/ah-sbj-probe"),
        PathBuf::from("/usr/ah-sbj-probe"),
    ] {
        if escaped.exists() {
            h.fail(format!(
                "a job write escaped to the host: {}",
                escaped.display()
            ));
        }
    }
    let workdir = h.db_path().parent().unwrap().join("sandbox-jobs").join(&id).join("work");
    if workdir.exists() {
        h.fail(format!("owned workspace not freed: {}", workdir.display()));
    }
    if !tagged_processes(&id).is_empty() {
        h.fail("exited job left tagged processes behind");
    }
    h.stop_daemon();
    h.assert_no_leak();
    h.note("PASS");
}

/// AH4 invariant 4 in full: a job must not be able to write any host path
/// outside its workspace — in particular the daemon user's `$HOME` and host
/// directories next to the workspace. Static mode is default-deny for writes
/// (agent-harbor#589, `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1).
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_rest_direct_launch_fs_isolation() {
    let mut h = Harness::new("t_ah_rest_direct_launch_fs_isolation");
    let (code, _) = h.run_ah(&["sandbox", "--via-daemon", "--", "true"], "");
    assert_eq!(code, 0);
    // The host home the jobs' daemon runs with (the fixture one): a probe
    // that escapes lands there, never in the real home.
    let home = h.home();
    let marker = format!("ah-sbj-escape-{}", std::process::id());
    let home_probe = home.join(&marker);
    let sibling_probe = h.state.path().join(&marker);
    let script = format!(
        "echo x > {home} 2>/dev/null; echo x > {sibling} 2>/dev/null; true",
        home = home_probe.display(),
        sibling = sibling_probe.display()
    );
    let (status, body) = h.post_job(&job_request("fs-escape", &["sh", "-c", &script]), None).await;
    assert_eq!(status, 201, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    h.wait_terminal(&id, Duration::from_secs(120)).await;
    let escaped: Vec<_> =
        [&home_probe, &sibling_probe].into_iter().filter(|p| p.exists()).collect();
    for p in &escaped {
        let _ = std::fs::remove_file(p);
    }
    if !escaped.is_empty() {
        h.fail(format!("job writes escaped to the host: {escaped:?}"));
    }
    h.stop_daemon();
    h.assert_no_leak();
    h.note("PASS");
}

/// The `local-sandbox` substrate runs a job with `allowContainers: false`,
/// which its launcher, `ah sandbox`, enforces (Sandbox-Spec § Backend
/// admission, SBP-M4): the job's command runs and cannot create a user
/// namespace (`unshare -U` fails). Control: the same job with
/// `allowContainers: true` creates one. No job option carries a value a
/// Linux `local` launch path leaves unenforced any more, so none is refused
/// as unenforced; `allowNestedSandbox: true` with `allowContainers: false`
/// is refused by the launcher (exit `2`, `sandbox_keys_conflict`) before
/// the command runs.
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_rest_job_with_containers_false_cannot_create_a_user_namespace() {
    let mut h = Harness::new("t_ah_rest_job_with_containers_false_cannot_create_a_user_namespace");
    let (code, _) = h.run_ah(&["sandbox", "--via-daemon", "--", "true"], "");
    assert_eq!(code, 0);
    let unshare = String::from_utf8_lossy(
        &std::process::Command::new("sh")
            .args(["-c", "command -v unshare"])
            .reliable_output()
            .expect("sh")
            .stdout,
    )
    .trim()
    .to_string();
    assert!(
        unshare.starts_with('/'),
        "this test needs unshare(1) on PATH"
    );
    let script = format!(
        "if {unshare} -U true 2>/dev/null; then echo userns=ok; else echo userns=denied; fi"
    );
    for (name, allow_containers, expected) in [
        ("containers-false", false, "userns=denied\n"),
        ("containers-true", true, "userns=ok\n"),
    ] {
        let mut req = job_request(name, &["sh", "-c", &script]);
        req.working_directory = Some(h.root.join("work").to_string_lossy().into_owned());
        req.sandbox = SandboxJobOptions {
            allow_containers: Some(allow_containers),
            ..SandboxJobOptions::default()
        };
        let (status, body) = h.post_job(&req, None).await;
        if status != 201 {
            h.fail(format!("{name}: REST launch -> {status} {body}"));
        }
        let id = body["id"].as_str().unwrap().to_string();
        let job = h.wait_terminal(&id, Duration::from_secs(120)).await;
        let stdout = h.logs(&id, "stdout").await;
        let stderr = h.logs(&id, "stderr").await;
        h.note(format!("{name}: stdout {stdout:?}\nstderr {stderr}"));
        if stdout != expected || job.exit_code != Some(0) {
            h.fail(format!(
                "{name}: expected {expected:?} from a job that exits 0: {job:?} {stdout:?}"
            ));
        }
    }
    // `allowNestedSandbox: true` cannot hold under `allowContainers: false`
    // (a nested sandbox starts by creating a user namespace): the launcher
    // refuses the job before its command runs, naming the flag with a
    // selection refusal's id, and the job fails rather than running without
    // one of the two.
    let name = "nested-without-containers";
    let mut req = job_request(name, &["sh", "-c", "echo command-ran"]);
    req.working_directory = Some(h.root.join("work").to_string_lossy().into_owned());
    req.sandbox = SandboxJobOptions {
        allow_containers: Some(false),
        allow_nested_sandbox: Some(true),
        ..SandboxJobOptions::default()
    };
    let (status, body) = h.post_job(&req, None).await;
    if status != 201 {
        h.fail(format!("{name}: REST launch -> {status} {body}"));
    }
    let id = body["id"].as_str().unwrap().to_string();
    let job = h.wait_terminal(&id, Duration::from_secs(120)).await;
    let stdout = h.logs(&id, "stdout").await;
    let stderr = h.logs(&id, "stderr").await;
    h.note(format!(
        "{name}: {job:?}\nstdout {stdout:?}\nstderr {stderr}"
    ));
    if stdout.contains("command-ran") || job.command_exit_code.is_some() {
        h.fail(format!("{name}: the command ran: {job:?} {stdout:?}"));
    }
    if matches!(job.exit_code, None | Some(0))
        || !stderr.contains("sandbox_keys_conflict")
        || !stderr.contains("--allow-nested-sandbox yes needs containers = true")
    {
        h.fail(format!(
            "{name}: not refused naming --allow-nested-sandbox: {job:?}\n{stderr}"
        ));
    }
    h.stop_daemon();
    h.assert_no_leak();
    h.note("PASS");
}

/// A job's launcher runs with its daemon's identity: the daemon's own
/// database, home, control socket and snapshot daemon, whatever the request
/// carries. Before this held, the launcher (a second `ah` with a cleared
/// environment) fell back to the user's real daemon database and to the
/// machine-wide snapshot daemon, which snapshotted the dataset holding the
/// job's working directory.
///
/// The daemon's job launcher is replaced (`AH_BIN`) by a script that records
/// its environment and exits without sandboxing anything, so this test reaches
/// no snapshot daemon and no database even when the property is broken.
#[tokio::test(flavor = "multi_thread")]
async fn t_ah_rest_job_launcher_runs_with_its_daemons_identity() {
    let mut h = Harness::new("t_ah_rest_job_launcher_runs_with_its_daemons_identity");
    let recorded = h.root.join("launcher-env");
    std::fs::create_dir_all(&recorded).unwrap();
    let launcher = h.root.join("recording-launcher.sh");
    ah_test_process_tree::write_executable(
        &launcher,
        format!(
            "#!/bin/sh\n# Record a job launcher's environment; pass anything else to ah.\n\
             if [ \"$1\" = sandbox ]; then env > '{dir}'/launcher-$$.env; exit 0; fi\n\
             exec '{ah}' \"$@\"\n",
            dir = recorded.display(),
            ah = AH
        ),
    )
    .unwrap();
    let mut via = h.ah();
    via.env("AH_BIN", &launcher)
        .args([
            "sandbox",
            "--via-daemon",
            "--job-name",
            "identity-cli",
            "--",
            "true",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let status = via.status().unwrap();
    h.note(format!("via-daemon probe exit: {status:?}"));
    if !h.pid_file().exists() {
        h.fail("--via-daemon did not auto-start the daemon");
    }
    // A request that names another database and the machine-wide socket.
    let mut request = job_request("identity-rest", &["true"]);
    request.env.insert(
        "AH_DAEMON_DB_PATH".into(),
        h.root.join("not-the-daemons.sqlite").to_string_lossy().into_owned(),
    );
    request.env.insert(
        "AH_FS_SNAPSHOTS_DAEMON_SOCKET".into(),
        "/run/agentharborfsd/ah-fs-snapshots-daemon".into(),
    );
    request.env.insert(
        "AH_DAEMON_CONTROL_SOCK".into(),
        h.root.join("not-the-daemons.sock").to_string_lossy().into_owned(),
    );
    let (status, body) = h.post_job(&request, None).await;
    if status != 201 {
        h.fail(format!("POST -> {status} {body}"));
    }
    let id = body["id"].as_str().unwrap().to_string();
    h.wait_terminal(&id, Duration::from_secs(60)).await;

    let envs: Vec<String> = std::fs::read_dir(&recorded)
        .unwrap()
        .flatten()
        .map(|e| std::fs::read_to_string(e.path()).unwrap())
        .collect();
    if envs.len() != 2 {
        h.fail(format!(
            "expected two recorded launchers, found {}",
            envs.len()
        ));
    }
    let expected = [
        (
            "AH_DAEMON_DB_PATH",
            h.db_path().to_string_lossy().into_owned(),
        ),
        ("AH_FS_SNAPSHOTS_DAEMON_SOCKET", h.snapshots_socket.clone()),
        (
            "AH_HOME",
            h.root.join("ah-home").to_string_lossy().into_owned(),
        ),
        (
            "AH_DAEMON_CONTROL_SOCK",
            h.root.join("d.sock").to_string_lossy().into_owned(),
        ),
    ];
    for env in &envs {
        for (key, value) in &expected {
            let line = format!("{key}={value}");
            if !env.lines().any(|l| l == line) {
                h.fail(format!("a job launcher ran without {line}:\n{env}"));
            }
        }
    }
    h.stop_daemon();
    h.assert_no_leak();
    h.note("PASS");
}
