// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// One test runs the board's own program and reads what it printed.
#![allow(clippy::disallowed_methods)]

//! The board recognises its hub before the first request
//! (`specs/Voice-Apps.md` § "Pairing and signed requests", step 2 and "The
//! hub's certificate").
//!
//! Every check is a real TLS handshake against a server in this process,
//! with certificates made here: what is tested is what rustls does with the
//! chain a server presents under the board's verifier, not a stub of it. The
//! server counts the connections it accepted and the HTTP requests it read,
//! so "fails at TLS" means a connection came and no request did.
//!
//! The verifier is `ah_voice_endpoint::hub_tls`, shared with every endpoint;
//! the board brings ring and ureq.

use std::io::{BufRead as _, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_voice_board::link::{HubUrl, PairingRecord, STATE_FILE, pair};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair,
    KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest as _, Sha256};

/// A CA made for one test.
struct Ca {
    cert: rcgen::Certificate,
    key: KeyPair,
}

impl Ca {
    fn new(name: &str) -> Self {
        Self::with(name, |_| {})
    }

    /// A CA whose parameters `edit` changes last, such as its dates.
    fn with(name: &str, edit: impl FnOnce(&mut CertificateParams)) -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name.push(DnType::CommonName, name);
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        edit(&mut params);
        let cert = params.self_signed(&key).unwrap();
        Self { cert, key }
    }

    fn der(&self) -> CertificateDer<'static> {
        self.cert.der().clone()
    }

    /// The link's fingerprint, computed here from the key rcgen made, not by
    /// the board's own parser.
    fn fingerprint(&self) -> String {
        hex::encode(Sha256::digest(self.key.public_key_der()))
    }

    /// A server certificate for `names` and its key.
    fn issue(&self, names: &[&str]) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        self.issue_with(names, |_| {})
    }

    /// As [`Ca::issue`], with `edit` changing the certificate's parameters last.
    fn issue_with(
        &self,
        names: &[&str],
        edit: impl FnOnce(&mut CertificateParams),
    ) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let key = KeyPair::generate().unwrap();
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        let mut params = CertificateParams::new(names).unwrap();
        params.distinguished_name.push(DnType::CommonName, "hub");
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        edit(&mut params);
        let cert = params.signed_by(&key, &self.cert, &self.key).unwrap();
        let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
        (cert.der().clone(), der)
    }
}

/// A server's own self-signed certificate for `names`, its key, and its
/// fingerprint (computed from rcgen's key, not by the code under test).
fn self_signed(
    names: &[&str],
    edit: impl FnOnce(&mut CertificateParams),
) -> (CertificateDer<'static>, PrivateKeyDer<'static>, String) {
    let key = KeyPair::generate().unwrap();
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let mut params = CertificateParams::new(names).unwrap();
    params.distinguished_name.push(DnType::CommonName, "hub");
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    edit(&mut params);
    let cert = params.self_signed(&key).unwrap();
    let fingerprint = hex::encode(Sha256::digest(key.public_key_der()));
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der()));
    (cert.der().clone(), der, fingerprint)
}

/// One HTTP request the server read.
#[derive(Debug, Clone)]
struct Seen {
    head: String,
    body: Vec<u8>,
}

type Answer = Arc<dyn Fn(&Seen) -> (u16, String) + Send + Sync>;

/// A hub stand-in on a loopback port: TLS with `chain` when given, plain
/// http otherwise.
struct FakeHub {
    addr: SocketAddr,
    accepted: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl FakeHub {
    fn start(
        tls: Option<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>)>,
        answer: Answer,
    ) -> Self {
        let config = tls.map(|(chain, key)| {
            Arc::new(
                rustls::ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(chain, key)
                .unwrap(),
            )
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let accepted = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (a, s) = (accepted.clone(), seen.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                a.fetch_add(1, Ordering::SeqCst);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let (config, s, answer) = (config.clone(), s.clone(), answer.clone());
                std::thread::spawn(move || match config {
                    Some(config) => {
                        let Ok(conn) = rustls::ServerConnection::new(config) else {
                            return;
                        };
                        serve_one(rustls::StreamOwned::new(conn, stream), &s, &answer);
                    }
                    None => serve_one(stream, &s, &answer),
                });
            }
        });
        Self {
            addr,
            accepted,
            seen,
        }
    }

    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

fn serve_one<S: Read + Write>(stream: S, seen: &Mutex<Vec<Seen>>, answer: &Answer) {
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        // A failed handshake ends here, before any request is read.
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        if line == "\r\n" {
            break;
        }
        head.push_str(&line);
    }
    let length = head
        .lines()
        .find_map(|l| {
            let (n, v) = l.split_once(':')?;
            n.trim().eq_ignore_ascii_case("content-length").then(|| v.trim().parse().ok())?
        })
        .unwrap_or(0usize);
    let mut body = vec![0; length];
    if reader.read_exact(&mut body).is_err() {
        return;
    }
    let request = Seen { head, body };
    let (status, text) = answer(&request);
    seen.lock().unwrap().push(request);
    let mut stream = reader.into_inner();
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.flush();
}

/// A hub that answers a start with the endpoint id of a key it holds.
fn already_paired(endpoint_id: &'static str) -> Answer {
    Arc::new(move |_| (200, format!(r#"{{"endpointId":"{endpoint_id}"}}"#)))
}

fn surface() -> serde_json::Value {
    serde_json::json!({"kind": "endpoint", "mic": true, "speaker": true, "screen": "none"})
}

fn pair_with(link: &str, dir: &std::path::Path) -> anyhow::Result<String> {
    let url = HubUrl::parse(link).map_err(anyhow::Error::msg)?;
    pair(
        &url,
        "kitchen board",
        surface(),
        dir,
        Duration::from_millis(50),
        |_, _| {},
    )
}

#[test]
fn a_pinned_link_pairs_with_the_hub_that_has_its_ca() {
    let ca = Ca::new("hub CA");
    let (leaf, key) = ca.issue(&["127.0.0.1"]);
    let hub = FakeHub::start(Some((vec![leaf, ca.der()], key)), already_paired("ep-7"));
    let link = format!(
        "https://127.0.0.1:{}#fp={}",
        hub.addr.port(),
        ca.fingerprint()
    );
    let dir = tempfile::tempdir().unwrap();

    assert_eq!(pair_with(&link, dir.path()).unwrap(), "ep-7");
    let seen = hub.seen();
    assert_eq!(seen.len(), 1, "one start, and no status poll after a 200");
    assert!(
        seen[0].head.starts_with("POST /api/v1/voice/endpoints/pairings "),
        "{}",
        seen[0].head
    );
    assert!(!seen[0].body.is_empty(), "the start carries its body");
    let record: PairingRecord =
        serde_json::from_slice(&std::fs::read(dir.path().join(STATE_FILE)).unwrap()).unwrap();
    assert_eq!(record.hub, link, "the link is kept with its mark");
    assert_eq!(record.endpoint_id.as_deref(), Some("ep-7"));
    assert_eq!(record.pairing_id, None);
}

#[test]
fn a_fake_hub_with_another_root_fails_at_tls() {
    let ours = Ca::new("hub CA");
    let theirs = Ca::new("another CA");
    let (leaf, key) = theirs.issue(&["127.0.0.1"]);
    let fake = FakeHub::start(
        Some((vec![leaf, theirs.der()], key)),
        already_paired("ep-x"),
    );
    let link = format!(
        "https://127.0.0.1:{}#fp={}",
        fake.addr.port(),
        ours.fingerprint()
    );
    let dir = tempfile::tempdir().unwrap();

    let error = pair_with(&link, dir.path()).unwrap_err().to_string();
    assert!(error.contains(&ours.fingerprint()), "{error}");
    assert!(
        error.contains(ah_voice_endpoint::hub_tls::COPY_THE_LINK_AGAIN),
        "{error}"
    );
    assert!(fake.accepted() >= 1, "the board did connect");
    assert!(fake.seen().is_empty(), "and sent no request");
    assert!(!dir.path().join(STATE_FILE).exists());
}

#[test]
fn a_relay_presenting_the_hubs_root_beside_its_own_certificate_fails_at_tls() {
    // The hub's root certificate is public: a relay can present it, but it
    // cannot have the hub's CA sign its own server certificate.
    let hub_ca = Ca::new("hub CA");
    let relay_ca = Ca::new("relay CA");
    let (leaf, key) = relay_ca.issue(&["127.0.0.1"]);
    let relay = FakeHub::start(
        Some((vec![leaf, hub_ca.der(), relay_ca.der()], key)),
        already_paired("ep-x"),
    );
    let link = format!(
        "https://127.0.0.1:{}#fp={}",
        relay.addr.port(),
        hub_ca.fingerprint()
    );
    let dir = tempfile::tempdir().unwrap();

    assert!(pair_with(&link, dir.path()).is_err());
    assert!(relay.accepted() >= 1, "the board did connect");
    assert!(relay.seen().is_empty(), "and sent no request");
    assert!(!dir.path().join(STATE_FILE).exists());
}

#[test]
fn a_link_with_neither_mark_is_refused_before_any_connection() {
    let ca = Ca::new("hub CA");
    let (leaf, key) = ca.issue(&["127.0.0.1"]);
    let hub = FakeHub::start(Some((vec![leaf, ca.der()], key)), already_paired("ep-x"));
    let dir = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ah-voice-board"))
        .arg("--state-dir")
        .arg(dir.path())
        .args(["pair", "--name", "kitchen board", "--hub"])
        .arg(format!("https://127.0.0.1:{}", hub.addr.port()))
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("#fp=") && stderr.contains("#public"),
        "says what is missing: {stderr}"
    );
    assert_eq!(hub.accepted(), 0, "nothing connected to the hub");
    assert!(!dir.path().join(STATE_FILE).exists());
}

/// Every name resolves to the test server.
struct To(SocketAddr);

impl ureq::Resolver for To {
    fn resolve(&self, _netloc: &str) -> std::io::Result<Vec<SocketAddr>> {
        Ok(vec![self.0])
    }
}

#[test]
fn a_root_only_in_the_system_store_does_not_satisfy_a_public_link() {
    let ca = Ca::new("a root installed on the device");
    let (leaf, key) = ca.issue(&["hub.test"]);
    let hub = FakeHub::start(
        Some((vec![leaf, ca.der()], key)),
        Arc::new(|_| (200, "{}".into())),
    );
    // The device's store, as every TLS library that reads one finds it.
    let store = tempfile::tempdir().unwrap();
    let pem = store.path().join("ca.pem");
    std::fs::write(&pem, ca.cert.pem()).unwrap();
    std::env::set_var("SSL_CERT_FILE", &pem);
    std::env::set_var("SSL_CERT_DIR", store.path());

    let get = |link: &str| {
        let url = HubUrl::parse(link).unwrap();
        ah_voice_board::tls::agent_builder(url.link.trust())
            .resolver(To(hub.addr))
            .build()
            .get(&format!("{}/probe", url.base))
            .call()
            .map_err(Box::new)
    };
    let port = hub.addr.port();
    // The server and its certificate are good for hub.test: pinned, it answers.
    get(&format!("https://hub.test:{port}#fp={}", ca.fingerprint())).expect("pinned control");
    assert_eq!(hub.seen().len(), 1);

    let error = get(&format!("https://hub.test:{port}#public")).unwrap_err();
    assert!(matches!(*error, ureq::Error::Transport(_)), "{error}");
    assert_eq!(hub.seen().len(), 1, "no request under #public");
}

#[test]
fn the_fingerprint_is_the_sha256_of_the_cas_public_key_info() {
    let ca = Ca::new("hub CA");
    assert_eq!(
        ah_voice_endpoint::hub_tls::spki_sha256_hex(ca.der().as_ref()).as_deref(),
        Some(ca.fingerprint().as_str())
    );
}

#[test]
fn a_hub_showing_one_self_signed_certificate_is_pinned_by_that_certificate() {
    let (cert, key, fingerprint) = self_signed(&["127.0.0.1"], |_| {});
    let hub = FakeHub::start(Some((vec![cert], key)), already_paired("ep-5"));
    let link = format!("https://127.0.0.1:{}#fp={fingerprint}", hub.addr.port());
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(pair_with(&link, dir.path()).unwrap(), "ep-5");
    assert_eq!(hub.seen().len(), 1);
}

#[test]
fn a_self_signed_certificate_is_still_checked_for_its_address_and_dates() {
    for (what, names, dates) in [
        ("another address", ["10.9.9.9"], None),
        ("expired", ["127.0.0.1"], Some((2000, 2001))),
    ] {
        let (cert, key, fingerprint) = self_signed(&names, |params| {
            if let Some((from, to)) = dates {
                params.not_before = rcgen::date_time_ymd(from, 1, 1);
                params.not_after = rcgen::date_time_ymd(to, 1, 1);
            }
        });
        let hub = FakeHub::start(Some((vec![cert], key)), already_paired("ep-x"));
        let link = format!("https://127.0.0.1:{}#fp={fingerprint}", hub.addr.port());
        let dir = tempfile::tempdir().unwrap();
        assert!(pair_with(&link, dir.path()).is_err(), "{what}");
        assert!(hub.accepted() >= 1, "{what}: the board did connect");
        assert!(hub.seen().is_empty(), "{what}: and sent no request");
    }
}

#[test]
fn a_self_signed_ca_certificate_is_refused_as_the_servers_own() {
    // What `openssl req -x509` makes by default: marked as a CA. The WebPKI
    // rules refuse a CA certificate as a server's own, pinned or not.
    let (cert, key, fingerprint) = self_signed(&["127.0.0.1"], |params| {
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained)
    });
    let hub = FakeHub::start(Some((vec![cert], key)), already_paired("ep-x"));
    let link = format!("https://127.0.0.1:{}#fp={fingerprint}", hub.addr.port());
    let dir = tempfile::tempdir().unwrap();
    assert!(pair_with(&link, dir.path()).is_err());
    assert!(hub.accepted() >= 1, "the board did connect");
    assert!(hub.seen().is_empty(), "and sent no request");
}

/// Dates long past: 2000 to 2001.
fn long_past(params: &mut CertificateParams) {
    params.not_before = rcgen::date_time_ymd(2000, 1, 1);
    params.not_after = rcgen::date_time_ymd(2001, 1, 1);
}

#[test]
fn an_expired_ca_still_pins_its_hub() {
    // § "The hub's certificate": "The CA is trusted by its key, so its own
    // dates are not checked." A hub whose CA is long past its dates pairs
    // while the certificate it serves is in its own.
    let ca = Ca::with("hub CA", long_past);
    let (leaf, key) = ca.issue(&["127.0.0.1"]);
    let hub = FakeHub::start(Some((vec![leaf, ca.der()], key)), already_paired("ep-8"));
    let link = format!(
        "https://127.0.0.1:{}#fp={}",
        hub.addr.port(),
        ca.fingerprint()
    );
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(pair_with(&link, dir.path()).unwrap(), "ep-8");
    assert_eq!(hub.seen().len(), 1);

    // Negative control: the same CA's certificate out of its own dates fails
    // at TLS, so the dates that pass above are only the CA's.
    let (old, old_key) = ca.issue_with(&["127.0.0.1"], long_past);
    let stale = FakeHub::start(Some((vec![old, ca.der()], old_key)), already_paired("ep-x"));
    let link = format!(
        "https://127.0.0.1:{}#fp={}",
        stale.addr.port(),
        ca.fingerprint()
    );
    let dir = tempfile::tempdir().unwrap();
    assert!(pair_with(&link, dir.path()).is_err());
    assert!(stale.accepted() >= 1, "the board did connect");
    assert!(stale.seen().is_empty(), "and sent no request");
}
