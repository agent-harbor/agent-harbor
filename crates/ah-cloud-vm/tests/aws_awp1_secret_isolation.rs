// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: the `aws-provisioner` secret never leaves the vault and the minting
//! process (AWC-AREQ2: "never written to Terraform state or plans, to
//! user-data, to a guest, to a log, or to an environment file").
//! `specs/Cloud-VM-AWS-Account-Contract.md`,
//! `specs/Credential-Threat-Model.md` (credential isolation).
//!
//! The launch runs in a **child process** (this test binary, re-executed on
//! `awp1_launch_child` with a cleared environment), so what it writes and
//! what it hands to its own children is observable from outside: the child
//! mints a session from the vault credential, sends `RunInstances` with the
//! bootstrap payload as user-data, writes its full TRACE log and a session
//! file, and runs a recorder child that dumps the environment it inherited,
//! as any launch-time child (an `ssh`, a `terraform`) would inherit it. The
//! parent then scans every byte the launch produced, for the access key id
//! and for the secret half: every file under the launch's tree (home,
//! session directory, logs, children's recordings, and the vault directory
//! itself, which must hold only ciphertext), the child's stdout and stderr,
//! every EC2 request (headers, body, and the decoded user-data), and every
//! STS request (where the key id is allowed in the one place the protocol
//! puts it: the `Credential=` scope of the signed `AssumeRole`; the secret is
//! allowed nowhere).
//!
//! Mocks (`allowed_mocks`): STS and EC2 are the recording endpoints of
//! `support::aws_fakes` (AWS has no local mode for STS; EC2 costs money); the
//! `aws` program on the child's `PATH` is a stub that records its arguments
//! and environment, standing in for the AWS CLI that a profile source runs.
//! The vault is a real `ah_vault::Vault`; the launch is the production
//! adapter.
//!
//! What the launch writes today is exactly what the scan covers: the
//! launch's own temp directory (`TMPDIR` points inside the scanned tree, so a
//! temp file would be found), its home, session directory, log, children's
//! recordings and the vault, plus everything it sends (EC2, STS, IAM). A
//! third launch (`vault-rotating`) holds a key past `credential.rotate_after_days`,
//! so the mint-time rotation runs inside the launch: the old key and secret,
//! and the **replacement** key and secret it creates, are all needles, and
//! the IAM requests are scanned like the STS ones.
//!
//! The run's resource **ledger** (AWC-AREQ5 L1, AWP2) is scanned too: the
//! child's `AH_HOME` is inside the launch's tree, so the adapter writes the
//! ledger at its documented default location
//! (`<AH_HOME>/cloud/aws/ledger/<run>.jsonl`), and the scan must have read
//! that file, which must exist and hold the launch's instance.
//!
//! Vacuity guard: the same scan, run over a tree, a request pair and an
//! environment dump into which the secret is deliberately planted, finds it
//! in every one, a ledger file included. A second guard: the recorder child
//! and the `aws` stub do record the environment they were given (shown by
//! the profile launch); a third: the ledger file exists, is non-empty, holds
//! the launched instance, and is among the files the scan read.
//! Negative control: a launch from a profile source (no vault credential)
//! scans clean, and its `aws` child ran with a recorded, clean environment.
//! Falsifying mutation (performed by hand, recorded in the milestone file):
//! making the minter run `aws` with the key in its environment, in
//! `aws_session.rs`, turns the scan red; leaving the ledger out of the scan
//! turns the third guard red.

#![cfg(unix)]

mod support;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use ah_cloud_bootstrap::{
    BootstrapPayload, CreatorCredential, EnrollmentDetails, EnrollmentMethod,
};
use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment, AwsLaunchOptions};
use ah_cloud_vm::aws_ledger::{ledger_file_name, read_ledger};
use ah_cloud_vm::aws_provisioner::{
    AwsProvisionerCredential, ProvisionerMaterial, ProvisionerMetadata, Secret,
    VaultProvisionerStore,
};
use ah_cloud_vm::aws_session::{
    AwsCredentialConfig, AwsCredentialSource, AwsSessionContext, CredentialSelection,
};
use ah_cloud_vm::mock_http::CapturedRequest;
use ah_process_output::ReliableOutput;
use ah_vault::Vault;
use ah_vm::VmCreateOptions;
use base64::Engine as _;
use support::aws_fakes::{Ec2Fake, IamFake, KeyRecord, KeyStore, StsFake, event_log, key_store};
use support::{TestLog, parse_form};

const ACCOUNT: &str = "123456789012";
const ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";
/// The distinctive long-lived key the scan hunts for.
const KEY_ID: &str = "AKIAHARBORPROV2026XQ";
const SECRET: &str = "HarborVaultSecretHalfDistinct0123456789Z";
const VAULT_PASSPHRASE: &str = "awp1-isolation-vault-passphrase";
const CHILD_ROOT: &str = "AWP1_LAUNCH_CHILD_ROOT";
/// The run the child's launch is narrowed to.
const RUN_ID: &str = "run-awp1-0001";

/// The launch's ledger under its tree: the documented default location below
/// the child's `AH_HOME` (`<root>/state`).
fn ledger_path(root: &Path) -> PathBuf {
    root.join("state/cloud/aws/ledger").join(ledger_file_name(RUN_ID))
}

fn needles() -> Vec<(&'static str, &'static str)> {
    vec![("access key id", KEY_ID), ("secret access key", SECRET)]
}

// ---------------------------------------------------------------------------
// The launch child
// ---------------------------------------------------------------------------

fn payload(vm_id: &str) -> BootstrapPayload {
    BootstrapPayload::new(
        vm_id,
        "org-awp1",
        "proj-awp1",
        CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "agent".to_string(),
            purpose: "awp1".to_string(),
        },
        EnrollmentDetails {
            server_url: "https://ah.example.net:8443".to_string(),
            fleet_url: Some("https://ah.example.net:4433".to_string()),
            server_spiffe_id: "spiffe://ah.local/ah/serve/awp1".to_string(),
            server_tls_pin_sha256: "ab".repeat(32),
            method: EnrollmentMethod::JwtToken,
            token: Some("jwt".to_string()),
            token_jti: Some("jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        },
    )
}

/// A `tracing` writer that appends every event to the launch's log file.
#[derive(Clone)]
struct FileWriter(std::sync::Arc<Mutex<std::fs::File>>);

impl std::io::Write for FileWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.lock().unwrap().flush()
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for FileWriter {
    type Writer = FileWriter;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The child half: the launch. Without the marker variable it is not a child
/// and has nothing to do.
#[test]
fn awp1_launch_child() {
    let Some(root) = std::env::var_os(CHILD_ROOT).map(PathBuf::from) else {
        return;
    };
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));

    // The full TRACE log of the launch, in a file the parent scans.
    let log_file = std::fs::File::create(root.join("logs/launch.log")).unwrap();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(FileWriter(std::sync::Arc::new(Mutex::new(log_file))))
        .finish();
    tracing::subscriber::set_global_default(subscriber).unwrap();

    let context = AwsSessionContext::new(RUN_ID, "sess-awp1-0001").unwrap();
    let mode = var("AWP1_MODE");
    let env = AwsEnvironment::from_process();
    let mut config = AwsEc2Config {
        endpoint_override: Some(var("AWP1_EC2_URL")),
        session: Some(context),
        ..AwsEc2Config::default()
    };
    let orch = match mode.as_str() {
        "vault" | "vault-rotating" => {
            config.credential = AwsCredentialConfig {
                selection: CredentialSelection::Session(AwsCredentialSource::VaultStaticKey),
                // The default is 30 days: a 90-day-old key rotates, a new one does not.
                ..AwsCredentialConfig::default()
            };
            let mut vault = Vault::open(var("AWP1_VAULT_DIR"));
            vault.unlock(&var("AWP1_VAULT_PASSPHRASE")).expect("unlock the vault");
            AwsEc2Orchestrator::from_session_credentials(
                env,
                config,
                Some(std::sync::Arc::new(VaultProvisionerStore::new(vault))),
            )
        }
        "profile" => {
            config.credential = AwsCredentialConfig {
                selection: CredentialSelection::Session(AwsCredentialSource::Profile),
                profile: Some("sso".to_string()),
                ..AwsCredentialConfig::default()
            };
            AwsEc2Orchestrator::from_session_credentials(env, config, None)
        }
        other => panic!("unknown mode {other}"),
    }
    .expect("construct the adapter");

    let id = orch
        .create_vm_with_launch_options(
            &VmCreateOptions {
                name: Some("vm-awp1"),
                image: "ami-0awp1plain",
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: vec![],
                ssh_user: None,
                cloud_init: None,
            },
            &payload("vm-awp1"),
            &BTreeMap::new(),
            None,
            &AwsLaunchOptions::default(),
        )
        .expect("the launch");

    // The session's own file.
    std::fs::write(
        root.join("session/launch.json"),
        serde_json::json!({
            "vm_id": id, "run_id": RUN_ID, "session_id": "sess-awp1-0001", "mode": mode,
        })
        .to_string(),
    )
    .unwrap();

    // A child of the launch, as an `ssh` or a `terraform` would be: it gets
    // whatever environment this process has, and records it.
    let out = Command::new("/usr/bin/env").reliable_output().expect("run the recorder child");
    std::fs::write(root.join("children/launch-child.env"), out.stdout).unwrap();
}

// ---------------------------------------------------------------------------
// The parent: set up, run, scan
// ---------------------------------------------------------------------------

struct Launched {
    root: PathBuf,
    sts: StsFake,
    iam: IamFake,
    keys: KeyStore,
    ec2: Ec2Fake,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Write an executable script.
fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Run one launch in `root` in `mode` (`vault`, `vault-rotating` or `profile`).
fn launch(root: &Path, mode: &str) -> Launched {
    for d in [
        "home/.aws",
        "session",
        "logs",
        "children",
        "bin",
        "vault",
        "tmp",
    ] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    let keys = key_store();
    let events = event_log();
    let sts = StsFake::start(keys.clone(), events.clone(), ACCOUNT);
    sts.allow_role(ROLE);
    let ec2 = Ec2Fake::start(keys.clone(), events.clone());
    let iam = IamFake::start(
        keys.clone(),
        events.clone(),
        "arn:aws:iam::123456789012:user/ah-provisioner",
        &[KEY_ID],
    );

    // The `aws` stub: records its arguments and its environment, and for
    // `configure export-credentials` prints a profile session's document.
    let children = root.join("children");
    let profile_doc = root.join("profile-doc.json");
    std::fs::write(
        &profile_doc,
        serde_json::json!({
            "Version": 1,
            "AccessKeyId": "ASIAPROFILESESSION01",
            "SecretAccessKey": "awp1-profile-session-secret-00000000000",
            "SessionToken": "awp1-profile-session-token",
            "Expiration": (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        })
        .to_string(),
    )
    .unwrap();
    keys.lock().unwrap().insert(
        "ASIAPROFILESESSION01".to_string(),
        KeyRecord {
            secret: "awp1-profile-session-secret-00000000000".to_string(),
            token: Some("awp1-profile-session-token".to_string()),
            arn: "arn:aws:sts::123456789012:assumed-role/Sso/person".to_string(),
        },
    );
    let d = children.display();
    write_script(
        &root.join("bin/aws"),
        &format!(
            r#"#!/bin/sh
n=0
if [ -f '{d}/aws-count' ]; then read n < '{d}/aws-count'; fi
n=$((n + 1))
echo "$n" > '{d}/aws-count'
echo "$*" > '{d}/aws-call-'"$n"'.args'
/usr/bin/env > '{d}/aws-call-'"$n"'.env'
while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done < '{p}'
"#,
            p = profile_doc.display()
        ),
    );
    std::fs::write(
        root.join("home/.aws/config"),
        "[profile sso]\nlogin_session = arn:aws:sts::123456789012:assumed-role/Sso/person\nregion = us-east-1\n",
    )
    .unwrap();

    if mode == "vault" || mode == "vault-rotating" {
        // A real vault holding the distinctive key.
        let mut vault = Vault::open(root.join("vault"));
        vault.create(VAULT_PASSPHRASE).unwrap();
        let store = VaultProvisionerStore::new(vault);
        store
            .put(&AwsProvisionerCredential {
                name: "aws-provisioner".into(),
                metadata: ProvisionerMetadata {
                    account_id: ACCOUNT.into(),
                    role_arn: ROLE.into(),
                    region: "us-east-1".into(),
                    key_id: KEY_ID.into(),
                    // A key past `rotate_after_days` in the rotating launch.
                    created_at: if mode == "vault-rotating" {
                        chrono::Utc::now() - chrono::Duration::days(90)
                    } else {
                        chrono::Utc::now()
                    },
                    rotated_at: None,
                },
                material: ProvisionerMaterial::StaticKey {
                    access_key_id: KEY_ID.into(),
                    secret_access_key: Secret::new(SECRET),
                },
            })
            .unwrap();
        keys.lock().unwrap().insert(
            KEY_ID.to_string(),
            KeyRecord {
                secret: SECRET.to_string(),
                token: None,
                arn: "arn:aws:iam::123456789012:user/ah-provisioner".to_string(),
            },
        );
    }

    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "awp1_launch_child", "--nocapture"])
        .env_clear()
        .env(CHILD_ROOT, root)
        .env("AWP1_MODE", mode)
        .env("AWP1_EC2_URL", ec2.url())
        .env("AWP1_VAULT_DIR", root.join("vault"))
        .env("AWP1_VAULT_PASSPHRASE", VAULT_PASSPHRASE)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", root.join("bin").display()),
        )
        .env("HOME", root.join("home"))
        .env("AWS_CONFIG_FILE", root.join("home/.aws/config"))
        .env(
            "AWS_SHARED_CREDENTIALS_FILE",
            root.join("home/.aws/credentials"),
        )
        .env("AWS_ENDPOINT_URL_STS", sts.url())
        .env("AWS_ENDPOINT_URL_IAM", iam.url())
        .env("TMPDIR", root.join("tmp"))
        // The state directory, so the ledger lands inside the scanned tree.
        .env("AH_HOME", root.join("state"))
        .env("AWS_REGION", "us-east-1")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .reliable_output()
        .expect("run the launch child");
    assert!(
        output.status.success(),
        "the launch child failed: {}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    Launched {
        root: root.to_path_buf(),
        sts,
        iam,
        keys,
        ec2,
        stdout: output.stdout,
        stderr: output.stderr,
    }
}

/// Where each needle was found in `bytes`, named by `label`. Searches the raw
/// bytes, the percent-decoded form fields and one level of base64 decoding of
/// every form value (the user-data travels base64-encoded).
fn scan_blob(label: &str, bytes: &[u8], needles: &[(&str, &str)]) -> Vec<String> {
    let mut views: Vec<(String, Vec<u8>)> = vec![("raw".into(), bytes.to_vec())];
    for (k, v) in url::form_urlencoded::parse(bytes) {
        views.push((format!("field {k}"), v.as_bytes().to_vec()));
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(v.as_bytes()) {
            views.push((format!("base64 of field {k}"), decoded));
        }
    }
    if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(bytes) {
        views.push(("base64".into(), decoded));
    }
    let mut found = Vec::new();
    for (view, data) in &views {
        for (name, needle) in needles {
            if data.windows(needle.len()).any(|w| w == needle.as_bytes()) {
                found.push(format!("{label}: the {name} appears in {view}"));
            }
        }
    }
    found
}

/// Scan every file under `root`; returns the files read and the findings.
fn scan_tree(root: &Path, needles: &[(&str, &str)]) -> (Vec<PathBuf>, Vec<String>) {
    let mut found = Vec::new();
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                found.extend(scan_blob(&path.display().to_string(), &bytes, needles));
                files.push(path);
            }
        }
    }
    (files, found)
}

/// An EC2 request: its body and every header value.
fn scan_ec2_request(req: &CapturedRequest, needles: &[(&str, &str)]) -> Vec<String> {
    let mut found = scan_blob("ec2 body", &req.body, needles);
    for (name, value) in &req.headers {
        found.extend(scan_blob(
            &format!("ec2 header {name}"),
            value.as_bytes(),
            needles,
        ));
    }
    found
}

/// An STS request: the secret nowhere; the key id only in `Authorization`.
fn scan_sts_request(req: &CapturedRequest, needles: &[(&str, &str)]) -> Vec<String> {
    let mut found = scan_blob("sts body", &req.body, needles);
    for (name, value) in &req.headers {
        let mut hits = scan_blob(&format!("sts header {name}"), value.as_bytes(), needles);
        if name == "authorization" {
            // The one place the protocol puts the key id: `Credential=<id>/…`.
            hits.retain(|h| !h.contains("key id"));
        }
        found.extend(hits);
    }
    found
}

/// An IAM request: like STS, and additionally `DeleteAccessKey` names the key
/// to delete in its `AccessKeyId` field (the protocol's own place for it). A
/// secret is allowed nowhere.
fn scan_iam_request(req: &CapturedRequest, needles: &[(&str, &str)]) -> Vec<String> {
    let mut found = scan_sts_request(req, needles);
    found.retain(|f| {
        !(f.starts_with("sts body:")
            && f.contains("key id")
            && (f.ends_with("in raw") || f.ends_with("in field AccessKeyId")))
    });
    found
}

/// Everything the launch produced, scanned; returns the files read and the
/// findings.
fn scan_launch(l: &Launched, log: &TestLog) -> (Vec<PathBuf>, Vec<String>) {
    let mut needles = needles();
    // Every long-lived key the IAM endpoint issued during the launch (the
    // replacement of a rotation) is a needle too: id and secret.
    let issued: Vec<(String, String)> = l
        .keys
        .lock()
        .unwrap()
        .iter()
        .filter(|(id, _)| id.starts_with("AKIAFAKEROTATED"))
        .map(|(id, r)| (id.clone(), r.secret.clone()))
        .collect();
    for (id, secret) in &issued {
        needles.push(("replacement key id", Box::leak(id.clone().into_boxed_str())));
        needles.push((
            "replacement secret access key",
            Box::leak(secret.clone().into_boxed_str()),
        ));
    }
    let needles = needles;
    let (files, mut found) = scan_tree(&l.root, &needles);
    found.extend(scan_blob("child stdout", &l.stdout, &needles));
    found.extend(scan_blob("child stderr", &l.stderr, &needles));
    let ec2_requests = l.ec2.requests();
    for req in &ec2_requests {
        found.extend(scan_ec2_request(req, &needles));
    }
    for req in l.sts.server.captured() {
        found.extend(scan_sts_request(&req, &needles));
    }
    // IAM requests are signed like STS ones: the key id only in `Authorization`.
    for req in l.iam.server.captured() {
        found.extend(scan_iam_request(&req, &needles));
    }
    log.line(format!(
        "scanned {} files, {} EC2 requests: {found:?}",
        files.len(),
        ec2_requests.len()
    ));
    (files, found)
}

/// The third vacuity guard: the launch wrote its ledger where the contract
/// says, it is non-empty and records the launched instance, and the scan read
/// it.
fn assert_ledger_scanned(root: &Path, scanned: &[PathBuf]) {
    let ledger = ledger_path(root);
    let contents = read_ledger(&ledger).expect("read the ledger");
    assert!(
        std::fs::metadata(&ledger).map(|m| m.len()).unwrap_or(0) > 0,
        "the launch wrote its ledger at {}",
        ledger.display()
    );
    assert!(
        contents.created().any(|r| r.id == "i-0awp1launched" && r.run == RUN_ID),
        "the ledger records the launched instance: {contents:?}"
    );
    assert!(
        scanned.contains(&ledger),
        "the scan read the ledger {}: {scanned:?}",
        ledger.display()
    );
}

fn count_aws_calls(root: &Path) -> usize {
    std::fs::read_dir(root.join("children"))
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| {
            e.file_name().to_string_lossy().ends_with(".env")
                && e.file_name().to_string_lossy().starts_with("aws-call-")
        })
        .count()
}

#[test]
fn aws_provisioner_secret_never_leaves_the_vault_and_minter() {
    let log = TestLog::new("aws_provisioner_secret_never_leaves_the_vault_and_minter");
    let work = tempfile::tempdir().unwrap();
    let needles = needles();

    // ---- Vacuity guard: the scan finds the secret where it is planted. ----
    {
        let plant = work.path().join("plant");
        std::fs::create_dir_all(plant.join("logs")).unwrap();
        std::fs::create_dir_all(plant.join("children")).unwrap();
        std::fs::write(
            plant.join("logs/launch.log"),
            format!("oops secret={SECRET}"),
        )
        .unwrap();
        std::fs::write(
            plant.join("children/aws-call-1.env"),
            format!("PATH=/bin\nAWS_SECRET_ACCESS_KEY={SECRET}\n"),
        )
        .unwrap();
        // The ledger, at the place a launch writes it.
        let planted_ledger = ledger_path(&plant);
        std::fs::create_dir_all(planted_ledger.parent().unwrap()).unwrap();
        std::fs::write(
            &planted_ledger,
            format!("{{\"v\":1,\"event\":\"created\",\"id\":\"{KEY_ID}\"}}\n"),
        )
        .unwrap();
        let (files, tree) = scan_tree(&plant, &needles);
        assert_eq!(files.len(), 3);
        assert!(tree.iter().any(|f| f.contains("launch.log")), "{tree:?}");
        assert!(
            tree.iter().any(|f| f.contains(&ledger_file_name(RUN_ID))),
            "{tree:?}"
        );
        assert!(
            tree.iter().any(|f| f.contains("aws-call-1.env")),
            "{tree:?}"
        );

        // The user-data case: the key id inside base64 user-data of a request.
        let user_data = base64::engine::general_purpose::STANDARD.encode(format!(
            "#cloud-config\nwrite_files: [{{content: {KEY_ID}}}]\n"
        ));
        let body = serde_urlencoded::to_string([
            ("Action", "RunInstances"),
            ("UserData", user_data.as_str()),
        ])
        .unwrap();
        let planted_ec2 = CapturedRequest {
            method: ah_cloud_vm::mock_http::Method::Post,
            uri: "/".into(),
            headers: Default::default(),
            body: body.into_bytes(),
        };
        let ec2 = scan_ec2_request(&planted_ec2, &needles);
        assert!(
            ec2.iter().any(|f| f.contains("base64 of field UserData")),
            "{ec2:?}"
        );

        // The STS case: the secret in a body is found; the key id in
        // Authorization (the protocol's own place) is not a finding.
        let mut headers = std::collections::HashMap::new();
        headers.insert(
            "authorization".to_string(),
            format!("AWS4-HMAC-SHA256 Credential={KEY_ID}/x"),
        );
        let allowed = CapturedRequest {
            method: ah_cloud_vm::mock_http::Method::Post,
            uri: "/".into(),
            headers: headers.clone(),
            body: b"Action=AssumeRole".to_vec(),
        };
        assert!(scan_sts_request(&allowed, &needles).is_empty());
        let leaking = CapturedRequest {
            body: format!("Action=AssumeRole&Leak={SECRET}").into_bytes(),
            ..allowed
        };
        assert!(!scan_sts_request(&leaking, &needles).is_empty());
        log.line("vacuity guard: the scan found every planted secret");
    }

    // ---- The launch from the vault credential. ----
    let vault_root = work.path().join("vault-launch");
    let vault_launch = launch(&vault_root, "vault");
    // The launch really happened, through a minted session, not the long-lived key.
    let issued = vault_launch.sts.issued();
    assert_eq!(issued.len(), 1, "one session minted");
    assert_eq!(
        issued[0].signer.as_deref(),
        Some(KEY_ID),
        "minted with the vault key"
    );
    let runs: Vec<_> = vault_launch
        .ec2
        .requests()
        .into_iter()
        .filter(|r| parse_form(&r.body).get("Action").map(String::as_str) == Some("RunInstances"))
        .collect();
    assert_eq!(runs.len(), 1, "one RunInstances");
    assert_eq!(
        vault_launch.ec2.signers().last().unwrap().as_ref().unwrap(),
        &issued[0].access_key_id,
        "EC2 is signed with the session, not the long-lived key"
    );
    let user_data = parse_form(&runs[0].body).get("UserData").cloned().expect("user-data");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(&user_data)
        .expect("user-data is base64");
    assert!(
        !decoded.is_empty() && std::str::from_utf8(&decoded).is_ok(),
        "the user-data is readable text"
    );
    // The recorder child ran, with the launch's environment.
    let child_env = std::fs::read_to_string(vault_root.join("children/launch-child.env")).unwrap();
    assert!(
        child_env.contains("AWP1_MODE=vault"),
        "the recorder saw the launch's environment"
    );
    assert!(
        !child_env.contains("AWS_SECRET_ACCESS_KEY"),
        "no AWS secret variable was exported"
    );
    let (files, findings) = scan_launch(&vault_launch, &log);
    assert!(
        files.len() >= 7,
        "the scan covered the launch's files: {files:?}"
    );
    assert_ledger_scanned(&vault_root, &files);
    assert!(
        findings.is_empty(),
        "the long-lived key leaked: {findings:#?}"
    );
    // The minter ran no `aws` child at all.
    assert_eq!(
        count_aws_calls(&vault_root),
        0,
        "the vault source shells out to nothing"
    );
    // The key was used where it must be: signing the one AssumeRole.
    let sts_requests = vault_launch.sts.server.captured();
    assert!(
        sts_requests
            .iter()
            .any(|r| r.headers.get("authorization").is_some_and(|a| a.contains(KEY_ID))),
        "the vault key signs the AssumeRole"
    );
    log.line("vault launch: scan clean");

    // ---- The launch that rotates the key at mint time: old and replacement keys, all scanned. ----
    let rotating_root = work.path().join("rotating-launch");
    let rotating = launch(&rotating_root, "vault-rotating");
    let iam_calls: Vec<_> = rotating
        .iam
        .server
        .captured()
        .iter()
        .map(|r| parse_form(&r.body).get("Action").cloned().unwrap_or_default())
        .collect();
    assert_eq!(
        iam_calls,
        ["ListAccessKeys", "CreateAccessKey", "DeleteAccessKey"],
        "the launch rotated the key"
    );
    let replacement: Vec<String> = rotating
        .keys
        .lock()
        .unwrap()
        .keys()
        .filter(|id| id.starts_with("AKIAFAKEROTATED"))
        .cloned()
        .collect();
    assert_eq!(replacement.len(), 1, "one replacement key was issued");
    assert_eq!(
        rotating.sts.issued()[0].signer.as_deref(),
        Some(replacement[0].as_str()),
        "the session was minted with the replacement key"
    );
    // The vault on disk holds only ciphertext, and the scan includes it.
    let (files, findings) = scan_launch(&rotating, &log);
    assert!(files.len() >= 7, "{files:?}");
    assert_ledger_scanned(&rotating_root, &files);
    assert!(
        findings.is_empty(),
        "a key leaked during rotation: {findings:#?}"
    );
    // Vacuity guard for the dynamic needles: the replacement secret, planted, is found.
    let planted_secret = rotating.keys.lock().unwrap().get(&replacement[0]).unwrap().secret.clone();
    let planted = rotating_root.join("session/planted.txt");
    std::fs::write(&planted, format!("x {planted_secret} y")).unwrap();
    let (_, planted_findings) = scan_launch(&rotating, &log);
    assert!(
        planted_findings.iter().any(|f| f.contains("replacement secret")),
        "{planted_findings:?}"
    );
    std::fs::remove_file(&planted).unwrap();
    log.line("rotating launch: scan clean");

    // ---- Negative control: a launch from a profile source, no vault credential. ----
    let profile_root = work.path().join("profile-launch");
    let profile_launch = launch(&profile_root, "profile");
    assert_eq!(
        count_aws_calls(&profile_root),
        1,
        "the profile source ran the `aws` stub once"
    );
    let aws_env = std::fs::read_to_string(profile_root.join("children/aws-call-1.env")).unwrap();
    assert!(
        aws_env.contains("AWP1_MODE=profile"),
        "the stub recorded the child's environment"
    );
    let (files, findings) = scan_launch(&profile_launch, &log);
    assert_ledger_scanned(&profile_root, &files);
    assert!(findings.is_empty(), "{findings:#?}");
    log.line("negative control: the profile launch scans clean");
}
