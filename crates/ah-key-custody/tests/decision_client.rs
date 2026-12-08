// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The client side of the broker's decision service
//! (`ah_key_custody::linux::decision_client`; APR-AREQ14), the way
//! `ah approvals` reaches the decision keys on Linux.
//!
//! The broker here is a stand-in on a Unix socket that greets, records each
//! request line and answers as told: what is tested is the client's wire and
//! how it reads each answer, especially each refusal into a reason that names
//! what is missing. The real broker's routing is tested in `decision_broker`.
//!
//! Run: `cargo nextest run -p ah-key-custody --test decision_client`

#![cfg(target_os = "linux")]

use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_key_custody::linux::decision_client::{DecisionClient, DecisionError};
use ah_key_custody::protocol::GREETING;
use ah_key_custody::{Refusal, RefusalCode, Request, Response};

/// A stand-in broker answering each connection's one request with the next
/// of `answers`, and recording the requests.
struct StandIn {
    socket: PathBuf,
    requests: Arc<Mutex<Vec<String>>>,
    _dir: tempfile::TempDir,
}

impl StandIn {
    fn start(answers: Vec<Response>) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let socket = dir.path().join("custody.sock");
        let listener = UnixListener::bind(&socket).expect("bind");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requests);
        std::thread::spawn(move || {
            for answer in answers {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                writeln!(stream, "{GREETING}").expect("greet");
                let mut line = String::new();
                BufReader::new(stream.try_clone().expect("clone"))
                    .read_line(&mut line)
                    .expect("read the request");
                seen.lock().unwrap().push(line.trim_end().to_string());
                writeln!(stream, "{}", answer.encode()).expect("answer");
            }
        });
        Self {
            socket,
            requests,
            _dir: dir,
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|line| Request::parse(line).expect("a request line"))
            .collect()
    }
}

/// Create, sign and delete send their requests and read the broker's
/// answers: the public half, the signature, done.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn the_client_sends_each_request_and_reads_its_answer() {
    let broker = StandIn::start(vec![
        Response::DecisionKey(vec![4; 65]),
        Response::Signature(vec![9; 64]),
        Response::Done,
    ]);
    let client = DecisionClient::new(&broker.socket);
    assert_eq!(client.create("codetracer").expect("create"), vec![4; 65]);
    assert_eq!(
        client.sign("codetracer", b"message", "Approve it").expect("sign"),
        vec![9; 64]
    );
    client.delete("codetracer").expect("delete");
    assert_eq!(
        broker.requests(),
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
}

/// Each refusal reads as a reason that names what is missing (APR-AREQ12:
/// `no TPM`, `no polkit agent`), and a broker that is not there names the
/// socket and the NixOS option that brings it up (APR-AREQ15).
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[test]
fn refusals_and_a_missing_broker_name_what_is_missing() {
    let cases = [
        (RefusalCode::NoTpm, "no TPM"),
        (RefusalCode::NoPolkitAgent, "no polkit agent"),
        (RefusalCode::NotConfirmed, "not confirmed"),
        (RefusalCode::NoDecisionKey, "no decision key"),
        (RefusalCode::NotPinned, "not an Agent Harbor build"),
    ];
    for (code, words) in cases {
        let broker = StandIn::start(vec![Response::Refused(Refusal::new(code, "detail"))]);
        let error = DecisionClient::new(&broker.socket)
            .sign("codetracer", b"m", "p")
            .expect_err("refused");
        assert!(matches!(error, DecisionError::Refused(_)), "{error:?}");
        let text = error.to_string();
        assert!(text.contains(words), "{code:?} reads {text:?}");
    }

    let gone = tempfile::tempdir().expect("tempdir");
    let socket = gone.path().join("custody.sock");
    let error = DecisionClient::new(&socket).create("codetracer").expect_err("no broker");
    assert!(matches!(error, DecisionError::NoBroker { .. }), "{error:?}");
    let text = error.to_string();
    assert!(
        text.contains(&socket.display().to_string()) && text.contains("approvalDecisions"),
        "{text}"
    );
}
