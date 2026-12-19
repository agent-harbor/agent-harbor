// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The decision service of the key-custody broker: the Linux decision helper
//! of `specs/Interactive-Login-Requests.md` APR-AREQ12 and APR-AREQ14.
//!
//! The TPM and polkit are fakes here. The fake TPM holds software P-256 keys
//! and signs only with the auth value it created a key with; the fake polkit
//! records every confirmation it was asked for and answers as told. The real
//! TPM backend is tested against a software TPM in `decision_tpm.rs`.
//!
//! Run: `cargo nextest run -p ah-key-custody --test decision_keys`

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ah_key_custody::decision::{
    DECIDE_ACTION_ID, DecisionService, DecisionTpm, PersonCheck, StoredDecisionKey,
};
use ah_key_custody::{Refusal, RefusalCode, Request, Response};
use p256::ecdsa::signature::Verifier as _;
use p256::ecdsa::{Signature, SigningKey, VerifyingKey};
use sha2::{Digest as _, Sha256};

/// A fake key: its signing key and the auth value it was created with.
type KeyAndAuth = (SigningKey, Vec<u8>);

/// A software TPM: each key's "private blob" names its signing key, and it
/// signs only with the auth value the key was created with.
#[derive(Default)]
struct FakeTpm {
    keys: Mutex<HashMap<Vec<u8>, KeyAndAuth>>,
    signed: Mutex<u32>,
    next: Mutex<u8>,
}

impl DecisionTpm for FakeTpm {
    fn create(&self) -> Result<StoredDecisionKey, Refusal> {
        let mut next = self.next.lock().unwrap();
        *next += 1;
        let key = SigningKey::from_slice(&[*next; 32]).expect("key");
        let blob = format!("blob-{next}").into_bytes();
        let auth = vec![0xA0 ^ *next; 32];
        let public_key = key.verifying_key().to_encoded_point(false).as_bytes().to_vec();
        self.keys.lock().unwrap().insert(blob.clone(), (key, auth.clone()));
        Ok(StoredDecisionKey::new(
            public_key,
            b"tpm-public".to_vec(),
            blob,
            auth,
        ))
    }

    fn sign(&self, key: &StoredDecisionKey, digest: &[u8; 32]) -> Result<[u8; 64], Refusal> {
        let keys = self.keys.lock().unwrap();
        let (signing, auth) = keys
            .get(key.tpm_private())
            .ok_or_else(|| Refusal::new(RefusalCode::NoTpm, "the TPM cannot load the key"))?;
        if auth.as_slice() != key.auth() {
            return Err(Refusal::new(
                RefusalCode::NoTpm,
                "the key's auth value is wrong",
            ));
        }
        *self.signed.lock().unwrap() += 1;
        use p256::ecdsa::signature::hazmat::PrehashSigner as _;
        let signature: Signature = signing.sign_prehash(digest).expect("sign");
        Ok(signature.to_bytes().into())
    }
}

/// A polkit that answers as told and records who it was asked about.
struct FakePerson {
    confirms: bool,
    asked: Mutex<Vec<(i32, String)>>,
}

impl FakePerson {
    fn answering(confirms: bool) -> Self {
        Self {
            confirms,
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl PersonCheck for FakePerson {
    fn confirm(&self, pid: i32, prompt: &str) -> Result<(), Refusal> {
        self.asked.lock().unwrap().push((pid, prompt.to_string()));
        if self.confirms {
            Ok(())
        } else {
            Err(Refusal::new(
                RefusalCode::NotConfirmed,
                format!("polkit did not authenticate the person for {DECIDE_ACTION_ID}"),
            ))
        }
    }
}

/// The fakes, shared between a fixture and the service it hands them to.
struct SharedPerson(Arc<FakePerson>);
struct SharedTpm(Arc<FakeTpm>);

impl PersonCheck for SharedPerson {
    fn confirm(&self, pid: i32, prompt: &str) -> Result<(), Refusal> {
        self.0.confirm(pid, prompt)
    }
}

impl DecisionTpm for SharedTpm {
    fn create(&self) -> Result<StoredDecisionKey, Refusal> {
        self.0.create()
    }
    fn sign(&self, key: &StoredDecisionKey, digest: &[u8; 32]) -> Result<[u8; 64], Refusal> {
        self.0.sign(key, digest)
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    keys_dir: std::path::PathBuf,
    tpm: Arc<FakeTpm>,
    person: Arc<FakePerson>,
    service: DecisionService,
}

fn fixture(confirms: bool) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let keys_dir = dir.path().join("decision-keys");
    let tpm = Arc::new(FakeTpm::default());
    let person = Arc::new(FakePerson::answering(confirms));
    let service = DecisionService::new(
        &keys_dir,
        Box::new(SharedTpm(Arc::clone(&tpm))),
        Box::new(SharedPerson(Arc::clone(&person))),
    )
    .expect("service");
    Fixture {
        _dir: dir,
        keys_dir,
        tpm,
        person,
        service,
    }
}

fn create(fixture: &Fixture, name: &str) -> Response {
    fixture.service.handle(
        4242,
        &Request::DecisionCreate {
            name: name.to_string(),
        },
    )
}

fn sign(fixture: &Fixture, name: &str, message: &[u8]) -> Response {
    fixture.service.handle(
        4242,
        &Request::DecisionSign {
            name: name.to_string(),
            message: message.to_vec(),
            prompt: "Approve approval request req-7: send the reply".to_string(),
        },
    )
}

fn refused(response: &Response) -> RefusalCode {
    match response {
        Response::Refused(refusal) => refusal.code,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A decision key is created once per name. Only its public half leaves the
/// service: no answer carries the TPM blob or the auth value. The key file is
/// readable by the broker's uid alone.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn a_decision_key_is_created_once_and_only_its_public_half_leaves() {
    let fixture = fixture(true);
    let created = create(&fixture, "codetracer");
    let Response::DecisionKey(public_key) = &created else {
        panic!("expected a decision key, got {created:?}");
    };
    assert_eq!(public_key.len(), 65, "an uncompressed SEC1 P-256 point");
    assert_eq!(public_key[0], 0x04);
    VerifyingKey::from_sec1_bytes(public_key).expect("a P-256 public key");

    let line = created.encode();
    for secret in [b"blob-1".to_vec(), vec![0xA1; 32]] {
        assert!(
            !line.contains(&hex::encode(&secret)),
            "the answer carries the TPM blob or the auth value: {line}"
        );
    }
    assert!(
        fixture.person.asked.lock().unwrap().is_empty(),
        "creating a key asks no confirmation of its own"
    );

    let file = fixture.keys_dir.join("codetracer.key");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&file).expect("key file").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "the key file is the broker's alone");
        let dir_mode =
            std::fs::metadata(&fixture.keys_dir).expect("dir").permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
    }
    ah_key_custody::owner_only::open(&file).expect("the key file is owner-only");
    ah_key_custody::owner_only::check_dir(&fixture.keys_dir).expect("so is its directory");

    assert_eq!(
        refused(&create(&fixture, "codetracer")),
        RefusalCode::DecisionKeyExists,
        "a name is created once"
    );
}

/// Signing asks polkit to authenticate the requesting process every time, and
/// signs nothing without it. A confirmed signature is ECDSA P-256 with SHA-256
/// over the message, verifiable with the key's public half.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn signing_needs_the_persons_confirmation_every_time() {
    let refusing = fixture(false);
    create(&refusing, "codetracer");
    let message = b"ah-approval-decision-v1\nreq-7\nchallenge\ndigest";
    assert_eq!(
        refused(&sign(&refusing, "codetracer", message)),
        RefusalCode::NotConfirmed
    );
    assert_eq!(
        *refusing.tpm.signed.lock().unwrap(),
        0,
        "nothing was signed"
    );

    let fixture = fixture(true);
    let Response::DecisionKey(public_key) = create(&fixture, "codetracer") else {
        panic!("no key");
    };
    let verifying = VerifyingKey::from_sec1_bytes(&public_key).expect("key");
    for round in 1..=2 {
        let answer = sign(&fixture, "codetracer", message);
        let Response::Signature(bytes) = &answer else {
            panic!("expected a signature, got {answer:?}");
        };
        let signature = Signature::from_slice(bytes).expect("r || s");
        verifying.verify(message, &signature).expect("verifies over the message");
        let asked = fixture.person.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), round, "one confirmation per signature");
        assert_eq!(
            asked[round - 1].0,
            4242,
            "polkit is asked about the requesting process"
        );
        assert!(asked[round - 1].1.contains("req-7"), "{asked:?}");
    }
    let digest: [u8; 32] = Sha256::digest(message).into();
    assert_ne!(digest, [0; 32]);
}

/// A name with no key is refused before the person is asked anything. A
/// deleted key signs nothing, and deleting is idempotent. A name that is not
/// 1..=64 ASCII letters, digits, `-`, `_` or `.` (or is `.` or `..`) is
/// refused and touches no file.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn unknown_deleted_and_malformed_names_sign_nothing() {
    let fixture = fixture(true);
    let message = b"message";
    assert_eq!(
        refused(&sign(&fixture, "nobody", message)),
        RefusalCode::NoDecisionKey
    );
    assert!(
        fixture.person.asked.lock().unwrap().is_empty(),
        "no confirmation for no key"
    );

    create(&fixture, "codetracer");
    let delete = Request::DecisionDelete {
        name: "codetracer".to_string(),
    };
    assert_eq!(fixture.service.handle(4242, &delete), Response::Done);
    assert_eq!(
        refused(&sign(&fixture, "codetracer", message)),
        RefusalCode::NoDecisionKey
    );
    assert_eq!(
        fixture.service.handle(4242, &delete),
        Response::Done,
        "idempotent"
    );

    let long = "x".repeat(65);
    for bad in ["", "..", ".", "../escape", "a/b", "naïve", long.as_str()] {
        assert_eq!(
            refused(&create(&fixture, bad)),
            RefusalCode::Malformed,
            "{bad:?}"
        );
        assert_eq!(
            refused(&sign(&fixture, bad, message)),
            RefusalCode::Malformed,
            "{bad:?}"
        );
    }
    let parent = fixture.keys_dir.parent().expect("parent");
    let stray: Vec<_> = std::fs::read_dir(parent)
        .expect("read parent")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name())
        .filter(|name| name != "decision-keys")
        .collect();
    assert!(
        stray.is_empty(),
        "no file outside the keys directory: {stray:?}"
    );
}

/// Make `path` readable by everyone: `chmod` on Unix, `icacls` on Windows.
fn broaden(path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if path.is_dir() { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).expect("chmod");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("icacls")
            .arg(path)
            .args(["/grant", "*S-1-1-0:(R)"])
            .status()
            .expect("icacls");
        assert!(status.success(), "icacls: {status}");
    }
}

/// A key file someone made looser is refused and not read: nothing is
/// signed and polkit is not asked. It can still be deleted. A key directory
/// made looser is refused when the service starts, not tightened again.
///
/// @tag ah-key-custody approvals security
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn a_looser_key_file_or_directory_is_refused() {
    let fixture = fixture(true);
    create(&fixture, "codetracer");
    // The vacuity guard: the same key signs while it is owner-only.
    assert!(
        matches!(sign(&fixture, "codetracer", b"m"), Response::Signature(_)),
        "an owner-only key signs"
    );
    let asked = fixture.person.asked.lock().unwrap().len();
    let signed = *fixture.tpm.signed.lock().unwrap();

    broaden(&fixture.keys_dir.join("codetracer.key"));
    let answer = sign(&fixture, "codetracer", b"m");
    assert_eq!(refused(&answer), RefusalCode::InspectionFailed);
    let Response::Refused(refusal) = &answer else {
        unreachable!()
    };
    assert!(refusal.detail.contains("owner-only"), "{}", refusal.detail);
    assert_eq!(
        fixture.person.asked.lock().unwrap().len(),
        asked,
        "polkit not asked"
    );
    assert_eq!(
        *fixture.tpm.signed.lock().unwrap(),
        signed,
        "nothing signed"
    );

    let delete = Request::DecisionDelete {
        name: "codetracer".to_string(),
    };
    assert_eq!(fixture.service.handle(4242, &delete), Response::Done);

    broaden(&fixture.keys_dir);
    let again = DecisionService::new(
        &fixture.keys_dir,
        Box::new(FakeTpm::default()),
        Box::new(FakePerson::answering(true)),
    );
    let Err(error) = again else {
        panic!("a looser key directory was accepted");
    };
    assert!(ah_key_custody::owner_only::is_looser(&error), "{error}");
}

/// The decision requests and answers survive the wire, and a request carries
/// no more than the protocol's limits.
///
/// @tag ah-key-custody approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq14-the-linux-decision-helper-lives-inside-ah-key-custodys-broker-statusapproved
#[test]
fn decision_requests_and_answers_round_trip_the_wire() {
    for request in [
        Request::DecisionCreate {
            name: "codetracer".to_string(),
        },
        Request::DecisionSign {
            name: "codetracer".to_string(),
            message: b"ah-approval-decision-v1\nreq\nchallenge\ndigest".to_vec(),
            prompt: "Approve approval request req: send it".to_string(),
        },
        Request::DecisionDelete {
            name: "codetracer".to_string(),
        },
    ] {
        assert_eq!(Request::parse(&request.encode()), Ok(request.clone()));
    }
    for response in [
        Response::DecisionKey(vec![4; 65]),
        Response::Signature(vec![7; 64]),
        Response::Done,
    ] {
        assert_eq!(Response::parse(&response.encode()), Ok(response.clone()));
    }
    for code in [
        RefusalCode::NoDecisionKey,
        RefusalCode::DecisionKeyExists,
        RefusalCode::NotConfirmed,
        RefusalCode::NoTpm,
        RefusalCode::NoPolkitAgent,
    ] {
        let refused = Response::Refused(Refusal::new(code, "detail"));
        assert_eq!(Response::parse(&refused.encode()), Ok(refused));
    }
    let huge = Request::DecisionSign {
        name: "codetracer".to_string(),
        message: vec![0; ah_key_custody::protocol::MAX_MESSAGE + 1],
        prompt: String::new(),
    };
    assert!(Request::parse(&huge.encode()).is_err());
}
