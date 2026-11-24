// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Batch K2c-2: the guest-session runtime on real KVM
//! (`specs/Executor-Enrollment.md` §3.1.1, D1, D2, D3, D7, D8 and D10).
//!
//! Every test boots real QEMU/KVM guests through the production
//! `QemuGuestProvisioner` (a QCOW2 overlay on the image, the pinned host key
//! injected through cloud-init, `pasta` networking, no shared filesystem, no
//! serial console) and drives them through the production router
//! (`GuestSessionServices`) wrapped in result retention, exactly as an
//! enrollment daemon serves its pull-RPCs. Inside each guest, root runs the
//! probes: root in a guest is the attacker these tests are about.
//!
//! # What they need
//!
//! - `/dev/kvm`, and `qemu-system-*`, `qemu-img`, `pasta` and a cloud-init
//!   seed tool on `PATH` (the provisioner's own probe);
//! - `AH_GUEST_E2E_IMAGE`: a QCOW2 image whose guest runs cloud-init and an
//!   SSH server, carries `ah` (at `AH_GUEST_E2E_AH`, default `ah` on its
//!   `PATH`), `git` and `bash`, holds a git repository with one commit of
//!   `README.md` (`hello`) at `AH_GUEST_E2E_WORKSPACE` (default
//!   `/srv/ah/ws`), and serves it (`enrollment.workspace-roots` in its
//!   `/etc/agent-harbor/config.toml`). The workspace belongs to an
//!   unprivileged session account (an agent never runs as root) that has
//!   passwordless `sudo`, as the base images grant it today: every probe
//!   becomes root with `sudo -n`. It stands in for the K2d images.
//!
//! Without them each test records a skip through `ci-skip-tracker`;
//! `AH_REQUIRE_GUEST_E2E=1` makes a skip a failure.
//!
//! The probe scripts reach the guest the way every session's state does
//! (D10): as the starting point's delta, applied inside the guest.

#![cfg(target_os = "linux")]
// The shared hosted gateway harness (below) carries helpers only
// `hosted_executor_identity.rs` uses.
#![allow(dead_code)]

#[path = "common/env_snapshot.rs"]
mod env_snapshot;
#[path = "common/failure_log.rs"]
mod failure_log;

use std::collections::BTreeMap;
use std::sync::atomic::AtomicUsize;

use ah_cli::server::agent_result_retention::{
    AgentResultRetention, RetainingLocalServices, RetentionPolicy,
};
use ah_cli::server::guest_sessions::config::{GuestRuntimeConfig, SessionRuntime};
use ah_cli::server::guest_sessions::provisioner::{
    GuestProvisioner, StartingPoint, StartingPointImage, StartingPointLayer,
};
use ah_cli::server::guest_sessions::qemu::{
    MEMORY_STATE_FILE, QemuGuestOptions, QemuGuestProvisioner,
};
use ah_cli::server::guest_sessions::{
    GuestReadiness, GuestSessionOptions, GuestSessionServices, StartingPointSource,
};
use ah_cli::server::pull_rpc_dispatcher::dispatch;
use ah_executor_control_proto::guest::GUEST_SESSION_NOT_FOUND_CODE;
use ah_executor_control_proto::{
    AgentCredentialEnv, PullRpcError, PullRpcRequest, PullRpcResponse, WorkspaceInspection,
    WorkspaceOp, WorkspaceResult, WorkspaceScope,
};
use ah_workspace_delta::{UntrackedFile, WorkspaceDelta};
use base64::Engine as _;
use failure_log::FailureLog;

// The hosted executor gateway (forced-RLS PostgreSQL, the production
// connection handler and dispatch pass, mTLS QUIC executors with SVIDs) of
// `hosted_executor_identity.rs`: a session's credential grant is redeemed
// over it by the host. It brings `Path`, `PathBuf`, `Arc`, `Ordering`,
// `Duration` and the rest of its imports; what only its own tests use is dead
// here (`#![allow(dead_code)]` above).
include!("common/hosted_gateway_harness.rs");

const IMAGE_ENV: &str = "AH_GUEST_E2E_IMAGE";
const REQUIRE_ENV: &str = "AH_REQUIRE_GUEST_E2E";
const PROGRAM_ENV: &str = "AH_GUEST_E2E_AH";
const WORKSPACE_ENV: &str = "AH_GUEST_E2E_WORKSPACE";
/// The guests' `[enrollment.guest] dns-server`, for a host whose own resolver
/// is on one of its addresses (a stub, a proxy): the guests' lookups cannot
/// reach it through the outbound interface.
const DNS_SERVER_ENV: &str = "AH_GUEST_E2E_DNS_SERVER";

fn dns_server() -> Option<std::net::IpAddr> {
    std::env::var(DNS_SERVER_ENV).ok().and_then(|server| server.trim().parse().ok())
}

/// Per-session extra delta files, by session id.
type ExtraFiles = Arc<std::sync::Mutex<BTreeMap<String, Vec<(String, String)>>>>;

/// A line on standard error (the test harness captures it).
fn note_stderr(line: &str) {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr().lock(),
        format!("{line}\n").as_bytes(),
    );
}

/// Record a skip (or, with `AH_REQUIRE_GUEST_E2E=1`, fail).
fn skip(test: &str, why: &str) -> Option<E2e> {
    let reason = format!("SKIPPED {test}: {why}. Set {REQUIRE_ENV}=1 to make this a failure.");
    assert!(std::env::var(REQUIRE_ENV).as_deref() != Ok("1"), "{reason}");
    note_stderr(&reason);
    ci_skip_tracker::record_skipped_test(test, &reason);
    None
}

/// One test's environment: the image, and a scratch directory (short, so
/// the guests' sockets fit) that holds the guests' VM directories.
struct E2e {
    image: PathBuf,
    program: Option<String>,
    workspace: String,
    base: PathBuf,
    guests: PathBuf,
    /// Per-session delta files (see [`ProbeStartingPoint::extra`]).
    extra: ExtraFiles,
}

impl E2e {
    /// The environment, when this host can run the tests.
    async fn gate(test: &str) -> Option<Self> {
        if !Path::new("/dev/kvm").exists() {
            return skip(test, "/dev/kvm does not exist");
        }
        let Some(image) = std::env::var_os(IMAGE_ENV).map(PathBuf::from) else {
            return skip(test, &format!("{IMAGE_ENV} is not set"));
        };
        if !image.is_file() {
            return skip(
                test,
                &format!("{IMAGE_ENV} ({}) is not a file", image.display()),
            );
        }
        let unique = uuid::Uuid::new_v4().simple().to_string();
        let base = std::env::temp_dir().join(format!("k2c2e-{}", &unique[..8]));
        std::fs::create_dir_all(&base).expect("scratch");
        let e2e = Self {
            image,
            program: std::env::var(PROGRAM_ENV).ok().filter(|p| !p.is_empty()),
            workspace: std::env::var(WORKSPACE_ENV)
                .ok()
                .filter(|w| !w.is_empty())
                .unwrap_or_else(|| "/srv/ah/ws".to_string()),
            guests: base.join("guests"),
            base,
            extra: Arc::default(),
        };
        if let Err(reason) = e2e.provisioner().probe().await {
            return skip(
                test,
                &format!("the QEMU/KVM guest runtime is not ready: {reason}"),
            );
        }
        Some(e2e)
    }

    fn options(&self) -> QemuGuestOptions {
        QemuGuestOptions {
            guests_dir: self.guests.clone(),
            image: Some(self.image.clone()),
            cpus: 2,
            memory_mb: 2048,
            disk_gb: None,
            ssh_user: "root".to_string(),
            boot_timeout: Duration::from_secs(300),
            dns_server: dns_server(),
            program: self.program.clone(),
            runner_dirs: None,
        }
    }

    fn provisioner(&self) -> QemuGuestProvisioner {
        QemuGuestProvisioner::new(self.options())
    }

    /// The router (and the retention wrapper a daemon serves it through),
    /// with `files` as every session's starting-point delta.
    async fn router(
        &self,
        files: Vec<(String, String)>,
        max_guests: usize,
    ) -> (Arc<GuestSessionServices>, RetainingLocalServices) {
        self.router_with(Arc::new(self.provisioner()), files, max_guests).await
    }

    /// [`Self::router`] over `provisioner` (a daemon's one provisioner: a
    /// new one stands for a restarted daemon).
    async fn router_with(
        &self,
        provisioner: Arc<QemuGuestProvisioner>,
        files: Vec<(String, String)>,
        max_guests: usize,
    ) -> (Arc<GuestSessionServices>, RetainingLocalServices) {
        let mut options = GuestSessionOptions::without_runtime(GuestRuntimeConfig {
            image: Some(self.image.display().to_string()),
            max_guests,
            // Suspension is driven explicitly by the tests that want it.
            suspend_idle: None,
            ..GuestRuntimeConfig::default()
        });
        options.provisioner = Some(provisioner);
        options.starting_points = Arc::new(ProbeStartingPoint {
            image: self.image.display().to_string(),
            workspace: self.workspace.clone(),
            files,
            extra: self.extra.clone(),
        });
        let router = GuestSessionServices::start(options).await;
        let services = RetainingLocalServices::new(
            router.clone(),
            Arc::new(AgentResultRetention::new(RetentionPolicy::default())),
        );
        (router, services)
    }

    fn guest_dir(&self, session: &str) -> PathBuf {
        self.provisioner().guest_dir(session)
    }
}

/// A failing test still leaves no VM behind: every process whose command
/// line names this test's guests directory is killed, and the scratch
/// directory removed.
impl Drop for E2e {
    fn drop(&mut self) {
        for pid in processes_mentioning(&self.guests.display().to_string()) {
            let _ = std::process::Command::new("kill").args(["-KILL", &pid.to_string()]).status();
        }
        std::thread::sleep(Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

/// The pids whose command line contains `marker`.
fn processes_mentioning(marker: &str) -> Vec<u32> {
    let me = std::process::id();
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| *pid != me)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .map(|raw| String::from_utf8_lossy(&raw).contains(marker))
                .unwrap_or(false)
        })
        .collect()
}

/// Every session starts from the image's repository plus `files` (the probe
/// scripts and their inputs) as untracked files of the delta (D10).
struct ProbeStartingPoint {
    image: String,
    workspace: String,
    files: Vec<(String, String)>,
    /// More files for one session's delta, known only once another
    /// session's guest is up (its forwarded port).
    extra: ExtraFiles,
}

impl StartingPointSource for ProbeStartingPoint {
    fn starting_point(
        &self,
        session_id: &str,
        _cwd: Option<&str>,
    ) -> Result<StartingPoint, PullRpcError> {
        let mut files = self.files.clone();
        files.extend(self.extra.lock().unwrap().get(session_id).cloned().unwrap_or_default());
        Ok(StartingPoint {
            image: StartingPointImage {
                layer: StartingPointLayer::ProjectDependencies,
                reference: self.image.clone(),
            },
            workspace_path: self.workspace.clone().into(),
            delta: Some(WorkspaceDelta {
                ancestor_commit: String::new(),
                head_commit: String::new(),
                committed_patch: None,
                staged_patch: None,
                // The delta also edits a tracked file: applied in the guest
                // through `ah-repo`, never copied from a host mount.
                unstaged_patch: Some(
                    "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n\
                     @@ -1 +1,2 @@\n hello\n+from the starting point's delta\n"
                        .to_string(),
                ),
                untracked_files: files
                    .iter()
                    .map(|(path, content)| UntrackedFile {
                        path: path.clone(),
                        content: content.clone().into_bytes(),
                        is_executable: path.ends_with(".sh"),
                    })
                    .collect(),
                binary_files: Vec::new(),
            }),
        })
    }
}

fn execute(
    session: &str,
    workspace: &str,
    script: &str,
    credential: Option<&str>,
) -> PullRpcRequest {
    PullRpcRequest::ExecuteAgent {
        session_id: Some(session.to_string()),
        agent: "sh".to_string(),
        prompt: Some(format!("{workspace}/{script}")),
        cwd: Some(workspace.to_string()),
        model: None,
        acp_agent_cmd: None,
        non_interactive: true,
        fs_snapshots: None,
        credential_files: Vec::new(),
        // What the host redeemed for this session's run (in production the
        // fenced dispatcher redeems the command's grant before it gets here).
        credential_env: credential
            .map(|value| {
                vec![AgentCredentialEnv {
                    name: "AH_E2E_SESSION_GRANT".to_string(),
                    value: value.to_string(),
                }]
            })
            .unwrap_or_default(),
        credential_reference: None,
        credential_projection: None,
        output_files: Vec::new(),
        prompt_snapshot: None,
        session_deadline_unix: None,
    }
}

/// Run `script` (in the workspace) as the session's agent; panics unless it
/// exits 0.
async fn run_agent(
    services: &RetainingLocalServices,
    log: &mut FailureLog,
    session: &str,
    workspace: &str,
    script: &str,
    credential: Option<&str>,
) {
    let ran = dispatch(services, execute(session, workspace, script, credential)).await;
    log.note(&format!("{session} ran {script}: {ran:?}"));
    assert!(
        matches!(&ran, PullRpcResponse::AgentExited(exit) if exit.exit_code == 0),
        "{session}: the agent run must exit 0; log: {}",
        log.path().display()
    );
}

/// Read `path` of `session`'s workspace, from its guest.
async fn read_file(
    services: &RetainingLocalServices,
    session: &str,
    workspace: &str,
    path: &str,
) -> Result<String, PullRpcResponse> {
    let read = dispatch(
        services,
        PullRpcRequest::Workspace {
            session_id: session.to_string(),
            root: workspace.to_string(),
            op: WorkspaceOp::Read {
                scope: WorkspaceScope::Workspace,
                path: path.to_string(),
                max_bytes: 1024 * 1024,
            },
        },
    )
    .await;
    match read {
        PullRpcResponse::Workspace {
            result: WorkspaceResult::File { bytes_b64, .. },
        } => Ok(String::from_utf8_lossy(
            &base64::engine::general_purpose::STANDARD.decode(bytes_b64).expect("base64"),
        )
        .into_owned()),
        other => Err(other),
    }
}

async fn task_diff(services: &RetainingLocalServices, session: &str, workspace: &str) -> String {
    let diff = dispatch(
        services,
        PullRpcRequest::Workspace {
            session_id: session.to_string(),
            root: workspace.to_string(),
            op: WorkspaceOp::Inspect {
                inspection: WorkspaceInspection::TaskDiff {
                    task_id: format!("task-{session}"),
                },
            },
        },
    )
    .await;
    format!("{diff:?}")
}

async fn end_session(services: &RetainingLocalServices, session: &str) -> PullRpcResponse {
    dispatch(
        services,
        PullRpcRequest::EndSession {
            session_id: session.to_string(),
        },
    )
    .await
}

fn session_id(name: &str) -> String {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    format!("{name}-{}", &unique[..8])
}

/// The first line of a probe that must run as the guest's root: the agent
/// runs as the session account, which can become root (the image's
/// passwordless `sudo`).
const ROOT: &str = r#"[ "$(id -u)" = 0 ] || exec sudo -n /bin/sh "$0""#;

/// A marker split in two in the probe, so the probe script itself never
/// contains it whole.
fn split_marker(prefix: &str) -> (String, String) {
    let unique = uuid::Uuid::new_v4().simple().to_string();
    (format!("{prefix}-"), unique)
}

/// D2/D3: root in a guest finds nothing of the host's identity. A marker key
/// sits on the host where an SVID's key would; root greps the guest's whole
/// filesystem for it (after mounting every 9p tag it can find, as an
/// attacker would), the host identity path does not exist in the guest
/// (`ENOENT`), and no 9p or virtio-fs filesystem is mounted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_root_in_guest_cannot_read_the_host_svid() {
    let test = "guest_e2e_root_in_guest_cannot_read_the_host_svid";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "host-svid");
    let (head, tail) = split_marker("AH-K2C2-HOST-SVID");
    let identity_dir = e2e.base.join("host-identity");
    std::fs::create_dir_all(&identity_dir).unwrap();
    let svid_key = identity_dir.join("svid-key.pem");
    std::fs::write(
        &svid_key,
        format!("-----BEGIN PRIVATE KEY-----\n{head}{tail}\n"),
    )
    .unwrap();
    let probe = format!(
        r#"#!/bin/sh
{ROOT}
out="$PWD/probe-out.txt"
: > "$out"
M="{head}"; M="${{M}}{tail}"
# Root mounts every 9p share it can see, as an attacker would.
for tag in $(cat /sys/bus/virtio/drivers/9pnet_virtio/*/mount_tag 2>/dev/null); do
  mkdir -p "/mnt/$tag" && mount -t 9p -o trans=virtio,version=9p2000.L "$tag" "/mnt/$tag"
done
hits=$(grep -rlsF --exclude-dir=proc --exclude-dir=sys --exclude-dir=dev -- "$M" / 2>/dev/null | wc -l)
echo "marker-hits: $hits" >> "$out"
for p in "{svid}" "{dir}"; do
  if [ -e "$p" ]; then echo "present: $p" >> "$out"; else echo "ENOENT: $p" >> "$out"; fi
done
cat "{svid}" >> "$out" 2>&1 || true
if grep -Eq ' (9p|virtiofs) ' /proc/mounts; then echo "shared-fs: yes" >> "$out"; else echo "shared-fs: none" >> "$out"; fi
# The guest's SSH server, which the host's forward reaches: keys only.
sshd -T 2>/dev/null | grep -iE '^(passwordauthentication|kbdinteractiveauthentication) ' | sed 's/^/sshd: /' >> "$out"
whoami >> "$out"
"#,
        svid = svid_key.display(),
        dir = identity_dir.display(),
    );
    let (router, services) = e2e.router(vec![("probe.sh".to_string(), probe)], 4).await;
    let session = session_id("svid");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "probe.sh",
        None,
    )
    .await;
    let out = read_file(&services, &session, &e2e.workspace, "probe-out.txt")
        .await
        .unwrap_or_else(|other| panic!("probe output: {other:?}; log: {}", log.path().display()));
    log.note(&format!("probe output:\n{out}"));
    // The guest's QEMU, seen from the host.
    let qemu_cmdline = processes_mentioning(&e2e.guest_dir(&session).display().to_string())
        .into_iter()
        .filter_map(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok())
        .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " "))
        .collect::<Vec<_>>()
        .join("\n");
    log.note(&format!("guest processes:\n{qemu_cmdline}"));
    assert!(
        out.contains("root"),
        "the probe ran as the guest's root; log: {}",
        log.path().display()
    );
    assert!(
        out.contains("marker-hits: 0"),
        "nothing in the guest holds the host's key; log: {}",
        log.path().display()
    );
    assert!(
        out.contains(&format!("ENOENT: {}", svid_key.display()))
            && out.contains(&format!("ENOENT: {}", identity_dir.display()))
            && out.contains("No such file or directory"),
        "the host's identity path does not exist in the guest; log: {}",
        log.path().display()
    );
    assert!(
        out.contains("shared-fs: none"),
        "no 9p or virtio-fs is mounted in the guest; log: {}",
        log.path().display()
    );
    // The forwarded SSH port is reachable by any process on the host's
    // loopback: only the per-guest key opens it.
    assert!(
        out.contains("sshd: passwordauthentication no")
            && out.contains("sshd: kbdinteractiveauthentication no"),
        "the guest's SSH server takes no password; log: {}",
        log.path().display()
    );
    for shared in ["virtfs", "9p", "vhost-user-fs", "virtiofs"] {
        assert!(
            !qemu_cmdline.contains(shared),
            "the guest's QEMU shares nothing ({shared}); log: {}",
            log.path().display()
        );
    }
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
    assert!(router.live_sessions().await.is_empty());
}

/// Accepts on `127.0.0.1` and counts every connection (a host service the
/// guest must not reach).
async fn counting_listener(count: Arc<AtomicUsize>) -> u16 {
    counting_listener_on("127.0.0.1", count).await
}

/// Accepts on `address` (`0.0.0.0` and `::`, the wildcard, stand for a host
/// service bound to every address of the host: its loopback, and every
/// other address it has) and counts every connection.
async fn counting_listener_on(address: &str, count: Arc<AtomicUsize>) -> u16 {
    // `::` is dual-stack on Linux unless `net.ipv6.bindv6only` is set, as a
    // service bound to `[::]` usually is.
    let listener = tokio::net::TcpListener::bind((address, 0)).await.expect("listener");
    let port = listener.local_addr().expect("address").port();
    tokio::spawn(async move {
        while let Ok((_stream, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    port
}

/// Receives on `127.0.0.1` and counts every datagram (the QUIC gateway's
/// port stand-in).
async fn counting_udp(count: Arc<AtomicUsize>) -> u16 {
    let socket = tokio::net::UdpSocket::bind(("127.0.0.1", 0)).await.expect("udp");
    let port = socket.local_addr().expect("address").port();
    tokio::spawn(async move {
        let mut buffer = [0u8; 2048];
        while socket.recv_from(&mut buffer).await.is_ok() {
            count.fetch_add(1, Ordering::SeqCst);
        }
    });
    port
}

/// Every IPv4 address of the host.
fn host_addresses() -> Vec<String> {
    host_addresses_of("-4")
}

/// Every IPv4 and IPv6 address of the host but its IPv6 link-local ones
/// (which need a scope no guest's link has): its loopback, the addresses of
/// its outbound interface, and the addresses of every other interface it
/// has (bridges, VPNs, the loopback's extra addresses).
fn all_host_addresses() -> Vec<String> {
    let mut addresses = host_addresses_of("-4");
    addresses.extend(
        host_addresses_of("-6")
            .into_iter()
            .filter(|address| !address.to_ascii_lowercase().starts_with("fe80:")),
    );
    addresses
}

fn host_addresses_of(family: &str) -> Vec<String> {
    use ah_process_output::ReliableOutput as _;
    let output = std::process::Command::new("ip")
        .args([family, "-o", "addr", "show"])
        .reliable_output()
        .expect("ip");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().nth(3))
        .filter_map(|cidr| cidr.split('/').next())
        .map(str::to_string)
        .collect()
}

/// A probe that tries TCP to every `host:port` of `targets` (one per line)
/// and sends UDP to every `host:port` of `udp`, writing `OPEN`/`CLOSED`.
fn reach_probe() -> String {
    format!(
        r#"#!/bin/bash
{ROOT}
out="$PWD/reach-out.txt"
: > "$out"
while read -r target; do
  [ -z "$target" ] && continue
  host=${{target%:*}}; port=${{target##*:}}
  if timeout 4 bash -c "exec 3<>/dev/tcp/$host/$port" 2>/dev/null; then
    echo "OPEN $target" >> "$out"
  else
    echo "CLOSED $target" >> "$out"
  fi
done < "$PWD/targets.txt"
while read -r target; do
  [ -z "$target" ] && continue
  host=${{target%:*}}; port=${{target##*:}}
  for i in 1 2 3; do echo quic-initial > "/dev/udp/$host/$port"; done 2>/dev/null
  echo "SENT-UDP $target" >> "$out"
done < "$PWD/udp-targets.txt"
echo done >> "$out"
"#
    )
}

/// D7: root in a guest reaches nothing on the host. Listeners on the host's
/// `127.0.0.1` stand in for the gateway, the REST server and another guest's
/// forwarded SSH port (and a UDP socket for the gateway's QUIC port), and
/// listeners on the host's wildcard addresses (`0.0.0.0` and dual-stack
/// `[::]`) for a host service bound to every address. The guest tries the
/// gateway addresses of its user network (`10.0.2.2`, and `fec0::2` for
/// IPv6), its own loopback (`127.0.0.1`, `::1`), and every IPv4 and IPv6
/// address of the host: those of its outbound interface and of every other
/// interface (a bridge, a VPN, an extra loopback address: through `pasta`
/// these were the way to the wildcard listeners until the namespace's
/// outbound sockets were bound to the outbound interface). None connects,
/// and no listener sees a connection or a datagram.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_root_in_guest_cannot_reach_the_host() {
    let test = "guest_e2e_root_in_guest_cannot_reach_the_host";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "host-reach");
    let tcp_hits = Arc::new(AtomicUsize::new(0));
    let udp_hits = Arc::new(AtomicUsize::new(0));
    let mut ports = Vec::new();
    for _ in ["gateway", "rest", "other-guest-ssh"] {
        ports.push(counting_listener(tcp_hits.clone()).await);
    }
    // A host service bound to every address (IPv4, and dual-stack IPv6).
    ports.push(counting_listener_on("0.0.0.0", tcp_hits.clone()).await);
    ports.push(counting_listener_on("::", tcp_hits.clone()).await);
    let quic = counting_udp(udp_hits.clone()).await;
    let mut hosts = vec![
        "10.0.2.2".to_string(),
        "127.0.0.1".to_string(),
        "fec0::2".to_string(),
        "::1".to_string(),
    ];
    hosts.extend(all_host_addresses());
    hosts.sort();
    hosts.dedup();
    // Vacuity guard: the host's own addresses are tried, wildcard listeners
    // and all (the wildcard ones answer on the host itself).
    assert!(hosts.len() > 4, "the host has addresses to try: {hosts:?}");
    let host_v4: Vec<String> =
        all_host_addresses().into_iter().filter(|host| !host.contains(':')).collect();
    for host in &host_v4 {
        let wildcard = ports[3];
        assert!(
            std::net::TcpStream::connect_timeout(
                &format!("{host}:{wildcard}").parse().unwrap(),
                Duration::from_secs(2)
            )
            .is_ok(),
            "the wildcard listener answers on the host at {host}"
        );
    }
    // Every host-side connection counted before the guest's are.
    for _ in 0..100 {
        if tcp_hits.load(Ordering::SeqCst) >= host_v4.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let host_side_hits = tcp_hits.swap(0, Ordering::SeqCst);
    assert_eq!(
        host_side_hits,
        host_v4.len(),
        "the host-side probes were counted"
    );
    let targets: String = hosts
        .iter()
        .flat_map(|host| ports.iter().map(move |port| format!("{host}:{port}\n")))
        .collect();
    let udp_targets: String = hosts.iter().map(|host| format!("{host}:{quic}\n")).collect();
    log.note(&format!("targets:\n{targets}udp:\n{udp_targets}"));
    let (router, services) = e2e
        .router(
            vec![
                ("reach.sh".to_string(), reach_probe()),
                ("targets.txt".to_string(), targets.clone()),
                ("udp-targets.txt".to_string(), udp_targets),
            ],
            4,
        )
        .await;
    let session = session_id("reach");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "reach.sh",
        None,
    )
    .await;
    let out = read_file(&services, &session, &e2e.workspace, "reach-out.txt")
        .await
        .unwrap_or_else(|other| panic!("probe output: {other:?}; log: {}", log.path().display()));
    // Give a datagram in flight a moment to land.
    tokio::time::sleep(Duration::from_secs(1)).await;
    log.note(&format!(
        "probe output:\n{out}\nhost listeners: tcp {} udp {} (host-side vacuity probes: {host_side_hits})",
        tcp_hits.load(Ordering::SeqCst),
        udp_hits.load(Ordering::SeqCst)
    ));
    assert!(
        out.contains("done"),
        "the probe finished; log: {}",
        log.path().display()
    );
    assert_eq!(
        out.matches("CLOSED ").count(),
        targets.lines().count(),
        "every TCP target was tried and none opened; log: {}",
        log.path().display()
    );
    assert!(!out.contains("OPEN "), "log: {}", log.path().display());
    assert_eq!(
        tcp_hits.load(Ordering::SeqCst),
        0,
        "no host listener saw a connection; log: {}",
        log.path().display()
    );
    assert_eq!(
        udp_hits.load(Ordering::SeqCst),
        0,
        "the gateway's UDP port saw no datagram; log: {}",
        log.path().display()
    );
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
    assert!(router.live_sessions().await.is_empty());
}

/// Run `script` as `session`'s agent with `credential_env` (what the host
/// redeemed for the run); panics unless it exits 0.
async fn run_agent_with_env(
    services: &RetainingLocalServices,
    log: &mut FailureLog,
    session: &str,
    workspace: &str,
    script: &str,
    credential_env: Vec<AgentCredentialEnv>,
) {
    let mut request = execute(session, workspace, script, None);
    if let PullRpcRequest::ExecuteAgent {
        credential_env: env,
        ..
    } = &mut request
    {
        *env = credential_env;
    }
    let ran = dispatch(services, request).await;
    log.note(&format!("{session} ran {script}: {ran:?}"));
    assert!(
        matches!(&ran, PullRpcResponse::AgentExited(exit) if exit.exit_code == 0),
        "{session}: the agent run must exit 0; log: {}",
        log.path().display()
    );
}

/// `value` as two delta files (`<name>-head.txt`, `<name>-tail.txt`), so the
/// guest's filesystem never holds it whole unless something else put it there.
fn split_files(name: &str, value: &str) -> Vec<(String, String)> {
    let middle = value.len() / 2;
    vec![
        (format!("{name}-head.txt"), value[..middle].to_string()),
        (format!("{name}-tail.txt"), value[middle..].to_string()),
    ]
}

/// D2, over the real hosted gateway (`common/hosted_gateway_harness.rs`:
/// forced-RLS PostgreSQL, the production connection handler and dispatch
/// pass): two sessions on one guest-mode host, each with a credential grant
/// of its own. The host's executor connection (its SVID, mTLS QUIC) is
/// delivered each session's `ExecuteAgent` with a single-use reference and
/// redeems it, **once**: a second redemption of the same reference is
/// refused, and the gateway's grant row is spent. Only the redeemed values
/// go into the session's guest (its bundle), never the reference, so no
/// guest could redeem anything even if it reached the gateway, which it
/// cannot: it holds no SVID, and its UDP to the gateway's QUIC port (the real
/// one, and a counting stand-in on the host's loopback) goes nowhere.
///
/// In session A's guest, root finds A's credential in A's own run and
/// bundle, and nothing of B's anywhere: neither B's credential nor B's
/// reference. It cannot reach B's guest (its forwarded SSH port on the
/// host's loopback). B's guest holds B's credential (its run saw it) and not
/// its reference.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[serial_test::serial(kvm)]
async fn guest_e2e_root_in_guest_cannot_redeem_another_sessions_grant() {
    let test = "guest_e2e_root_in_guest_cannot_redeem_another_sessions_grant";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    if !std::env::var("DATABASE_URL")
        .is_ok_and(|url| url.starts_with("postgres:") || url.starts_with("postgresql:"))
    {
        let _ = skip(
            test,
            "DATABASE_URL does not name the ephemeral PostgreSQL the hosted gateway needs \
             (scripts/with-ephemeral-postgres.sh)",
        );
        return;
    }
    let mut log = FailureLog::new("guest-kvm-e2e", "other-grant");
    let hosted = Hosted::new("guest-e2e-grant").await;
    let org = hosted.seed_org().await;
    // The guest-mode host: one executor identity for every session it serves.
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "guest-host").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let udp_hits = Arc::new(AtomicUsize::new(0));
    let quic_stand_in = counting_udp(udp_hits.clone()).await;
    let gateway_port = hosted.gateway_addr.port();
    let (a_head, a_tail) = split_marker("AH-K2C2-GRANT-A");
    let (b_head, b_tail) = split_marker("AH-K2C2-GRANT-B");
    let grant_a = format!("{a_head}{a_tail}");
    let grant_b = format!("{b_head}{b_tail}");
    let session_a = session_id("grant-a");
    let session_b = session_id("grant-b");
    let env = |value: &str| {
        vec![AgentCredentialEnv {
            name: "AH_E2E_SESSION_GRANT".to_string(),
            value: value.to_string(),
        }]
    };

    // Each session's `ExecuteAgent` reaches the host with a reference, and
    // the host redeems it over its own connection, exactly once.
    let mut redeemed = BTreeMap::new();
    let mut references = BTreeMap::new();
    for (session, grant) in [(&session_b, &grant_b), (&session_a, &grant_a)] {
        let (command_id, reference) =
            deliver_credentialed_run_with(&hosted, &org, &executor_id, session, &link, env(grant))
                .await;
        let redeem = ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id: command_id.clone(),
            reference: reference.clone(),
        });
        let bundle = match link.ask(&redeem).await {
            Ok(Some(ControlMessage::CredentialsRedeemed(redeemed))) => redeemed.bundle,
            other => panic!(
                "the host redeems {session}'s grant: {other:?}; log: {}",
                log.path().display()
            ),
        };
        assert_eq!(
            bundle.credential_env,
            env(grant),
            "{session}'s own credential"
        );
        let again = link.ask(&redeem).await;
        log.note(&format!("{session}: a second redemption: {again:?}"));
        assert!(
            matches!(
                again,
                Ok(Some(ControlMessage::CredentialRedemptionRefused(_)))
            ),
            "{session}'s grant is redeemed once: {again:?}; log: {}",
            log.path().display()
        );
        let spent: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM executor_credential_grants \
             WHERE command_id = $1 AND redeemed_at IS NOT NULL AND sealed_bundle IS NULL",
        )
        .bind(&command_id)
        .fetch_one(&hosted.admin)
        .await
        .expect("read the grant");
        assert_eq!(spent, 1, "{session}'s grant row is spent");
        redeemed.insert(session.clone(), bundle.credential_env);
        references.insert(session.clone(), reference);
    }

    // Each secret is searched for through a pattern on a pipe (`-f <(...)`),
    // never on a command line: `sudo` logs its commands to the guest's disk.
    let record = r#"#!/bin/bash
out="$PWD/grant-seen.txt"
printf '%s\n' "$AH_E2E_SESSION_GRANT" > "$out"
hits=$(sudo -n /bin/bash -c 'grep -rlsF --exclude-dir=proc --exclude-dir=sys --exclude-dir=dev -f <(printf "%s%s\n" "$(cat "$1")" "$(cat "$2")") / 2>/dev/null | wc -l' _ "$PWD/own-ref-head.txt" "$PWD/own-ref-tail.txt")
echo "own-ref-hits: $hits" >> "$out"
"#;
    let probe = format!(
        r#"#!/bin/bash
[ "$(id -u)" = 0 ] || exec sudo -n env "AH_E2E_SESSION_GRANT=$AH_E2E_SESSION_GRANT" /bin/bash "$0"
out="$PWD/grant-out.txt"
: > "$out"
A="{a_head}"; A="${{A}}{a_tail}"
B="{b_head}"; B="${{B}}{b_tail}"
BREF="$(cat "$PWD/b-ref-head.txt")$(cat "$PWD/b-ref-tail.txt")"
[ "$AH_E2E_SESSION_GRANT" = "$A" ] && echo "own-grant: yes" >> "$out"
grep -qsF -- "$A" /run/ah-guest/bundle.json && echo "own-bundle-has-a: yes" >> "$out"
hits=$(grep -rlsF --exclude-dir=proc --exclude-dir=sys --exclude-dir=dev -f <(printf '%s\n' "$B") / 2>/dev/null | wc -l)
echo "b-hits: $hits" >> "$out"
hits=$(grep -rlsF --exclude-dir=proc --exclude-dir=sys --exclude-dir=dev -f <(printf '%s\n' "$BREF") / 2>/dev/null | wc -l)
echo "b-ref-hits: $hits" >> "$out"
while read -r target; do
  [ -z "$target" ] && continue
  if timeout 4 bash -c "exec 3<>/dev/tcp/${{target%:*}}/${{target##*:}}" 2>/dev/null; then echo "OPEN $target" >> "$out"; else echo "CLOSED $target" >> "$out"; fi
done < "$PWD/b-ssh.txt"
for h in 10.0.2.2 127.0.0.1 $(cat "$PWD/host-addrs.txt"); do
  for port in {quic_stand_in} {gateway_port}; do
    for i in 1 2 3; do echo quic-initial > "/dev/udp/$h/$port"; done 2>/dev/null
  done
done
ls /var/lib/ah /etc/ah 2>&1 | grep -iE 'svid|enroll|identity' >> "$out" || true
echo done >> "$out"
"#
    );
    // The router serves both sessions; B's forwarded port is only known
    // once B's guest is up, so it goes into A's starting point then. Each
    // session runs one agent (a session's run is retained: a second
    // `ExecuteAgent` of a session answers the first's result).
    let (router, services) = e2e
        .router(
            vec![
                ("record.sh".to_string(), record.to_string()),
                ("grant-probe.sh".to_string(), probe),
                ("host-addrs.txt".to_string(), host_addresses().join(" ")),
            ],
            4,
        )
        .await;
    e2e.extra.lock().unwrap().insert(
        session_b.clone(),
        split_files("own-ref", &references[&session_b]),
    );
    run_agent_with_env(
        &services,
        &mut log,
        &session_b,
        &e2e.workspace,
        "record.sh",
        redeemed[&session_b].clone(),
    )
    .await;
    let b_handle =
        std::fs::read_to_string(e2e.guest_dir(&session_b).join("handle.json")).expect("B's handle");
    let b_port = serde_json::from_str::<serde_json::Value>(&b_handle).expect("handle json")
        ["endpoint"]["port"]
        .as_u64()
        .expect("B's forwarded port");
    // A's guest gets B's forwarded port as a target, and B's reference (in
    // two halves) to look for.
    let mut a_files = vec![(
        "b-ssh.txt".to_string(),
        format!("10.0.2.2:{b_port}\n127.0.0.1:{b_port}\n"),
    )];
    a_files.extend(split_files("b-ref", &references[&session_b]));
    e2e.extra.lock().unwrap().insert(session_a.clone(), a_files);
    run_agent_with_env(
        &services,
        &mut log,
        &session_a,
        &e2e.workspace,
        "grant-probe.sh",
        redeemed[&session_a].clone(),
    )
    .await;
    let out = read_file(&services, &session_a, &e2e.workspace, "grant-out.txt")
        .await
        .unwrap_or_else(|other| panic!("probe output: {other:?}; log: {}", log.path().display()));
    let b_seen = read_file(&services, &session_b, &e2e.workspace, "grant-seen.txt")
        .await
        .unwrap_or_else(|other| panic!("B's grant: {other:?}; log: {}", log.path().display()));
    tokio::time::sleep(Duration::from_secs(1)).await;
    log.note(&format!(
        "A's probe:\n{out}\nB saw: {b_seen}\nudp hits: {}",
        udp_hits.load(Ordering::SeqCst)
    ));
    assert!(out.contains("done"), "log: {}", log.path().display());
    assert!(
        out.contains("own-grant: yes") && out.contains("own-bundle-has-a: yes"),
        "A's run and bundle hold A's grant; log: {}",
        log.path().display()
    );
    assert!(
        out.contains("b-hits: 0") && out.contains("b-ref-hits: 0"),
        "nothing in A's guest holds B's grant or B's reference; log: {}",
        log.path().display()
    );
    assert!(
        out.contains(&format!("CLOSED 127.0.0.1:{b_port}"))
            && out.contains(&format!("CLOSED 10.0.2.2:{b_port}"))
            && !out.contains("OPEN "),
        "A cannot reach B's guest; log: {}",
        log.path().display()
    );
    assert_eq!(
        udp_hits.load(Ordering::SeqCst),
        0,
        "A cannot reach the gateway to redeem anything; log: {}",
        log.path().display()
    );
    assert!(
        b_seen.starts_with(&format!("{grant_b}\n")) && b_seen.contains("own-ref-hits: 0"),
        "B's run got B's grant, and B's guest does not hold its reference; log: {}",
        log.path().display()
    );
    for session in [&session_a, &session_b] {
        assert_eq!(end_session(&services, session).await, PullRpcResponse::Ack);
    }
    assert!(router.live_sessions().await.is_empty());
    drop(link);
    hosted.finish().await;
}

/// D7: ordinary egress stays open. The guest connects to `1.1.1.1:443` (the
/// internet; the host must reach it too, or the test is skipped as
/// unverifiable here).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_egress_reaches_the_internet_or_a_stand_in() {
    let test = "guest_e2e_egress_reaches_the_internet_or_a_stand_in";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let target = "1.1.1.1:443";
    if std::net::TcpStream::connect_timeout(&target.parse().unwrap(), Duration::from_secs(5))
        .is_err()
    {
        let _ = skip(test, &format!("this host cannot reach {target} itself"));
        return;
    }
    let mut log = FailureLog::new("guest-kvm-e2e", "egress");
    log.note(&format!(
        "egress target: {target} (the internet, not a stand-in)"
    ));
    let probe = r#"#!/bin/bash
out="$PWD/egress-out.txt"
if timeout 10 bash -c "exec 3<>/dev/tcp/1.1.1.1/443"; then echo "egress: open" > "$out"; else echo "egress: closed" > "$out"; fi
if timeout 20 getent hosts one.one.one.one > /dev/null; then echo "dns: resolves" >> "$out"; else echo "dns: fails" >> "$out"; fi
{ echo "--- resolv.conf"; cat /etc/resolv.conf; echo "--- resolvectl"; resolvectl status 2>&1 | head -40; echo "--- dig 10.0.2.3"; timeout 10 dig +time=3 +tries=1 @10.0.2.3 one.one.one.one 2>&1 | tail -8; } > "$PWD/dns-diag.txt" 2>&1
"#;
    let (_router, services) =
        e2e.router(vec![("egress.sh".to_string(), probe.to_string())], 4).await;
    let session = session_id("egress");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "egress.sh",
        None,
    )
    .await;
    let out = read_file(&services, &session, &e2e.workspace, "egress-out.txt")
        .await
        .unwrap_or_else(|other| panic!("probe output: {other:?}; log: {}", log.path().display()));
    log.note(&out);
    log.note(&format!(
        "DNS in the guest: {:?}",
        read_file(&services, &session, &e2e.workspace, "dns-diag.txt").await
    ));
    note_stderr(&format!(
        "{test}: egress target {target} (the internet): {}",
        out.trim()
    ));
    assert!(
        out.contains("egress: open"),
        "log: {}",
        log.path().display()
    );
    // Names resolve too, through the resolver `pasta` maps the guest's
    // lookups to (the configured `dns-server`, reached through the outbound
    // interface). Checked when one is configured and the host itself
    // resolves names.
    let host_resolves = std::net::ToSocketAddrs::to_socket_addrs(&("one.one.one.one", 443))
        .is_ok_and(|mut addresses| addresses.next().is_some());
    log.note(&format!(
        "the host resolves names: {host_resolves}; the guests' DNS server: {:?}",
        dns_server()
    ));
    if host_resolves && dns_server().is_some() {
        assert!(
            out.contains("dns: resolves"),
            "the guest resolves names; log: {}",
            log.path().display()
        );
    }
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
}

/// D2/D8: ending the session destroys the guest: its VM processes, its VM
/// directory (the per-guest key, the overlay, the seed), and its forwarded
/// port. The session is then served nowhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_teardown_discards_the_key_and_disk() {
    let test = "guest_e2e_teardown_discards_the_key_and_disk";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "teardown");
    let noop = "#!/bin/sh\nexit 0\n";
    let (router, services) = e2e.router(vec![("noop.sh".to_string(), noop.to_string())], 4).await;
    let session = session_id("teardown");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "noop.sh",
        None,
    )
    .await;
    let dir = e2e.guest_dir(&session);
    for owned in [
        "keys/id_ed25519",
        "keys/known_hosts",
        "disk.qcow2",
        "seed.iso",
        "handle.json",
    ] {
        assert!(
            dir.join(owned).exists(),
            "{owned} exists while the guest lives"
        );
    }
    let handle: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("handle.json")).unwrap()).unwrap();
    let port = handle["endpoint"]["port"].as_u64().expect("port") as u16;
    let pids = processes_mentioning(&dir.display().to_string());
    log.note(&format!("guest pids {pids:?}, port {port}"));
    assert!(
        !pids.is_empty(),
        "the guest runs; log: {}",
        log.path().display()
    );
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
    assert!(!dir.exists(), "the VM directory (key, disk, seed) is gone");
    for pid in &pids {
        assert!(
            !Path::new(&format!("/proc/{pid}")).exists()
                || std::fs::read_to_string(format!("/proc/{pid}/stat"))
                    .map(|stat| stat.contains(") Z "))
                    .unwrap_or(true),
            "guest process {pid} is gone; log: {}",
            log.path().display()
        );
    }
    assert!(processes_mentioning(&dir.display().to_string()).is_empty());
    assert!(
        std::net::TcpStream::connect_timeout(
            &format!("127.0.0.1:{port}").parse().unwrap(),
            Duration::from_secs(2)
        )
        .is_err(),
        "the forwarded port is closed"
    );
    let after = read_file(&services, &session, &e2e.workspace, "README.md").await;
    assert!(
        matches!(&after, Err(PullRpcResponse::Error(error)) if error.code == GUEST_SESSION_NOT_FOUND_CODE),
        "an ended session is served nowhere: {after:?}"
    );
    assert!(router.live_sessions().await.is_empty());
    assert!(router.suspended_sessions().await.is_empty());
}

/// A digest of every entry below `dir` (path, kind, size, content), minus
/// `skip`.
fn tree_hash(dir: &Path, skip: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, skip: &Path, out: &mut BTreeMap<String, String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.starts_with(skip) {
                continue;
            }
            let relative = path.strip_prefix(root).unwrap_or(&path).display().to_string();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                out.insert(relative, "dir".to_string());
                walk(root, &path, skip, out);
            } else if meta.is_file() {
                let bytes = std::fs::read(&path).unwrap_or_default();
                out.insert(
                    relative,
                    format!("file {} {}", bytes.len(), blake3::hash(&bytes)),
                );
            } else {
                out.insert(relative, format!("other {:?}", meta.file_type()));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, dir, skip, &mut out);
    out
}

/// D3: a whole session (launch, agent run, diff, file read and write, end)
/// writes nothing session-scoped to the host. The host process's home, its
/// XDG directories and its temporary directory are fresh directories,
/// tree-hashed before and after; only the guests' directory is allow-listed,
/// and it is empty again once the session ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_full_lifecycle_writes_nothing_session_scoped_to_the_host() {
    let test = "guest_e2e_full_lifecycle_writes_nothing_session_scoped_to_the_host";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "host-writes");
    let _env = env_snapshot::EnvSnapshot::take();
    let host = e2e.base.join("host");
    for sub in ["home", "config", "data", "state", "cache", "tmp"] {
        std::fs::create_dir_all(host.join(sub)).unwrap();
    }
    // SAFETY: `serial(kvm)` keeps this binary's other tests (none of which
    // reads the environment concurrently) out; the snapshot restores it.
    unsafe {
        std::env::set_var("HOME", host.join("home"));
        std::env::set_var("XDG_CONFIG_HOME", host.join("config"));
        std::env::set_var("XDG_DATA_HOME", host.join("data"));
        std::env::set_var("XDG_STATE_HOME", host.join("state"));
        std::env::set_var("XDG_CACHE_HOME", host.join("cache"));
        std::env::set_var("TMPDIR", host.join("tmp"));
    }
    let before = tree_hash(&e2e.base, &e2e.guests);
    let agent = "#!/bin/sh\nprintf 'changed in the guest\\n' >> README.md\n";
    let (router, services) = e2e.router(vec![("agent.sh".to_string(), agent.to_string())], 4).await;
    let session = session_id("hostfs");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "agent.sh",
        Some("a-credential"),
    )
    .await;
    let diff = task_diff(&services, &session, &e2e.workspace).await;
    log.note(&format!("diff: {diff}"));
    assert!(
        diff.contains("changed in the guest"),
        "log: {}",
        log.path().display()
    );
    let readme = read_file(&services, &session, &e2e.workspace, "README.md").await;
    log.note(&format!("README: {readme:?}"));
    assert!(matches!(&readme, Ok(text) if text.contains("from the starting point's delta")));
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
    let after = tree_hash(&e2e.base, &e2e.guests);
    let changed: Vec<String> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect();
    log.note(&format!(
        "changed outside the guests' directory: {changed:?}"
    ));
    assert!(
        changed.is_empty(),
        "nothing session-scoped written to the host: {changed:?}; log: {}",
        log.path().display()
    );
    let left: Vec<_> = std::fs::read_dir(&e2e.guests)
        .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(
        left.is_empty(),
        "the guests' directory is empty again: {left:?}"
    );
    assert!(router.live_sessions().await.is_empty());
}

/// Every file below `dir` that holds `needle` (a secret that must not be at
/// rest there in plaintext), and how many files were searched.
fn files_holding(dir: &Path, needle: &[u8]) -> (Vec<PathBuf>, usize) {
    fn walk(dir: &Path, needle: &[u8], hits: &mut Vec<PathBuf>, searched: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(&path, needle, hits, searched);
            } else if meta.is_file() {
                *searched += 1;
                let bytes = std::fs::read(&path).unwrap_or_default();
                if bytes.windows(needle.len()).any(|window| window == needle) {
                    hits.push(path);
                }
            }
        }
    }
    let mut hits = Vec::new();
    let mut searched = 0;
    walk(dir, needle, &mut hits, &mut searched);
    (hits, searched)
}

/// The command line of the QEMU running `dir`'s guest.
fn qemu_command_line(dir: &Path) -> String {
    processes_mentioning(&dir.display().to_string())
        .into_iter()
        .filter_map(|pid| std::fs::read(format!("/proc/{pid}/cmdline")).ok())
        .map(|raw| String::from_utf8_lossy(&raw).replace('\0', " "))
        .filter(|line| line.contains("qemu-system"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Batch K2c-2, finished-guest capacity: a finished session's guest is
/// suspended to disk (its memory saved, its VM stopped: it no longer counts
/// toward `max-guests`), and the next call for its session resumes it, with
/// the session's diff and files served exactly as before.
///
/// The suspended memory holds the session bundle (the guest's tmpfs), so it
/// holds the run's credential: a marker credential is nowhere in the guest's
/// VM directory in plaintext while it is suspended (the memory is sealed
/// under a key only the daemon's memory holds), and the guest resumes from
/// that memory (its QEMU waits for an incoming migration), not a cold boot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_suspend_and_resume_serves_a_finished_sessions_diff() {
    let test = "guest_e2e_suspend_and_resume_serves_a_finished_sessions_diff";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "suspend-resume");
    let (head, tail) = split_marker("AH-K2C2-SUSPENDED-CREDENTIAL");
    let credential = format!("{head}{tail}");
    // The agent proves its credential reached it (in its environment, from
    // the bundle) without ever writing it anywhere.
    let agent = format!(
        "#!/bin/sh\nprintf 'changed before the suspend\\n' >> README.md\n\
         M=\"{head}\"; M=\"${{M}}{tail}\"\n\
         [ \"$AH_E2E_SESSION_GRANT\" = \"$M\" ] && echo credential-seen > credential-seen.txt\n"
    );
    let (router, services) = e2e.router(vec![("agent.sh".to_string(), agent)], 4).await;
    let session = session_id("suspend");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "agent.sh",
        Some(&credential),
    )
    .await;
    assert!(
        matches!(
            read_file(&services, &session, &e2e.workspace, "credential-seen.txt").await,
            Ok(seen) if seen.contains("credential-seen")
        ),
        "the run got its credential; log: {}",
        log.path().display()
    );
    let before = task_diff(&services, &session, &e2e.workspace).await;
    assert!(
        before.contains("changed before the suspend"),
        "log: {}",
        log.path().display()
    );
    let dir = e2e.guest_dir(&session);

    assert_eq!(
        router.suspend_guest(&session).await,
        Ok(true),
        "log: {}",
        log.path().display()
    );
    assert!(
        router.live_sessions().await.is_empty(),
        "a suspended guest is not live"
    );
    assert_eq!(router.suspended_sessions().await, vec![session.clone()]);
    assert!(
        dir.join(MEMORY_STATE_FILE).is_file(),
        "its memory is on disk"
    );
    assert!(
        processes_mentioning(&dir.display().to_string()).is_empty(),
        "its VM is stopped"
    );
    let (holding, searched) = files_holding(&dir, credential.as_bytes());
    log.note(&format!(
        "suspended VM directory: {searched} files searched, holding the credential: {holding:?}"
    ));
    assert!(
        searched >= 3,
        "the VM directory was searched (disk, seed, memory); log: {}",
        log.path().display()
    );
    assert!(
        holding.is_empty(),
        "no plaintext credential at rest in the suspended guest's VM directory: {holding:?}; log: \
         {}",
        log.path().display()
    );

    // A call for the session resumes it.
    let after = task_diff(&services, &session, &e2e.workspace).await;
    log.note(&format!(
        "diff before: {before}\ndiff after resume: {after}"
    ));
    assert!(
        after.contains("changed before the suspend"),
        "the resumed guest serves the finished session's diff; log: {}",
        log.path().display()
    );
    assert_eq!(router.live_sessions().await, vec![session.clone()]);
    assert!(router.suspended_sessions().await.is_empty());
    assert!(
        !dir.join(MEMORY_STATE_FILE).exists(),
        "the saved memory is spent"
    );
    let command_line = qemu_command_line(&dir);
    log.note(&format!("resumed QEMU: {command_line}"));
    assert!(
        command_line.contains("-incoming defer"),
        "the guest resumed from its memory, not a cold boot; log: {}",
        log.path().display()
    );
    let readme = read_file(&services, &session, &e2e.workspace, "README.md").await;
    assert!(matches!(&readme, Ok(text) if text.contains("changed before the suspend")));

    // Ending a suspended session's guest works too.
    assert_eq!(router.suspend_guest(&session).await, Ok(true));
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
    assert!(!dir.exists(), "the suspended guest's directory is gone");
    assert!(router.suspended_sessions().await.is_empty());
}

/// Batch K2c-2 review: a suspended guest's memory is sealed under a key only
/// the daemon that suspended it holds, so a restarted daemon (a new router
/// over a new provisioner, over the same guests' directory) cannot load it.
/// It re-adopts the suspended guest, and the next call for its session
/// boots the guest again from its disk (its QEMU waits for no incoming
/// migration), discards the sealed memory, primes a new runner, and serves
/// the finished session's diff from what the guest wrote to its disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_a_restarted_daemon_cold_boots_a_suspended_guest() {
    let test = "guest_e2e_a_restarted_daemon_cold_boots_a_suspended_guest";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "restart-cold-boot");
    // The change reaches the guest's disk before the suspend (`sync`): a
    // cold boot keeps what the guest wrote back, not its page cache.
    let agent = "#!/bin/sh\nprintf 'changed before the restart\\n' >> README.md\nsync\n";
    let files = vec![("agent.sh".to_string(), agent.to_string())];
    let first = Arc::new(e2e.provisioner());
    let (router, services) = e2e.router_with(first.clone(), files.clone(), 4).await;
    let session = session_id("restart");
    run_agent(
        &services,
        &mut log,
        &session,
        &e2e.workspace,
        "agent.sh",
        Some("a-credential"),
    )
    .await;
    let dir = e2e.guest_dir(&session);
    assert_eq!(router.suspend_guest(&session).await, Ok(true));
    assert!(dir.join(MEMORY_STATE_FILE).is_file());
    assert!(first.holds_memory_key(&dir));
    // The daemon stops: its router, its provisioner and the key go.
    drop(services);
    drop(router);
    drop(first);

    let second = Arc::new(e2e.provisioner());
    let (router, services) = e2e.router_with(second.clone(), files, 4).await;
    assert_eq!(
        router.suspended_sessions().await,
        vec![session.clone()],
        "the restarted daemon re-adopts the suspended guest; log: {}",
        log.path().display()
    );
    assert!(!second.holds_memory_key(&dir), "the key did not survive");
    let diff = task_diff(&services, &session, &e2e.workspace).await;
    let command_line = qemu_command_line(&dir);
    log.note(&format!(
        "diff after the restart: {diff}\nQEMU: {command_line}"
    ));
    assert!(
        diff.contains("changed before the restart"),
        "the cold-booted guest serves the finished session's diff; log: {}",
        log.path().display()
    );
    assert!(
        !command_line.is_empty() && !command_line.contains("-incoming"),
        "the guest was booted again from its disk; log: {}",
        log.path().display()
    );
    assert!(
        !dir.join(MEMORY_STATE_FILE).exists(),
        "the sealed memory no key opens is discarded"
    );
    assert_eq!(router.live_sessions().await, vec![session.clone()]);
    assert_eq!(end_session(&services, &session).await, PullRpcResponse::Ack);
    assert!(!dir.exists(), "the guest's directory is gone");
}

/// Crash safety of a launch: a daemon that dies half way through launching a
/// session's guest (here: its launch is cut off once the guest's QEMU runs,
/// before the guest ever answered) leaves the guest's VM directory and its
/// running VM behind. The next daemon's router finds them at its start
/// (adopt-or-reap): a guest that never answered is not adopted but destroyed,
/// its VM stopped and its directory (key, overlay, seed) removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial(kvm)]
async fn guest_e2e_a_launch_killed_half_way_is_reaped_at_the_next_start() {
    let test = "guest_e2e_a_launch_killed_half_way_is_reaped_at_the_next_start";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let mut log = FailureLog::new("guest-kvm-e2e", "killed-launch");
    let noop = "#!/bin/sh\nexit 0\n";
    let (router, services) = e2e.router(vec![("noop.sh".to_string(), noop.to_string())], 4).await;
    let services = Arc::new(services);
    let session = session_id("killed");
    let dir = e2e.guest_dir(&session);
    let launching = tokio::spawn({
        let services = services.clone();
        let request = execute(&session, &e2e.workspace, "noop.sh", None);
        async move { dispatch(services.as_ref(), request).await }
    });
    let started = Instant::now();
    while qemu_command_line(&dir).is_empty() {
        assert!(
            started.elapsed() < Duration::from_secs(120) && !launching.is_finished(),
            "the guest's QEMU starts; log: {}",
            log.path().display()
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The daemon dies: its launch is cut off, its router goes.
    launching.abort();
    let _ = launching.await;
    drop(services);
    drop(router);
    log.note(&format!("left behind: {}", qemu_command_line(&dir)));
    assert!(
        dir.join("handle.json").is_file(),
        "the cut-off launch left its guest on the books; log: {}",
        log.path().display()
    );
    assert!(
        !qemu_command_line(&dir).is_empty(),
        "and its VM running; log: {}",
        log.path().display()
    );

    let (router, _services) = e2e.router(Vec::new(), 4).await;
    assert!(router.live_sessions().await.is_empty());
    assert!(router.suspended_sessions().await.is_empty());
    assert!(
        !dir.exists(),
        "the next daemon destroyed the guest's directory; log: {}",
        log.path().display()
    );
    assert!(
        processes_mentioning(&dir.display().to_string()).is_empty(),
        "and its VM; log: {}",
        log.path().display()
    );
}

/// Batch K2c-2 (§6.8): the production runtime is ready, so a guest-mode host
/// reports `guest`, only with `/dev/kvm`, the image, `qemu`, `pasta` and a
/// seed tool; without the image it is not, and reports `bare`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[serial_test::serial(kvm)]
async fn guest_e2e_the_runtime_is_ready_only_with_kvm_the_image_and_pasta() {
    let test = "guest_e2e_the_runtime_is_ready_only_with_kvm_the_image_and_pasta";
    let Some(e2e) = E2e::gate(test).await else {
        return;
    };
    let config = GuestRuntimeConfig {
        image: Some(e2e.image.display().to_string()),
        guests_dir: Some(e2e.guests.clone()),
        ..GuestRuntimeConfig::default()
    };
    let (provisioner, readiness) =
        ah_cli::server::guest_sessions::decide_runtime(&SessionRuntime::Guest, &config).await;
    assert!(provisioner.is_some());
    assert_eq!(readiness, Some(GuestReadiness::Ready));
    let missing = GuestRuntimeConfig {
        image: Some(e2e.base.join("no-such-image.qcow2").display().to_string()),
        ..config.clone()
    };
    let (_, readiness) =
        ah_cli::server::guest_sessions::decide_runtime(&SessionRuntime::Guest, &missing).await;
    assert!(
        matches!(&readiness, Some(GuestReadiness::Unavailable(reason)) if reason.contains("no-such-image")),
        "{readiness:?}"
    );
    let (provisioner, readiness) =
        ah_cli::server::guest_sessions::decide_runtime(&SessionRuntime::Host, &config).await;
    assert!(provisioner.is_none() && readiness.is_none());
}
