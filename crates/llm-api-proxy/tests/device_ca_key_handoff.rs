// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The stand-in agent is a Python script, like the other launcher tests.
#![cfg(unix)]

//! The device CA key hand-off of `raw-tls-mitm-launch` (decision Q108,
//! `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an upgrade).
//!
//! `ah` reads the device CA's key and hands it to the proxy on a pre-filled
//! pipe (`--device-ca-key-fifo`); the proxy then signs the routed hosts with
//! the device CA without opening any key store. A key that does not arrive,
//! or is not the CA's, refuses the launch before the agent starts, on
//! standard error with exit status 78.
//!
//! The real `llm-api-proxy raw-tls-mitm-launch` runs; the device CA is
//! generated for the test with its key in an in-memory store, so nothing
//! touches a real keychain or Secret Service. The stand-in agent reaches
//! the listener through `HTTPS_PROXY` and verifies the provider host's
//! certificate against the device CA alone, as an agent that trusts only
//! the macOS trust settings would. The upstream is never reached.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ah_proxy_ca_custody::{CaKeyStore, KeyringCaKeyStore};
use llm_api_proxy::device_ca::{create_key_fifo, device_ca_dir, device_ca_state};
use llm_api_proxy::remote::ProxyCa;

/// A provider host the device CA permits.
const HOST: &str = "daily-cloudcode-pa.googleapis.com";

/// The stand-in: CONNECT through `HTTPS_PROXY`, TLS verified against the
/// device CA only, the outcome written to the marker file.
const STAND_IN_PY: &str = r#"
import os, socket, ssl, sys, urllib.parse
marker, device_ca, host = sys.argv[1], sys.argv[2], sys.argv[3]
try:
    proxy = urllib.parse.urlsplit(os.environ["HTTPS_PROXY"])
    sock = socket.create_connection((proxy.hostname, proxy.port), timeout=10)
    sock.sendall(("CONNECT %s:443 HTTP/1.1\r\nHost: %s:443\r\n\r\n" % (host, host)).encode())
    answer = b""
    while b"\r\n\r\n" not in answer:
        chunk = sock.recv(4096)
        if not chunk:
            break
        answer += chunk
    ssl.create_default_context(cafile=device_ca).wrap_socket(sock, server_hostname=host).close()
    outcome = "ok"
except Exception as error:
    outcome = type(error).__name__ + ": " + str(error)
with open(marker, "w") as f:
    f.write(outcome)
"#;

fn device_ca(root: &Path, name: &str) -> (PathBuf, ProxyCa) {
    let store: Arc<dyn CaKeyStore> =
        Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store"));
    let dir = device_ca_dir(&root.join(name));
    let (ca, _) = device_ca_state(&dir, store).load_or_generate(&[]).expect("a device CA");
    (dir, ca)
}

struct Launch {
    status: Option<i32>,
    stderr: String,
    marker: Option<String>,
    elapsed: Duration,
}

/// `raw-tls-mitm-launch` with the device CA in `dir` and its key on `fifo`,
/// running the stand-in.
async fn launch(root: &Path, label: &str, dir: &Path, fifo: &Path) -> Launch {
    let work = root.join(label);
    std::fs::create_dir_all(&work).expect("mkdir");
    let script = work.join("stand-in.py");
    std::fs::write(&script, STAND_IN_PY).expect("write the stand-in");
    let marker = work.join("marker");
    let stderr = work.join("proxy.stderr");
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", &work)
        .env("RUST_LOG", "off")
        .arg("raw-tls-mitm-launch")
        // A connect-redirect origin is required; a TEST-NET address nothing
        // dials.
        .args(["--origin", "192.0.2.1:443"])
        .arg("--out-dir")
        .arg(work.join("capture"))
        .args(["--route", &format!("{HOST}=http://127.0.0.1:9")])
        .args(["--child-env-template", "HTTPS_PROXY=http://{mitm_addr}"])
        .arg("--device-ca-dir")
        .arg(dir)
        .arg("--device-ca-key-fifo")
        .arg(fifo)
        .arg("--")
        .arg("python3")
        .arg(&script)
        .arg(&marker)
        .arg(dir.join("ca.pem"))
        .arg(HOST)
        .stdout(std::fs::File::create(work.join("proxy.stdout")).expect("stdout file"))
        .stderr(std::fs::File::create(&stderr).expect("stderr file"))
        .kill_on_drop(true);
    let started = std::time::Instant::now();
    let status = tokio::time::timeout(Duration::from_secs(60), command.status())
        .await
        .expect("the launch ends")
        .expect("run raw-tls-mitm-launch");
    Launch {
        status: status.code(),
        stderr: std::fs::read_to_string(&stderr).unwrap_or_default(),
        marker: std::fs::read_to_string(&marker).ok(),
        elapsed: started.elapsed(),
    }
}

/// The handed-over key signs the routed host with the device CA, and the
/// launch writes the device CA as the child's `ca.pem`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_handed_over_key_signs_with_the_device_ca() {
    let root = tempfile::tempdir().expect("tempdir");
    let (dir, ca) = device_ca(root.path(), "device");
    let fifo = create_key_fifo(&root.path().join("handoff"), &ca).expect("hand over the key");
    let run = launch(root.path(), "handed-over", &dir, &fifo).await;
    assert_eq!(run.status, Some(0), "{}", run.stderr);
    assert_eq!(run.marker.as_deref(), Some("ok"), "{}", run.stderr);
    let written = std::fs::read_to_string(root.path().join("handed-over/capture/ca.pem"))
        .expect("the launch's ca.pem");
    assert_eq!(
        written,
        ca.cert_pem(),
        "the listener signs with the device CA"
    );
    assert!(!fifo.exists(), "the pipe is gone once read");
    assert!(!run.stderr.contains("PRIVATE KEY"), "{}", run.stderr);
}

/// A key that never arrives, or is another CA's, refuses the launch at
/// once, before the agent starts, naming the repair.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_key_that_does_not_load_refuses_the_launch_before_the_agent_starts() {
    let root = tempfile::tempdir().expect("tempdir");
    let (dir, _) = device_ca(root.path(), "device");
    let (_, other) = device_ca(root.path(), "other");
    let not_a_fifo = root.path().join("a-plain-file");
    std::fs::write(&not_a_fifo, b"").expect("write");
    let wrong_key = create_key_fifo(&root.path().join("handoff"), &other).expect("hand over");
    for (label, fifo) in [("not-a-fifo", not_a_fifo), ("another-cas-key", wrong_key)] {
        let run = launch(root.path(), label, &dir, &fifo).await;
        assert_eq!(run.status, Some(78), "{label}: {}", run.stderr);
        assert!(run.marker.is_none(), "{label}: the agent must not start");
        assert!(
            run.elapsed < Duration::from_secs(10),
            "{label}: {:?}",
            run.elapsed
        );
        for needle in [
            "device CA cannot be used",
            "refused before the agent starts",
            "ah health fix-proxy-trust",
        ] {
            assert!(
                run.stderr.contains(needle),
                "{label}: {needle:?} in {}",
                run.stderr
            );
        }
        assert!(!run.stderr.contains(other.key_pem()), "{label}");
    }
}
