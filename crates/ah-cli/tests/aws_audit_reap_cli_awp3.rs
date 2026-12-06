// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AWP3: `ah cloud aws audit` and `ah cloud aws reap` through the real `ah`
//! binary (`specs/CLI/cloud-aws.md`; `specs/Cloud-VM-AWS-Account-Contract.md`,
//! AWC-AREQ7: "CLI commands with a JSON mode").
//!
//! What is real: the `ah` binary, its configuration and credential
//! resolution (no `[cloud.aws.credential]` table and no vault: the labelled
//! legacy chain over the environment's key), the run ledger in `AH_HOME`,
//! the audit and the reaper. What is mocked (`allowed_mocks`): EC2, through
//! `AWS_EC2_ENDPOINT`, by the recording endpoint of `ah-cloud-vm`'s tests
//! (`support::aws_fakes::Ec2Fake`), which verifies every signature and keeps
//! an inventory; AWS has no local mode and a real account costs money. The
//! library test `aws_audit_and_reap_find_and_remove_expired_resources` proves
//! the rules through minted sessions; this test proves the command line is
//! wired to them, with its JSON documents and exit codes.
//!
//! - `ah_cloud_aws_audit_and_reap_print_json_and_exit_by_outcome`: the audit
//!   lists the expired and the live run and the ledger's open entry (exit 0);
//!   a reap whose `DeregisterImage` fails prints its report, the snapshot
//!   deferred and the image failed, and exits 14; the next reap deletes
//!   them (exit 0); `reap` without a target is a usage error (exit 2).
//!   Vacuity guard: the endpoint holds the expired resources before and none
//!   after. Negative control: the unmanaged volume and the live run survive.
//!   Last, `reap --run` of the live run deletes its volume although its
//!   deadline is two hours away, after printing to stderr what it will
//!   delete with the volume's expiry and deadline, and its JSON outcome
//!   carries both (the manager's decision of 2026-12-05). No output of any
//!   command carries the secret key.

#![cfg(unix)]

#[path = "../../ah-cloud-vm/tests/support/mod.rs"]
mod aws_support;

use std::path::{Path, PathBuf};
use std::process::Command;

use ah_cloud_vm::aws_ledger::{LedgerRecord, RunLedger};
use ah_process_output::ReliableOutput;
use aws_support::aws_fakes::{Ec2Fake, KeyRecord, event_log, key_store};
use serde_json::Value;

const KEY_ID: &str = "AKIAAWP3CLITEST00001";
const SECRET: &str = "awp3CliSecretKeyValueNotARealOne0123456789";
const REGION: &str = "us-east-1";
const EXPIRED: &str = "lease-awp3-cli-expired";
const LIVE: &str = "lease-awp3-cli-live";

/// One command's output, kept in a unique log file whose path is printed
/// only when the test fails.
struct Logs {
    dir: PathBuf,
    written: std::sync::Mutex<Vec<PathBuf>>,
}

impl Drop for Logs {
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            for p in self.written.lock().unwrap().iter() {
                let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
                eprintln!("test log: {} ({size} bytes)", p.display());
            }
        }
    }
}

fn ah(home: &Path, ec2: &Ec2Fake) -> Command {
    let mut cmd = Command::new(assert_cmd::cargo::cargo_bin!("ah"));
    cmd.env("AH_HOME", home.join("ah-home"))
        .env("HOME", home)
        .env("_AH_TEST_HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env("AWS_EC2_METADATA_DISABLED", "true")
        .env("AWS_EC2_ENDPOINT", ec2.url())
        .env("AWS_ACCESS_KEY_ID", KEY_ID)
        .env("AWS_SECRET_ACCESS_KEY", SECRET)
        .env("AWS_REGION", REGION)
        .env("AWS_DEFAULT_REGION", REGION)
        .env(
            "AWS_SHARED_CREDENTIALS_FILE",
            home.join("no-aws-credentials"),
        )
        .env("AWS_CONFIG_FILE", home.join("no-aws-config"))
        .env_remove("AWS_PROFILE")
        .env_remove("AWS_SESSION_TOKEN")
        .env_remove("AWS_ROLE_ARN")
        .env_remove("AWS_WEB_IDENTITY_TOKEN_FILE")
        .env_remove("AH_VAULT_PASSPHRASE")
        .env_remove("DBUS_SESSION_BUS_ADDRESS")
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL");
    cmd
}

fn run(logs: &Logs, name: &str, cmd: &mut Command) -> (i32, String) {
    let (code, stdout, _) = run_with_stderr(logs, name, cmd);
    (code, stdout)
}

/// [`run`], with the command's stderr too. Neither stream may carry the
/// secret key.
fn run_with_stderr(logs: &Logs, name: &str, cmd: &mut Command) -> (i32, String, String) {
    let output = cmd.reliable_output().expect("spawn ah");
    let path = logs.dir.join(format!("{name}-{}.log", std::process::id()));
    let mut text = format!("status={}\n--- stdout\n", output.status).into_bytes();
    text.extend_from_slice(&output.stdout);
    text.extend_from_slice(b"\n--- stderr\n");
    text.extend_from_slice(&output.stderr);
    std::fs::write(&path, &text).unwrap();
    logs.written.lock().unwrap().push(path);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        !stdout.contains(SECRET) && !stderr.contains(SECRET),
        "{name}: the secret key reached the output"
    );
    (output.status.code().unwrap_or(-1), stdout, stderr)
}

fn ids(list: &Value) -> Vec<String> {
    let mut out: Vec<String> = list
        .as_array()
        .expect("an array")
        .iter()
        .map(|o| {
            format!(
                "{} {}",
                o["kind"].as_str().unwrap(),
                o["id"].as_str().unwrap()
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn ah_cloud_aws_audit_and_reap_print_json_and_exit_by_outcome() {
    let home = tempfile::tempdir().unwrap();
    let logs = Logs {
        dir: home.path().to_path_buf(),
        written: Default::default(),
    };
    let keys = key_store();
    keys.lock().unwrap().insert(
        KEY_ID.to_string(),
        KeyRecord {
            secret: SECRET.to_string(),
            token: None,
            arn: "arn:aws:iam::123456789012:user/ah-awp3".to_string(),
        },
    );
    let ec2 = Ec2Fake::start(keys, event_log());

    let now = chrono::Utc::now();
    let past = (now - chrono::Duration::hours(2)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let future = (now + chrono::Duration::hours(2)).format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let tags = |run: &'static str, deadline: &str| -> Vec<(&'static str, String)> {
        vec![
            ("ah:managed", "true".to_string()),
            ("ah:run", run.to_string()),
            ("ah:deadline", deadline.to_string()),
        ]
    };
    let seed = |kind: &str, id: &str, tags: &[(&str, String)], links: &[&str]| {
        let tags: Vec<(&str, &str)> = tags.iter().map(|(k, v)| (*k, v.as_str())).collect();
        ec2.seed_resource(kind, id, &tags, "", links);
    };
    let expired = tags(EXPIRED, &past);
    seed(
        "security-group",
        "sg-0awp3cli",
        &expired,
        &["ah-run-awp3-cli"],
    );
    seed("volume", "vol-0awp3cli", &expired, &[]);
    seed("image", "ami-0awp3cli", &expired, &["snap-0awp3cli"]);
    seed("snapshot", "snap-0awp3cli", &expired, &[]);
    seed("volume", "vol-0awp3clilive", &tags(LIVE, &future), &[]);
    seed(
        "volume",
        "vol-0awp3cliunmanaged",
        &[
            ("ah:run", EXPIRED.to_string()),
            ("ah:deadline", past.clone()),
        ],
        &[],
    );
    // The expired run's ledger holds its security group, as its launch wrote
    // it.
    let ledger = RunLedger::new(&home.path().join("ah-home/cloud/aws/ledger"), EXPIRED);
    ledger
        .append(&[LedgerRecord::created(
            EXPIRED,
            "sess-awp3-cli",
            "security-group",
            "sg-0awp3cli",
            REGION,
            "CreateSecurityGroup",
            None,
        )])
        .unwrap();
    let expired_ids = [
        "image ami-0awp3cli",
        "security-group sg-0awp3cli",
        "snapshot snap-0awp3cli",
        "volume vol-0awp3cli",
    ];
    // Vacuity guard: present before.
    for id in expired_ids {
        let (kind, id) = id.split_once(' ').unwrap();
        assert!(ec2.holds(kind, id), "{kind} {id}");
    }

    // The audit.
    let (code, out) = run(
        &logs,
        "audit",
        ah(home.path(), &ec2).args(["--json", "cloud", "aws", "audit"]),
    );
    assert_eq!(code, 0, "{out}");
    let audit: Value = serde_json::from_str(&out).expect("one JSON document");
    let of = |expiry: &str| -> Vec<String> {
        let list: Vec<Value> = audit["resources"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["expiry"] == expiry)
            .cloned()
            .collect();
        ids(&Value::Array(list))
    };
    assert_eq!(of("expired"), expired_ids, "{out}");
    assert_eq!(of("live"), ["volume vol-0awp3clilive"], "{out}");
    assert!(!out.contains("unmanaged"), "{out}");
    assert_eq!(audit["expired"], 4);
    assert_eq!(audit["regions"], serde_json::json!([REGION]));
    let ledgers = audit["ledgers"].as_array().unwrap();
    assert_eq!(ledgers.len(), 1, "{out}");
    assert_eq!(ledgers[0]["run"], EXPIRED);
    assert_eq!(ledgers[0]["open"][0]["id"], "sg-0awp3cli");
    assert_eq!(ledgers[0]["open"][0]["exists"], true);

    // The text form.
    let (code, text) = run(
        &logs,
        "audit-text",
        ah(home.path(), &ec2).args(["cloud", "aws", "audit"]),
    );
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("expired") && text.contains("sg-0awp3cli"),
        "{text}"
    );

    // Usage: one target exactly.
    let (code, _) = run(
        &logs,
        "reap-usage",
        ah(home.path(), &ec2).args(["cloud", "aws", "reap"]),
    );
    assert_eq!(code, 2);

    // A reap whose image cannot be deregistered: report printed, exit 14.
    ec2.refuse_deregister("ami-0awp3cli", true);
    let (code, out) = run(
        &logs,
        "reap-refused",
        ah(home.path(), &ec2).args([
            "--json",
            "cloud",
            "aws",
            "reap",
            "--all-expired",
            "--termination-wait",
            "1",
        ]),
    );
    assert_eq!(code, 14, "{out}");
    let report: Value = serde_json::from_str(&out).expect("the report, printed once");
    assert_eq!(report["layer"], "reap");
    assert_eq!(report["scope"], "all-expired");
    assert_eq!(ids(&report["failed"]), ["image ami-0awp3cli"], "{out}");
    assert_eq!(
        ids(&report["deferred"]),
        ["snapshot snap-0awp3cli"],
        "{out}"
    );
    assert_eq!(
        ids(&report["deleted"]),
        ["security-group sg-0awp3cli", "volume vol-0awp3cli"],
        "{out}"
    );
    assert_eq!(ids(&report["kept"]), ["volume vol-0awp3clilive"], "{out}");
    let closed = report["deleted"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "sg-0awp3cli")
        .unwrap()["ledger"]
        .clone();
    assert_eq!(closed, "closed");

    // Allowed again: the next reap finishes the job.
    ec2.refuse_deregister("ami-0awp3cli", false);
    let (code, out) = run(
        &logs,
        "reap",
        ah(home.path(), &ec2).args([
            "--json",
            "cloud",
            "aws",
            "reap",
            "--all-expired",
            "--termination-wait",
            "1",
        ]),
    );
    assert_eq!(code, 0, "{out}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        ids(&report["deleted"]),
        ["image ami-0awp3cli", "snapshot snap-0awp3cli"],
        "{out}"
    );

    // Vacuity guard: absent after. Negative control: the unmanaged volume and
    // the live run survive.
    for id in expired_ids {
        let (kind, id) = id.split_once(' ').unwrap();
        assert!(!ec2.holds(kind, id), "{kind} {id}");
    }
    assert!(ec2.holds("volume", "vol-0awp3cliunmanaged"));
    assert!(ec2.holds("volume", "vol-0awp3clilive"));
    // The ledger closed the group, removed by the reaper.
    let contents = ledger.read().unwrap();
    assert!(contents.open().is_empty(), "{contents:#?}");
    assert!(
        contents
            .closed()
            .any(|r| r.id == "sg-0awp3cli" && r.layer.as_deref() == Some("reap"))
    );

    let (code, out) = run(
        &logs,
        "audit-after",
        ah(home.path(), &ec2).args(["--json", "cloud", "aws", "audit"]),
    );
    assert_eq!(code, 0, "{out}");
    let audit: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(audit["expired"], 0, "{out}");
    assert_eq!(
        ids(&audit["resources"]),
        ["volume vol-0awp3clilive"],
        "{out}"
    );

    // `reap --run` ignores the deadline: it says first what it will delete,
    // with each resource's expiry and deadline, and the JSON carries both.
    let (code, out, err) = run_with_stderr(
        &logs,
        "reap-run",
        ah(home.path(), &ec2).args([
            "--json",
            "cloud",
            "aws",
            "reap",
            "--run",
            LIVE,
            "--termination-wait",
            "1",
        ]),
    );
    assert_eq!(code, 0, "{out}\n{err}");
    assert!(
        err.contains(&format!(
            "reap --run {LIVE}: will delete 1 resource in {REGION}:"
        )),
        "{err}"
    );
    assert!(
        err.contains(&format!(
            "will delete volume vol-0awp3clilive run={LIVE} expiry=live deadline={future}"
        )),
        "{err}"
    );
    let report: Value = serde_json::from_str(&out).expect("one JSON document on stdout");
    assert_eq!(report["scope"], "run");
    assert_eq!(report["run"], LIVE);
    assert_eq!(
        ids(&report["deleted"]),
        ["volume vol-0awp3clilive"],
        "{out}"
    );
    assert_eq!(report["deleted"][0]["expiry"], "live", "{out}");
    assert_eq!(
        report["deleted"][0]["effective_deadline"],
        future.as_str(),
        "{out}"
    );
    assert!(!ec2.holds("volume", "vol-0awp3clilive"));
    assert!(ec2.holds("volume", "vol-0awp3cliunmanaged"));
}
