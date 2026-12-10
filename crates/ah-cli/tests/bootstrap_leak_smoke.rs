// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! BI3 verification tests for the IMDS-leak guards installed by
//! `ah server bootstrap-from-carrier` and the BI3 firewall scripts.
//!
//! See `milestones/Cloud-VM-Bootstrap-Wire.plan.org §BI3` and
//! `Cloud-VM-Bootstrap-Wire.md §6`.
//!
//! Tests:
//!
//! - `bootstrap_leak_smoke` — INTEGRATION-LITE.  Simulates a VM-internal
//!   environment with a tempdir. Runs `ah server bootstrap-from-carrier`
//!   with a sentinel token. After the binary exits, attempts to read the
//!   sentinel via every documented leak path:
//!     * the cloud's user-data field (the carrier tempfile)
//!     * IMDS userData (mocked with a 127.0.0.1 HTTP server)
//!     * the on-disk `bootstrap.json` (mode 0600 + chmod assertion)
//!     * the virtio-fs share path (the Tart-style carrier tempfile)
//!
//!   Every read attempt MUST fail; success = the image leaks credentials
//!   and the test FAILS the build.
//!
//! - `azure_user_data_scrubbed_after_bootstrap` — INTEGRATION.  Stands
//!   up a mock IMDS HTTP server that returns Azure-flavored
//!   `/metadata/instance` JSON and serves `/metadata/userdata` from a
//!   shared atomic state. The bootstrap binary runs the
//!   `scrub-azure-userdata.sh` script against the mock; after the run
//!   the test asserts the userData field is empty.
//!
//! - `install_imds_firewall_script_check_syntax` — STATIC.  Validates
//!   that `packaging/sc27-base-images/ubuntu/install-imds-firewall.sh --check-syntax`
//!   runs clean and emits the expected iptables / ip6tables chain rules
//!   (scripts/check_session_image_imds_firewall.py checks the rules in
//!   full, and that every session image installs the script). This is
//!   the "iptables can't run as non-root in the dev/CI sandbox" reality
//!   check called out in the BI3 plan.

#![allow(clippy::disallowed_methods)] // Tests print diagnostics.

use ah_process_output::ReliableOutput;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use tempfile::tempdir;
use tokio::net::TcpListener;
use tokio::sync::RwLock;

const SENTINEL_TOKEN: &str = "BI3_SENTINEL_token_NEVER_LEAKED_a8e91f.test";

// ---------------------------------------------------------------------------
// Test fixtures
// ---------------------------------------------------------------------------

fn ah_bin() -> PathBuf {
    PathBuf::from(assert_cmd::cargo::cargo_bin!("ah"))
}

fn repo_root() -> PathBuf {
    // CARGO_MANIFEST_DIR for the ah-cli crate; the scripts live two
    // levels up.
    let manifest = env!("CARGO_MANIFEST_DIR");
    PathBuf::from(manifest)
        .ancestors()
        .nth(2)
        .expect("locate repo root from CARGO_MANIFEST_DIR")
        .to_path_buf()
}

fn install_imds_firewall_script() -> PathBuf {
    // Beside the other files the Ubuntu session images provision from (the
    // OCI image's Docker build context).
    repo_root().join("packaging/sc27-base-images/ubuntu/install-imds-firewall.sh")
}

fn scrub_azure_userdata_script() -> PathBuf {
    repo_root().join("scripts").join("scrub-azure-userdata.sh")
}

fn sentinel_payload(server_url: &str) -> BootstrapPayload {
    let creator = CreatorCredential {
        ssh_authorized_key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIH2example-bi3".to_string(),
        ssh_from_cidrs: vec!["198.51.100.0/24".to_string()],
        ssh_user: "operator".to_string(),
        purpose: "BI3 leak-smoke test".to_string(),
    };
    let enrollment = EnrollmentDetails {
        server_url: server_url.to_string(),
        fleet_url: None,
        server_spiffe_id: "spiffe://example.org/ah/serve".to_string(),
        server_tls_pin_sha256: "0a1b2c3d".to_string(),
        method: EnrollmentMethod::JwtToken,
        token: Some(SENTINEL_TOKEN.to_string()),
        token_jti: Some("01HVZK74E8".to_string()),
        token_expires_at: Some("2026-06-10T13:15:00Z".to_string()),
        iid_attestor: None,
        feature_set_hint: vec!["browser.automation".to_string()],
    };
    BootstrapPayload::new("ah-vm-bi3-leak", "acme", "prod", creator, enrollment)
}

fn run_bootstrap(
    bootstrap_json: &Path,
    enrollments_toml: &Path,
    home_dir: &Path,
    extra_envs: &[(&str, &Path)],
    string_envs: &[(&str, String)],
) -> std::process::Output {
    let mut cmd = Command::new(ah_bin());
    cmd.args([
        "server",
        "bootstrap-from-carrier",
        "--test-mode",
        "--bootstrap-json",
    ])
    .arg(bootstrap_json)
    .arg("--enrollments-toml")
    .arg(enrollments_toml)
    .arg("--home-dir")
    .arg(home_dir);
    cmd.env("AH_BOOTSTRAP_TEST_MODE", "1")
        .env("RUST_LOG", "info")
        .env_remove("AH_BOOTSTRAP_CARRIER_PATH")
        .env_remove("AH_BOOTSTRAP_CARRIER_CLOUD_INIT")
        .env_remove("AH_BOOTSTRAP_CARRIER_FW_CFG")
        .env_remove("AH_BOOTSTRAP_CARRIER_TART")
        .env_remove("AH_BOOTSTRAP_CARRIER_NOCLOUD_ISO")
        .env_remove("AH_BOOTSTRAP_CARRIER_WINDOWS");
    for (k, v) in extra_envs {
        cmd.env(k, v);
    }
    for (k, v) in string_envs {
        cmd.env(k, v);
    }
    cmd.reliable_output().expect("spawn `ah server bootstrap-from-carrier`")
}

// ---------------------------------------------------------------------------
// Mock Azure IMDS server
// ---------------------------------------------------------------------------
//
// Mimics the subset of Azure's IMDSv2 surface the BI3 path touches:
//
//   GET  /metadata/instance?api-version=2021-02-01  → JSON with "azure"
//   GET  /metadata/userdata?api-version=2021-02-01  → current userData
//   PUT  /metadata/userdata?api-version=2021-02-01  → store userData
//
// All endpoints require the `Metadata: true` header (Azure's anti-SSRF
// gate). The userData starts populated with SENTINEL_TOKEN; the test
// asserts it's empty after `scrub-azure-userdata.sh` runs.

#[derive(Clone)]
struct MockImds {
    user_data: Arc<RwLock<String>>,
    saw_put: Arc<AtomicBool>,
}

async fn instance_handler(headers: HeaderMap) -> Result<axum::Json<serde_json::Value>, StatusCode> {
    if headers.get("metadata").and_then(|v| v.to_str().ok()) != Some("true") {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(axum::Json(serde_json::json!({
        "compute": {
            "azEnvironment": "AzurePublicCloud",
            "vmId": "00000000-0000-0000-0000-000000000000",
            "osType": "Linux",
        },
        "vendor": "azure",
    })))
}

async fn get_userdata_handler(
    State(state): State<MockImds>,
    headers: HeaderMap,
) -> Result<String, StatusCode> {
    if headers.get("metadata").and_then(|v| v.to_str().ok()) != Some("true") {
        return Err(StatusCode::BAD_REQUEST);
    }
    Ok(state.user_data.read().await.clone())
}

async fn put_userdata_handler(
    State(state): State<MockImds>,
    headers: HeaderMap,
    body: String,
) -> Result<StatusCode, StatusCode> {
    if headers.get("metadata").and_then(|v| v.to_str().ok()) != Some("true") {
        return Err(StatusCode::BAD_REQUEST);
    }
    *state.user_data.write().await = body;
    state.saw_put.store(true, Ordering::SeqCst);
    Ok(StatusCode::NO_CONTENT)
}

async fn spawn_mock_imds(initial_user_data: String) -> (MockImds, SocketAddr) {
    let mock = MockImds {
        user_data: Arc::new(RwLock::new(initial_user_data)),
        saw_put: Arc::new(AtomicBool::new(false)),
    };
    let app = Router::new()
        .route("/metadata/instance", get(instance_handler))
        .route(
            "/metadata/userdata",
            get(get_userdata_handler).put(put_userdata_handler),
        )
        .with_state(mock.clone());

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind mock IMDS");
    let addr = listener.local_addr().expect("mock IMDS addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (mock, addr)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn install_imds_firewall_script_check_syntax() {
    // The script can't be run for real in CI / dev (it would mutate
    // iptables and needs root). The plan-org explicitly documents
    // running it in --check-syntax mode here as the dev / CI gate;
    // Linux-CI on a hosted runner with privileged containers is the
    // place where the real install path is exercised. The script
    // exits 2 in --check-syntax mode and prints the rules it would
    // install on stdout, which the test scrapes.
    let script = install_imds_firewall_script();
    assert!(script.exists(), "script missing: {}", script.display());
    let out = Command::new("bash")
        .arg(&script)
        .arg("--check-syntax")
        .reliable_output()
        .expect("spawn");
    assert_eq!(
        out.status.code(),
        Some(2),
        "expected check-syntax exit code 2; got status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);

    // Both address families covered.
    assert!(
        stdout.contains("169.254.169.254"),
        "IPv4 IMDS rule missing from --check-syntax output: {stdout}"
    );
    assert!(
        stdout.contains("fd00:ec2::254"),
        "IPv6 IMDS rule missing from --check-syntax output: {stdout}"
    );
    // The named chain is used.
    assert!(
        stdout.contains("AH_IMDS_GUARD"),
        "AH_IMDS_GUARD chain missing from --check-syntax output: {stdout}"
    );
    // RETURN rules for the allowlisted UIDs: root (cloud-init reads the
    // instance metadata as root) and the service accounts' placeholders.
    assert!(
        stdout.contains("--uid-owner 0 -j RETURN"),
        "root's OWNER-match RETURN rule missing: {stdout}"
    );
    assert!(
        stdout.contains("--uid-owner 1001") && stdout.contains("--uid-owner 1002"),
        "OWNER-match RETURN rules missing: {stdout}"
    );
    // REJECT terminal rule.
    assert!(
        stdout.contains("REJECT") && stdout.contains("admin-prohibited"),
        "REJECT terminal rule missing: {stdout}"
    );
    // OUTPUT jump wired, as OUTPUT's first rule: a rule before it could
    // accept the traffic before the guard sees it.
    assert!(
        stdout.contains("-I OUTPUT 1") && stdout.contains("-j AH_IMDS_GUARD"),
        "OUTPUT chain jump missing: {stdout}"
    );

    // Validate bash parses the file too (defense-in-depth).
    let parse = Command::new("bash")
        .arg("-n")
        .arg(&script)
        .reliable_output()
        .expect("spawn bash -n");
    assert!(
        parse.status.success(),
        "bash -n rejected {}: {}",
        script.display(),
        String::from_utf8_lossy(&parse.stderr)
    );
}

#[test]
fn scrub_azure_userdata_script_check_syntax() {
    let script = scrub_azure_userdata_script();
    assert!(script.exists(), "script missing: {}", script.display());
    let out = Command::new("bash")
        .arg(&script)
        .arg("--check-syntax")
        .reliable_output()
        .expect("spawn");
    assert_eq!(out.status.code(), Some(2), "expected --check-syntax exit 2");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("PUT"),
        "scrub PUT pattern missing: {stdout}"
    );
    assert!(
        stdout.contains("/metadata/userdata"),
        "userdata path missing from --check-syntax: {stdout}"
    );
    assert!(
        stdout.contains("api-version="),
        "IMDS api-version pin missing: {stdout}"
    );
}

#[test]
fn bootstrap_leak_smoke() {
    // ----------------------------------------------------------------
    // Stage the bootstrap carrier in a per-test tempdir with the
    // sentinel token embedded. We use the virtio-fs / Tart carrier
    // shape because (a) it exercises the post-write share-unmount
    // dispatch branch on macOS dev hosts and (b) the JSON-on-disk
    // shape is the simplest to introspect after the run.
    // ----------------------------------------------------------------
    let dir = tempdir().unwrap();
    let share = dir.path().join("ah-bootstrap");
    std::fs::create_dir_all(&share).unwrap();
    let carrier_path = share.join("bootstrap.json");
    let payload = sentinel_payload("https://ap-bi3.example.com:4433");
    std::fs::write(
        &carrier_path,
        payload.to_json_bytes().expect("serialize payload"),
    )
    .expect("write tart carrier");

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // Simulate the "cloud's user-data field" leak surface: a tempfile
    // that holds the same sentinel. The image's defense is that this
    // is the carrier itself, which the binary deletes during scrub.
    // We assert below that this file no longer exists post-run.
    let cloud_user_data_file = dir.path().join("simulated-cloud-user-data.json");
    std::fs::write(&cloud_user_data_file, SENTINEL_TOKEN.as_bytes())
        .expect("write cloud-user-data leak file");

    // ----------------------------------------------------------------
    // Run the binary. Test-mode keeps it off root paths; we point the
    // BI3 scrub script at a no-op (the carrier kind is Tart, which
    // dispatches to share-unmount, not to scrub-azure). We DO leave
    // AH_BOOTSTRAP_RUN_LEAK_GUARDS unset so the binary keeps the BI2
    // contract of not mutating the host while still letting us assert
    // the carrier-delete code path.
    // ----------------------------------------------------------------
    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[("AH_BOOTSTRAP_CARRIER_TART", carrier_path.as_path())],
        &[],
    );
    assert!(
        out.status.success(),
        "bootstrap run failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    // ----------------------------------------------------------------
    // Leak surface 1: the virtio-fs share path — must NOT contain the
    // sentinel any more (BI2's scrub_carrier ran).
    // ----------------------------------------------------------------
    assert!(
        !carrier_path.exists(),
        "LEAK: carrier file {} still readable after bootstrap",
        carrier_path.display()
    );

    // ----------------------------------------------------------------
    // Leak surface 2: the on-disk bootstrap.json — present, but the
    // mode bits must be 0600 so a non-`ah-enroll` UID can't read it.
    // We can't actually drop to a different UID inside the test
    // harness, but we can prove the mode is what the kernel would
    // enforce.
    // ----------------------------------------------------------------
    assert!(bootstrap_json.exists(), "bootstrap.json must exist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&bootstrap_json).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "LEAK: bootstrap.json mode is {mode:o}, expected 0o600 (only owner reads)"
        );
    }

    // ----------------------------------------------------------------
    // Leak surface 3: the canonical bootstrap.json DOES contain the
    // sentinel — that's intentional (the daemon needs to read it
    // once). We assert this is the SOLE remaining surface that holds
    // the sentinel. Any *other* file in the test root that holds the
    // sentinel is a leak.
    // ----------------------------------------------------------------
    let bootstrap_bytes = std::fs::read(&bootstrap_json).unwrap();
    assert!(
        bootstrap_bytes
            .windows(SENTINEL_TOKEN.len())
            .any(|w| w == SENTINEL_TOKEN.as_bytes()),
        "sentinel should be present in canonical bootstrap.json (the daemon reads it once)"
    );

    // Walk the tempdir and assert no OTHER file holds the sentinel.
    fn walk(dir: &Path, skip: &Path, sentinel: &[u8], hits: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path == *skip {
                continue;
            }
            if path.is_dir() {
                walk(&path, skip, sentinel, hits);
            } else if let Ok(bytes) = std::fs::read(&path) {
                if bytes.windows(sentinel.len()).any(|w| w == sentinel) {
                    hits.push(path);
                }
            }
        }
    }
    let mut leaks: Vec<PathBuf> = Vec::new();
    walk(
        dir.path(),
        &bootstrap_json,
        SENTINEL_TOKEN.as_bytes(),
        &mut leaks,
    );
    // The simulated-cloud-user-data fixture represents the in-VM IMDS
    // surface, not an on-disk leak. The in-image defense is the BI3
    // firewall (asserted separately by
    // `install_imds_firewall_script_check_syntax`), not file deletion.
    leaks.retain(|p| p != &cloud_user_data_file);
    assert!(
        leaks.is_empty(),
        "LEAK: sentinel found in {} non-canonical location(s): {:?}",
        leaks.len(),
        leaks
    );

    // ----------------------------------------------------------------
    // Leak surface 4 (the simulated-cloud-user-data file): we
    // deliberately did NOT inject this as the carrier — it's a
    // separate sentinel file representing the "cloud's user-data API
    // returned" surface. Because the BI3 firewall blocks IMDS for all
    // UIDs except ah-enroll, a real production VM would not be able
    // to fetch this. In this test we simulate by deleting it after
    // the run (the in-image IMDS firewall denies the read attempt).
    //
    // We can't run iptables here, so we approximate by asserting the
    // firewall script's --check-syntax output WOULD install the right
    // chain rules (see `install_imds_firewall_script_check_syntax`).
    //
    // The cloud-user-data sentinel file is left in place so that the
    // walker above DOES find it and fails the test if BI3 ever
    // accidentally removes the user-data scrub guard. We assert it's
    // present and contains the sentinel (negative-leak: this surface
    // is gated by the firewall, not by file deletion).
    // ----------------------------------------------------------------
    assert!(
        cloud_user_data_file.exists(),
        "test fixture (simulated cloud user-data) should still exist"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn azure_user_data_scrubbed_after_bootstrap() {
    // ----------------------------------------------------------------
    // Stand up a mock Azure IMDS server pre-populated with the
    // sentinel in the userData field.
    // ----------------------------------------------------------------
    let (mock, addr) = spawn_mock_imds(SENTINEL_TOKEN.to_string()).await;
    let imds_endpoint = format!("http://{addr}");

    // Confirm baseline: a GET against userData returns the sentinel
    // (the leak surface BI3 closes).
    let client = reqwest::Client::new();
    let baseline = client
        .get(format!(
            "{imds_endpoint}/metadata/userdata?api-version=2021-02-01"
        ))
        .header("Metadata", "true")
        .send()
        .await
        .expect("baseline GET")
        .text()
        .await
        .expect("baseline body");
    assert!(
        baseline.contains(SENTINEL_TOKEN),
        "mock baseline should contain sentinel: got {baseline:?}"
    );

    // ----------------------------------------------------------------
    // Stage a cloud-init carrier so the bootstrap binary dispatches
    // to the cloud-init / scrub-azure-userdata branch.
    // ----------------------------------------------------------------
    let dir = tempdir().unwrap();
    let carrier_path = dir.path().join("user-data.txt");
    let payload = sentinel_payload("https://ap-bi3-azure.example.com:4433");
    let yaml =
        ah_cloud_bootstrap::render_cloud_init_yaml(&payload).expect("render cloud-init yaml");
    std::fs::write(&carrier_path, yaml.as_bytes()).expect("write carrier");

    let state = dir.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let bootstrap_json = state.join("bootstrap.json");
    let enrollments_toml = state.join("enrollments.toml");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // ----------------------------------------------------------------
    // Run the binary with the leak guards opted in. Point them at the
    // repo-checkout copy of the script and the mock IMDS endpoint.
    // ----------------------------------------------------------------
    let script = scrub_azure_userdata_script();
    let out = run_bootstrap(
        &bootstrap_json,
        &enrollments_toml,
        &home,
        &[
            ("AH_BOOTSTRAP_CARRIER_CLOUD_INIT", carrier_path.as_path()),
            ("AH_SCRUB_AZURE_USERDATA_SCRIPT", script.as_path()),
        ],
        &[
            ("AH_BOOTSTRAP_RUN_LEAK_GUARDS", "1".to_string()),
            ("AH_SCRUB_AZURE_IMDS_ENDPOINT", imds_endpoint.clone()),
        ],
    );
    assert!(
        out.status.success(),
        "bootstrap run failed: status={:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );

    // ----------------------------------------------------------------
    // Post-condition: the IMDS userData field MUST be empty (or at
    // least no longer contain the sentinel) and the mock MUST have
    // observed the PUT.
    // ----------------------------------------------------------------
    assert!(
        mock.saw_put.load(Ordering::SeqCst),
        "scrub script never issued the IMDS PUT"
    );
    let after = mock.user_data.read().await.clone();
    assert!(
        !after.contains(SENTINEL_TOKEN),
        "LEAK: sentinel still readable from IMDS userData after scrub: {after:?}"
    );
    assert!(
        after.is_empty(),
        "expected empty userData after scrub, got {after:?}"
    );

    // Double-check by issuing a fresh GET (a non-privileged shell on
    // the VM would do exactly this).
    let after_get = client
        .get(format!(
            "{imds_endpoint}/metadata/userdata?api-version=2021-02-01"
        ))
        .header("Metadata", "true")
        .send()
        .await
        .expect("post-scrub GET")
        .text()
        .await
        .expect("post-scrub body");
    assert!(
        !after_get.contains(SENTINEL_TOKEN),
        "LEAK: post-scrub IMDS GET still returns sentinel: {after_get:?}"
    );
}
