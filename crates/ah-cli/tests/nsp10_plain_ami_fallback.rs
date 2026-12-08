// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore AKIANSP noble keygen ahsession objcopy sudoers nopasswd

//! NSP10 deliverable 5 (CVA-AREQ3; `specs/Cloud-VM-Adapters.md` § "Running a
//! session on a plain base instance"): an AWS session whose account and
//! region hold no session image runs on the plain base image, through both
//! REST routes, with the session runtime and no starting-point bundle (the
//! sessions these routes can express name no starting point).
//!
//! Each test runs against a recording EC2 endpoint, with a local QEMU/KVM VM
//! standing in for every plain base instance, and (the route tests) a locally
//! started `ah server start` whose operations worker launches through
//! `ah_named_starting_points::aws_delivery::start_aws_session`.
//!
//! - `e2e_nsp10_plain_instance_runner_refuses_a_changed_ah`: the runner
//!   (`launch_aws_plain_session`) checks the configured `ah` before the
//!   launch and its copy afterwards. When the file changes in between (the
//!   endpoint appends to it when it receives `RunInstances`), the launch
//!   fails with `ChecksumMismatch` before any provisioning step, the
//!   instance is terminated, and the launch keeps no key or pin.
//! - `e2e_nsp10_vm_sessions_launch_falls_back_to_plain_ami`: `POST
//!   /api/v1/vm-sessions/launch` (`aws-ec2`, `base_image = default`, agent
//!   `nsp10-probe`, a test key in `credential_env`). Negative controls
//!   first, on the same server. A tagged session image takes the image path:
//!   one `RunInstances` of it, carrying the BI1 payload, and no plain-image
//!   lookup. A failing `DescribeImages` (HTTP 500) launches nothing. A
//!   reference that is neither an `ami-…` nor a session base image name
//!   launches nothing. Then, with no tagged image, the server launches
//!   Canonical's Ubuntu 24.04 image with only the SSH access document as
//!   `UserData`, the runner provisions the stand-in with the session base
//!   image template's scripts and hands over the payload, and the guest
//!   enrolls. The launch answers `agent_exited`, exit 0, with the probe's
//!   output from the guest. The test key reached the probe (its SHA-256),
//!   in no EC2 request and no file on the guest, so it came in
//!   `ExecuteAgent`'s `credential_env`. The handoff is consumed, the
//!   runner's key is revoked and the guest runs the checked binary. The
//!   server terminates the instance once the session ends.
//! - `e2e_nsp10_rest_cloud_image_route_falls_back_to_plain_ami`: a REST task
//!   (`POST /api/v1/tasks`, Claude, the task's own `llmProvider` key) whose
//!   exactly selected `cloud-vm-image` starting point names the session base
//!   image (`default`). Negative control first: an artifact naming its own
//!   `ami-…` takes the image path (a `RunInstances` of that AMI, no
//!   plain-image lookup), so an image holding a starting point never falls
//!   back. Then the fallback: the task's child VM session runs on the
//!   stand-in, the task's session completes with the probe's output, and the
//!   probe saw the session's provider key in `ANTHROPIC_API_KEY`. The key is
//!   in no EC2 request. That automatic selection never picks a cloud image
//!   (CVA-AREQ1) is `automatic_selection_never_picks_a_cloud_vm_image` in
//!   `ah-rest-server`; the fallback changes nothing in selection.
//!
//! The refusal of a session on the plain base without
//! `[cloud.aws] plain-base-ah-binary`, before any EC2 request, needs no VM:
//! `crates/ah-named-starting-points/tests/nsp10_plain_session_runner.rs`.
//!
//! Gated like NSP7's VM tests (`AH_NSP7_VM_GATE=1`); run by `just
//! test-nsp10-plain-ami-fallback`. Off the gate each test prints
//! `SKIP-LOUD … NOT RUN`, which is not a pass.
//!
//! allowed_mocks:
//! - The recording endpoint (`ah_cloud_vm::mock_http`, catalog in
//!   `nsp10_ec2_support`) stands in for EC2, which costs money and cannot
//!   run here. A `RunInstances` of a Canonical image boots the stand-in VM
//!   from exactly the request's `UserData`, after answering, as EC2 answers
//!   with a pending instance (so how long the host takes to prepare a VM
//!   never reaches the adapter's request timeout). Any other `RunInstances` is
//!   recorded and boots nothing. `DescribeInstances` reports the launched
//!   instances running at `127.0.0.1`. `TerminateInstances` kills a
//!   stand-in, except in the route tests, which keep it running after the
//!   server terminates its instance so they can inspect the guest; they
//!   assert that the termination arrived. The server reaches the stand-in's forwarded SSH port through
//!   `AH_AWS_PLAIN_BASE_SSH_PORT`, the endpoint's counterpart of
//!   `AWS_EC2_ENDPOINT`.
//! - The agent is `tests/nsp10-session-guest/nsp10-probe`, a shell script
//!   standing in for an LLM agent's CLI (as `nsp10-probe`, and as `claude`
//!   for the REST task), because a real agent needs a model, which is
//!   non-deterministic and costs money. The enrollment agent runs it as it
//!   runs an agent's CLI.
//!
//! Stated deviations, test-only. The stand-in's disk is the pinned Ubuntu
//! 24.04 cloud image with three additions, made by one preparation boot
//! whose cloud-init state, host keys and machine id are then cleared:
//! - this build's `ah` is Nix-linked, so its runtime libraries are placed
//!   at their store paths (production configures a static binary);
//! - the probe agent is installed;
//! - an `nsp10-inspect` account, with its own key and sudo rule, lets the
//!   test inspect the guest after the runner has removed its own access.
//!
//! The REST test's artifact is written into the server's database directly,
//! as the image-building path records one, because no REST endpoint records
//! starting points. Everything else is real: the server, its worker and
//! enrollment, the runner, OpenSSH, cloud-init, the template's scripts,
//! systemd and the bootstrap oneshot.

#[path = "../../ah-reprobuild-cache/tests/nsp7_support/vm.rs"]
mod vm;

#[path = "../../ah-reprobuild-cache/tests/nsp10_ec2_support/mod.rs"]
mod nsp10_ec2_support;

#[path = "../../ah-cloud-vm/tests/support/mod.rs"]
mod aws_support;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::aws::{AwsCredentials, AwsEc2Config, AwsEc2Orchestrator, AwsLaunchOptions};
use ah_cloud_vm::aws_images::{PLAIN_BASE_ADMIN_USER, PLAIN_BASE_OWNER};
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_named_starting_points::aws_delivery::{
    AwsDeliveryError, AwsSessionRequest, PlainSessionOptions, launch_aws_plain_session,
};
use ah_named_starting_points::delivery::{
    DEFAULT_TARGET_STAGING, SshTarget, TargetChannel as _, TargetDeclaration,
};
use ah_named_starting_points::session_guest::{DEFAULT_PROVISIONING_STAGING, SessionGuestError};
use ah_process_output::ReliableOutput as _;
use ah_vm::VmCreateOptions;
use aws_support::{parse_form, requests_for};
use base64::Engine as _;
use nsp10_ec2_support::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vm::{VmProcess, free_port, note, run};

const REGION: &str = "eu-central-1";
/// The inspection account of the prepared stand-in disk.
const INSPECT_USER: &str = "nsp10-inspect";
/// The scoped credential variable the probe reports by its digest.
const CREDENTIAL_ENV: &str = "NSP10_PROBE_CREDENTIAL";
/// The files a plain base launch writes in its work directory.
const LAUNCH_FILES: [&str; 6] = [
    "session.bundle",
    "id_ed25519",
    "id_ed25519.pub",
    "host_ed25519_key",
    "host_ed25519_key.pub",
    "known_hosts",
];
/// The REST artifact's repository (its starting point's identity).
const REPO_URL: &str = "https://example.test/nsp10-plain-ami.git";
const REPO_COMMIT: &str = "nsp10-plain-ami-commit";

/// Whether the VM tests run (`just test-nsp10-plain-ami-fallback` sets it).
fn gate(test: &str) -> bool {
    if std::env::var("AH_NSP7_VM_GATE").as_deref() == Ok("1") {
        true
    } else {
        note(format!(
            "SKIP-LOUD {test}: NOT RUN. Set AH_NSP7_VM_GATE=1 \
             (just test-nsp10-plain-ami-fallback); it boots real VMs"
        ));
        false
    }
}

// ───────────────────────── the recording endpoint ─────────────────────────

/// What the endpoint knows and how it answers.
#[derive(Default)]
struct Endpoint {
    /// The account holds the tagged session image.
    session_image: bool,
    /// `DescribeImages` answers HTTP 500.
    fail_describe_images: bool,
    /// Launched, not terminated: `(instance, image)`.
    instances: Vec<(String, String)>,
    /// The stand-in VM of each plain instance.
    stand_ins: BTreeMap<String, VmProcess>,
    /// Plain and other launches so far (number the instances).
    launches: usize,
    /// The SSH port the next stand-in's port 22 is forwarded to.
    next_port: u16,
    /// Appended to on a plain `RunInstances` (the checksum control).
    change_on_launch: Option<PathBuf>,
    /// Actions the endpoint does not model.
    unexpected: Vec<String>,
    /// Keep a terminated instance's stand-in running for the test's
    /// inspection (the route tests); otherwise termination kills it.
    keep_terminated: bool,
    /// Stand-ins of terminated instances, kept for inspection.
    terminated: BTreeMap<String, VmProcess>,
    /// Plain instances whose stand-in is still being prepared or started
    /// ([`boot_stand_in`]); it joins `stand_ins` (or, if the instance was
    /// terminated meanwhile, `terminated` or nothing) once it has started.
    booting: std::collections::BTreeSet<String>,
}

/// Prepare and start the stand-in VM of the plain instance `id`, after its
/// `RunInstances` was answered, then file it as `TerminateInstances` would
/// have had it been there already: under `stand_ins` while the instance is
/// launched, under `terminated` if it was terminated meanwhile and the test
/// keeps terminated stand-ins, otherwise dropped (which kills it). A failed
/// start is recorded in `unexpected`, which the tests check, as well as
/// noted; the launch then fails to reach the instance.
fn boot_stand_in(
    state: &Mutex<Endpoint>,
    id: &str,
    disk: Option<&Path>,
    user_data: &str,
    port: u16,
) {
    let started = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match disk {
        Some(disk) => VmProcess::start_on(disk, id, user_data, port),
        None => VmProcess::start(id, user_data, port),
    }));
    let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    state.booting.remove(id);
    let vm = match started {
        Ok(vm) => vm,
        Err(panic) => {
            let why = panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            note(format!(
                "[nsp10] the stand-in for {id} did not start: {why}"
            ));
            state.unexpected.push(format!("the stand-in for {id} did not start: {why}"));
            return;
        }
    };
    if state.instances.iter().any(|(launched, _)| launched == id) {
        state.stand_ins.insert(id.to_string(), vm);
    } else if state.keep_terminated {
        state.terminated.insert(id.to_string(), vm);
    }
}

struct RecordingEc2 {
    server: MockServer,
    state: Arc<Mutex<Endpoint>>,
}

impl RecordingEc2 {
    /// Boots stand-ins from `stand_in_disk`, or from the pinned base image.
    fn start(stand_in_disk: Option<PathBuf>) -> Self {
        let state = Arc::new(Mutex::new(Endpoint::default()));
        let shared = state.clone();
        let server = MockServer::start();
        server.route(Method::Post, "/", move |req: &CapturedRequest| {
            let form = parse_form(&req.body);
            let mut state = shared.lock().expect("state");
            let mut images = own_images(state.session_image);
            images.extend(public_images());
            match form.get("Action").map(String::as_str) {
                Some("DescribeImages") if state.fail_describe_images => {
                    CannedResponse::err(500, "InternalError")
                }
                Some("DescribeImages") => {
                    CannedResponse::ok_xml(describe_images_xml(&ec2_filter(&images, &form)))
                }
                Some("RunInstances") => {
                    let image = form.get("ImageId").cloned().unwrap_or_default();
                    let plain = images.iter().any(|i| i.id == image && i.owner == PLAIN_BASE_OWNER);
                    state.launches += 1;
                    let id = format!(
                        "i-0nsp10{}{}",
                        if plain { "plain" } else { "image" },
                        state.launches
                    );
                    if plain {
                        if let Some(path) = &state.change_on_launch {
                            use std::io::Write as _;
                            std::fs::OpenOptions::new()
                                .append(true)
                                .open(path)
                                .and_then(|mut f| f.write_all(b"changed after the check\n"))
                                .expect("change the configured ah");
                        }
                        let user_data = decoded_user_data(&form);
                        note(format!(
                            "[nsp10] booting the stand-in for {id} from the launch's user data ({} bytes)",
                            user_data.len()
                        ));
                        // EC2 answers `RunInstances` at once with a pending
                        // instance and boots it afterwards. Preparing and
                        // starting the stand-in takes tens of seconds on a
                        // loaded host, close to the adapter's request
                        // timeout, so it happens on a thread of its own,
                        // after the answer, and outside the state lock.
                        state.booting.insert(id.clone());
                        let port = state.next_port;
                        let disk = stand_in_disk.clone();
                        let (boot_state, boot_id) = (shared.clone(), id.clone());
                        std::thread::spawn(move || {
                            boot_stand_in(&boot_state, &boot_id, disk.as_deref(), &user_data, port);
                        });
                    }
                    state.instances.push((id.clone(), image));
                    CannedResponse::ok_xml(run_instances_xml(&id))
                }
                Some("DescribeInstances") => {
                    let wanted: Vec<&String> = (1..)
                        .map_while(|n| form.get(&format!("InstanceId.{n}")))
                        .collect();
                    let listed: Vec<(String, String)> = state
                        .instances
                        .iter()
                        .filter(|(id, _)| wanted.is_empty() || wanted.contains(&id))
                        .cloned()
                        .collect();
                    CannedResponse::ok_xml(describe_instances_xml(&listed))
                }
                Some("TerminateInstances") => {
                    let ids: Vec<String> = (1..)
                        .map_while(|n| form.get(&format!("InstanceId.{n}")).cloned())
                        .collect();
                    state.instances.retain(|(id, _)| !ids.contains(id));
                    for id in &ids {
                        // Dropping the stand-in kills its QEMU process.
                        if let Some(vm) = state.stand_ins.remove(id) {
                            if state.keep_terminated {
                                state.terminated.insert(id.clone(), vm);
                            }
                        }
                    }
                    CannedResponse::ok_xml(TERMINATE_INSTANCES_XML)
                }
                other => {
                    let action = format!("{other:?}");
                    state.unexpected.push(action.clone());
                    CannedResponse::err(400, format!("unexpected action {action}"))
                }
            }
        });
        Self { server, state }
    }

    fn orchestrator(&self) -> AwsEc2Orchestrator {
        AwsEc2Orchestrator::new(
            AwsCredentials {
                access_key_id: "AKIANSP10RUNNER".to_string(),
                secret_access_key: "nsp10-runner-not-a-secret".to_string(),
                session_token: None,
                region: REGION.to_string(),
                expiration: None,
            },
            AwsEc2Config {
                endpoint_override: Some(self.server.base_url.clone()),
                ..AwsEc2Config::default()
            },
        )
        .expect("the adapter")
    }

    fn requests(&self, action: &str) -> Vec<BTreeMap<String, String>> {
        requests_for(&self.server.captured(), action)
    }

    fn with<T>(&self, f: impl FnOnce(&mut Endpoint) -> T) -> T {
        f(&mut self.state.lock().expect("state"))
    }

    /// The `RunInstances` requests since `from`, and whether any
    /// `DescribeImages` since then asked Canonical (the plain-image lookup).
    fn since(&self, from: usize) -> (Vec<BTreeMap<String, String>>, bool) {
        let captured: Vec<CapturedRequest> =
            self.server.captured().into_iter().skip(from).collect();
        let runs = requests_for(&captured, "RunInstances");
        let plain_lookup = requests_for(&captured, "DescribeImages")
            .iter()
            .any(|d| d.get("Owner.1").map(String::as_str) == Some(PLAIN_BASE_OWNER));
        (runs, plain_lookup)
    }
}

// ───────────────────────── the stand-in's disk ─────────────────────────

/// The stand-in's disk (module docs, stated deviations): the overlay's path
/// and the inspection key.
fn prepare_stand_in_disk(work: &Path, ah: &Path) -> (PathBuf, PathBuf) {
    let key = work.join("inspect_key");
    run(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key),
        "ssh-keygen",
    );
    let public = std::fs::read_to_string(key.with_extension("pub")).expect("pub");
    let port = free_port();
    // cloud-init grants the account sudo for this boot; the preparation
    // writes its own rule too, because cloud-init rewrites its sudoers file
    // for the users of each new instance.
    let mut vm = VmProcess::start(
        "nsp10-prepare",
        &format!(
            "#cloud-config\nusers:\n  - default\n  - name: {INSPECT_USER}\n    shell: /bin/bash\n    \
             sudo: \"ALL=(ALL) NOPASSWD:ALL\"\n    ssh_authorized_keys:\n      - {}\n\
             package_update: false\npackage_upgrade: false\n",
            public.trim()
        ),
        port,
    );
    let mut target = inspect_target(&key, port);
    wait_for(&mut target, &mut vm, "the preparation VM");
    let libs = work.join("ah-runtime-libs.tar");
    let listed = run(
        Command::new("ldd").arg(ah).env_remove("LD_PRELOAD"),
        "ldd ah",
    );
    let mut paths: Vec<String> = listed
        .lines()
        .flat_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let mut out = Vec::new();
            if fields.first().is_some_and(|f| f.starts_with('/')) {
                out.push(fields[0].to_string());
            }
            if fields.get(1) == Some(&"=>") && fields.get(2).is_some_and(|f| f.starts_with('/')) {
                out.push(fields[2].to_string());
            }
            out
        })
        .collect();
    paths.sort();
    paths.dedup();
    run(
        Command::new("tar").args(["--dereference", "-cf"]).arg(&libs).args(&paths),
        "tar the runtime libraries",
    );
    let probe =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/nsp10-session-guest/nsp10-probe");
    target.put(&libs, "/var/tmp/ah-runtime-libs.tar").expect("copy the libraries");
    target.put(&probe, "/var/tmp/nsp10-probe").expect("copy the probe");
    let _ = std::fs::remove_file(&libs);
    let prepared = target
        .run(&format!(
            "set -euo pipefail\n\
             tar -xf /var/tmp/ah-runtime-libs.tar -C /\n\
             install -m 0755 /var/tmp/nsp10-probe /usr/local/bin/nsp10-probe\n\
             install -m 0755 /var/tmp/nsp10-probe /usr/local/bin/claude\n\
             rm -f /var/tmp/ah-runtime-libs.tar /var/tmp/nsp10-probe\n\
             echo '{INSPECT_USER} ALL=(ALL) NOPASSWD:ALL' >/etc/sudoers.d/90-{INSPECT_USER}\n\
             chmod 0440 /etc/sudoers.d/90-{INSPECT_USER}\n\
             visudo -cf /etc/sudoers.d/90-{INSPECT_USER} >/dev/null\n\
             [ ! -e /usr/bin/ah ] && [ ! -e /var/lib/ah ] && ! id agent >/dev/null 2>&1\n\
             cloud-init clean --logs --seed --machine-id\n\
             rm -f /etc/ssh/ssh_host_*\n\
             sync\n\
             systemctl poweroff --no-block\n\
             echo prepared\n"
        ))
        .expect("prepare");
    assert!(
        prepared.status == 0 && prepared.stdout.contains("prepared"),
        "preparing the stand-in disk failed: {prepared:?}"
    );
    let deadline = Instant::now() + Duration::from_secs(300);
    while vm.exited().is_none() {
        assert!(
            Instant::now() < deadline,
            "the preparation VM did not power off"
        );
        std::thread::sleep(Duration::from_secs(2));
    }
    let disk = work.join("stand-in.qcow2");
    std::fs::rename(vm.dir.path().join("disk.qcow2"), &disk).expect("keep the prepared disk");
    note(format!(
        "[nsp10] stand-in disk prepared: {}",
        disk.display()
    ));
    (disk, key)
}

fn inspect_target(key: &Path, port: u16) -> SshTarget {
    SshTarget {
        declaration: TargetDeclaration::without_images("nsp10-inspect"),
        host: "127.0.0.1".to_string(),
        port,
        user: INSPECT_USER.to_string(),
        key: key.to_path_buf(),
        known_hosts: None,
        host_key_alias: None,
        session_account: None,
    }
}

/// Wait (bounded) for SSH and cloud-init on `vm`.
fn wait_for(target: &mut SshTarget, vm: &mut VmProcess, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        if let Ok(out) = target.run("cloud-init status --wait >/dev/null 2>&1; echo up") {
            if out.stdout.contains("up") {
                return;
            }
        }
        if let Some(status) = vm.exited() {
            panic!(
                "{what} exited ({status}); serial: {}",
                vm.serial_log().display()
            );
        }
        assert!(
            Instant::now() < deadline,
            "{what}: SSH did not come up in 600 s"
        );
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// The build's `ah` without debug information (what a release ships), as
/// the session-guest test does.
fn stripped_ah(work: &Path) -> PathBuf {
    let stripped = work.join("ah");
    run(
        Command::new("objcopy")
            .arg("--strip-debug")
            .arg(env!("CARGO_BIN_EXE_ah"))
            .arg(&stripped),
        "objcopy --strip-debug",
    );
    stripped
}

// ───────────────────────── the server ─────────────────────────

/// A process of ours killed when dropped.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        // Our own child (`ah server start` below).
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The last lines of a log, for a failure's message (the work directory is
/// removed when the test ends).
fn log_tail(path: &Path) -> String {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| format!("({e})"));
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(60)..].join("\n")
}

/// A locally started `ah server start` over the recording endpoint.
struct LocalServer {
    dir: PathBuf,
    rest: u16,
    fleet: u16,
    _process: Killed,
}

impl LocalServer {
    /// An isolated home whose `[cloud.aws] plain-base-ah-binary` is `ah`,
    /// the recording endpoint as EC2 with credentials that are not real, the
    /// address the guest reaches the host at (QEMU's user-network gateway),
    /// and the stand-in's forwarded SSH port.
    fn start(dir: &Path, ah: &Path, ec2: &RecordingEc2, stand_in_port: u16) -> Self {
        let home = dir.join("home");
        for sub in [
            "home/.config",
            "home/.local/share",
            "home/.local/state",
            "home/.cache",
            "sockets",
            "ah-home",
        ] {
            std::fs::create_dir_all(dir.join(sub)).expect("server dirs");
        }
        std::fs::write(
            dir.join("ah-home/config.toml"),
            format!("[cloud.aws]\nplain-base-ah-binary = \"{}\"\n", ah.display()),
        )
        .expect("config");
        let rest = free_port();
        let fleet = free_port();
        let log = std::fs::File::create(dir.join("server.log")).expect("server log");
        let child = Command::new(env!("CARGO_BIN_EXE_ah"))
            .args([
                "server",
                "start",
                "--rest-port",
                &rest.to_string(),
                "--fleet-listen",
            ])
            .arg(format!("127.0.0.1:{fleet}"))
            .args([
                "--acp-standard-agents=false",
                "--acp-agent-cmd",
                "/bin/echo",
                "--acp-uds",
            ])
            .arg(dir.join("sockets/acp.sock"))
            // The test runner exports `AH_REST_PORT=0`, which the server would
            // prefer to `--rest-port`.
            .env_remove("AH_REST_PORT")
            .env_remove("AWS_PROFILE")
            .env_remove("AWS_SESSION_TOKEN")
            .env_remove("ANTHROPIC_API_KEY")
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("AH_HOME", dir.join("ah-home"))
            .env("AH_DAEMON_PID_FILE", dir.join("daemon.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", dir.join("sockets/control.sock"))
            .env("AH_DAEMON_DB_PATH", dir.join("daemon.db"))
            .env("AH_SOCKET_DIR", dir.join("sockets"))
            .env("AH_EC2_METADATA_DISABLED", "true")
            .env("AWS_EC2_METADATA_DISABLED", "true")
            .env("AWS_EC2_ENDPOINT", &ec2.server.base_url)
            .env("AWS_ACCESS_KEY_ID", "AKIANSP10SERVER")
            .env("AWS_SECRET_ACCESS_KEY", "nsp10-server-not-a-secret")
            .env("AWS_REGION", REGION)
            .env("AWS_DEFAULT_REGION", REGION)
            .env("AH_CLOUD_PUBLIC_ADDRESS", "10.0.2.2")
            .env(
                ah_cli::agent::operations_worker::PLAIN_BASE_SSH_PORT_ENV,
                stand_in_port.to_string(),
            )
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("log"))
            .stderr(log)
            .spawn()
            .expect("ah server start");
        let mut process = Killed(child);
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            if curl(&[
                "-fsS",
                "-o",
                "/dev/null",
                &format!("http://127.0.0.1:{rest}/api/v1/healthz"),
            ])
            .0
            {
                break;
            }
            if let Ok(Some(status)) = process.0.try_wait() {
                panic!(
                    "ah server exited ({status}); its log:\n{}",
                    log_tail(&dir.join("server.log"))
                );
            }
            assert!(
                Instant::now() < deadline,
                "ah server did not answer in 180 s; its log:\n{}",
                log_tail(&dir.join("server.log"))
            );
            std::thread::sleep(Duration::from_secs(1));
        }
        // The server publishes its endpoints in its PID file once it has
        // started, after the REST listener answers; the REST task route reads
        // them from there.
        while !dir.join("daemon.pid").is_file() {
            assert!(
                Instant::now() < deadline,
                "ah server wrote no PID file at {}; its directory: {:?}; its log:\n{}",
                dir.join("daemon.pid").display(),
                std::fs::read_dir(dir)
                    .map(|d| d.flatten().map(|e| e.file_name()).collect::<Vec<_>>()),
                log_tail(&dir.join("server.log"))
            );
            std::thread::sleep(Duration::from_secs(1));
        }
        note(format!(
            "[nsp10] ah server start: REST {rest}, fleet {fleet}"
        ));
        Self {
            dir: dir.to_path_buf(),
            rest,
            fleet,
            _process: process,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.rest)
    }

    /// The server's output and the tails of the log files under its
    /// directories, for a failure's message.
    fn log(&self) -> String {
        let mut text = log_tail(&self.dir.join("server.log"));
        let mut logs: Vec<PathBuf> = Vec::new();
        let mut stack = vec![self.dir.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "log")
                    && path != self.dir.join("server.log")
                {
                    logs.push(path);
                }
            }
        }
        for path in logs {
            text.push_str(&format!(
                "\n--- {} ---\n{}",
                path.display(),
                log_tail(&path)
            ));
        }
        text
    }

    /// A session's status, events and logs, for a failure's message.
    fn story(&self, session: &str) -> String {
        // `events` is a stream: every read is bounded.
        let get = |path: String| curl(&["-sS", "--max-time", "5", &self.url(&path)]).1;
        format!(
            "session: {}\nevents: {}\nlogs: {}",
            get(format!("/api/v1/sessions/{session}")),
            get(format!("/api/v1/sessions/{session}/events")),
            get(format!("/api/v1/sessions/{session}/logs")),
        )
    }

    /// `GET path` as JSON.
    fn get(&self, path: &str) -> serde_json::Value {
        let (ok, body) = curl(&["-fsS", "--max-time", "30", &self.url(path)]);
        assert!(ok, "GET {path}: {body}");
        serde_json::from_str(&body).unwrap_or_else(|e| panic!("GET {path}: {e}: {body}"))
    }

    /// A `vm-sessions/launch` request for the probe.
    fn vm_session_request(
        &self,
        name: &str,
        image: &str,
        timeout_ms: u64,
        key: &str,
    ) -> serde_json::Value {
        serde_json::json!({
            "vm_orchestrator": "aws-ec2",
            "vm_name": name,
            "base_image": image,
            "agent": "nsp10-probe",
            "prompt": "nsp10 run a command on the plain instance",
            "server_url": self.url(""),
            "owner_rest_base_url": self.url(""),
            "fleet_url": format!("https://127.0.0.1:{}", self.fleet),
            "enrollment_timeout_ms": timeout_ms,
            "credential_env": [{"name": CREDENTIAL_ENV, "value": key}],
            "output_files": ["nsp10-probe.out"],
        })
    }

    /// `POST path` with `body` in a thread; joins to `(HTTP code, body)`.
    fn post(
        &self,
        path: &str,
        body: &serde_json::Value,
    ) -> std::thread::JoinHandle<(String, String)> {
        let file = self.dir.join(format!("request-{}.json", unique()));
        std::fs::write(&file, body.to_string()).expect("request");
        let out = self.dir.join(format!("response-{}.json", unique()));
        let url = self.url(path);
        std::thread::spawn(move || {
            let output = Command::new("curl")
                .args([
                    "-sS",
                    "--max-time",
                    "1500",
                    "-H",
                    "Content-Type: application/json",
                    "-o",
                ])
                .arg(&out)
                .args(["-w", "%{http_code}", "--data"])
                .arg(format!("@{}", file.display()))
                .arg(&url)
                .stdin(Stdio::null())
                .reliable_output()
                .expect("curl");
            (
                String::from_utf8_lossy(&output.stdout).into_owned(),
                std::fs::read_to_string(&out).unwrap_or_default(),
            )
        })
    }
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default()
}

fn curl(args: &[&str]) -> (bool, String) {
    let output = Command::new("curl")
        .args(args)
        .stdin(Stdio::null())
        .reliable_output()
        .expect("curl");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

// ───────────────────────── assertions shared by the routes ─────────────────────────

/// `needle` in a request body as it is, base64-encoded, or in its decoded
/// `UserData`.
fn carries(body: &[u8], needle: &str) -> bool {
    let text = String::from_utf8_lossy(body);
    let b64 = base64::engine::general_purpose::STANDARD.encode(needle);
    let user_data = parse_form(body)
        .get("UserData")
        .and_then(|u| base64::engine::general_purpose::STANDARD.decode(u).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    text.contains(needle) || text.contains(&b64) || user_data.contains(needle)
}

fn sha256_hex(text: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

/// The plain launch's `RunInstances`: Canonical's image, terminating on a
/// guest-initiated shutdown, with the SSH access document as its only
/// `UserData` (no payload, token or `secret`). Returns the runner's
/// authorized key field.
fn assert_plain_launch(run: &BTreeMap<String, String>, secret: &str) -> String {
    assert_eq!(
        run.get("ImageId").map(String::as_str),
        Some(EXPECTED_PLAIN),
        "{run:?}"
    );
    assert_eq!(
        run.get("InstanceInitiatedShutdownBehavior").map(String::as_str),
        Some("terminate"),
        "{run:?}"
    );
    let user_data = decoded_user_data(run);
    note(format!(
        "[nsp10] the plain launch's user data: {} bytes",
        user_data.len()
    ));
    let (head, body) = user_data.split_once('\n').expect("lines");
    assert_eq!(head, "#cloud-config");
    let config: serde_json::Value = serde_json::from_str(body).expect("JSON cloud-config");
    let mut keys: Vec<&str> =
        config.as_object().expect("a table").keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        [
            "disable_root",
            "ssh_authorized_keys",
            "ssh_deletekeys",
            "ssh_genkeytypes",
            "ssh_keys",
            "ssh_pwauth"
        ],
        "the SSH access document and nothing else"
    );
    for absent in [secret, "write_files", "bootstrap", "enrollment", "token"] {
        assert!(
            !user_data.contains(absent),
            "{absent:?} is not in the plain launch's user data"
        );
    }
    config["ssh_authorized_keys"][0]
        .as_str()
        .and_then(|k| k.split_whitespace().nth(1))
        .expect("the runner's key")
        .to_string()
}

/// The guest after the handover, inspected through the test's own account:
/// its machine id and what it holds. Asserts the handoff is consumed, the
/// provisioning directory removed, the runner's key revoked, the checked
/// binary installed, and `secret` in no file of the scanned trees.
/// Returns the guest's machine id and the probe output files it holds (the
/// probe writes `nsp10-probe.out` in its working directory).
fn inspect_guest(
    key: &Path,
    port: u16,
    runner_key: &str,
    secret: &str,
    ah_digest: &str,
) -> (String, String) {
    let mut inspect = inspect_target(key, port);
    let seen = inspect
        .run(&format!(
            "set -u\n\
             echo machine-id: $(cat /etc/machine-id)\n\
             [ -e /var/lib/ah/bootstrap.json ] && echo HANDOFF-PRESENT || echo handoff-gone\n\
             ls -A /var/lib/ah | sed 's/^/var-lib-ah: /'\n\
             [ -e {DEFAULT_PROVISIONING_STAGING} ] && echo STAGING-PRESENT || echo staging-gone\n\
             for f in $(grep -rlF -- '{secret}' /var/lib/ah /var/lib/cloud /var/tmp /tmp /root /home /etc 2>/dev/null | sort); do echo secret-in: $f; done\n\
             echo runner-key-authorized: $(grep -cF -- '{runner_key}' /home/{PLAIN_BASE_ADMIN_USER}/.ssh/authorized_keys)\n\
             echo ah: $(sha256sum /usr/bin/ah | cut -d' ' -f1)\n\
             for f in $(find / -xdev -name nsp10-probe.out 2>/dev/null); do echo probe-file: $f; cat \"$f\"; done\n"
        ))
        .expect("inspect the guest");
    note(format!("[nsp10] the guest:\n{}", seen.stdout));
    assert!(seen.stdout.contains("handoff-gone"), "{}", seen.stdout);
    assert!(
        !seen.stdout.lines().any(|l| l.starts_with("var-lib-ah: .bootstrap")),
        "no handoff copy is left beside it: {}",
        seen.stdout
    );
    assert!(seen.stdout.contains("staging-gone"), "{}", seen.stdout);
    assert!(
        !seen.stdout.lines().any(|l| l.starts_with("secret-in: ")),
        "no file on the guest holds the session's key: {}",
        seen.stdout
    );
    assert!(
        seen.stdout.contains("runner-key-authorized: 0"),
        "{}",
        seen.stdout
    );
    assert!(
        seen.stdout
            .contains(&format!("ah: {}", ah_digest.trim_start_matches("sha256:"))),
        "the guest runs the checked binary: {}",
        seen.stdout
    );
    let machine_id = seen
        .stdout
        .lines()
        .find_map(|l| l.strip_prefix("machine-id: "))
        .expect("the guest's machine id")
        .trim()
        .to_string();
    let probe_files = seen
        .stdout
        .split_once("probe-file: ")
        .map(|(_, rest)| rest.to_string())
        .unwrap_or_default();
    (machine_id, probe_files)
}

/// The probe ran in the guest whose machine id is `machine_id`, as `agent`,
/// under the enrolled guest's units, and saw `expected` (`name: digest`).
fn assert_probe_ran(output: &str, machine_id: &str, expected: &[String]) {
    let mut wanted = vec![
        "NSP10-PROBE-BEGIN".to_string(),
        "NSP10-PROBE-END".to_string(),
        "os: Ubuntu 24.04".to_string(),
        "user: agent".to_string(),
        "bootstrap-unit: active".to_string(),
        "enrollment-agent: active".to_string(),
        format!("machine-id: {machine_id}"),
    ];
    wanted.extend_from_slice(expected);
    for line in wanted {
        assert!(
            output.contains(&line),
            "{line:?} in the probe's output:\n{output}"
        );
    }
}

/// Wait (bounded) until EC2 is asked to terminate the plain instance the
/// session ran on: whatever ends the session tears its instance down.
fn wait_terminated(ec2: &RecordingEc2, run: &BTreeMap<String, String>, server: &LocalServer) {
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        let plain: Vec<String> = ec2.with(|s| s.terminated.keys().cloned().collect());
        if !plain.is_empty() {
            note(format!("[nsp10] the server terminated {plain:?}"));
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the server never terminated the plain instance of {:?}; its log:\n{}",
            run.get("ImageId"),
            server.log()
        );
        std::thread::sleep(Duration::from_secs(2));
    }
}

fn no_secret_in_ec2(ec2: &RecordingEc2, secret: &str) {
    for request in ec2.server.captured() {
        assert!(
            !carries(&request.body, secret),
            "the session key is in no EC2 request: {}",
            String::from_utf8_lossy(&request.body)
        );
    }
}

fn vm(name: &str) -> VmCreateOptions<'_> {
    VmCreateOptions {
        name: Some(name),
        image: "default",
        cpus: None,
        memory_mb: None,
        disk_gb: None,
        mounts: vec![],
        ssh_user: None,
        cloud_init: None,
    }
}

fn control_payload() -> BootstrapPayload {
    BootstrapPayload::new(
        "vm-nsp10-control",
        "org-nsp10",
        "proj-nsp10",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "nsp10".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.net:8443".to_string(),
            fleet_url: None,
            server_spiffe_id: "spiffe://ah.local/ah/serve/nsp10".to_string(),
            server_tls_pin_sha256: "cd".repeat(32),
            method: EnrollmentMethod::JwtToken,
            token: Some("nsp10-control-token".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

// ───────────────────────── the tests ─────────────────────────

/// A configured `ah` that changes after the check is refused by its copy's
/// checksum, before any provisioning, and the instance is terminated.
/// @tag nsp10
/// @tag e2e
#[test]
fn e2e_nsp10_plain_instance_runner_refuses_a_changed_ah() {
    if !gate("e2e_nsp10_plain_instance_runner_refuses_a_changed_ah") {
        return;
    }
    let work = tempfile::Builder::new().prefix("nsp10-checksum-").tempdir().expect("work");
    let control = work.path().join("control-ah");
    std::fs::write(&control, b"nsp10 checksum control\n").expect("control binary");
    let ec2 = RecordingEc2::start(None);
    let port = free_port();
    ec2.with(|s| {
        s.next_port = port;
        s.change_on_launch = Some(control.clone());
    });
    let launch_work = work.path().join("launch");
    let payload = control_payload();
    let tags = BTreeMap::from([("ah-lease-id".to_string(), "lease-nsp10-control".to_string())]);
    let started = Instant::now();
    let refused = launch_aws_plain_session(
        &ec2.orchestrator(),
        &AwsSessionRequest {
            region: REGION,
            vm: vm("nsp10-control"),
            bootstrap: &payload,
            tags: &tags,
            idempotency_token: Some("op-nsp10-control"),
            launch: &AwsLaunchOptions {
                plain_base_ah_binary: Some(control.clone()),
                ..AwsLaunchOptions::default()
            },
        },
        &PlainSessionOptions {
            bundle: None,
            work_dir: &launch_work,
            ssh_port: port,
            reachable_within: Duration::from_secs(600),
            provisioning_staging: DEFAULT_PROVISIONING_STAGING,
            bundle_staging: DEFAULT_TARGET_STAGING,
        },
    );
    note(format!(
        "[nsp10] checksum control: {refused:?} after {:?}",
        started.elapsed()
    ));
    match refused {
        Err(AwsDeliveryError::AfterLaunch {
            instance_id,
            terminated,
            error,
        }) => {
            assert_eq!(instance_id, "i-0nsp10plain1");
            assert_eq!(terminated, "ok");
            assert!(
                matches!(
                    *error,
                    AwsDeliveryError::SessionGuest(SessionGuestError::ChecksumMismatch { .. })
                ),
                "a changed ah is refused by its checksum: {error}"
            );
        }
        other => panic!("a changed ah fails after the launch: {other:?}"),
    }
    let terminations = ec2.requests("TerminateInstances");
    assert_eq!(terminations.len(), 1, "{terminations:?}");
    assert_eq!(
        terminations[0].get("InstanceId.1").map(String::as_str),
        Some("i-0nsp10plain1")
    );
    assert!(
        ec2.with(|s| s.stand_ins.is_empty() && s.booting.is_empty()),
        "the stand-in was terminated"
    );
    for kept in LAUNCH_FILES {
        assert!(
            !launch_work.join(kept).exists(),
            "a failed launch keeps no {kept}"
        );
    }
}

/// `vm-sessions/launch` of `default` with no session image in the account
/// runs the session on the plain base image; with the image it takes the
/// image path; a failed lookup and a non-base reference launch nothing.
/// @tag nsp10
/// @tag e2e
#[test]
fn e2e_nsp10_vm_sessions_launch_falls_back_to_plain_ami() {
    if !gate("e2e_nsp10_vm_sessions_launch_falls_back_to_plain_ami") {
        return;
    }
    let work = tempfile::Builder::new().prefix("nsp10-vm-sessions-").tempdir().expect("work");
    let ah = stripped_ah(work.path());
    let (disk, inspect_key) = prepare_stand_in_disk(work.path(), &ah);
    let ec2 = RecordingEc2::start(Some(disk));
    let port = free_port();
    ec2.with(|s| {
        s.next_port = port;
        s.keep_terminated = true;
    });
    let server = LocalServer::start(&work.path().join("server"), &ah, &ec2, port);
    let key = format!("sk-nsp10-vm-session-test-key-{}", std::process::id());

    // ── Negative controls: nothing boots for any of them. ──
    // A tagged session image: the image path, with the payload in UserData.
    ec2.with(|s| s.session_image = true);
    let from = ec2.server.captured().len();
    let (_, body) = server
        .post(
            "/api/v1/vm-sessions/launch",
            &server.vm_session_request("nsp10-image", "default", 15_000, &key),
        )
        .join()
        .expect("launch");
    let (runs, plain_lookup) = ec2.since(from);
    note(format!("[nsp10] tagged image: {body}"));
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        runs[0].get("ImageId").map(String::as_str),
        Some(SESSION_IMAGE)
    );
    assert!(
        decoded_user_data(&runs[0]).contains("bootstrap.json"),
        "the image path carries the payload"
    );
    assert!(!plain_lookup, "no plain-image lookup on the image path");
    ec2.with(|s| s.session_image = false);
    // A lookup that fails launches nothing.
    ec2.with(|s| s.fail_describe_images = true);
    let from = ec2.server.captured().len();
    let (_, body) = server
        .post(
            "/api/v1/vm-sessions/launch",
            &server.vm_session_request("nsp10-lookup-fails", "default", 15_000, &key),
        )
        .join()
        .expect("launch");
    note(format!("[nsp10] failed lookup: {body}"));
    let (runs, _) = ec2.since(from);
    assert!(
        runs.is_empty(),
        "a failed lookup launches nothing: {runs:?}"
    );
    assert!(
        !ec2.requests("DescribeImages").is_empty(),
        "the lookup was made (and failed)"
    );
    ec2.with(|s| s.fail_describe_images = false);
    // A reference that is no session image reference launches nothing.
    let from = ec2.server.captured().len();
    let (_, body) = server
        .post(
            "/api/v1/vm-sessions/launch",
            &server.vm_session_request("nsp10-other-ref", "team-build-box", 15_000, &key),
        )
        .join()
        .expect("launch");
    note(format!("[nsp10] non-base reference: {body}"));
    let (runs, plain_lookup) = ec2.since(from);
    assert!(
        runs.is_empty() && !plain_lookup,
        "a non-base reference never falls back: {runs:?}"
    );
    assert!(
        ec2.with(|s| s.stand_ins.is_empty() && s.booting.is_empty()),
        "nothing was booted"
    );

    // ── The fallback. ──
    let from = ec2.server.captured().len();
    let name = format!("nsp10-plain-{}", std::process::id());
    let started = Instant::now();
    let (http, body) = server
        .post(
            "/api/v1/vm-sessions/launch",
            &server.vm_session_request(&name, "default", 600_000, &key),
        )
        .join()
        .expect("launch");
    note(format!(
        "[nsp10] vm-sessions/launch: HTTP {http} after {:?}",
        started.elapsed()
    ));
    assert_eq!(http, "200", "{body}; the server's log:\n{}", server.log());
    let response: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(
        response["status"],
        "agent_exited",
        "{body}; the server's log:\n{}",
        server.log()
    );
    assert_eq!(response["exit_code"], 0, "{body}");
    assert_eq!(response["executor_id"], name.as_str(), "{body}");
    let probe_out = response["output_files"]
        .as_array()
        .and_then(|files| files.iter().find(|f| f["path"] == "nsp10-probe.out"))
        .and_then(|f| f["content_base64"].as_str())
        .map(|b| {
            String::from_utf8_lossy(
                &base64::engine::general_purpose::STANDARD.decode(b).expect("base64"),
            )
            .into_owned()
        })
        .unwrap_or_default();
    note(format!("[nsp10] nsp10-probe.out:\n{probe_out}"));

    let (runs, plain_lookup) = ec2.since(from);
    assert!(plain_lookup, "the plain-image lookup was made");
    assert_eq!(runs.len(), 1, "one launch, the plain one: {runs:?}");
    let runner_key = assert_plain_launch(&runs[0], &key);
    wait_terminated(&ec2, &runs[0], &server);
    let ah_digest = format!(
        "sha256:{}",
        run(Command::new("sha256sum").arg(&ah), "sha256sum ah")
            .split_whitespace()
            .next()
            .unwrap_or_default()
    );
    let (machine_id, probe_files) =
        inspect_guest(&inspect_key, port, &runner_key, &key, &ah_digest);
    assert_probe_ran(
        &probe_out,
        &machine_id,
        &[format!("credential-sha256: {}", sha256_hex(&key))],
    );
    assert!(
        !probe_out.contains(&key),
        "the probe reports the key's digest only"
    );
    // The output the launch returned is the file the probe wrote in the guest.
    assert!(
        probe_files.contains(probe_out.trim()),
        "the returned output is the guest's file: {probe_files}"
    );
    no_secret_in_ec2(&ec2, &key);
    assert!(
        ec2.with(|s| s.unexpected.is_empty()),
        "{:?}",
        ec2.with(|s| s.unexpected.clone())
    );
    // The launch's work directory sits beside the server's database.
    let launches = server.dir.join("aws-plain-base");
    assert!(
        std::fs::read_dir(&launches).map(|d| d.count() == 0).unwrap_or(true),
        "the server keeps no launch's keys or pin: {}",
        launches.display()
    );
}

/// Record a `cloud-vm-image` starting point naming `reference` in the
/// database the server in `server_dir` will open; its id. Done before the
/// server starts: two processes writing one SQLite database at once corrupted
/// it in an earlier run.
fn record_artifact(server_dir: &Path, reference: &str, recipe: &str) -> String {
    use ah_domain_types::starting_point::{
        StartingPointArchitecture, StartingPointArtifactKind, StartingPointExecutionEnvironment,
        StartingPointExecutionEnvironmentKind,
    };
    use ah_local_db::{
        Database, PoolConfig, RecordLayer4BranchStartingPointArtifactParams, StartingPointStore,
        TenantContext,
    };
    std::fs::create_dir_all(server_dir).expect("server dir");
    let db_path = server_dir.join("daemon.db");
    let reference = reference.to_string();
    let recipe = recipe.to_string();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async move {
            let db = Database::open_sqlite_path(&db_path, &PoolConfig::default())
                .await
                .expect("open the server's database");
            let id = StartingPointStore::new(db.pool(), &TenantContext::default())
                .record_layer4_branch_starting_point_artifact(
                    &RecordLayer4BranchStartingPointArtifactParams {
                        repo_url: REPO_URL.to_string(),
                        resolved_source_commit: REPO_COMMIT.to_string(),
                        source_ref: Some("refs/heads/main".to_string()),
                        recipe_cache_key: format!("{recipe}-key"),
                        recipe_name: recipe.clone(),
                        mode: "clean".to_string(),
                        parent_artifact_identity: format!("{recipe}-parent"),
                        artifact_kind: StartingPointArtifactKind::CloudVmImage,
                        provider: "aws-ec2".to_string(),
                        provider_reference: reference,
                        provider_metadata: BTreeMap::new(),
                        execution_environment: StartingPointExecutionEnvironment {
                            kind: StartingPointExecutionEnvironmentKind::CloudVm,
                            name: "aws-ec2".to_string(),
                        },
                        architecture: StartingPointArchitecture::current(),
                        size_bytes: 8 << 30,
                        actual_size_bytes: None,
                        logical_size_bytes: None,
                        build_duration: Duration::from_secs(1),
                        created_at: chrono::Utc::now(),
                    },
                )
                .await
                .expect("record the cloud image starting point")
                .id;
            db.pool().close().await;
            id
        })
}

/// A Claude task exactly selecting `starting_point`, with its own provider
/// key.
fn task_request(starting_point: &str, workspace: &Path, key: &str) -> serde_json::Value {
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::{
        CreateTaskRequest, LlmProviderConfig, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
        RuntimeType,
    };
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: Some("nsp10-plain-ami".to_string()),
        prompt: "nsp10 run a command on the plain instance".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: Some(url::Url::parse(REPO_URL).expect("url")),
            branch: Some("main".to_string()),
            commit: Some(REPO_COMMIT.to_string()),
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "default".to_string(),
            count: 1,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: Some(LlmProviderConfig {
            api_style: Default::default(),
            base_url: url::Url::parse("https://llm.nsp10.example.test/v1").expect("url"),
            api_key: key.to_string(),
            api_key_is_placeholder: false,
            model: None,
        }),
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: Default::default(),
        webhooks: Vec::new(),
        from_snapshot: Some(starting_point.to_string()),
        context_files: None,
        task_context_files: None,
        fleet: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    };
    serde_json::to_value(request).expect("JSON")
}

/// The session's status, polled until it ends or `within` passes.
fn wait_session_end(server: &LocalServer, session: &str, within: Duration) -> String {
    let deadline = Instant::now() + within;
    loop {
        let status = server.get(&format!("/api/v1/sessions/{session}"))["status"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "the session {session} did not end (status {status}); the server's log:\n{}",
            server.log()
        );
        std::thread::sleep(Duration::from_secs(2));
    }
}

/// A REST task whose exactly selected cloud image names the session base
/// image runs on the plain base image when the account holds none; one
/// naming its own AMI takes the image path.
/// @tag nsp10
/// @tag e2e
#[test]
fn e2e_nsp10_rest_cloud_image_route_falls_back_to_plain_ami() {
    if !gate("e2e_nsp10_rest_cloud_image_route_falls_back_to_plain_ami") {
        return;
    }
    let work = tempfile::Builder::new().prefix("nsp10-rest-route-").tempdir().expect("work");
    let ah = stripped_ah(work.path());
    let (disk, inspect_key) = prepare_stand_in_disk(work.path(), &ah);
    let ec2 = RecordingEc2::start(Some(disk));
    let port = free_port();
    ec2.with(|s| {
        s.next_port = port;
        s.keep_terminated = true;
    });
    let server_dir = work.path().join("server");
    let ami_artifact = record_artifact(&server_dir, "ami-0nsp10startingpoint", "nsp10-own-ami");
    let artifact = record_artifact(&server_dir, "default", "nsp10-base-image");
    let server = LocalServer::start(&server_dir, &ah, &ec2, port);
    let workspace = work.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    let key = format!("sk-ant-nsp10-rest-session-key-{}", std::process::id());

    // ── The fallback: the artifact names the session base image. ──
    let from = ec2.server.captured().len();
    let started = Instant::now();
    let (http, body) = server
        .post("/api/v1/tasks", &task_request(&artifact, &workspace, &key))
        .join()
        .expect("task");
    assert!(http.starts_with('2'), "create task: HTTP {http} {body}");
    let created: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    let session = created["session_ids"][0].as_str().expect("a session").to_string();
    let status = wait_session_end(&server, &session, Duration::from_secs(1200));
    note(format!(
        "[nsp10] the task's session {session}: {status} after {:?}",
        started.elapsed()
    ));
    // `events` is a stream: the read is bounded and takes what it has.
    let events = curl(&[
        "-sS",
        "--max-time",
        "5",
        &server.url(&format!("/api/v1/sessions/{session}/events")),
    ])
    .1;
    let logs = curl(&[
        "-fsS",
        "--max-time",
        "30",
        &server.url(&format!("/api/v1/sessions/{session}/logs")),
    ])
    .1;
    let sessions = curl(&["-fsS", "--max-time", "30", &server.url("/api/v1/sessions")]).1;
    // The task's session is delegated to a child VM session
    // (`vm-session-ah-cloud-sp-…`, naming it as its parent), which records
    // the agent's output in its logs.
    let listed: serde_json::Value = serde_json::from_str(&sessions).expect("the session list");
    let child = listed["items"]
        .as_array()
        .or_else(|| listed.as_array())
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str())
        .filter(|id| id.starts_with("vm-session-ah-cloud-sp-"))
        .find(|id| server.get(&format!("/api/v1/sessions/{id}")).to_string().contains(&session))
        .unwrap_or_else(|| panic!("no child VM session names {session} as its parent: {sessions}"))
        .to_string();
    let child_status = server.get(&format!("/api/v1/sessions/{child}"))["status"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let child_logs = curl(&[
        "-fsS",
        "--max-time",
        "30",
        &server.url(&format!("/api/v1/sessions/{child}/logs")),
    ])
    .1;
    note(format!(
        "[nsp10] the child VM session {child}: {child_status}"
    ));
    assert_eq!(child_status, "completed", "{}", server.story(&child));
    let record = format!("{events}\n{logs}\n{child_logs}");
    assert_eq!(
        status,
        "completed",
        "the task's session takes the child's zero exit; {}\nlog:\n{}",
        server.story(&session),
        server.log()
    );

    let (runs, plain_lookup) = ec2.since(from);
    assert!(plain_lookup, "the plain-image lookup was made");
    let plain: Vec<&BTreeMap<String, String>> = runs
        .iter()
        .filter(|r| r.get("ImageId").map(String::as_str) == Some(EXPECTED_PLAIN))
        .collect();
    assert_eq!(plain.len(), 1, "{runs:?}");
    let runner_key = assert_plain_launch(plain[0], &key);
    wait_terminated(&ec2, plain[0], &server);
    let ah_digest = format!(
        "sha256:{}",
        run(Command::new("sha256sum").arg(&ah), "sha256sum ah")
            .split_whitespace()
            .next()
            .unwrap_or_default()
    );
    let (machine_id, probe_files) =
        inspect_guest(&inspect_key, port, &runner_key, &key, &ah_digest);
    // The child's outcome reaches the task's session: it records the
    // delegation with the child's zero exit. (A Claude session's output
    // travels in its uploaded session recording, which this test does not
    // decode; the probe's own output file in the guest shows what it ran.)
    assert!(
        events.contains("\"status\":\"agent_exited\",\"exitCode\":0"),
        "the task's session records the child's zero exit: {events}"
    );
    assert_probe_ran(
        &probe_files,
        &machine_id,
        &[format!("anthropic-key-sha256: {}", sha256_hex(&key))],
    );
    assert!(
        !record.contains(&key),
        "the records carry the key's digest only"
    );
    // ── Negative control, after the fallback: an artifact naming its own AMI
    // never falls back. (Its session then waits for an enrollment that never
    // comes, and the task executor runs no further task meanwhile, so it runs
    // last.) ──
    let from = ec2.server.captured().len();
    let (http, body) = server
        .post(
            "/api/v1/tasks",
            &task_request(&ami_artifact, &workspace, &key),
        )
        .join()
        .expect("task");
    assert!(http.starts_with('2'), "create task: HTTP {http} {body}");
    let created: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    let ami_session = created["session_ids"][0].as_str().unwrap_or_default().to_string();
    let stand_ins_before = ec2.with(|s| s.stand_ins.len() + s.booting.len());
    let deadline = Instant::now() + Duration::from_secs(120);
    let runs = loop {
        let (runs, _) = ec2.since(from);
        if !runs.is_empty() {
            break runs;
        }
        assert!(
            Instant::now() < deadline,
            "the task reached no RunInstances; {}\nlog:\n{}",
            server.story(&ami_session),
            server.log()
        );
        std::thread::sleep(Duration::from_secs(1));
    };
    let (_, plain_lookup) = ec2.since(from);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        runs[0].get("ImageId").map(String::as_str),
        Some("ami-0nsp10startingpoint")
    );
    assert!(
        !plain_lookup,
        "an artifact's own AMI is launched, never the plain base"
    );
    assert_eq!(
        ec2.with(|s| s.stand_ins.len() + s.booting.len()),
        stand_ins_before,
        "nothing was booted for it"
    );

    no_secret_in_ec2(&ec2, &key);
    assert!(
        ec2.with(|s| s.unexpected.is_empty()),
        "{:?}",
        ec2.with(|s| s.unexpected.clone())
    );
}
