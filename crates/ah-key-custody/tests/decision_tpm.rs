// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The decision service's TPM backend against a software TPM
//! (`specs/Interactive-Login-Requests.md` APR-AREQ13, APR-AREQ14).
//!
//! Like `ah-vault`'s `tpwi_m23_tpm_pcr_binding`, this file starts its own
//! `swtpm` and refuses, naming what is missing, rather than skipping: the
//! repository dev shell provides `swtpm` and `tpm2-tss`.
//!
//! Run (needs the `tpm` feature):
//! `cargo nextest run -p ah-key-custody --features tpm --test decision_tpm`

#![cfg(tpm_backend)]

use std::net::{SocketAddr, TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use ah_key_custody::decision::{DecisionService, DecisionTpm, PersonCheck, StoredDecisionKey};
use ah_key_custody::linux::tpm_decision::TpmDecisionKeys;
use ah_key_custody::{Refusal, RefusalCode, Request, Response};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, VerifyingKey};
use sha2::{Digest as _, Sha256};

fn refuse(what: &str) -> ! {
    panic!(
        "refusing a vacuous pass of the TPM decision-key test: {what}. Run it inside the \
         repository dev shell (`nix develop`), which provides swtpm and tpm2-tss."
    )
}

/// A `swtpm` of this test's own, reached through `TPM2TOOLS_TCTI`.
struct SoftwareTpm {
    child: Child,
    _state: tempfile::TempDir,
}

impl Drop for SoftwareTpm {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port_pair() -> u16 {
    for _ in 0..64 {
        let Ok(first) = TcpListener::bind("127.0.0.1:0") else {
            refuse("cannot bind a loopback port");
        };
        let Ok(port) = first.local_addr().map(|addr| addr.port()) else {
            refuse("cannot read the bound port");
        };
        if port != u16::MAX && TcpListener::bind(("127.0.0.1", port + 1)).is_ok() {
            return port;
        }
    }
    refuse("no free pair of loopback ports in 64 tries")
}

impl SoftwareTpm {
    fn start() -> Self {
        let state = tempfile::tempdir().unwrap_or_else(|e| refuse(&format!("tempdir: {e}")));
        let port = free_port_pair();
        let child = Command::new("swtpm")
            .args(["socket", "--tpm2", "--server"])
            .arg(format!("type=tcp,port={port}"))
            .arg("--ctrl")
            .arg(format!("type=tcp,port={}", port + 1))
            .args(["--flags", "not-need-init,startup-clear", "--tpmstate"])
            .arg(format!("dir={}", state.path().display()))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap_or_else(|e| refuse(&format!("cannot spawn `swtpm socket` ({e})")));
        let tpm = Self {
            child,
            _state: state,
        };
        for p in [port, port + 1] {
            let addr: SocketAddr = format!("127.0.0.1:{p}").parse().expect("address");
            let deadline = Instant::now() + Duration::from_secs(60);
            while TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err() {
                if Instant::now() >= deadline {
                    refuse(&format!("swtpm did not listen on 127.0.0.1:{p} within 60s"));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        // nextest runs each test in its own process, so this variable is this
        // test's alone.
        std::env::set_var(
            "TPM2TOOLS_TCTI",
            format!("swtpm:host=localhost,port={port}"),
        );
        tpm
    }
}

/// A decision key the TPM creates signs verifiably with its auth value, and
/// signs nothing with another. Each key is its own.
///
/// @tag ah-key-custody approvals tpm
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn a_tpm_decision_key_signs_only_with_its_auth_value() {
    let _tpm = SoftwareTpm::start();
    let keys = TpmDecisionKeys::open().unwrap_or_else(|r| refuse(&format!("open: {r}")));
    let key = keys.create().expect("create");
    let other = keys.create().expect("create another");
    assert_eq!(key.public_key().len(), 65);
    assert_ne!(key.public_key(), other.public_key(), "each key is its own");

    let message = b"ah-approval-decision-v1\nreq-7\nchallenge\ndigest";
    let digest: [u8; 32] = Sha256::digest(message).into();
    let signature = keys.sign(&key, &digest).expect("sign");
    let verifying = VerifyingKey::from_sec1_bytes(key.public_key()).expect("public key");
    let signature = Signature::from_slice(&signature).expect("r || s");
    verifying.verify(message, &signature).expect("verifies over the message");

    let mut wrong_auth = key.auth().to_vec();
    wrong_auth[0] ^= 1;
    let tampered = StoredDecisionKey::new(
        key.public_key().to_vec(),
        key.tpm_public().to_vec(),
        key.tpm_private().to_vec(),
        wrong_auth,
    );
    let refused = keys.sign(&tampered, &digest).expect_err("a wrong auth value signs nothing");
    assert_eq!(refused.code, RefusalCode::NoTpm, "{refused}");
}

struct Confirms;

impl PersonCheck for Confirms {
    fn confirm(&self, _pid: i32, _prompt: &str) -> Result<(), Refusal> {
        Ok(())
    }
}

/// Through the decision service, a key created in the TPM signs a decision
/// message that its public half verifies.
///
/// @tag ah-key-custody approvals tpm
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn the_service_signs_with_a_tpm_held_key() {
    let _tpm = SoftwareTpm::start();
    let dir = tempfile::tempdir().expect("tempdir");
    let keys = TpmDecisionKeys::open().unwrap_or_else(|r| refuse(&format!("open: {r}")));
    let service = DecisionService::new(
        &dir.path().join("decision-keys"),
        Box::new(keys),
        Box::new(Confirms),
    )
    .expect("service");
    let Response::DecisionKey(public_key) = service.handle(
        1,
        &Request::DecisionCreate {
            name: "codetracer".to_string(),
        },
    ) else {
        panic!("no key");
    };
    let message = b"ah-approval-decision-v1\nreq-9\nchallenge\ndigest".to_vec();
    let answer = service.handle(
        1,
        &Request::DecisionSign {
            name: "codetracer".to_string(),
            message: message.clone(),
            prompt: "Approve approval request req-9".to_string(),
        },
    );
    let Response::Signature(bytes) = answer else {
        panic!("expected a signature, got {answer:?}");
    };
    let verifying = VerifyingKey::from_sec1_bytes(&public_key).expect("public key");
    verifying
        .verify(&message, &Signature::from_slice(&bytes).expect("r || s"))
        .expect("verifies");
}
