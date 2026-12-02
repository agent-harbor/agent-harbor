// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP1: `ah credentials aws add|show|rotate` and the vault's standard
//! behaviour for the `aws-provisioner` credential, through the real `ah`
//! binary and a real vault (`specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ2).
//!
//! What is real: the `ah` binary, the vault (`ah credentials init`, a
//! passphrase-unlocked vault on a temp `AH_HOME`), the sealing, the listing
//! from the vault's sync state (the set `ah credentials push` uploads), and
//! the rotation protocol end to end. What is mocked (`allowed_mocks`): AWS has
//! no local mode for IAM or STS, so `AWS_ENDPOINT_URL_IAM` and
//! `AWS_ENDPOINT_URL_STS` point at a small recording endpoint
//! (`ah_cloud_vm::mock_http`) that answers the four calls rotation makes. It
//! does **not** verify signatures: the protocol's strictness (signature
//! verification, the two-key limit, failure cases and their order) is proven in
//! `ah-cloud-vm`'s `aws_provisioner_rotation_keeps_the_old_key_on_failure`;
//! this test proves the command line is wired to it. Every key in the test is
//! a fixture string.
//!
//! Vacuity guard: the recording endpoint's own call list shows the rotation
//! made its calls, and `show` is read before and after. Negative control:
//! `show` of a name that was never added fails, and no command prints the
//! secret half.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use tempfile::TempDir;

const VAULT_PASSPHRASE: &str = "awp1-cli-vault-passphrase";
const KEY_ID: &str = "AKIAHARBORCLITEST001";
const SECRET: &str = "HarborCliSecretHalfDistinct0123456789ABC";
const NEW_KEY_ID: &str = "AKIAHARBORCLINEW0001";
const NEW_SECRET: &str = "HarborCliNewSecretHalfDistinct0123456789";
const ROLE: &str = "arn:aws:iam::123456789012:role/ah-provisioner";

/// A unique log file for one command's output; printed only on failure.
struct Logs {
    dir: PathBuf,
    failed: Mutex<Vec<PathBuf>>,
}

fn ah(home: &Path) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("AH_HOME", home)
        .env("HOME", home)
        .env("_AH_TEST_HOME", home)
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env("AH_VAULT_PASSPHRASE", VAULT_PASSPHRASE)
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL");
    cmd
}

fn run(logs: &Logs, name: &str, cmd: &mut Command) -> (std::process::Output, String) {
    let output = cmd.reliable_output().expect("spawn ah");
    let path = logs.dir.join(format!("{name}-{}.log", std::process::id()));
    let mut text = format!("status={}\n--- stdout\n", output.status).into_bytes();
    text.extend_from_slice(&output.stdout);
    text.extend_from_slice(b"\n--- stderr\n");
    text.extend_from_slice(&output.stderr);
    std::fs::write(&path, &text).unwrap();
    logs.failed.lock().unwrap().push(path);
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output, combined)
}

impl Drop for Logs {
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            for p in self.failed.lock().unwrap().iter() {
                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", p.display());
            }
        }
    }
}

/// The recording IAM and STS endpoint: one user holding one key, and the
/// answers rotation needs.
struct AwsStandIn {
    server: MockServer,
    calls: Arc<Mutex<Vec<String>>>,
}

fn start_aws_stand_in() -> AwsStandIn {
    let server = MockServer::start();
    let calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let keys = Arc::new(Mutex::new(vec![KEY_ID.to_string()]));
    let recorded = calls.clone();
    server.route(Method::Post, "/", move |req: &CapturedRequest| {
        let form: std::collections::BTreeMap<String, String> =
            url::form_urlencoded::parse(&req.body).map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let action = form.get("Action").cloned().unwrap_or_default();
        let signer = req
            .headers
            .get("authorization")
            .and_then(|a| a.split("Credential=").nth(1))
            .and_then(|c| c.split('/').next())
            .unwrap_or_default()
            .to_string();
        recorded.lock().unwrap().push(format!("{action}:{signer}"));
        let xml = |body: String| CannedResponse { status: 200, body, content_type: "text/xml" };
        match action.as_str() {
            "GetCallerIdentity" => xml(
                "<GetCallerIdentityResponse><GetCallerIdentityResult>\
                 <Arn>arn:aws:iam::123456789012:user/ah-provisioner</Arn>\
                 <Account>123456789012</Account></GetCallerIdentityResult></GetCallerIdentityResponse>"
                    .to_string(),
            ),
            "ListAccessKeys" => {
                let members: String = keys
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|k| format!("<member><AccessKeyId>{k}</AccessKeyId></member>"))
                    .collect();
                xml(format!(
                    "<ListAccessKeysResponse><ListAccessKeysResult><AccessKeyMetadata>{members}\
                     </AccessKeyMetadata></ListAccessKeysResult></ListAccessKeysResponse>"
                ))
            }
            "CreateAccessKey" => {
                keys.lock().unwrap().push(NEW_KEY_ID.to_string());
                xml(format!(
                    "<CreateAccessKeyResponse><CreateAccessKeyResult><AccessKey>\
                     <AccessKeyId>{NEW_KEY_ID}</AccessKeyId><SecretAccessKey>{NEW_SECRET}</SecretAccessKey>\
                     </AccessKey></CreateAccessKeyResult></CreateAccessKeyResponse>"
                ))
            }
            "DeleteAccessKey" => {
                let id = form.get("AccessKeyId").cloned().unwrap_or_default();
                keys.lock().unwrap().retain(|k| *k != id);
                xml("<DeleteAccessKeyResponse/>".to_string())
            }
            other => CannedResponse::err(400, format!("unexpected action {other}")),
        }
    });
    AwsStandIn { server, calls }
}

#[test]
fn aws_provisioner_credential_is_added_shown_listed_and_rotated_from_the_cli() {
    let work = TempDir::new().unwrap();
    let logs = Logs {
        dir: work.path().to_path_buf(),
        failed: Mutex::new(Vec::new()),
    };
    let home = work.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // A real vault.
    let (out, _) = run(
        &logs,
        "init",
        ah(&home).args(["credentials", "init", "--device-name", "awp1-test-device"]),
    );
    assert!(out.status.success(), "credentials init");

    // add: the secret half comes from the environment, never a flag.
    let add_args = [
        "credentials",
        "aws",
        "add",
        "prov",
        "--account-id",
        "123456789012",
        "--role-arn",
        ROLE,
        "--region",
        "us-east-1",
        "--access-key-id",
        KEY_ID,
    ];
    let (out, text) = run(&logs, "add-no-secret", ah(&home).args(add_args));
    assert!(!out.status.success(), "no secret supplied is an error");
    assert!(text.contains("AH_AWS_SECRET_ACCESS_KEY"), "{text}");
    let (out, text) = run(
        &logs,
        "add",
        ah(&home).env("AH_AWS_SECRET_ACCESS_KEY", SECRET).args(add_args),
    );
    assert!(out.status.success(), "add: {text}");
    assert!(
        text.contains("prov") && text.contains("123456789012"),
        "{text}"
    );
    assert!(
        !text.contains(SECRET),
        "add never prints the secret half: {text}"
    );

    // A malformed credential is refused before it is sealed.
    let (out, text) = run(
        &logs,
        "add-bad-key",
        ah(&home).env("AH_AWS_SECRET_ACCESS_KEY", "short").args([
            "credentials",
            "aws",
            "add",
            "bad",
            "--account-id",
            "123456789012",
            "--role-arn",
            ROLE,
            "--access-key-id",
            KEY_ID,
        ]),
    );
    assert!(
        !out.status.success() && text.contains("40 characters"),
        "{text}"
    );
    assert!(!text.contains("short\n"), "{text}");

    // show: the metadata, as JSON, with no secret.
    let (out, text) = run(
        &logs,
        "show",
        ah(&home).args(["credentials", "--json", "aws", "show", "prov"]),
    );
    assert!(out.status.success(), "show: {text}");
    let shown: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("show --json is one JSON document");
    assert_eq!(shown["account_id"], "123456789012");
    assert_eq!(shown["role_arn"], ROLE);
    assert_eq!(shown["region"], "us-east-1");
    assert_eq!(shown["key_id"], KEY_ID);
    assert_eq!(shown["kind"], "aws-provisioner");
    assert!(shown["created_at"].as_str().is_some_and(|t| t.ends_with('Z')));
    assert!(shown["rotated_at"].is_null());
    assert!(!text.contains(SECRET), "show never prints the secret half");

    // Standard vault behaviour: it is a sealed object in the sync set, listed
    // with the other service credentials (and so uploaded by `push`).
    let (out, text) = run(
        &logs,
        "list",
        ah(&home).args(["credentials", "--json", "list", "--services"]),
    );
    assert!(out.status.success(), "list: {text}");
    assert!(
        text.contains("svc_prov_aws"),
        "the object is in the vault's set: {text}"
    );

    // `push --kind aws-provisioner --account <label> --from-stdin`: the
    // secret half arrives on stdin only. No server is configured here, so the
    // upload that follows the seal fails; the seal is what this checks (the
    // upload is the vault's ordinary push, covered by its own tests).
    let doc = serde_json::json!({
        "account_id": "123456789012", "role_arn": ROLE,
        "access_key_id": "AKIAHARBORCLISTDIN01",
        "secret_access_key": "HarborCliStdinSecretHalfDistinct01234567",
    })
    .to_string();
    let mut cmd = ah(&home);
    cmd.args([
        "credentials",
        "push",
        "--kind",
        "aws-provisioner",
        "--account",
        "stdin-prov",
        "--from-stdin",
    ])
    .stdin(std::process::Stdio::piped())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("spawn ah");
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), doc.as_bytes()).unwrap();
    let out = child.reliable_wait_with_output().expect("wait for ah");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !text.contains("HarborCliStdinSecretHalfDistinct"),
        "the secret is never echoed: {text}"
    );
    let (out, text) = run(
        &logs,
        "show-stdin",
        ah(&home).args(["credentials", "--json", "aws", "show", "stdin-prov"]),
    );
    assert!(
        out.status.success(),
        "the credential was sealed from stdin: {text}"
    );
    assert!(text.contains("AKIAHARBORCLISTDIN01"));
    // Without --from-stdin the kind is refused by the parser.
    let (out, _) = run(
        &logs,
        "push-no-stdin",
        ah(&home).args([
            "credentials",
            "push",
            "--kind",
            "aws-provisioner",
            "--account",
            "x",
        ]),
    );
    assert!(!out.status.success());

    // Negative control: a credential that was never added.
    let (out, text) = run(
        &logs,
        "show-missing",
        ah(&home).args(["credentials", "aws", "show", "nope"]),
    );
    assert!(!out.status.success(), "{text}");
    assert!(
        text.contains("no aws-provisioner credential `nope`"),
        "{text}"
    );

    // rotate, against the recording IAM/STS endpoint.
    let aws = start_aws_stand_in();
    let (out, text) = run(
        &logs,
        "rotate",
        ah(&home)
            .env("AWS_ENDPOINT_URL_IAM", &aws.server.base_url)
            .env("AWS_ENDPOINT_URL_STS", &aws.server.base_url)
            .args(["credentials", "--json", "aws", "rotate", "prov"]),
    );
    assert!(out.status.success(), "rotate: {text}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).expect("rotate --json");
    assert_eq!(report["action"], "rotated");
    assert_eq!(report["old_key_id"], KEY_ID);
    assert_eq!(report["new_key_id"], NEW_KEY_ID);
    assert_eq!(report["old_key_deleted"], true);
    assert!(
        !text.contains(SECRET) && !text.contains(NEW_SECRET),
        "rotate never prints a secret half"
    );
    // Vacuity guard: the endpoint saw the whole protocol, the old key signing
    // until the replacement existed and the new key deleting the old one.
    let calls = aws.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![
            format!("GetCallerIdentity:{KEY_ID}"),
            format!("ListAccessKeys:{KEY_ID}"),
            format!("CreateAccessKey:{KEY_ID}"),
            format!("GetCallerIdentity:{NEW_KEY_ID}"),
            format!("DeleteAccessKey:{NEW_KEY_ID}"),
        ]
    );
    // The vault now describes the new key.
    let (out, text) = run(
        &logs,
        "show-rotated",
        ah(&home).args(["credentials", "--json", "aws", "show", "prov"]),
    );
    assert!(out.status.success(), "{text}");
    let shown: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(shown["key_id"], NEW_KEY_ID);
    assert!(shown["rotated_at"].as_str().is_some());

    // A rotation of an entry that changed after the request is a no-op.
    let before = aws.calls.lock().unwrap().len();
    let (out, text) = run(
        &logs,
        "rotate-young",
        ah(&home)
            .env("AWS_ENDPOINT_URL_IAM", &aws.server.base_url)
            .env("AWS_ENDPOINT_URL_STS", &aws.server.base_url)
            .args([
                "credentials",
                "--json",
                "aws",
                "rotate",
                "prov",
                "--max-age-days",
                "30",
            ]),
    );
    assert!(out.status.success(), "{text}");
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["action"], "unchanged");
    assert_eq!(
        aws.calls.lock().unwrap().len(),
        before,
        "a young key is not rotated and nothing is called"
    );
}
