// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! NSP9: AWS credential sources and their re-resolution before expiry.
//!
//! Mocks (`allowed_mocks`, NSP9 plan):
//! - IMDSv2 is served by a local HTTP server (`ah_cloud_vm::mock_http`),
//!   because a real metadata service exists only on EC2. The server enforces
//!   the IMDSv2 contract (a `PUT /latest/api/token` with a TTL header, then
//!   GETs that must carry the token), so a client that skips the token step
//!   fails here as it would on EC2.
//! - The `credential_process` and `aws configure export-credentials` helpers
//!   are stub shell scripts that print the documented JSON document
//!   (<https://docs.aws.amazon.com/sdkref/latest/guide/feature-process-credentials.html>),
//!   because the real AWS CLI needs a login.
//! - The EC2 endpoint in the re-resolution test is the in-process recording
//!   server, because EC2 costs money and cannot run in CI; the signed
//!   requests are asserted at the wire.
//! - `e2e_nsp9_adapter_construction_does_no_network_io` points the IMDS
//!   endpoint override at a local TCP listener that counts connections and
//!   never answers, because a real metadata service exists only on EC2; the
//!   count of connections is the evidence, so nothing the listener could
//!   answer matters.
//!
//! Vacuity guards: the helper's invocation count and the recorded requests'
//! signing keys are asserted; the construction test's negative control shows
//! the first API call does connect to the listener. Falsifying mutations
//! (performed during NSP9): resolving once and never again turns
//! `e2e_nsp9_expired_credentials_are_re_resolved` red; resolving the chain
//! in the adapter's constructor turns
//! `e2e_nsp9_adapter_construction_does_no_network_io` red.
//!
//! Every resolution runs against temp `HOME`, `AWS_CONFIG_FILE` and
//! `AWS_SHARED_CREDENTIALS_FILE`: the host's `~/.aws` is never read, and each
//! source of `e2e_nsp9_each_credential_source_resolves` runs in its own
//! process with a cleared environment (the child is this test binary,
//! re-executed on `nsp9_credential_source_child`).
//!
//! The helper scripts are POSIX shell, so these tests are Unix-only.

#![cfg(unix)]

mod support;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_cloud_vm::aws::{AwsEc2Config, AwsEc2Orchestrator, AwsEnvironment};
use ah_cloud_vm::creds::CredentialSource;
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use ah_process_output::ReliableOutput;
use ah_vm::VmOrchestrator;
use support::TestLog;

/// Set in the child's environment: where it writes what it resolved.
const CHILD_OUT_ENV: &str = "NSP9_CREDENTIAL_CHILD_OUT";

/// The child half of `e2e_nsp9_each_credential_source_resolves`: resolve the
/// standard chain from this process's (cleared) environment and write the
/// result as JSON. Without the marker variable it is not a child and has
/// nothing to do.
#[test]
fn nsp9_credential_source_child() {
    let Some(out) = std::env::var_os(CHILD_OUT_ENV) else {
        return;
    };
    let result = match ah_cloud_vm::aws_credentials::resolve(
        &AwsEnvironment::from_process(),
        CredentialSource::Auto,
    ) {
        Ok((creds, origin)) => serde_json::json!({
            "access_key_id": creds.access_key_id,
            "secret_access_key": creds.secret_access_key,
            "session_token": creds.session_token,
            "region": creds.region,
            "expiration": creds.expiration.map(|e| e.to_rfc3339()),
            "origin": format!("{origin:?}"),
        }),
        Err(e) => serde_json::json!({ "error": e.to_string() }),
    };
    std::fs::write(out, serde_json::to_vec_pretty(&result).unwrap()).unwrap();
}

/// Write an executable script.
fn write_script(path: &Path, body: &str) {
    std::fs::write(path, body).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A `credential_process`-style helper. Invocation `n` prints
/// `<dir>/response-<n>.json` when it exists, else `<dir>/response.json`, and
/// records its arguments and the invocation count. Shell builtins only, so
/// the helper needs no `PATH`.
fn write_helper(path: &Path, dir: &Path) {
    let d = dir.display();
    write_script(
        path,
        &format!(
            r#"#!/bin/sh
n=0
if [ -f '{d}/count' ]; then read n < '{d}/count'; fi
n=$((n + 1))
echo "$n" > '{d}/count'
echo "$*" > '{d}/args-'"$n"
f='{d}/response-'"$n"'.json'
[ -f "$f" ] || f='{d}/response.json'
while IFS= read -r line || [ -n "$line" ]; do printf '%s\n' "$line"; done < "$f"
"#
        ),
    );
}

fn process_json(key: &str, secret: &str, token: &str, expires_in: chrono::Duration) -> String {
    serde_json::json!({
        "Version": 1,
        "AccessKeyId": key,
        "SecretAccessKey": secret,
        "SessionToken": token,
        "Expiration": (chrono::Utc::now() + expires_in).to_rfc3339(),
    })
    .to_string()
}

fn read_count(dir: &Path) -> u32 {
    std::fs::read_to_string(dir.join("count"))
        .map(|s| s.trim().parse().unwrap())
        .unwrap_or(0)
}

/// Run the child with only `vars` in its environment.
fn run_child(log: &TestLog, case: &str, work: &Path, vars: &[(&str, String)]) -> serde_json::Value {
    let out = work.join(format!("{case}.json"));
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", "nsp9_credential_source_child", "--nocapture"])
        .env_clear()
        .env(CHILD_OUT_ENV, &out);
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let output = cmd.reliable_output().expect("spawn credential child");
    log.line(format!(
        "[{case}] child exit {:?}\nstdout:\n{}\nstderr:\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "[{case}] child failed; see {}",
        log.path().display()
    );
    let text = std::fs::read_to_string(&out).unwrap_or_else(|e| {
        panic!(
            "[{case}] child wrote no result ({e}); see {}",
            log.path().display()
        )
    });
    log.line(format!("[{case}] resolved: {text}"));
    serde_json::from_str(&text).unwrap()
}

/// The variables every child gets: a temp home and explicit config and
/// credentials files, so nothing on the host is read, and IMDS off unless
/// the case turns it on.
fn base_vars(home: &Path) -> Vec<(&'static str, String)> {
    vec![
        ("HOME", home.display().to_string()),
        (
            "AWS_CONFIG_FILE",
            home.join("aws-config").display().to_string(),
        ),
        (
            "AWS_SHARED_CREDENTIALS_FILE",
            home.join("aws-credentials").display().to_string(),
        ),
        ("AWS_EC2_METADATA_DISABLED", "true".to_string()),
    ]
}

/// A local IMDSv2 server enforcing the token flow.
fn start_imds(token: &'static str) -> MockServer {
    let server = MockServer::start();
    server.route(
        Method::Put,
        "/latest/api/token",
        move |req: &CapturedRequest| {
            if req.headers.contains_key("x-aws-ec2-metadata-token-ttl-seconds") {
                CannedResponse {
                    status: 200,
                    body: token.to_string(),
                    content_type: "text/plain",
                }
            } else {
                CannedResponse::err(400, "missing ttl header")
            }
        },
    );
    server.route(Method::Get, "/latest/", move |req: &CapturedRequest| {
        if req.headers.get("x-aws-ec2-metadata-token").map(String::as_str) != Some(token) {
            return CannedResponse::err(401, "IMDSv2 token required");
        }
        let text = |body: &str| CannedResponse {
            status: 200,
            body: body.to_string(),
            content_type: "text/plain",
        };
        match req.uri.as_str() {
            "/latest/meta-data/iam/security-credentials/" => text("nsp9-role\n"),
            "/latest/meta-data/iam/security-credentials/nsp9-role" => {
                CannedResponse::ok_json(serde_json::json!({
                    "Code": "Success",
                    "Type": "AWS-HMAC",
                    "AccessKeyId": "ASIAIMDSKEY",
                    "SecretAccessKey": "imds-secret",
                    "Token": "imds-token",
                    "Expiration": (chrono::Utc::now() + chrono::Duration::hours(6)).to_rfc3339(),
                }))
            }
            "/latest/meta-data/placement/region" => text("eu-north-1"),
            other => CannedResponse::err(404, format!("no metadata at {other}")),
        }
    });
    server
}

#[test]
fn e2e_nsp9_each_credential_source_resolves() {
    let log = TestLog::new("e2e_nsp9_each_credential_source_resolves");
    let work = tempfile::tempdir().unwrap();

    // --- environment ---
    let home = work.path().join("env-home");
    std::fs::create_dir_all(&home).unwrap();
    let mut vars = base_vars(&home);
    vars.extend([
        ("AWS_ACCESS_KEY_ID", "AKIAENVKEY".to_string()),
        ("AWS_SECRET_ACCESS_KEY", "env-secret".to_string()),
        ("AWS_SESSION_TOKEN", "env-token".to_string()),
        ("AWS_REGION", "ca-central-1".to_string()),
    ]);
    let r = run_child(&log, "environment", work.path(), &vars);
    assert_eq!(r["origin"], "Environment");
    assert_eq!(r["access_key_id"], "AKIAENVKEY");
    assert_eq!(r["secret_access_key"], "env-secret");
    assert_eq!(r["session_token"], "env-token");
    assert_eq!(r["region"], "ca-central-1");

    // --- credentials-file profile, region from [profile name] ---
    let home = work.path().join("profile-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("aws-credentials"),
        "[default]\naws_access_key_id = AKIADEFAULT\naws_secret_access_key = default-secret\n\
         [dev]\naws_access_key_id = AKIADEVKEY\naws_secret_access_key = dev-secret\n",
    )
    .unwrap();
    std::fs::write(
        home.join("aws-config"),
        "[default]\nregion = us-west-1\n[profile dev]\nregion = eu-central-1\n",
    )
    .unwrap();
    let mut vars = base_vars(&home);
    vars.push(("AWS_PROFILE", "dev".to_string()));
    let r = run_child(&log, "profile", work.path(), &vars);
    assert_eq!(r["origin"], "ProfileKeys");
    assert_eq!(r["access_key_id"], "AKIADEVKEY");
    assert_eq!(r["secret_access_key"], "dev-secret");
    assert_eq!(
        r["region"], "eu-central-1",
        "region comes from [profile dev]"
    );
    // `[default]` stays the default profile's documented form.
    let r = run_child(&log, "profile-default", work.path(), &base_vars(&home));
    assert_eq!(r["access_key_id"], "AKIADEFAULT");
    assert_eq!(r["region"], "us-west-1");

    // --- negative control: `[foo]` in the config file is not a profile ---
    let home = work.path().join("old-form-home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("aws-credentials"),
        "[foo]\naws_access_key_id = AKIAFOOKEY\naws_secret_access_key = foo-secret\n",
    )
    .unwrap();
    std::fs::write(home.join("aws-config"), "[foo]\nregion = ap-south-1\n").unwrap();
    let mut vars = base_vars(&home);
    vars.push(("AWS_PROFILE", "foo".to_string()));
    let r = run_child(&log, "old-form", work.path(), &vars);
    assert_eq!(r["access_key_id"], "AKIAFOOKEY");
    assert_eq!(
        r["region"], "us-east-1",
        "a config-file `[foo]` section must not supply profile foo's region"
    );

    // --- credential_process helper ---
    let home = work.path().join("process-home");
    let helper_dir = work.path().join("process-helper");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&helper_dir).unwrap();
    write_helper(&helper_dir.join("creds.sh"), &helper_dir);
    std::fs::write(
        helper_dir.join("response.json"),
        process_json(
            "ASIAPROCKEY",
            "proc-secret",
            "proc-token",
            chrono::Duration::hours(1),
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("aws-config"),
        format!(
            "[profile ci]\nregion = ap-northeast-1\ncredential_process = {} --role \"ci role\"\n",
            helper_dir.join("creds.sh").display()
        ),
    )
    .unwrap();
    let mut vars = base_vars(&home);
    vars.push(("AWS_PROFILE", "ci".to_string()));
    let r = run_child(&log, "credential_process", work.path(), &vars);
    assert_eq!(r["origin"], "CredentialProcess");
    assert_eq!(r["access_key_id"], "ASIAPROCKEY");
    assert_eq!(r["secret_access_key"], "proc-secret");
    assert_eq!(r["session_token"], "proc-token");
    assert_eq!(r["region"], "ap-northeast-1");
    assert!(
        r["expiration"].is_string(),
        "the helper's Expiration is kept"
    );
    assert_eq!(read_count(&helper_dir), 1, "the helper ran exactly once");
    assert_eq!(
        std::fs::read_to_string(helper_dir.join("args-1")).unwrap().trim(),
        "--role ci role",
        "the command line is split into words, quotes honoured"
    );

    // --- `aws configure export-credentials` for an AWS CLI login profile ---
    let home = work.path().join("export-home");
    let cli_dir = work.path().join("export-cli");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cli_dir).unwrap();
    write_helper(&cli_dir.join("aws"), &cli_dir);
    std::fs::write(
        cli_dir.join("response.json"),
        process_json(
            "ASIASSOKEY",
            "sso-secret",
            "sso-token",
            chrono::Duration::hours(8),
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("aws-config"),
        "[profile sso-dev]\nsso_session = corp\nsso_account_id = 111122223333\n\
         sso_role_name = Dev\nregion = us-east-2\n[sso-session corp]\n\
         sso_start_url = https://corp.awsapps.com/start\nsso_region = us-east-1\n",
    )
    .unwrap();
    let mut vars = base_vars(&home);
    vars.push(("AWS_PROFILE", "sso-dev".to_string()));
    vars.push(("PATH", cli_dir.display().to_string()));
    let r = run_child(&log, "export-credentials", work.path(), &vars);
    assert_eq!(r["origin"], "ExportCredentials");
    assert_eq!(r["access_key_id"], "ASIASSOKEY");
    assert_eq!(r["session_token"], "sso-token");
    assert_eq!(r["region"], "us-east-2");
    assert_eq!(
        std::fs::read_to_string(cli_dir.join("args-1")).unwrap().trim(),
        "configure export-credentials --profile sso-dev --format process"
    );

    // --- IMDSv2 against a local metadata server ---
    let imds = start_imds("nsp9-imds-session-token");
    let home = work.path().join("imds-home");
    std::fs::create_dir_all(&home).unwrap();
    let mut vars: Vec<(&str, String)> = base_vars(&home)
        .into_iter()
        .filter(|(k, _)| *k != "AWS_EC2_METADATA_DISABLED")
        .collect();
    vars.push(("AWS_EC2_METADATA_SERVICE_ENDPOINT", imds.base_url.clone()));
    let r = run_child(&log, "imds", work.path(), &vars);
    assert_eq!(r["origin"], "InstanceMetadata");
    assert_eq!(r["access_key_id"], "ASIAIMDSKEY");
    assert_eq!(r["secret_access_key"], "imds-secret");
    assert_eq!(r["session_token"], "imds-token");
    assert_eq!(
        r["region"], "eu-north-1",
        "region from the instance placement"
    );
    let seen: Vec<(Method, String, bool)> = imds
        .captured()
        .iter()
        .map(|r| {
            (
                r.method,
                r.uri.clone(),
                r.headers.contains_key("x-aws-ec2-metadata-token"),
            )
        })
        .collect();
    log.line(format!("IMDS requests: {seen:?}"));
    assert_eq!(
        seen.first().map(|s| s.0),
        Some(Method::Put),
        "the token PUT comes first"
    );
    assert!(
        seen.iter().skip(1).all(|(m, _, has_token)| *m == Method::Get && *has_token),
        "every metadata GET carries the IMDSv2 token: {seen:?}"
    );
    assert!(
        seen.len() >= 3,
        "token, role list and role credentials were fetched"
    );
}

/// The recording EC2 endpoint for the re-resolution test: answers
/// `DescribeRegions` (a cheap call to sign).
fn start_ec2() -> MockServer {
    let server = MockServer::start();
    server.route(Method::Post, "/", |_req| {
        CannedResponse::ok_xml(
            "<DescribeRegionsResponse><regionInfo><item><regionName>us-east-1</regionName>\
             </item></regionInfo></DescribeRegionsResponse>",
        )
    });
    server
}

/// `(access key id, security token, SignedHeaders)` of each recorded call.
fn signing_of(server: &MockServer) -> Vec<(String, String, String)> {
    server
        .captured()
        .iter()
        .map(|r| {
            let auth = r.headers.get("authorization").cloned().unwrap_or_default();
            let key = auth
                .split("Credential=")
                .nth(1)
                .and_then(|s| s.split('/').next())
                .unwrap_or_default()
                .to_string();
            let signed = auth
                .split("SignedHeaders=")
                .nth(1)
                .and_then(|s| s.split(',').next())
                .unwrap_or_default()
                .to_string();
            let token = r.headers.get("x-amz-security-token").cloned().unwrap_or_default();
            (key, token, signed)
        })
        .collect()
}

fn helper_env(home: &Path, helper: &Path) -> AwsEnvironment {
    std::fs::write(
        home.join("aws-config"),
        format!(
            "[default]\nregion = us-east-1\ncredential_process = {}\n",
            helper.display()
        ),
    )
    .unwrap();
    AwsEnvironment {
        home: Some(home.to_path_buf()),
        config_file: Some(home.join("aws-config")),
        credentials_file: Some(home.join("aws-credentials")),
        imds_disabled: true,
        ..AwsEnvironment::default()
    }
}

fn orchestrator(env: AwsEnvironment, endpoint: &str, margin: Duration) -> AwsEc2Orchestrator {
    AwsEc2Orchestrator::from_environment(
        env,
        AwsEc2Config {
            endpoint_override: Some(endpoint.to_string()),
            credential_refresh_margin: margin,
            ..AwsEc2Config::default()
        },
    )
    .expect("orchestrator from the credential_process profile")
}

#[test]
fn e2e_nsp9_expired_credentials_are_re_resolved() {
    use ah_cloud_vm::CloudOrchestrator;
    let log = TestLog::new("e2e_nsp9_expired_credentials_are_re_resolved");
    let work = tempfile::tempdir().unwrap();

    // Phase 1 — after expiry. Margin zero, so only expiry itself triggers.
    // The first credentials live a few seconds: long enough that building
    // the orchestrator and the first call finish inside that window on a
    // loaded host, short enough to wait out.
    const FIRST_LIFETIME_SECS: i64 = 4;
    let home: PathBuf = work.path().join("phase1");
    std::fs::create_dir_all(&home).unwrap();
    write_helper(&home.join("creds.sh"), &home);
    let first_expiry = chrono::Utc::now() + chrono::Duration::seconds(FIRST_LIFETIME_SECS);
    std::fs::write(
        home.join("response-1.json"),
        process_json(
            "ASIAFIRSTKEY",
            "first-secret",
            "first-token",
            chrono::Duration::seconds(FIRST_LIFETIME_SECS),
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("response.json"),
        process_json(
            "ASIASECONDKEY",
            "second-secret",
            "second-token",
            chrono::Duration::hours(1),
        ),
    )
    .unwrap();
    let ec2 = start_ec2();
    let orch = orchestrator(
        helper_env(&home, &home.join("creds.sh")),
        &ec2.base_url,
        Duration::ZERO,
    );
    assert_eq!(read_count(&home), 0, "construction runs no helper");

    orch.list_regions().expect("first call");
    assert_eq!(
        read_count(&home),
        1,
        "the first call resolved the credentials"
    );
    assert!(
        chrono::Utc::now() < first_expiry,
        "the host was too slow to make the second call before expiry; the test cannot judge"
    );
    orch.list_regions().expect("call with still-valid credentials");
    assert_eq!(
        read_count(&home),
        1,
        "still-valid credentials do not call the helper"
    );

    // Wait until the first credentials have expired.
    while chrono::Utc::now() <= first_expiry + chrono::Duration::milliseconds(200) {
        std::thread::sleep(Duration::from_millis(100));
    }
    orch.list_regions().expect("call after expiry");
    assert_eq!(read_count(&home), 2, "the helper ran again after expiry");
    orch.list_regions().expect("call with the fresh credentials");
    assert_eq!(read_count(&home), 2, "fresh credentials are reused");

    let signing = signing_of(&ec2);
    log.line(format!("phase 1 signing: {signing:?}"));
    assert_eq!(signing.len(), 4, "four calls reached the endpoint");
    assert_eq!(signing[0].0, "ASIAFIRSTKEY");
    assert_eq!(signing[0].1, "first-token");
    assert_eq!(signing[1].0, "ASIAFIRSTKEY");
    assert_eq!(
        signing[2].0, "ASIASECONDKEY",
        "the call after expiry signs with new keys"
    );
    assert_eq!(signing[2].1, "second-token");
    assert_eq!(signing[3].0, "ASIASECONDKEY");
    for (_, _, signed) in &signing {
        assert!(
            signed.split(';').any(|h| h == "x-amz-security-token"),
            "the session token is a signed header: {signed}"
        );
    }

    // Phase 2 — before expiry. Credentials valid for a minute fall inside
    // the default five-minute margin, so the call after the one that
    // obtained them re-resolves while they still work.
    let home: PathBuf = work.path().join("phase2");
    std::fs::create_dir_all(&home).unwrap();
    write_helper(&home.join("creds.sh"), &home);
    std::fs::write(
        home.join("response-1.json"),
        process_json(
            "ASIASOONKEY",
            "soon-secret",
            "soon-token",
            chrono::Duration::seconds(60),
        ),
    )
    .unwrap();
    std::fs::write(
        home.join("response.json"),
        process_json(
            "ASIALATERKEY",
            "later-secret",
            "later-token",
            chrono::Duration::hours(1),
        ),
    )
    .unwrap();
    let ec2 = start_ec2();
    let orch = orchestrator(
        helper_env(&home, &home.join("creds.sh")),
        &ec2.base_url,
        ah_cloud_vm::aws::DEFAULT_REFRESH_MARGIN,
    );
    assert_eq!(read_count(&home), 0, "construction runs no helper");
    orch.list_regions().expect("first call");
    assert_eq!(read_count(&home), 1);
    orch.list_regions().expect("call inside the refresh margin");
    assert_eq!(read_count(&home), 2, "re-resolved before expiry");
    let signing = signing_of(&ec2);
    log.line(format!("phase 2 signing: {signing:?}"));
    assert_eq!(
        signing[0].0, "ASIASOONKEY",
        "the first call uses what it just obtained"
    );
    assert_eq!(
        signing[1].0, "ASIALATERKEY",
        "the next one, inside the margin, new keys"
    );

    // `get_vm` and friends share the same path; one more call type for good
    // measure, still on the fresh credentials.
    let _ = orch.get_vm(&"i-none".to_string());
    assert_eq!(read_count(&home), 2);
    let tally: BTreeMap<String, usize> =
        signing_of(&ec2).into_iter().fold(BTreeMap::new(), |mut m, s| {
            *m.entry(s.0).or_default() += 1;
            m
        });
    assert_eq!(
        tally.get("ASIASOONKEY"),
        Some(&1),
        "only the call that obtained them used the expiring keys"
    );
}

/// A TCP listener standing in for the IMDS endpoint that records every
/// connection and never answers: it proves whether, when and how often the
/// adapter dials the metadata service, whatever it would have asked.
struct SilentListener {
    url: String,
    connections: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

fn start_silent_listener() -> SilentListener {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let connections = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = connections.clone();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            seen.fetch_add(1, Ordering::SeqCst);
            // Held open and never answered, as a black-holed metadata
            // address behaves for a client that did connect.
            held.push(stream);
        }
    });
    SilentListener { url, connections }
}

/// The IMDS-only environment: nothing in the environment or the shared
/// files, the metadata endpoint pointed at `endpoint`.
fn imds_only_env(home: &Path, endpoint: Option<&str>) -> AwsEnvironment {
    AwsEnvironment {
        home: Some(home.to_path_buf()),
        config_file: Some(home.join("aws-config")),
        credentials_file: Some(home.join("aws-credentials")),
        imds_endpoint: endpoint.map(str::to_string),
        ..AwsEnvironment::default()
    }
}

/// The daemon builds its AWS adapter while it starts (image GC, the
/// reconciler, the operations worker), so building one must not touch the
/// network: credentials are resolved on the first request. Negative control:
/// that first request does dial the metadata endpoint, once (one attempt, no
/// retry), and gives up within the short IMDS timeout.
#[test]
fn e2e_nsp9_adapter_construction_does_no_network_io() {
    use ah_cloud_vm::CloudOrchestrator;
    use std::sync::atomic::Ordering;
    let log = TestLog::new("e2e_nsp9_adapter_construction_does_no_network_io");
    let work = tempfile::tempdir().unwrap();
    let imds = start_silent_listener();
    let ec2 = start_ec2();

    let started = std::time::Instant::now();
    let orch = orchestrator(
        imds_only_env(work.path(), Some(&imds.url)),
        &ec2.base_url,
        ah_cloud_vm::aws::DEFAULT_REFRESH_MARGIN,
    );
    let built_in = started.elapsed();
    // Give a connection the adapter might have started in the background
    // time to land before counting.
    std::thread::sleep(Duration::from_millis(300));
    log.line(format!(
        "constructed in {built_in:?}; IMDS connections: {}",
        imds.connections.load(Ordering::SeqCst)
    ));
    assert_eq!(
        imds.connections.load(Ordering::SeqCst),
        0,
        "construction dialled IMDS"
    );
    assert!(ec2.captured().is_empty(), "construction called EC2");

    // Negative control: the first API call resolves the chain, reaching
    // IMDS, which never answers.
    let started = std::time::Instant::now();
    let err = orch.list_regions().expect_err("no credentials behind a silent IMDS");
    let took = started.elapsed();
    log.line(format!("first call failed after {took:?}: {err}"));
    assert_eq!(
        imds.connections.load(Ordering::SeqCst),
        1,
        "one IMDS attempt, no retry"
    );
    assert!(
        took < Duration::from_secs(5),
        "the IMDS attempt is bounded: {took:?}"
    );
    assert!(ec2.captured().is_empty(), "nothing unsigned reached EC2");

    // A host with nothing configured (no environment keys, no profile, IMDS
    // neither pointed at nor detected) reports the adapter as not
    // configured, as it did before IMDS was implemented, and dials nothing.
    let none = AwsEc2Orchestrator::from_environment(
        imds_only_env(work.path(), None),
        AwsEc2Config::default(),
    );
    assert!(none.is_err(), "nothing configured, no adapter");
    // AWS_EC2_METADATA_DISABLED=true wins over an endpoint override.
    let disabled = AwsEc2Orchestrator::from_environment(
        AwsEnvironment {
            imds_disabled: true,
            ..imds_only_env(work.path(), Some(&imds.url))
        },
        AwsEc2Config::default(),
    );
    assert!(
        disabled.is_err(),
        "IMDS disabled, nothing else configured, no adapter"
    );
    // Local EC2 evidence makes the instance role a configured source.
    let on_ec2 = AwsEc2Orchestrator::from_environment(
        AwsEnvironment {
            on_ec2: true,
            ..imds_only_env(work.path(), None)
        },
        AwsEc2Config::default(),
    );
    assert!(on_ec2.is_ok(), "an EC2 host builds the adapter (lazily)");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        imds.connections.load(Ordering::SeqCst),
        1,
        "none of these dialled IMDS"
    );
}
