// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print progress (Logging Guidelines).
#![allow(clippy::disallowed_methods)]
#![cfg(target_os = "linux")]

//! The real OpenCode switched through the credential shim
//! (`specs/3rd-Party-Agents/Credential-Switching-Shim.md` § Verification 1, 2
//! and 4; ACS-AREQ1).
//!
//! The device side is the real device relay launch
//! (`llm-api-proxy raw-tls-mitm-launch --remote-proxy … --remote-proxy-credential-shim-*`,
//! as `ah agent start` builds it), starting the real OpenCode (1.19 or
//! newer: `AH_OPENCODE_BINARY`, else `PATH`) in a temporary `HOME` with its
//! vanilla settings and its placeholder ChatGPT login; the proxy side is the
//! real `serve-remote` with two held ChatGPT logins (`support/shim_host.rs`).
//! The session's account hits its usage limit at the simulated provider
//! before OpenCode's first model request.
//!
//! - **Verification 1 and 4** (`real_opencode_reading_its_auth_json_adopts_a_switch_written_by_the_shim`):
//!   OpenCode reading its login from `auth.json` (its own default) adopts
//!   the account the shim wrote on its first retry after the `503`; the
//!   provider sees the new account's id as OpenCode sent it, and nothing on
//!   the device holds a token the provider issued.
//! - **Verification 2** (`real_opencode_with_its_login_in_the_environment_does_not_adopt_and_is_substituted`):
//!   OpenCode handed its login in `OPENCODE_AUTH_CONTENT` (as a remote-mode
//!   `ah agent start` hands it, decision G5) keeps the old account on its
//!   retry (Q4, measured 2026-10-27), so the proxy records
//!   `switch_not_adopted`, serves the retry by substitution, and the turn
//!   completes. This is why a remote-mode OpenCode launch runs no shim.
//!
//! **Gated**: these run only with `AH_TEST_REQUIRE_REAL_AGENTS=1`, inside a
//! network namespace that has only a loopback interface, which they check
//! (`unshare -rn sh -c 'ip link set lo up && exec unshare -U
//! --map-user=$(id -u) --map-group=$(id -g) -- <test command>'`). With the
//! variable set, a missing or older OpenCode, or a run outside such a
//! namespace, fails the test; without it, they are skipped and recorded.
//! The relay's local-tunnel seam (`_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS`)
//! refuses anything OpenCode would reach outside the proxy, and its model
//! catalogue fetch, update check, LSP downloads and sharing are off.
//!
//! # Mocks
//!
//! - **Rotating provider** (`support/rotating_provider.rs`): ChatGPT's
//!   backend, with a usage limit on the session's first account.
//!   Justification: a test must never present a token to a real provider,
//!   and a real one cannot be made to hit a usage limit on demand.
//!
//! Every token here is a fake test value.

use ah_process_output::ReliableOutput;
#[path = "support/rotating_provider.rs"]
mod rotating_provider;
#[path = "support/shim_host.rs"]
mod shim_host;
#[path = "support/remote_proxy.rs"]
mod support;

use ah_credentials::held_placeholder::{PLACEHOLDER_LIFETIME, PlaceholderDescriptor};
use ah_credentials::switch_shim::ShimKey;
use rotating_provider::SIM_ANSWER_TEXT;
use serde_json::Value;
use shim_host::*;
use support::*;

/// Set to `1` to run these checks (and fail, rather than skip, when the real
/// OpenCode or the network namespace is missing).
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

/// OpenCode's switches off everything it would fetch from the internet.
const OPENCODE_HERMETIC_ENV: &[(&str, &str)] = &[
    ("OPENCODE_DISABLE_MODELS_FETCH", "1"),
    ("OPENCODE_DISABLE_AUTOUPDATE", "1"),
    ("OPENCODE_DISABLE_LSP_DOWNLOAD", "1"),
    ("OPENCODE_DISABLE_SHARE", "1"),
    ("_AH_TEST_RELAY_REFUSE_LOCAL_TUNNELS", "1"),
];

/// The network interfaces this process's network namespace has
/// (`/proc/self/net/dev`).
fn network_interfaces() -> Vec<String> {
    std::fs::read_to_string("/proc/self/net/dev")
        .unwrap_or_default()
        .lines()
        .skip(2)
        .filter_map(|line| line.split(':').next().map(|name| name.trim().to_string()))
        .collect()
}

/// The real OpenCode and its version, when these checks are to run here
/// (see the module documentation); `None` after recording a skip.
fn gated_real_opencode() -> Option<(PathBuf, String)> {
    let test = ci_skip_tracker::current_test_name();
    let required = std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() == Ok("1");
    let skip = |reason: String| {
        assert!(!required, "{REQUIRE_REAL_AGENTS_ENV}=1 but {reason}");
        println!("SKIPPED {test}: {reason}. Set {REQUIRE_REAL_AGENTS_ENV}=1 to run it.");
        ci_skip_tracker::record_skipped_test(&test, &reason);
        None
    };
    if !required {
        return skip(
            "the credential shim's real-agent checks run only on request, in an isolated network \
             namespace"
                .to_string(),
        );
    }
    let interfaces = network_interfaces();
    if interfaces != ["lo"] {
        return skip(format!(
            "this network namespace has {interfaces:?}, not only `lo` (run inside `unshare -rn sh \
             -c 'ip link set lo up && exec unshare -U --map-user=$(id -u) --map-group=$(id -g) \
             -- …'`)"
        ));
    }
    let binary = match std::env::var_os("AH_OPENCODE_BINARY").filter(|value| !value.is_empty()) {
        Some(path) => PathBuf::from(path),
        None => match which::which("opencode") {
            Ok(path) => path,
            Err(_) => {
                return skip("`opencode` is not on PATH and AH_OPENCODE_BINARY is unset".into());
            }
        },
    };
    let version = std::process::Command::new(&binary)
        .arg("--version")
        .stdin(Stdio::null())
        .reliable_output()
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .unwrap_or_default();
    let parts: Vec<u64> = version.split('.').filter_map(|part| part.trim().parse().ok()).collect();
    if parts.len() < 2 || (parts[0], parts[1]) < (1, 19) {
        return skip(format!(
            "the OpenCode at {} reports {version:?}; these checks need 1.19 or newer",
            binary.display()
        ));
    }
    Some((binary, version))
}

/// What one relay launch of OpenCode did.
struct Run {
    status: std::process::ExitStatus,
    stdout: String,
    stderr: String,
}

/// Launch the real `opencode` behind the real device relay for `session`,
/// with the credential shim rooted at `home` (`version` as the agent's
/// reported version), and, with `login_in_environment`, the session's
/// placeholder login also in `OPENCODE_AUTH_CONTENT`.
#[allow(clippy::too_many_arguments)]
async fn run_opencode(
    host: &Host,
    log: &mut TestLog,
    opencode: &Path,
    version: &str,
    session: &str,
    home: &Path,
    descriptor: &PlaceholderDescriptor,
    login_in_environment: bool,
) -> Run {
    let out = host.work.path().join(format!("relay-out-{session}"));
    std::fs::create_dir_all(&out).expect("relay out dir");
    let ca = out.join("verified-proxy-ca.pem");
    std::fs::write(&ca, &host.ca_pem).expect("CA copy");
    let fifo = llm_api_proxy::remote::relay::create_credential_fifo_with_shim_key(
        &out,
        session,
        VALID_TOKEN,
        Some(&ShimKey::generate()),
    )
    .expect("credential FIFO");
    let port = host.proxy.addr().port();
    let mut command = tokio::process::Command::new(proxy_binary());
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_STATE_HOME", home.join(".local/state"))
        .env("TMPDIR", home.join("tmp"))
        .env("RUST_LOG", "info")
        .envs(OPENCODE_HERMETIC_ENV.iter().copied())
        .args(["raw-tls-mitm-launch", "--out-dir"])
        .arg(&out)
        // As `ah agent start` runs it: the agent's output is the launch's.
        .arg("--inherit-child-stdio")
        .args(["--remote-proxy", &format!("https://{PUBLIC_NAME}:{port}")])
        .arg("--remote-proxy-ca")
        .arg(&ca)
        .args(["--remote-proxy-ca-sha256", &host.proxy.ca_sha256])
        .arg("--remote-proxy-credential-fifo")
        .arg(&fifo)
        .args(["--remote-proxy-dial", &host.proxy.addr().to_string()])
        // `TrustEnvFlags::for_agent(Opencode)`, as `ah agent start` passes.
        .args(["--inject-node-extra-ca", "--inject-curl-ca"])
        .arg("--remote-proxy-credential-shim-root")
        .arg(home)
        .args([
            "--remote-proxy-credential-shim-layout",
            "home",
            "--remote-proxy-credential-shim-agent",
            "opencode",
            "--remote-proxy-credential-shim-version",
            version,
            "--",
        ])
        .arg(opencode)
        .args([
            "run",
            "--model",
            "openai/gpt-5.5",
            "Reply with one short sentence.",
        ])
        .current_dir(home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    std::fs::create_dir_all(home.join("tmp")).expect("tmp");
    if login_in_environment {
        let content = descriptor
            .opencode_auth_content_expiring(chrono::Utc::now(), PLACEHOLDER_LIFETIME)
            .expect("OpenCode login");
        command.env(
            ah_credentials::opencode_login::AUTH_CONTENT_ENV,
            content.to_string(),
        );
    }
    let child = command.spawn().expect("spawn the relay launch");
    let output = timeout(Duration::from_secs(240), child.wait_with_output())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the OpenCode run did not finish (log {})",
                log.path.display()
            )
        })
        .expect("wait for the relay launch");
    let run = Run {
        status: output.status,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    };
    log.line(format!(
        "opencode run: {}\nstdout:\n{}\nstderr:\n{}",
        run.status, run.stdout, run.stderr
    ));
    run
}

/// OpenCode's login store in `home`.
fn auth_json(home: &Path) -> PathBuf {
    home.join(".local/share/opencode/auth.json")
}

/// One switched session of the real OpenCode: the host, the session, its
/// first and second accounts, and the run.
struct Switched {
    host: Host,
    session: String,
    first: String,
    second: &'static str,
    home: tempfile::TempDir,
    run: Run,
}

async fn switched_opencode(
    log: &mut TestLog,
    opencode: &Path,
    version: &str,
    run: &str,
    login_in_environment: bool,
) -> Switched {
    let host = Host::start(log, run).await;
    let (session, first, descriptor) = host.open_session(log, VALID_TOKEN, run, "opencode").await;
    let second = ACCOUNTS
        .iter()
        .map(|(name, _)| *name)
        .find(|name| *name != first)
        .expect("the other account");
    // The placeholder login, where OpenCode's own login writes it.
    let home = tempfile::tempdir().expect("home");
    let content = descriptor
        .opencode_auth_content_expiring(chrono::Utc::now(), PLACEHOLDER_LIFETIME)
        .expect("OpenCode login");
    std::fs::create_dir_all(auth_json(home.path()).parent().expect("dir")).expect("dir");
    std::fs::write(auth_json(home.path()), content.to_string()).expect("auth.json");
    // The session's first account is limited before OpenCode starts.
    host.sim.limit_family(host.families[&first], 3600);
    let outcome = run_opencode(
        &host,
        log,
        opencode,
        version,
        &session,
        home.path(),
        &descriptor,
        login_in_environment,
    )
    .await;
    log.line(format!("session events: {:?}", host.events(&session)));
    log.line(format!(
        "upstream model requests: {:?}",
        host.sim.inferences()
    ));
    Switched {
        host,
        session,
        first,
        second,
        home,
        run: outcome,
    }
}

/// The `(status, ChatGPT-Account-Id)` of every model request the provider
/// received.
fn model_requests(host: &Host) -> Vec<(u16, Option<String>)> {
    host.sim
        .inferences()
        .into_iter()
        .filter(|record| record.method == "POST" && record.path.ends_with("/responses"))
        .map(|record| (record.status, record.chatgpt_account_id))
        .collect()
}

/// Verification 1 and 4 with the real OpenCode reading its `auth.json`: the
/// shim rewrites its `openai` entry with the new account's placeholder, the
/// pending request is answered `503`, OpenCode's retry carries the new
/// account id (`switch_adopted`), the turn completes, and no token the
/// provider issued is on the device.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_opencode_reading_its_auth_json_adopts_a_switch_written_by_the_shim() {
    let Some((opencode, version)) = gated_real_opencode() else {
        return;
    };
    let mut log = TestLog::new("real_opencode_adopts_a_switch_written_by_the_shim");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let switched = switched_opencode(&mut log, &opencode, &version, "oc-file", false).await;
    let Switched {
        host,
        session,
        first,
        second,
        home,
        run,
    } = &switched;
    log.check(
        run.status.success() && run.stdout.contains(SIM_ANSWER_TEXT),
        format!("the real OpenCode completed its turn ({})", run.status),
    );
    let has = |name: &str| host.has_event(session, name);
    log.check(
        has("shim_attached") && has("account_switched") && has("switch_ordered"),
        "the session was switched through the shim",
    );
    log.check(
        has("switch_adopted") && !has("switch_not_adopted"),
        "OpenCode adopted the login the shim wrote",
    );
    let requests = model_requests(host);
    log.check(
        requests
            == vec![
                (429, Some(account_id_of(first).to_string())),
                (200, Some(account_id_of(second).to_string())),
            ],
        format!(
            "the provider saw the limited account, then the new account's id as OpenCode sent \
             it on its first retry: {requests:?}"
        ),
    );
    let login: Value =
        serde_json::from_slice(&std::fs::read(auth_json(home.path())).expect("auth.json"))
            .expect("auth.json JSON");
    log.check(
        login["openai"]["accountId"] == account_id_of(second),
        format!(
            "auth.json holds the new account: {}",
            login["openai"]["accountId"]
        ),
    );
    let mut device = String::new();
    for path in walk(home.path()) {
        device.push_str(&String::from_utf8_lossy(
            &std::fs::read(path).unwrap_or_default(),
        ));
    }
    device.push_str(&run.stdout);
    device.push_str(&run.stderr);
    assert_no_issued_token(
        &mut log,
        &host.sim,
        "the device's files and output",
        &device,
    );
    host.wait_for_event(&mut log, session, "shim_detached").await;
}

/// Verification 2 with the real OpenCode handed its login in
/// `OPENCODE_AUTH_CONTENT`: the shim writes `auth.json`, but OpenCode's
/// retry still carries the old account (Q4), so the proxy records
/// `switch_not_adopted` with the version, serves that retry by
/// substitution, and the turn completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn real_opencode_with_its_login_in_the_environment_does_not_adopt_and_is_substituted() {
    let Some((opencode, version)) = gated_real_opencode() else {
        return;
    };
    let mut log = TestLog::new("real_opencode_with_its_login_in_the_environment_does_not_adopt");
    log.line(format!("opencode: {} ({version})", opencode.display()));
    let switched = switched_opencode(&mut log, &opencode, &version, "oc-env", true).await;
    let Switched {
        host,
        session,
        first,
        run,
        ..
    } = &switched;
    log.check(
        run.status.success() && run.stdout.contains(SIM_ANSWER_TEXT),
        format!("the real OpenCode completed its turn ({})", run.status),
    );
    let not_adopted = host
        .events(session)
        .into_iter()
        .find(|event| event["event"] == "switch_not_adopted");
    log.check(
        host.has_event(session, "switch_ordered")
            && not_adopted
                .as_ref()
                .is_some_and(|event| event["reason"] == format!("agent_version {version}")),
        format!("the proxy recorded switch_not_adopted for {version}: {not_adopted:?}"),
    );
    log.check(
        !host.has_event(session, "switch_adopted"),
        "OpenCode did not adopt the rewritten auth.json",
    );
    let requests = model_requests(host);
    log.check(
        requests.first() == Some(&(429, Some(account_id_of(first).to_string())))
            && requests.last().is_some_and(|(status, _)| *status == 200),
        format!("the retry was served by substitution: {requests:?}"),
    );
}

/// Every regular file under `dir` (links not followed).
fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => files.push(entry.path()),
                _ => {}
            }
        }
    }
    files
}
