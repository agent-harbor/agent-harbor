// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah approvals`: enrolling, revoking and deciding as an approval front-end
//! (`specs/Interactive-Login-Requests.md` APR-AREQ12; `specs/CLI/approvals.md`).
//!
//! The platform key store and the server are fakes here: the key store holds
//! software P-256 keys and counts the confirmations it was asked for, and the
//! server checks every signature with the server's own verifier
//! (`ah_rest_server::handlers::approval_front_ends`). The server side is
//! covered end to end by `ah-rest-server`'s `approval_front_end_decision`.
//!
//! Run: `cargo nextest run -p ah-cli --test approvals_front_ends`

use std::collections::HashMap;
use std::sync::Mutex;

use ah_cli::approvals_cmd::{self, DecisionKeys, DecisionProof, FrontEndApi, RequestView};
use ah_rest_api_contract::{
    ApprovalDecisionRequest, ApprovalFrontEnd, ApprovalFrontEndList, ApprovalVerdict,
    DecisionChallenge, EnrolApprovalFrontEnd,
};
use ah_rest_server::handlers::approval_front_ends::{
    decision_digest, signature_verifies, signed_message,
};
use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature, SigningKey};

/// A software key store: one key per front-end name, and every confirmation
/// prompt it was asked to show.
#[derive(Default)]
struct SoftwareKeys {
    keys: Mutex<HashMap<String, SigningKey>>,
    prompts: Mutex<Vec<String>>,
    next_seed: Mutex<u8>,
}

impl SoftwareKeys {
    fn holds(&self, name: &str) -> bool {
        self.keys.lock().unwrap().contains_key(name)
    }

    fn prompts(&self) -> Vec<String> {
        self.prompts.lock().unwrap().clone()
    }
}

impl DecisionKeys for SoftwareKeys {
    fn create(&self, name: &str) -> Result<String> {
        let mut keys = self.keys.lock().unwrap();
        if keys.contains_key(name) {
            bail!("a decision key for {name} already exists");
        }
        let mut seed = self.next_seed.lock().unwrap();
        *seed += 1;
        let key = SigningKey::from_slice(&[*seed; 32]).expect("key");
        let public = URL_SAFE_NO_PAD.encode(key.verifying_key().to_encoded_point(false).as_bytes());
        keys.insert(name.to_string(), key);
        Ok(public)
    }

    fn sign(&self, name: &str, message: &[u8], prompt: &str) -> Result<String> {
        self.prompts.lock().unwrap().push(prompt.to_string());
        let keys = self.keys.lock().unwrap();
        let key = keys.get(name).ok_or_else(|| anyhow!("no decision key for {name}"))?;
        let signature: Signature = key.sign(message);
        Ok(URL_SAFE_NO_PAD.encode(signature.to_der().as_bytes()))
    }

    fn remove(&self, name: &str) -> Result<()> {
        self.keys.lock().unwrap().remove(name);
        Ok(())
    }
}

/// A server holding the enrolled public keys and issuing challenges; it
/// verifies a decision's signature as the decision route does. `tamper`
/// makes its challenges sign another request's bytes.
#[derive(Default)]
struct FakeServer {
    enrolled: Mutex<HashMap<String, String>>,
    revoked: Mutex<Vec<String>>,
    challenges: Mutex<u32>,
    decided: Mutex<Vec<(String, ApprovalDecisionRequest, String)>>,
    refuse_enrol: bool,
    refuse_revoke: bool,
    tamper: Option<&'static str>,
}

#[async_trait(?Send)]
impl FrontEndApi for FakeServer {
    async fn enrol(&self, body: &EnrolApprovalFrontEnd) -> Result<ApprovalFrontEnd> {
        if self.refuse_enrol {
            bail!("403: no person credential (APR-AREQ6)");
        }
        let mut enrolled = self.enrolled.lock().unwrap();
        if enrolled.contains_key(&body.name) {
            bail!("409: the name {} is taken", body.name);
        }
        enrolled.insert(body.name.clone(), body.public_key.clone());
        Ok(ApprovalFrontEnd {
            name: body.name.clone(),
            enrolled_by: "person-1".to_string(),
            enrolled_at: "2026-12-06T00:00:00Z".to_string(),
            last_used_at: None,
            revoked_at: None,
        })
    }

    async fn list(&self) -> Result<ApprovalFrontEndList> {
        let revoked = self.revoked.lock().unwrap();
        let mut front_ends: Vec<ApprovalFrontEnd> = self
            .enrolled
            .lock()
            .unwrap()
            .keys()
            .map(|name| ApprovalFrontEnd {
                name: name.clone(),
                enrolled_by: "person-1".to_string(),
                enrolled_at: "2026-12-06T00:00:00Z".to_string(),
                last_used_at: None,
                revoked_at: revoked.contains(name).then(|| "2026-12-06T01:00:00Z".to_string()),
            })
            .collect();
        front_ends.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(ApprovalFrontEndList { front_ends })
    }

    async fn revoke(&self, name: &str) -> Result<()> {
        if self.refuse_revoke {
            bail!("403: no person credential (APR-AREQ6)");
        }
        self.revoked.lock().unwrap().push(name.to_string());
        Ok(())
    }

    async fn request_summary(&self, request_id: &str) -> Result<RequestView> {
        Ok(RequestView {
            step: format!("send the reply in {request_id}"),
            category: "email".to_string(),
            session_id: Some("s-41".to_string()),
        })
    }

    async fn challenge(
        &self,
        request_id: &str,
        decision: &ApprovalDecisionRequest,
    ) -> Result<DecisionChallenge> {
        let mut issued = self.challenges.lock().unwrap();
        *issued += 1;
        let challenge = format!("challenge-{issued}");
        let bound_to = self.tamper.unwrap_or(request_id);
        Ok(DecisionChallenge {
            signed_message: URL_SAFE_NO_PAD.encode(signed_message(
                bound_to,
                &challenge,
                &decision_digest(decision),
            )),
            challenge,
            expires_at: "2026-12-06T00:05:00Z".to_string(),
        })
    }

    async fn decide(
        &self,
        request_id: &str,
        decision: &ApprovalDecisionRequest,
        proof: &DecisionProof,
    ) -> Result<serde_json::Value> {
        let enrolled = self.enrolled.lock().unwrap();
        let public = enrolled.get(&proof.front_end).ok_or_else(|| anyhow!("403: not enrolled"))?;
        let message = signed_message(request_id, &proof.challenge, &decision_digest(decision));
        if !signature_verifies(public, &message, &proof.signature) {
            bail!("403: the signature does not verify");
        }
        self.decided.lock().unwrap().push((
            request_id.to_string(),
            decision.clone(),
            proof.front_end.clone(),
        ));
        Ok(serde_json::json!({ "id": request_id, "status": "Completed" }))
    }
}

fn approve() -> ApprovalDecisionRequest {
    ApprovalDecisionRequest {
        decision: ApprovalVerdict::Approve,
        edited_text: None,
        reason: Some("looks right".to_string()),
    }
}

/// Enrolling creates the front-end's decision key in the platform store and
/// sends only its public half. A server refusal removes the key it created. A
/// name this machine already holds a key for is not enrolled again, and that
/// key is kept.
///
/// @tag ah-cli approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[tokio::test]
async fn enrolling_creates_the_key_and_a_refusal_removes_it() {
    let keys = SoftwareKeys::default();
    let server = FakeServer::default();
    let enrolled = approvals_cmd::enrol(&keys, &server, "codetracer").await.expect("enrol");
    assert_eq!(enrolled.name, "codetracer");
    assert!(keys.holds("codetracer"));
    assert!(
        server.enrolled.lock().unwrap().contains_key("codetracer"),
        "the server holds its public half"
    );
    assert!(keys.prompts().is_empty(), "creating the key signs nothing");

    let again = approvals_cmd::enrol(&keys, &server, "codetracer").await;
    assert!(
        again.is_err(),
        "a name this machine holds a key for is not enrolled again"
    );
    assert!(keys.holds("codetracer"), "the existing key is kept");

    let refusing = FakeServer {
        refuse_enrol: true,
        ..FakeServer::default()
    };
    let refused = approvals_cmd::enrol(&keys, &refusing, "editor").await;
    let message = format!("{:#}", refused.expect_err("refused"));
    assert!(
        message.contains("APR-AREQ6"),
        "the server's reason is shown: {message}"
    );
    assert!(
        !keys.holds("editor"),
        "a refused enrolment leaves no key behind"
    );
}

/// Deciding asks for a challenge for this decision, checks that the bytes the
/// server gave bind this request and this decision, has the platform sign them
/// after a confirmation that names the request and the verdict, and sends the
/// decision with the front-end's name, the challenge and the signature. Bytes
/// bound to another request are refused before the person is asked anything.
///
/// @tag ah-cli approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[tokio::test]
async fn deciding_signs_only_bytes_bound_to_this_request_and_decision() {
    let keys = SoftwareKeys::default();
    let server = FakeServer::default();
    approvals_cmd::enrol(&keys, &server, "codetracer").await.expect("enrol");

    approvals_cmd::decide(&keys, &server, "codetracer", "req-7", &approve())
        .await
        .expect("decide");
    let decided = server.decided.lock().unwrap().clone();
    assert_eq!(decided.len(), 1);
    assert_eq!(decided[0].0, "req-7");
    assert_eq!(decided[0].1, approve());
    assert_eq!(decided[0].2, "codetracer");
    let prompts = keys.prompts();
    assert_eq!(prompts.len(), 1, "one confirmation per decision");
    assert!(
        prompts[0].contains("Approve")
            && prompts[0].contains("req-7")
            && prompts[0].contains("send the reply in req-7")
            && prompts[0].contains("session s-41")
            && prompts[0].contains("front-end codetracer"),
        "the confirmation names the verdict, the request, its session and the front-end \
         (Note 1219: a spoofed prompt at least reads differently): {}",
        prompts[0]
    );

    let tampering = FakeServer {
        tamper: Some("req-other"),
        ..FakeServer::default()
    };
    let tampering_keys = SoftwareKeys::default();
    approvals_cmd::enrol(&tampering_keys, &tampering, "codetracer")
        .await
        .expect("enrol");
    let refused = approvals_cmd::decide(
        &tampering_keys,
        &tampering,
        "codetracer",
        "req-7",
        &approve(),
    )
    .await;
    let message = format!("{:#}", refused.expect_err("refused"));
    assert!(message.contains("another request"), "{message}");
    assert!(
        tampering_keys.prompts().is_empty(),
        "the person is not asked to sign it"
    );
    assert!(tampering.decided.lock().unwrap().is_empty());

    let unknown = approvals_cmd::decide(&keys, &server, "nobody", "req-7", &approve()).await;
    assert!(
        unknown.is_err(),
        "a front-end with no key on this machine decides nothing"
    );
}

/// Revoking revokes the front-end on the server, then removes its key from
/// this machine; a refused revocation keeps the key. A revoked front-end is
/// listed as revoked.
///
/// @tag ah-cli approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[tokio::test]
async fn revoking_removes_the_key_only_after_the_server_revoked() {
    let keys = SoftwareKeys::default();
    let refusing = FakeServer {
        refuse_revoke: true,
        ..FakeServer::default()
    };
    approvals_cmd::enrol(&keys, &refusing, "codetracer").await.expect("enrol");
    assert!(approvals_cmd::revoke(&keys, &refusing, "codetracer").await.is_err());
    assert!(
        keys.holds("codetracer"),
        "a refused revocation keeps the key"
    );

    let server = FakeServer::default();
    let keys = SoftwareKeys::default();
    approvals_cmd::enrol(&keys, &server, "codetracer").await.expect("enrol");
    approvals_cmd::revoke(&keys, &server, "codetracer").await.expect("revoke");
    assert!(
        !keys.holds("codetracer"),
        "the revoked front-end's key is removed"
    );
    let lines = approvals_cmd::render_front_ends(&server.list().await.expect("list"));
    assert!(
        lines.iter().any(|line| line.contains("codetracer") && line.contains("revoked")),
        "{lines:?}"
    );
}

/// Where this host holds no decision key store (Windows in this build; Linux
/// without the key-custody broker running, as here), asking for
/// it is refused with a reason that names what is missing (APR-AREQ12:
/// Secure Enclave, Windows Hello, the Linux decision helper), never with a
/// key held in software.
///
/// @tag ah-cli approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[cfg(not(target_os = "macos"))]
#[test]
fn no_platform_key_store_is_available_yet() {
    let refused = approvals_cmd::platform_decision_keys();
    let message = format!("{:#}", refused.err().expect("refused"));
    let names_store = message.contains("Secure Enclave")
        || message.contains("Windows Hello")
        || message.contains("decision helper");
    assert!(names_store, "{message}");
}

/// On Linux the decision keys are the key-custody broker's (APR-AREQ14): the
/// adapter sends the broker its requests and hands back the public half and
/// the signature base64url, as the server takes them. Without a broker the
/// refusal names the decision helper and the NixOS option that brings it up
/// (APR-AREQ15).
///
/// @tag ah-cli approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[cfg(target_os = "linux")]
#[test]
fn on_linux_the_decision_keys_are_the_brokers() {
    use ah_key_custody::protocol::GREETING;
    use ah_key_custody::{Request, Response};
    use std::io::{BufRead as _, BufReader, Write as _};

    let dir = tempfile::tempdir().expect("tempdir");
    let socket = dir.path().join("custody.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).expect("bind");
    let answers = vec![
        Response::DecisionKey(vec![4; 65]),
        Response::Signature(vec![9; 64]),
        Response::Done,
    ];
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let recorded = std::sync::Arc::clone(&seen);
    let broker = std::thread::spawn(move || {
        for answer in answers {
            let (mut stream, _) = listener.accept().expect("accept");
            writeln!(stream, "{GREETING}").expect("greet");
            let mut line = String::new();
            BufReader::new(stream.try_clone().expect("clone"))
                .read_line(&mut line)
                .expect("request");
            recorded
                .lock()
                .unwrap()
                .push(Request::parse(line.trim_end()).expect("a request"));
            writeln!(stream, "{}", answer.encode()).expect("answer");
        }
    });

    let keys = approvals_cmd::broker_decision_keys(&socket);
    assert_eq!(
        keys.create("codetracer").expect("create"),
        URL_SAFE_NO_PAD.encode([4u8; 65])
    );
    assert_eq!(
        keys.sign("codetracer", b"message", "Approve it").expect("sign"),
        URL_SAFE_NO_PAD.encode([9u8; 64])
    );
    keys.remove("codetracer").expect("remove");
    broker.join().expect("broker");
    assert_eq!(
        seen.lock().unwrap().clone(),
        vec![
            Request::DecisionCreate {
                name: "codetracer".to_string()
            },
            Request::DecisionSign {
                name: "codetracer".to_string(),
                message: b"message".to_vec(),
                prompt: "Approve it".to_string(),
            },
            Request::DecisionDelete {
                name: "codetracer".to_string()
            },
        ]
    );

    let missing = dir.path().join("no-broker.sock");
    let refused = approvals_cmd::platform_decision_keys_at(&missing);
    let message = format!("{:#}", refused.err().expect("no broker"));
    assert!(
        message.contains("decision helper") && message.contains("approvalDecisions"),
        "{message}"
    );
}
