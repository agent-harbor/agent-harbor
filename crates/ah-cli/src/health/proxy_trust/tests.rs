// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy trust checks and the repair, on every host, against fakes: an
//! in-memory key store (`keyring_core`'s mock), a fake system trust and a
//! scripted operator. The macOS policy is exercised as a value
//! ([`CustodyPlatform::MacOs`]); no real keychain, Secret Service or trust
//! setting is touched.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_proxy_ca_custody::{
    CaKeyStore, CaKeyStoreError, CustodyPlatform, KeyAccess, KeyringCaKeyStore, KeyringSource,
};
use llm_api_proxy::remote::CaStateDir;
use llm_api_proxy::remote::ca::{self, PublicName};
use zeroize::Zeroizing;

use super::record::TrustRecord;
use super::repair::{Action, Conversation, Mode, Outcome, repair};
use super::system_trust::{FailureReason, SessionSignals, SystemTrust, TrustCallError, TrustState};
use super::{CaCheck, CaRole, KeyStorage, ProxyTrustContext, RemoteCaSource, checks, inspect};

/// The system trust settings, in memory, keyed by DER.
#[derive(Default)]
struct FakeTrust {
    trusted: Mutex<HashMap<Vec<u8>, TrustState>>,
    calls: Mutex<Vec<String>>,
    /// The session the repair sees (decision Q102).
    session: Mutex<SessionSignals>,
    /// What a trust change fails with, when set.
    failure: Mutex<Option<TrustCallError>>,
}

impl FakeTrust {
    fn set(&self, pem: &str, state: TrustState) {
        let der = super::pem_to_der(pem).expect("der");
        self.trusted.lock().expect("lock").insert(der, state);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
}

impl SystemTrust for FakeTrust {
    fn state(&self, cert_der: &[u8]) -> Result<TrustState, String> {
        Ok(self
            .trusted
            .lock()
            .expect("lock")
            .get(cert_der)
            .copied()
            .unwrap_or(TrustState::NotTrusted))
    }

    fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError> {
        self.calls.lock().expect("lock").push(format!("trust {sha256}"));
        if let Some(error) = self.failure.lock().expect("lock").clone() {
            return Err(error);
        }
        self.set(cert_pem, TrustState::Trusted);
        Ok(())
    }

    fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError> {
        self.calls.lock().expect("lock").push(format!("untrust {sha256}"));
        if let Some(error) = self.failure.lock().expect("lock").clone() {
            return Err(error);
        }
        self.set(cert_pem, TrustState::NotTrusted);
        Ok(())
    }

    fn session(&self) -> SessionSignals {
        self.session.lock().expect("lock").clone()
    }
}

/// The configured remote proxy's CA.
struct FakeRemote {
    cached: Option<String>,
    verified: Result<String, String>,
}

#[async_trait::async_trait]
impl RemoteCaSource for FakeRemote {
    fn proxy_url(&self) -> String {
        "https://proxy.example.com:18443".to_string()
    }

    fn cached(&self) -> Option<String> {
        self.cached.clone()
    }

    async fn verified(&self) -> Result<String, String> {
        self.verified.clone()
    }
}

/// A key store whose access list is wrong until a key is stored again.
#[derive(Debug)]
struct WrongAclStore {
    inner: KeyringCaKeyStore,
    wrong: Mutex<bool>,
}

impl CaKeyStore for WrongAclStore {
    fn store_name(&self) -> &'static str {
        "the fake Keychain"
    }
    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        self.inner.get(fingerprint)
    }
    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.inner.contains(fingerprint)
    }
    fn put(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        *self.wrong.lock().expect("lock") = false;
        self.inner.put(fingerprint, key_pem)
    }
    fn remove(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.inner.remove(fingerprint)
    }
    fn access(&self, _fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        Ok(if *self.wrong.lock().expect("lock") {
            KeyAccess::OtherApplications {
                missing: vec![PathBuf::from("/opt/agent-harbor/bin/llm-api-proxy")],
                unexpected: vec![PathBuf::from("/tmp/old-build/ah")],
            }
        } else {
            KeyAccess::Restricted
        })
    }
}

/// The operator: answers by action (default yes), and keeps what was said.
struct Operator {
    answers: HashMap<Action, bool>,
    said: Vec<String>,
    asked: Vec<Action>,
}

impl Operator {
    fn yes_to_all() -> Self {
        Self {
            answers: HashMap::new(),
            said: Vec::new(),
            asked: Vec::new(),
        }
    }

    fn answering(mut self, action: Action, answer: bool) -> Self {
        self.answers.insert(action, answer);
        self
    }
}

impl Conversation for Operator {
    fn say(&mut self, text: &str) {
        self.said.push(text.to_string());
    }

    fn confirm(&mut self, action: Action, _question: &str) -> bool {
        self.asked.push(action);
        self.answers.get(&action).copied().unwrap_or(true)
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    ctx: ProxyTrustContext,
    trust: Arc<FakeTrust>,
}

fn store() -> Arc<dyn CaKeyStore> {
    Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store"))
}

fn mac(store: Arc<dyn CaKeyStore>) -> Fixture {
    let temp = tempfile::tempdir().expect("tempdir");
    let trust = Arc::new(FakeTrust::default());
    let ctx = ProxyTrustContext {
        platform: CustodyPlatform::MacOs,
        key_store: store.clone(),
        launch_key_store: store,
        system_trust: Some(trust.clone()),
        state_dir: temp.path().join("llm-proxy"),
        remote: None,
        serve_remote_dir: None,
        systemd_credential: None,
    };
    Fixture {
        _temp: temp,
        ctx,
        trust,
    }
}

fn localhost() -> Vec<PublicName> {
    vec!["localhost".parse().expect("name")]
}

/// A remote proxy CA as an enrolled device sees it.
fn remote_ca_pem() -> String {
    let names: Vec<PublicName> = vec!["proxy.example.com".parse().expect("name")];
    ca::generate("Agent Harbor Remote LLM Proxy CA", &names).expect("CA").cert_pem
}

/// A `serve-remote` state directory of an earlier version: key in a file.
fn legacy_serve_remote(fixture: &mut Fixture) -> PathBuf {
    let dir = fixture._temp.path().join("serve-remote");
    CaStateDir::new(&dir).load_or_generate(&localhost()).expect("legacy CA");
    fixture.ctx.serve_remote_dir = Some(dir.clone());
    dir
}

fn check_of(checks: &[CaCheck], role: CaRole) -> &CaCheck {
    checks
        .iter()
        .find(|check| check.ca == role && !check.stale)
        .expect("an entry for the role")
}

fn any_problem(check: &CaCheck, needle: &str) -> bool {
    check.problems.iter().any(|problem| problem.contains(needle))
}

// ---- `ah health`: one report per broken state ----------------------------

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_missing_device_ca() {
    let fixture = mac(store());
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert!(!local.passes());
    assert!(any_problem(local, "no device CA"), "{local:?}");
    assert_eq!(local.trusted, Some(false));
    assert_eq!(local.sha256, None);
    let human = super::format_human(&report);
    assert!(human.contains("ah health fix-proxy-trust"), "{human}");
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_an_untrusted_device_ca_and_passes_once_trusted() {
    let fixture = mac(store());
    let (ca, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.key_storage, KeyStorage::OsStore);
    assert_eq!(local.name_constrained, Some(true));
    assert_eq!(local.trusted, Some(false));
    assert!(any_problem(local, "not trusted for SSL"), "{local:?}");

    fixture.trust.set(ca.cert_pem(), TrustState::Trusted);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    assert!(check_of(&report, CaRole::Local).passes(), "{report:?}");
}

/// The trust settings trust a CA Agent Harbor added earlier, not the current
/// one: the current CA is reported untrusted and the old one stale.
#[test]
#[serial_test::parallel(env)]
fn health_reports_trust_of_a_mismatched_ca() {
    let fixture = mac(store());
    let device = fixture.ctx.device_ca();
    let (old, _) = device.load_or_generate(&[]).expect("old CA");
    fixture.trust.set(old.cert_pem(), TrustState::Trusted);
    let mut record = TrustRecord::default();
    record.add(CaRole::Local, &old.metadata().sha256, old.cert_pem());
    record.save(&fixture.ctx.record_path()).expect("record");
    let current = device.rotate(&[]).expect("rotate");

    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(
        local.sha256.as_deref(),
        Some(current.metadata().sha256.as_str())
    );
    assert_eq!(local.trusted, Some(false));
    let stale = report.iter().find(|check| check.stale).expect("a stale entry");
    assert_eq!(
        stale.sha256.as_deref(),
        Some(old.metadata().sha256.as_str())
    );
    assert!(!stale.passes());
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_key_in_a_file() {
    let mut fixture = mac(store());
    let dir = legacy_serve_remote(&mut fixture);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let serve = check_of(&report, CaRole::ServeRemote);
    assert_eq!(serve.key_storage, KeyStorage::File);
    assert_eq!(
        serve.trusted, None,
        "a serve-remote CA needs no trust on its own host"
    );
    assert!(
        any_problem(serve, &dir.join("ca-key.pem").display().to_string()),
        "{serve:?}"
    );
    assert!(
        any_problem(serve, "any process of this user can read"),
        "{serve:?}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_file_key_on_linux_without_a_secret_service() {
    let mut fixture = mac(Arc::new(KeyringCaKeyStore::new(
        KeyringSource::Absent,
        "the Secret Service",
    )));
    fixture.ctx.platform = CustodyPlatform::Linux;
    fixture.ctx.system_trust = None;
    legacy_serve_remote(&mut fixture);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    assert!(
        report.iter().all(|check| check.ca != CaRole::Local),
        "no device CA on Linux"
    );
    let serve = check_of(&report, CaRole::ServeRemote);
    assert_eq!(serve.key_storage, KeyStorage::File);
    assert!(
        any_problem(serve, "the OS secret store is not available"),
        "{serve:?}"
    );
    // Decision Q52: the entry names the cause (here the store's own reason),
    // so a build without the Secret Service is told apart from a host
    // without one.
    assert!(
        any_problem(
            serve,
            "(the Secret Service is not available on this host: no store exists on this host)"
        ),
        "{serve:?}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_missing_key() {
    let key_store = store();
    let fixture = mac(key_store.clone());
    let (ca, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    key_store.remove(&ca.metadata().sha256).expect("lose the key");
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.key_storage, KeyStorage::Missing);
    assert!(any_problem(local, "private key is missing"), "{local:?}");
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_wrong_key_access_list() {
    let key_store = Arc::new(WrongAclStore {
        inner: KeyringCaKeyStore::in_memory("the fake Keychain").expect("store"),
        wrong: Mutex::new(false),
    });
    let fixture = mac(key_store.clone());
    fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    *key_store.wrong.lock().expect("lock") = true;
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.key_storage, KeyStorage::OsStore);
    assert!(
        any_problem(local, "access list is not this installation"),
        "{local:?}"
    );
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_an_unfetched_or_untrusted_remote_ca() {
    let mut fixture = mac(store());
    fixture.ctx.platform = CustodyPlatform::Linux; // no device CA entry
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: None,
        verified: Err("unreachable".into()),
    }));
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let remote = check_of(&report, CaRole::Remote);
    assert_eq!(remote.key_storage, KeyStorage::None);
    assert!(any_problem(remote, "not been fetched"), "{remote:?}");

    let pem = remote_ca_pem();
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(pem.clone()),
        verified: Ok(pem.clone()),
    }));
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let remote = check_of(&report, CaRole::Remote);
    assert_eq!(remote.name_constrained, Some(true));
    assert!(any_problem(remote, "not trusted for SSL"), "{remote:?}");
}

#[test]
#[serial_test::parallel(env)]
fn health_json_has_the_specified_shape() {
    let fixture = mac(store());
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let json = serde_json::to_value(&report).expect("json");
    let entry = &json[0];
    for field in [
        "ca",
        "sha256",
        "name_constrained",
        "key_storage",
        "trusted",
        "problems",
    ] {
        assert!(entry.get(field).is_some(), "missing {field}: {entry}");
    }
    assert_eq!(entry["ca"], "local");
    assert_eq!(entry["key_storage"], "missing");
    assert!(
        entry.get("stale").is_none(),
        "stale is emitted only when true"
    );
}

/// A key store that holds the key but whose access list lets any
/// application read it.
#[derive(Debug)]
struct AnyApplicationStore(KeyringCaKeyStore);

impl CaKeyStore for AnyApplicationStore {
    fn store_name(&self) -> &'static str {
        "the fake Keychain"
    }
    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        self.0.get(fingerprint)
    }
    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.0.contains(fingerprint)
    }
    fn put(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        self.0.put(fingerprint, key_pem)
    }
    fn remove(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.0.remove(fingerprint)
    }
    fn access(&self, _fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        Ok(KeyAccess::AnyApplication)
    }
}

/// A key store that exists but refuses this binary (a locked keychain, or
/// an item whose access list does not name it).
#[derive(Debug)]
struct RefusingStore;

impl RefusingStore {
    fn refusal() -> CaKeyStoreError {
        CaKeyStoreError::NotAuthorized {
            store: "the fake Keychain",
            reason: "the keychain is locked".to_string(),
        }
    }
}

impl CaKeyStore for RefusingStore {
    fn store_name(&self) -> &'static str {
        "the fake Keychain"
    }
    fn get(&self, _fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        Err(Self::refusal())
    }
    fn contains(&self, _fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        Err(Self::refusal())
    }
    fn put(&self, _fingerprint: &str, _key_pem: &str) -> Result<(), CaKeyStoreError> {
        Err(Self::refusal())
    }
    fn remove(&self, _fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        Err(Self::refusal())
    }
    fn access(&self, _fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        Err(Self::refusal())
    }
}

/// System trust settings that cannot be read.
struct UnreadableTrust;

impl SystemTrust for UnreadableTrust {
    fn state(&self, _cert_der: &[u8]) -> Result<TrustState, String> {
        Err("SecTrustSettingsCopyTrustSettings failed".to_string())
    }
    fn trust(&self, _cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
        panic!("a health check never changes trust");
    }
    fn untrust(&self, _cert_pem: &str, _sha256: &str) -> Result<(), TrustCallError> {
        panic!("a health check never changes trust");
    }
    fn session(&self) -> SessionSignals {
        SessionSignals::default()
    }
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_key_readable_by_any_application() {
    let fixture = mac(Arc::new(AnyApplicationStore(
        KeyringCaKeyStore::in_memory("the fake Keychain").expect("store"),
    )));
    let (ca, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    fixture.trust.set(ca.cert_pem(), TrustState::Trusted);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.key_storage, KeyStorage::OsStore);
    assert!(!local.passes());
    assert!(any_problem(local, "any application"), "{local:?}");
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_store_that_cannot_be_asked() {
    let mut fixture = mac(store());
    // The device CA was created (its key in the store), but the store now
    // refuses this binary.
    fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    fixture.ctx.key_store = Arc::new(RefusingStore);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.key_storage, KeyStorage::Missing);
    assert!(any_problem(local, "could not be asked"), "{local:?}");
    assert!(any_problem(local, "the keychain is locked"), "{local:?}");
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_ca_without_name_constraints() {
    let mut fixture = mac(store());
    // A device CA directory whose certificate is not name-constrained (an
    // earlier or foreign CA dropped there).
    let unconstrained = llm_api_proxy::mitm::generate_ca("unconstrained").expect("CA").cert_pem;
    let device_dir = fixture.ctx.device_ca_dir();
    std::fs::create_dir_all(&device_dir).expect("mkdir device CA");
    std::fs::write(device_dir.join("ca.pem"), &unconstrained).expect("write ca.pem");
    // And a remote proxy serving one.
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(unconstrained.clone()),
        verified: Ok(unconstrained),
    }));
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    for role in [CaRole::Local, CaRole::Remote] {
        let check = check_of(&report, role);
        assert_eq!(check.name_constrained, Some(false), "{check:?}");
        assert!(any_problem(check, "required name constraints"), "{check:?}");
    }
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_an_unparsable_certificate() {
    let mut fixture = mac(store());
    let device_dir = fixture.ctx.device_ca_dir();
    std::fs::create_dir_all(&device_dir).expect("mkdir device CA");
    std::fs::write(device_dir.join("ca.pem"), "not a certificate").expect("write ca.pem");
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some("not a certificate either".into()),
        verified: Err("unreachable".into()),
    }));
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert!(!local.passes() && !local.problems.is_empty(), "{local:?}");
    assert_eq!(local.sha256, None);
    let remote = check_of(&report, CaRole::Remote);
    assert!(any_problem(remote, "does not parse"), "{remote:?}");
}

#[test]
#[serial_test::parallel(env)]
fn health_reports_a_distrusted_ca_and_unreadable_trust_settings() {
    let fixture = mac(store());
    let (ca, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    fixture.trust.set(ca.cert_pem(), TrustState::Denied);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.trusted, Some(false));
    assert!(any_problem(local, "explicitly distrusted"), "{local:?}");

    let mut unreadable = fixture.ctx.clone();
    unreadable.system_trust = Some(Arc::new(UnreadableTrust));
    let report = checks(&unreadable, &inspect(&unreadable));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.trusted, Some(false));
    assert!(
        any_problem(local, "trust settings could not be read"),
        "{local:?}"
    );
}

// ---- `ah health fix-proxy-trust` ---------------------------------------------

#[tokio::test]
#[serial_test::parallel(env)]
async fn repair_fixes_every_check_when_the_operator_agrees() {
    let mut fixture = mac(store());
    let serve_dir = legacy_serve_remote(&mut fixture);
    let pem = remote_ca_pem();
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(pem.clone()),
        verified: Ok(pem.clone()),
    }));
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;

    let actions: Vec<(Action, Outcome)> =
        report.changes.iter().map(|change| (change.action, change.outcome)).collect();
    assert_eq!(
        actions,
        vec![
            (Action::CreateDeviceCa, Outcome::Done),
            (Action::MoveKeyToOsStore, Outcome::Done),
            (Action::DeleteKeyFile, Outcome::Done),
            (Action::TrustCa, Outcome::Done),
            (Action::TrustCa, Outcome::Done),
        ],
        "{:#?}",
        report.changes
    );
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
    assert!(
        !serve_dir.join("ca-key.pem").exists(),
        "the key file is gone"
    );
    assert!(!fixture.ctx.device_ca_dir().join("ca-key.pem").exists());
    let record = TrustRecord::load(&fixture.ctx.record_path()).expect("record");
    assert_eq!(record.entries().len(), 2, "both trusted CAs are recorded");
    // Every change was explained before it was asked.
    assert_eq!(operator.asked.len(), 5);
    assert!(operator.said.iter().any(|line| line.contains("name-constrained")));
    // No key material was said.
    assert!(operator.said.iter().all(|line| !line.contains("PRIVATE KEY")));
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_declined_deletion_keeps_the_file_and_fails() {
    let mut fixture = mac(store());
    fixture.ctx.platform = CustodyPlatform::Linux;
    fixture.ctx.system_trust = None;
    let serve_dir = legacy_serve_remote(&mut fixture);
    let mut operator = Operator::yes_to_all().answering(Action::DeleteKeyFile, false);
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    let outcomes: Vec<(Action, Outcome)> =
        report.changes.iter().map(|change| (change.action, change.outcome)).collect();
    assert_eq!(
        outcomes,
        vec![
            (Action::MoveKeyToOsStore, Outcome::Done),
            (Action::DeleteKeyFile, Outcome::Declined)
        ]
    );
    assert!(
        serve_dir.join("ca-key.pem").exists(),
        "a declined deletion keeps the file"
    );
    assert_eq!(report.exit_code(), 1);
    let serve = check_of(&report.checks, CaRole::ServeRemote);
    assert!(any_problem(serve, "a copy remains"), "{serve:?}");
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_declined_move_never_asks_to_delete() {
    let mut fixture = mac(store());
    fixture.ctx.platform = CustodyPlatform::Linux;
    fixture.ctx.system_trust = None;
    legacy_serve_remote(&mut fixture);
    let mut operator = Operator::yes_to_all().answering(Action::MoveKeyToOsStore, false);
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(operator.asked, vec![Action::MoveKeyToOsStore]);
    assert_eq!(report.changes[0].outcome, Outcome::Declined);
    assert_eq!(report.exit_code(), 1);
}

/// `--dry-run`, or no terminal: everything is explained, nothing changes.
#[tokio::test]
#[serial_test::parallel(env)]
async fn explain_mode_changes_nothing() {
    let mut fixture = mac(store());
    let serve_dir = legacy_serve_remote(&mut fixture);
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Explain).await;
    assert!(operator.asked.is_empty(), "nothing is asked");
    assert!(report.changes.iter().all(|change| change.outcome == Outcome::Skipped));
    let actions: Vec<Action> = report.changes.iter().map(|change| change.action).collect();
    assert!(actions.contains(&Action::CreateDeviceCa));
    assert!(actions.contains(&Action::MoveKeyToOsStore));
    assert!(actions.contains(&Action::DeleteKeyFile));
    assert!(actions.contains(&Action::TrustCa));
    assert_eq!(report.exit_code(), 1);
    assert!(serve_dir.join("ca-key.pem").exists());
    assert!(
        !fixture.ctx.device_ca_dir().exists(),
        "no device CA was created"
    );
    assert!(fixture.trust.calls().is_empty(), "no trust was changed");
    let json = serde_json::to_value(&report).expect("json");
    assert!(json["checks"].is_array() && json["changes"].is_array());
    assert_eq!(json["changes"][0]["outcome"], "skipped");
    assert_eq!(json["changes"][0]["action"], "create-device-ca");
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_stale_ca_agent_harbor_added_is_untrusted() {
    let fixture = mac(store());
    let device = fixture.ctx.device_ca();
    let (old, _) = device.load_or_generate(&[]).expect("old CA");
    fixture.trust.set(old.cert_pem(), TrustState::Trusted);
    let mut record = TrustRecord::default();
    record.add(CaRole::Local, &old.metadata().sha256, old.cert_pem());
    record.save(&fixture.ctx.record_path()).expect("record");
    let current = device.rotate(&[]).expect("rotate");
    fixture.trust.set(current.cert_pem(), TrustState::Trusted);

    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(report.changes.len(), 1, "{:#?}", report.changes);
    assert_eq!(report.changes[0].action, Action::UntrustStaleCa);
    assert_eq!(report.changes[0].outcome, Outcome::Done);
    assert_eq!(
        fixture.trust.calls(),
        vec![format!("untrust {}", old.metadata().sha256)]
    );
    assert!(
        !TrustRecord::load(&fixture.ctx.record_path())
            .expect("record")
            .contains(&old.metadata().sha256)
    );
    assert_eq!(report.exit_code(), 0);
}

/// A CA the system trusts that Agent Harbor did not add is never touched.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_trusted_ca_agent_harbor_did_not_add_is_left_alone() {
    let fixture = mac(store());
    let (current, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    fixture.trust.set(current.cert_pem(), TrustState::Trusted);
    let foreign = remote_ca_pem();
    fixture.trust.set(&foreign, TrustState::Trusted);
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert!(report.changes.is_empty(), "{:#?}", report.changes);
    assert!(fixture.trust.calls().is_empty());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn an_unconstrained_remote_ca_is_never_trusted() {
    let mut fixture = mac(store());
    fixture.ctx.platform = CustodyPlatform::Linux; // only the remote entry
    let unconstrained = llm_api_proxy::mitm::generate_ca("unconstrained").expect("CA").cert_pem;
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(unconstrained.clone()),
        verified: Ok(unconstrained),
    }));
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    let trust = report
        .changes
        .iter()
        .find(|change| change.action == Action::TrustCa)
        .expect("a trust change");
    assert_eq!(trust.outcome, Outcome::Failed);
    assert!(fixture.trust.calls().is_empty(), "no trust was added");
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_remote_ca_that_fails_verification_is_not_trusted() {
    let mut fixture = mac(store());
    fixture.ctx.platform = CustodyPlatform::Linux;
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(remote_ca_pem()),
        verified: Err("the served CA's fingerprint differs from the server's report".into()),
    }));
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(report.changes.len(), 1);
    assert_eq!(report.changes[0].outcome, Outcome::Skipped);
    assert!(report.changes[0].detail.as_deref().is_some_and(|d| d.contains("fingerprint")));
    assert!(fixture.trust.calls().is_empty());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn without_a_secret_service_the_key_cannot_move() {
    let mut fixture = mac(Arc::new(KeyringCaKeyStore::new(
        KeyringSource::Absent,
        "the Secret Service",
    )));
    fixture.ctx.platform = CustodyPlatform::Linux;
    fixture.ctx.system_trust = None;
    let serve_dir = legacy_serve_remote(&mut fixture);
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(report.changes.len(), 1);
    assert_eq!(report.changes[0].action, Action::MoveKeyToOsStore);
    assert_eq!(report.changes[0].outcome, Outcome::Skipped);
    assert!(operator.asked.is_empty());
    assert!(serve_dir.join("ca-key.pem").exists());
    assert_eq!(report.exit_code(), 1);
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_wrong_access_list_is_restored() {
    let key_store = Arc::new(WrongAclStore {
        inner: KeyringCaKeyStore::in_memory("the fake Keychain").expect("store"),
        wrong: Mutex::new(false),
    });
    let fixture = mac(key_store.clone());
    let (ca, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    fixture.trust.set(ca.cert_pem(), TrustState::Trusted);
    *key_store.wrong.lock().expect("lock") = true;
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(report.changes.len(), 1, "{:#?}", report.changes);
    assert_eq!(report.changes[0].action, Action::RestrictKeyAccess);
    assert_eq!(report.changes[0].outcome, Outcome::Done);
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
}

/// Decision Q108, in-process: the device CA created by build A of `ah`
/// (the simulated Keychain binds its key to A) is checked and repaired by
/// build B, at another path with other contents.
#[cfg(debug_assertions)]
struct Upgrade {
    _dir: tempfile::TempDir,
    keychain: PathBuf,
    build_a: PathBuf,
    build_b: PathBuf,
    /// Two later builds signed by [`TEAM`] (decision Q108's signing
    /// follow-up), at their own store paths.
    signed_c: PathBuf,
    signed_d: PathBuf,
}

/// A made-up Apple team identifier for the modelled team signatures.
#[cfg(debug_assertions)]
const TEAM: &str = "TEAM000001";

#[cfg(debug_assertions)]
impl Upgrade {
    fn new() -> Self {
        use ah_proxy_ca_custody::simulated_keychain::simulated_team_signature;
        let dir = tempfile::tempdir().expect("tempdir");
        let build = |store_path: &str, contents: &[u8]| {
            let path = dir.path().join(store_path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, contents).expect("write the build");
            path
        };
        let signed = |contents: &[u8]| {
            let mut bytes = contents.to_vec();
            bytes.extend_from_slice(&simulated_team_signature(TEAM, "com.agentharbor.ah"));
            bytes
        };
        let build_a = build("nix/store/aaaa-agent-harbor-cli-0.6.15/bin/ah", b"build A");
        let build_b = build("nix/store/bbbb-agent-harbor-cli-0.6.16/bin/ah", b"build B");
        let signed_c = build(
            "signed/cccc-agent-harbor-cli-0.6.17/bin/ah",
            &signed(b"build C"),
        );
        let signed_d = build(
            "signed/dddd-agent-harbor-cli-0.6.18/bin/ah",
            &signed(b"build D"),
        );
        Self {
            keychain: dir.path().join("keychain.json"),
            _dir: dir,
            build_a,
            build_b,
            signed_c,
            signed_d,
        }
    }

    fn deny(&self) {
        use ah_proxy_ca_custody::simulated_keychain::{Approval, State};
        let mut state = State::load(&self.keychain).expect("state");
        state.approval = Approval::Deny;
        state.save(&self.keychain).expect("save");
    }

    fn store(
        &self,
        build: &std::path::Path,
        interaction: ah_proxy_ca_custody::KeystoreInteraction,
    ) -> Arc<dyn CaKeyStore> {
        Arc::new(
            ah_proxy_ca_custody::simulated_keychain::SimulatedKeychainCaKeyStore::new(
                &self.keychain,
                build,
                vec![build.to_path_buf()],
                interaction,
            ),
        )
    }

    /// The context of `build` (the repair's: dialogs allowed; the launch
    /// check's: none).
    fn context(&self, build: &std::path::Path) -> Fixture {
        use ah_proxy_ca_custody::KeystoreInteraction;
        let mut fixture = mac(self.store(build, KeystoreInteraction::Allowed));
        fixture.ctx.launch_key_store = self.store(build, KeystoreInteraction::NotAllowed);
        fixture
    }

    fn approve(&self) {
        use ah_proxy_ca_custody::simulated_keychain::{Approval, State};
        let mut state = State::load(&self.keychain).expect("state");
        state.approval = Approval::Approve;
        state.save(&self.keychain).expect("save");
    }

    fn dialogs(&self) -> usize {
        ah_proxy_ca_custody::simulated_keychain::State::load(&self.keychain)
            .expect("state")
            .dialogs()
    }
}

/// After an upgrade `ah health` reports that this build cannot read the
/// device CA's key, with the fix, besides the access list naming the
/// previous build; it shows no dialog.
#[cfg(debug_assertions)]
#[test]
#[serial_test::parallel(env)]
fn health_reports_a_key_this_build_cannot_read_after_an_upgrade() {
    let upgrade = Upgrade::new();
    let a = upgrade.context(&upgrade.build_a);
    a.ctx.device_ca().load_or_generate(&[]).expect("build A creates the device CA");
    // Build B shares A's state directory: one device.
    let mut b = upgrade.context(&upgrade.build_b);
    b.ctx.state_dir = a.ctx.state_dir.clone();
    let report = checks(&b.ctx, &inspect(&b.ctx));
    let local = check_of(&report, CaRole::Local);
    assert_eq!(local.key_storage, KeyStorage::OsStore);
    assert!(
        any_problem(local, "access list is not this installation"),
        "{local:?}"
    );
    assert!(
        any_problem(local, "cannot read the private key without an approval"),
        "{local:?}"
    );
    assert!(any_problem(local, "Always Allow"), "{local:?}");
    // An ad-hoc build: the approval will be needed again at the next
    // upgrade, and signing is the way out.
    assert!(
        any_problem(local, "the next upgrade needs the approval again"),
        "{local:?}"
    );
    assert!(any_problem(local, "just sign-macos-cli"), "{local:?}");
    assert_eq!(upgrade.dialogs(), 0, "health shows no dialog");
    // Build A itself is fine.
    let report = checks(&a.ctx, &inspect(&a.ctx));
    let local = check_of(&report, CaRole::Local);
    assert!(
        !any_problem(local, "cannot read the private key"),
        "{local:?}"
    );
}

/// The repair re-binds the key with one approval (the read of the old
/// item), after which build B reads it with no dialog; denied, it fails
/// and changes nothing.
#[cfg(debug_assertions)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_repair_rebinds_the_key_to_the_new_build_with_one_approval() {
    let upgrade = Upgrade::new();
    let a = upgrade.context(&upgrade.build_a);
    let (ca, _) = a.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    let mut b = upgrade.context(&upgrade.build_b);
    b.ctx.state_dir = a.ctx.state_dir.clone();
    b.trust.set(ca.cert_pem(), TrustState::Trusted);

    // Denied at the dialog: the change fails, the key stays A's.
    let report = repair(&b.ctx, &mut Operator::yes_to_all(), Mode::Apply).await;
    let restore: Vec<_> = report
        .changes
        .iter()
        .filter(|change| change.action == Action::RestrictKeyAccess)
        .collect();
    assert_eq!(restore.len(), 1, "{:#?}", report.changes);
    assert_eq!(restore[0].outcome, Outcome::Failed, "{:#?}", report.changes);
    assert_ne!(report.exit_code(), 0);
    assert_eq!(upgrade.dialogs(), 1);

    // Approved: re-bound, and the launch check passes with no dialog.
    upgrade.approve();
    let report = repair(&b.ctx, &mut Operator::yes_to_all(), Mode::Apply).await;
    assert!(
        report
            .changes
            .iter()
            .any(|change| change.action == Action::RestrictKeyAccess
                && change.outcome == Outcome::Done),
        "{:#?}",
        report.changes
    );
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
    assert_eq!(upgrade.dialogs(), 2, "one more dialog: the approval");
    let report = checks(&b.ctx, &inspect(&b.ctx));
    let local = check_of(&report, CaRole::Local);
    assert!(local.problems.is_empty(), "{local:?}");
    assert!(
        b.ctx.launch_key_store.get(&ca.metadata().sha256).expect("read").is_some(),
        "build B's launch reads the key"
    );
    assert_eq!(upgrade.dialogs(), 2, "without a dialog");
}

/// Decision Q108's signing follow-up: the first build signed by the Apple
/// team meets a device CA key that an ad-hoc build created. `ah health`
/// says that this build is the team's, that the item is outside the team's
/// partition, and that one repair ends the per-upgrade approval; it shows
/// no dialog.
#[cfg(debug_assertions)]
#[test]
#[serial_test::parallel(env)]
fn health_tells_a_team_signed_build_to_recreate_an_ad_hoc_item_once() {
    let upgrade = Upgrade::new();
    let a = upgrade.context(&upgrade.build_a);
    a.ctx
        .device_ca()
        .load_or_generate(&[])
        .expect("the ad-hoc build creates the device CA");
    let mut c = upgrade.context(&upgrade.signed_c);
    c.ctx.state_dir = a.ctx.state_dir.clone();
    let report = checks(&c.ctx, &inspect(&c.ctx));
    let local = check_of(&report, CaRole::Local);
    for needle in [
        "cannot read the private key without an approval",
        &format!("signed by the Apple team {TEAM}"),
        &format!("not in that team's partition (teamid:{TEAM})"),
        "Run `ah health fix-proxy-trust` once",
        "Always Allow",
        "later builds signed by the team read it with no approval",
    ] {
        assert!(any_problem(local, needle), "{needle:?} in {local:?}");
    }
    assert!(
        !any_problem(local, "the next upgrade needs the approval again"),
        "{local:?}"
    );
    assert_eq!(upgrade.dialogs(), 0, "health shows no dialog");
}

/// After the one repair by a team-signed build, the next build signed by the
/// team, at another store path, reads the key as a launch does, and `ah
/// health` finds nothing to report: neither the read nor the access list,
/// which still names the previous build's path but admits this build by its
/// requirement. The repair proposes nothing and nothing asks again.
#[cfg(debug_assertions)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn after_one_team_signed_repair_the_next_team_signed_build_needs_nothing() {
    let upgrade = Upgrade::new();
    let a = upgrade.context(&upgrade.build_a);
    let (ca, _) = a.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    let mut c = upgrade.context(&upgrade.signed_c);
    c.ctx.state_dir = a.ctx.state_dir.clone();
    c.trust.set(ca.cert_pem(), TrustState::Trusted);
    upgrade.approve();
    let mut operator = Operator::yes_to_all();
    let report = repair(&c.ctx, &mut operator, Mode::Apply).await;
    let restore: Vec<_> = report
        .changes
        .iter()
        .filter(|change| change.action == Action::RestrictKeyAccess)
        .collect();
    assert_eq!(restore.len(), 1, "{:#?}", report.changes);
    assert_eq!(restore[0].outcome, Outcome::Done, "{:#?}", report.changes);
    let team_readers =
        format!("later builds signed by the Apple team {TEAM} may read it without a prompt");
    assert!(
        operator.said.iter().any(|said| said.contains(&team_readers)),
        "{:#?}",
        operator.said
    );
    assert_eq!(upgrade.dialogs(), 1, "the one approval");

    // The next pin bump: build D, signed by the same team. Nothing may ask.
    upgrade.deny();
    let mut d = upgrade.context(&upgrade.signed_d);
    d.ctx.state_dir = a.ctx.state_dir.clone();
    d.trust.set(ca.cert_pem(), TrustState::Trusted);
    assert!(
        d.ctx.launch_key_store.get(&ca.metadata().sha256).expect("read").is_some(),
        "build D's launch reads the key"
    );
    let report = checks(&d.ctx, &inspect(&d.ctx));
    let local = check_of(&report, CaRole::Local);
    assert!(local.problems.is_empty(), "{local:?}");
    let report = repair(&d.ctx, &mut Operator::yes_to_all(), Mode::Apply).await;
    assert!(report.changes.is_empty(), "{:#?}", report.changes);
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
    assert_eq!(upgrade.dialogs(), 1, "no dialog after the one approval");
    // The ad-hoc build that created the key is now outside it.
    assert!(
        upgrade
            .store(
                &upgrade.build_b,
                ah_proxy_ca_custody::KeystoreInteraction::NotAllowed
            )
            .get(&ca.metadata().sha256)
            .is_err()
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn a_passing_setup_changes_nothing() {
    let fixture = mac(store());
    let (ca, _) = fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    fixture.trust.set(ca.cert_pem(), TrustState::Trusted);
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert!(report.changes.is_empty());
    assert_eq!(report.exit_code(), 0);
    assert!(operator.asked.is_empty());
}

// ---- The `security` command lines (decision Q107) ------------------------

/// A `security` that records every argv and answers from a script: each
/// subcommand (`argv[1]`) maps to its output; an unscripted one succeeds
/// silently.
#[derive(Default)]
struct RecordingSecurity {
    calls: Mutex<Vec<Vec<String>>>,
    answers: HashMap<&'static str, super::system_trust::CommandOutput>,
}

impl RecordingSecurity {
    const HOME: &'static str = "/Users/someone";
    const KEYCHAIN: &'static str = "/Users/someone/Library/Keychains/login.keychain-db";

    fn new() -> Self {
        let mut security = Self::default();
        security.answer(
            "login-keychain",
            true,
            &format!("    \"{}\"\n", Self::KEYCHAIN),
            "",
        );
        security
    }

    fn answer(&mut self, subcommand: &'static str, success: bool, stdout: &str, stderr: &str) {
        self.answers.insert(
            subcommand,
            super::system_trust::CommandOutput {
                success,
                stdout: stdout.to_string(),
                stderr: stderr.to_string(),
            },
        );
    }

    fn calls(&self) -> Vec<Vec<String>> {
        self.calls.lock().expect("lock").clone()
    }
}

impl super::system_trust::CommandRunner for &RecordingSecurity {
    fn run(&self, argv: &[String]) -> Result<super::system_trust::CommandOutput, String> {
        self.calls.lock().expect("lock").push(argv.to_vec());
        Ok(argv
            .get(1)
            .and_then(|subcommand| self.answers.get(subcommand.as_str()))
            .cloned()
            .unwrap_or(super::system_trust::CommandOutput {
                success: true,
                ..Default::default()
            }))
    }
}

/// Every command is `/usr/bin/security` itself, run as this process's user:
/// never `sudo`, `osascript` or a shell (decision Q107).
fn assert_security_as_the_user(calls: &[Vec<String>]) {
    for call in calls {
        assert_eq!(call[0], "/usr/bin/security", "{call:?}");
        for word in call {
            assert!(
                ![
                    "sudo",
                    "/usr/bin/sudo",
                    "osascript",
                    "/usr/bin/osascript",
                    "/bin/sh",
                    "-c"
                ]
                .contains(&word.as_str())
                    && !word.contains("with administrator privileges"),
                "{call:?}"
            );
        }
    }
}

/// The trust change: the admin-domain SSL trust of the CA, with the
/// certificate added to the user's login keychain (not the System keychain,
/// which only root may write), by `security` run as the user, each word one
/// argv element.
#[test]
#[serial_test::parallel(env)]
fn the_trust_change_runs_security_as_the_user_in_the_admin_domain() {
    use super::system_trust::SecurityCli;
    let security = RecordingSecurity::new();
    SecurityCli::new(&security, RecordingSecurity::HOME)
        .trust(&remote_ca_pem())
        .expect("trusted");
    let calls = security.calls();
    assert_security_as_the_user(&calls);
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0], ["/usr/bin/security", "login-keychain"]);
    let add = &calls[1];
    assert_eq!(
        add[..add.len() - 1],
        [
            "/usr/bin/security",
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-p",
            "ssl",
            "-k",
            RecordingSecurity::KEYCHAIN,
        ]
    );
    assert!(
        !add.iter().any(|word| word.contains("System.keychain")),
        "{add:?}"
    );
    // The last word is the certificate file the mechanism wrote, removed
    // once the call returns.
    let cert = std::path::Path::new(add.last().expect("cert path"));
    assert!(cert.ends_with("proxy-ca.pem"), "{cert:?}");
    assert!(!cert.exists(), "the temporary certificate file is removed");
}

/// The removal of a stale CA: its admin-domain trust setting, with the same
/// mechanism, then the certificate from the login keychain when it is there.
#[test]
#[serial_test::parallel(env)]
fn the_removal_uses_the_same_domain_and_mechanism() {
    use super::system_trust::{SecurityCli, sha1_hex};
    let pem = remote_ca_pem();
    let der = super::pem_to_der(&pem).expect("der");
    let sha1 = sha1_hex(&der);

    let mut security = RecordingSecurity::new();
    security.answer(
        "find-certificate",
        true,
        &format!(
            "keychain: \"{}\"\nSHA-256 hash: 00\nSHA-1 hash: {}\n",
            RecordingSecurity::KEYCHAIN,
            sha1.to_lowercase()
        ),
        "",
    );
    SecurityCli::new(&security, RecordingSecurity::HOME)
        .untrust(&pem, &der)
        .expect("removed");
    let calls = security.calls();
    assert_security_as_the_user(&calls);
    let words: Vec<Vec<&str>> =
        calls.iter().map(|call| call.iter().map(String::as_str).collect()).collect();
    assert_eq!(words.len(), 4, "{words:?}");
    assert_eq!(
        words[0][..3],
        ["/usr/bin/security", "remove-trusted-cert", "-d"]
    );
    assert!(words[0][3].ends_with("proxy-ca.pem"), "{words:?}");
    assert_eq!(words[1], ["/usr/bin/security", "login-keychain"]);
    assert_eq!(
        words[2],
        [
            "/usr/bin/security",
            "find-certificate",
            "-a",
            "-Z",
            RecordingSecurity::KEYCHAIN
        ]
    );
    assert_eq!(
        words[3],
        [
            "/usr/bin/security",
            "delete-certificate",
            "-Z",
            sha1.as_str(),
            RecordingSecurity::KEYCHAIN
        ]
    );

    // Not in the login keychain (an earlier version's copy in the System
    // keychain, say): only the trust setting is removed; nothing asks for
    // root.
    let mut security = RecordingSecurity::new();
    security.answer("find-certificate", true, "SHA-1 hash: 0123\n", "");
    SecurityCli::new(&security, RecordingSecurity::HOME)
        .untrust(&pem, &der)
        .expect("removed");
    let calls = security.calls();
    assert_security_as_the_user(&calls);
    assert!(
        !calls.iter().any(|call| call[1] == "delete-certificate"),
        "{calls:?}"
    );

    // A trust setting already gone counts as removed; the certificate is
    // still deleted.
    let mut security = RecordingSecurity::new();
    security.answer(
        "remove-trusted-cert",
        false,
        "",
        "SecTrustSettingsRemoveTrustSettings: The specified item could not be found in the \
         keychain.\n",
    );
    security.answer(
        "find-certificate",
        true,
        &format!("SHA-1 hash: {sha1}\n"),
        "",
    );
    SecurityCli::new(&security, RecordingSecurity::HOME)
        .untrust(&pem, &der)
        .expect("already removed");
    assert!(
        security.calls().iter().any(|call| call[1] == "delete-certificate"),
        "{:?}",
        security.calls()
    );

    // Any other failure of the trust settings call stops the removal and
    // carries `security`'s message, which the diagnosis reads.
    let mut security = RecordingSecurity::new();
    security.answer(
        "remove-trusted-cert",
        false,
        "",
        "SecTrustSettingsRemoveTrustSettings: The authorization was canceled by the user.\n",
    );
    let error = SecurityCli::new(&security, RecordingSecurity::HOME)
        .untrust(&pem, &der)
        .expect_err("cancelled");
    assert_eq!(
        super::system_trust::diagnose(&error, &at_the_screen()).reason,
        Some(FailureReason::AuthorizationCanceled)
    );
    assert_eq!(security.calls().len(), 1, "{:?}", security.calls());
}

/// A failed trust settings call carries `security`'s stderr, from which the
/// diagnosis reads the fleet Mac's -60007 failure.
#[test]
#[serial_test::parallel(env)]
fn a_failed_trust_change_carries_securitys_message() {
    use super::system_trust::SecurityCli;
    let mut security = RecordingSecurity::new();
    security.answer(
        "add-trusted-cert",
        false,
        "",
        "SecTrustSettingsSetTrustSettings: The authorization was denied since no user \
         interaction was possible.\n",
    );
    let error = SecurityCli::new(&security, RecordingSecurity::HOME)
        .trust(&remote_ca_pem())
        .expect_err("failed");
    assert!(
        error.output.contains("no user interaction was possible"),
        "{error:?}"
    );
    assert_eq!(
        super::system_trust::diagnose(&error, &ssh_with_another_console_user()).reason,
        Some(FailureReason::InteractionNotPossible)
    );

    // A login keychain that cannot be named stops before any trust change.
    let mut security = RecordingSecurity::new();
    security.answer("login-keychain", true, "\n", "");
    SecurityCli::new(&security, RecordingSecurity::HOME)
        .trust(&remote_ca_pem())
        .expect_err("no keychain");
    assert_eq!(security.calls().len(), 1, "{:?}", security.calls());
}

#[test]
#[serial_test::parallel(env)]
fn securitys_listings_are_read() {
    use super::system_trust::{listing_has_sha1, parse_keychain_path};
    assert_eq!(
        parse_keychain_path("    \"/Users/a b/Library/Keychains/login.keychain-db\"\n").as_deref(),
        Some("/Users/a b/Library/Keychains/login.keychain-db")
    );
    assert_eq!(
        parse_keychain_path("/Users/x/login.keychain\n").as_deref(),
        Some("/Users/x/login.keychain")
    );
    assert_eq!(parse_keychain_path("  \n"), None);
    assert_eq!(parse_keychain_path("\"\""), None);

    let listing = "keychain: \"/k\"\nSHA-256 hash: AA\nSHA-1 hash: 0A1B\nkeychain: \"/k\"\n";
    assert!(listing_has_sha1(listing, "0a1b"));
    assert!(
        !listing_has_sha1(listing, "AA"),
        "the SHA-256 line is not the SHA-1"
    );
    assert!(!listing_has_sha1("", "0A1B"));
}

/// The login keychain the CA is added to must be a keychain file inside the
/// user's own home; anything else `security login-keychain` names is refused
/// before any trust change runs.
#[test]
#[serial_test::parallel(env)]
fn only_a_keychain_inside_the_users_home_is_written() {
    use super::system_trust::{SecurityCli, check_login_keychain};
    let home = std::path::Path::new("/Users/a b");
    for accepted in [
        "/Users/a b/Library/Keychains/login.keychain-db",
        "/Users/a b/Library/Keychains/login.keychain",
        "/Users/a b/Library/Keychains/we\"ird name.keychain-db",
    ] {
        assert_eq!(check_login_keychain(accepted, home), Ok(()), "{accepted}");
    }
    for refused in [
        "/Library/Keychains/System.keychain",
        "/Users/other/Library/Keychains/login.keychain-db",
        "/Users/a bc/Library/Keychains/login.keychain-db",
        "/Users/a b/../other/Library/Keychains/login.keychain-db",
        "/Users/a b/./Library/Keychains/login.keychain-db",
        "/Users/a b//Library/Keychains/login.keychain-db",
        "Library/Keychains/login.keychain-db",
        "/Users/a b/Library/Keychains/login.plist",
        "/Users/a b",
        "",
    ] {
        assert!(check_login_keychain(refused, home).is_err(), "{refused:?}");
    }
    assert!(
        check_login_keychain("/Users/a b/login.keychain-db", std::path::Path::new("")).is_err(),
        "an unknown home accepts nothing"
    );

    for printed in [
        "    \"/Library/Keychains/System.keychain\"\n",
        "    \"/Users/someone/../root/login.keychain-db\"\n",
    ] {
        let mut security = RecordingSecurity::new();
        security.answer("login-keychain", true, printed, "");
        let error = SecurityCli::new(&security, RecordingSecurity::HOME)
            .trust(&remote_ca_pem())
            .expect_err("refused");
        assert!(error.output.contains("not a keychain inside"), "{error:?}");
        assert_eq!(security.calls().len(), 1, "{:?}", security.calls());
    }
}

/// `remove-trusted-cert` in an admin domain that holds no trust settings at
/// all fails with `errSecNoTrustSettings`: the trust is already gone, so the
/// removal goes on to the login keychain.
#[test]
#[serial_test::parallel(env)]
fn a_domain_without_trust_settings_counts_as_removed() {
    use super::system_trust::{SecurityCli, sha1_hex};
    let pem = remote_ca_pem();
    let der = super::pem_to_der(&pem).expect("der");
    let mut security = RecordingSecurity::new();
    security.answer(
        "remove-trusted-cert",
        false,
        "",
        "SecTrustSettingsRemoveTrustSettings: No Trust Settings were found.\n",
    );
    security.answer(
        "find-certificate",
        true,
        &format!("SHA-1 hash: {}\n", sha1_hex(&der)),
        "",
    );
    SecurityCli::new(&security, RecordingSecurity::HOME)
        .untrust(&pem, &der)
        .expect("already removed");
    assert!(
        security.calls().iter().any(|call| call[1] == "delete-certificate"),
        "{:?}",
        security.calls()
    );
}

/// Under `sudo` the change is refused before `security` runs: root's login
/// keychain is out of reach of the user's agents (decision Q107).
#[test]
#[serial_test::parallel(env)]
fn a_trust_change_under_sudo_is_refused() {
    use super::system_trust::refuse_sudo;
    let error = refuse_sudo(0, Some("501")).expect_err("under sudo");
    assert!(error.output.contains("without sudo"), "{error:?}");
    assert!(refuse_sudo(501, None).is_ok());
    assert!(
        refuse_sudo(501, Some("501")).is_ok(),
        "SUDO_UID alone, not root"
    );
    assert!(refuse_sudo(0, None).is_ok(), "root's own login (no sudo)");
}

/// A hostile certificate path reaches the program as exactly one argument:
/// the real runner never goes through a shell. `/bin/sh` here only prints
/// its arguments; the path is never interpreted.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn the_runner_passes_each_word_as_one_argument() {
    use super::system_trust::{CommandRunner as _, ProcessRunner};
    let hostile = "/tmp/a\"b\\c'd $(touch pwned) `id` ;e\n\" & do shell script \"id\" & \"";
    let argv: Vec<String> = [
        "/bin/sh",
        "-c",
        "printf '%s\\0' \"$@\"",
        "sh",
        "remove-trusted-cert",
        "-d",
        hostile,
    ]
    .map(str::to_string)
    .to_vec();
    let output = ProcessRunner.run(&argv).expect("run /bin/sh");
    assert!(output.success, "{output:?}");
    let words: Vec<&str> = output.stdout.split('\0').filter(|word| !word.is_empty()).collect();
    assert_eq!(words, ["remove-trusted-cert", "-d", hostile]);
    assert!(ProcessRunner.run(&["/nonexistent/security".to_string()]).is_err());
}

/// A session probe that does not finish in time is abandoned, and killed,
/// instead of hanging the repair; one that does yields its stdout, and one
/// that fails or cannot start yields nothing.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn a_session_probe_is_bounded_in_time() {
    use super::system_trust::probe_stdout;
    use std::time::{Duration, Instant};

    let started = Instant::now();
    assert_eq!(
        probe_stdout("/bin/sh", &["-c", "sleep 30"], Duration::from_millis(200)),
        None
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );

    assert_eq!(
        probe_stdout("/bin/sh", &["-c", "echo Aqua"], Duration::from_secs(10)).as_deref(),
        Some("Aqua\n")
    );
    assert_eq!(
        probe_stdout(
            "/bin/sh",
            &["-c", "echo x; exit 1"],
            Duration::from_secs(10)
        ),
        None
    );
    assert_eq!(
        probe_stdout("/nonexistent/ah-probe", &[], Duration::from_secs(10)),
        None
    );
}

#[test]
#[serial_test::parallel(env)]
fn sha1_for_delete_certificate_is_uppercase_hex() {
    let der = super::pem_to_der(&remote_ca_pem()).expect("der");
    let sha1 = super::system_trust::sha1_hex(&der);
    assert_eq!(sha1.len(), 40);
    assert!(sha1.chars().all(|c| c.is_ascii_digit() || c.is_ascii_uppercase()));
}

// ---- A headless Linux proxy host: the systemd credential (Q62) -----------

/// A Linux proxy host without a Secret Service (a headless host).
fn headless_linux() -> Fixture {
    let mut fixture = mac(Arc::new(KeyringCaKeyStore::new(
        KeyringSource::Absent,
        "the Secret Service",
    )));
    fixture.ctx.platform = CustodyPlatform::Linux;
    fixture.ctx.system_trust = None;
    fixture
}

/// What `serve-remote` does when its unit loads the credential: it reads
/// the key from the credentials directory and records the source. The
/// credentials directory is a temporary stand-in for the one the service
/// manager creates (`0700`, the key at `0400`).
#[cfg(unix)]
fn serve_remote_loads_from_a_credential(
    fixture: &Fixture,
    dir: &std::path::Path,
) -> ah_proxy_ca_custody::SystemdCredential {
    use std::os::unix::fs::PermissionsExt as _;
    let key = std::fs::read_to_string(dir.join("ca-key.pem")).expect("key file");
    let credentials = fixture._temp.path().join("credentials");
    std::fs::create_dir_all(&credentials).expect("mkdir");
    std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o700)).expect("chmod");
    let credential = ah_proxy_ca_custody::SystemdCredential::in_dir(&credentials);
    std::fs::write(credential.path(), key).expect("write credential");
    std::fs::set_permissions(credential.path(), std::fs::Permissions::from_mode(0o400))
        .expect("chmod");
    let state = CaStateDir::new(dir).with_systemd_credential(Some(credential.clone()));
    let ca = state.load(&localhost()).expect("loads from the credential");
    assert_eq!(
        ca.key_source(),
        llm_api_proxy::remote::KeySource::SystemdCredential
    );
    state.record_key_source(&ca).expect("record");
    credential
}

/// The key in the credential, the file gone: the entry passes and says
/// where the key is.
#[cfg(unix)]
#[test]
#[serial_test::parallel(env)]
fn health_reports_a_key_in_a_systemd_credential() {
    let mut fixture = headless_linux();
    let dir = legacy_serve_remote(&mut fixture);
    serve_remote_loads_from_a_credential(&fixture, &dir);

    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let serve = check_of(&report, CaRole::ServeRemote);
    assert_eq!(serve.key_storage, KeyStorage::File, "the file copy remains");
    assert!(
        any_problem(serve, "systemd credential agent-harbor.llm-proxy-ca-key"),
        "{serve:?}"
    );
    assert!(any_problem(serve, "a copy remains"), "{serve:?}");

    std::fs::remove_file(dir.join("ca-key.pem")).expect("remove the file");
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let serve = check_of(&report, CaRole::ServeRemote);
    assert_eq!(serve.key_storage, KeyStorage::SystemdCredential);
    assert!(serve.passes(), "{serve:?}");
    let human = super::format_human(&report);
    assert!(human.contains("key in a systemd credential"), "{human}");
    let json = serde_json::to_value(serve).expect("json");
    assert_eq!(json["key_storage"], "systemd-credential");
}

/// On a headless host the file key cannot move into an OS store; the entry
/// and the repair name the systemd credential instead.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_headless_host_is_pointed_at_the_systemd_credential() {
    let mut fixture = headless_linux();
    legacy_serve_remote(&mut fixture);
    let report = checks(&fixture.ctx, &inspect(&fixture.ctx));
    let serve = check_of(&report, CaRole::ServeRemote);
    assert!(any_problem(serve, "decision Q62"), "{serve:?}");

    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert!(operator.asked.is_empty(), "nothing can be done here");
    let change = &report.changes[0];
    assert_eq!(change.action, Action::MoveKeyToOsStore);
    assert_eq!(change.outcome, Outcome::Skipped);
    let detail = change.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains(
            "systemd-creds encrypt --with-key=host+tpm2 --name=agent-harbor.llm-proxy-ca-key"
        ) && detail.contains("LoadCredentialEncrypted=agent-harbor.llm-proxy-ca-key:"),
        "{detail}"
    );
}

/// Migration: once `serve-remote` has loaded the key from the credential,
/// its record alone does not delete the key file (the repair names the
/// command that reads the credential instead); run with the credential
/// readable, the repair deletes the file after the operator confirms,
/// without an OS store, and declining keeps it.
#[cfg(unix)]
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_key_file_is_deleted_once_the_credential_holds_the_key() {
    let mut fixture = headless_linux();
    let dir = legacy_serve_remote(&mut fixture);
    let credential = serve_remote_loads_from_a_credential(&fixture, &dir);

    // Outside the credential's context: only the record.
    let mut outside = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut outside, Mode::Apply).await;
    assert!(
        outside.asked.is_empty(),
        "nothing is proposed on the record alone"
    );
    assert!(
        dir.join("ca-key.pem").exists(),
        "the record alone deletes nothing"
    );
    let change = &report.changes[0];
    assert_eq!(change.action, Action::DeleteKeyFile);
    assert_eq!(change.outcome, Outcome::Skipped);
    let detail = change.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("systemd-run --pty")
            && detail.contains("LoadCredentialEncrypted=agent-harbor.llm-proxy-ca-key:")
            && detail.contains("health fix-proxy-trust --proxy-state-dir"),
        "{detail}"
    );
    assert_eq!(report.exit_code(), 1);

    // Inside it: the credential is read.
    fixture.ctx.systemd_credential = Some(credential);
    let mut declining = Operator::yes_to_all().answering(Action::DeleteKeyFile, false);
    let report = repair(&fixture.ctx, &mut declining, Mode::Apply).await;
    assert_eq!(declining.asked, vec![Action::DeleteKeyFile]);
    assert!(
        dir.join("ca-key.pem").exists(),
        "a declined deletion keeps the file"
    );
    assert_eq!(report.exit_code(), 1);

    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(operator.asked, vec![Action::DeleteKeyFile]);
    assert!(
        operator.said.iter().any(|line| line.contains(
            "the systemd credential agent-harbor.llm-proxy-ca-key holds the identical key"
        )),
        "{:?}",
        operator.said
    );
    assert_eq!(report.changes[0].outcome, Outcome::Done);
    assert!(!dir.join("ca-key.pem").exists());
    assert_eq!(report.exit_code(), 0, "{:?}", report.checks);
    assert_eq!(
        check_of(&report.checks, CaRole::ServeRemote).key_storage,
        KeyStorage::SystemdCredential
    );
}

// ---- A failed trust change, and who can answer the prompt (Q102) ---------

use super::repair::{Change, RepairReport};
use super::system_trust::{
    ERR_AUTHORIZATION_CANCELED, ERR_AUTHORIZATION_DENIED,
    ERR_AUTHORIZATION_INTERACTION_NOT_ALLOWED, ERR_SEC_INTERACTION_NOT_ALLOWED, PromptReach,
    acting_uid, diagnose, tmux_environment_has_ssh,
};

/// The operator's own account.
const USER: u32 = 501;

/// A session at the Mac's own screen.
fn at_the_screen() -> SessionSignals {
    SessionSignals {
        ssh_env: false,
        tmux_attached_over_ssh: false,
        gui_session: Some(true),
        console_uid: Some(USER),
        user_uid: Some(USER),
    }
}

/// An SSH session, outside the graphical login session, while another user
/// is at the screen: the operator's report.
fn ssh_with_another_console_user() -> SessionSignals {
    SessionSignals {
        ssh_env: true,
        gui_session: Some(false),
        console_uid: Some(502),
        ..at_the_screen()
    }
}

fn check(role: CaRole, problems: &[&str]) -> CaCheck {
    CaCheck {
        ca: role,
        sha256: Some("ab".repeat(32)),
        name_constrained: Some(true),
        key_storage: KeyStorage::OsStore,
        trusted: Some(problems.is_empty()),
        stale: false,
        report_unavailable: None,
        problems: problems.iter().map(|problem| (*problem).to_string()).collect(),
    }
}

fn change(outcome: Outcome) -> Change {
    Change {
        ca: CaRole::Local,
        sha256: None,
        action: Action::TrustCa,
        outcome,
        detail: None,
        reason: None,
    }
}

/// `0` only when every CA is trusted and no change failed; any CA not
/// trusted, a partial result, or a failed or declined change exits `1`
/// (`specs/CLI/repo.md` § ah health fix-proxy-trust, "Output and exit
/// codes").
#[test]
#[serial_test::parallel(env)]
fn the_exit_code_is_zero_only_when_every_ca_is_trusted_and_every_change_was_made() {
    let report = |checks: Vec<CaCheck>, changes: Vec<Change>| RepairReport { checks, changes };
    let trusted = || check(CaRole::Local, &[]);
    let untrusted = |role| check(role, &["the CA is not trusted for SSL"]);

    assert_eq!(
        report(vec![trusted(), check(CaRole::Remote, &[])], vec![]).exit_code(),
        0
    );
    assert_eq!(
        report(vec![trusted()], vec![change(Outcome::Done)]).exit_code(),
        0
    );
    assert_eq!(
        report(
            vec![untrusted(CaRole::Local), untrusted(CaRole::Remote)],
            vec![]
        )
        .exit_code(),
        1,
        "no CA trusted"
    );
    assert_eq!(
        report(vec![trusted(), untrusted(CaRole::Remote)], vec![]).exit_code(),
        1,
        "one of two trusted"
    );
    // A change that did not happen fails the run even when the checks read
    // afterwards pass.
    assert_eq!(
        report(vec![trusted()], vec![change(Outcome::Failed)]).exit_code(),
        1,
        "a failed change"
    );
    assert_eq!(
        report(vec![trusted()], vec![change(Outcome::Declined)]).exit_code(),
        1,
        "a declined change"
    );
}

#[test]
#[serial_test::parallel(env)]
fn the_session_decides_whether_the_prompt_can_be_answered() {
    assert_eq!(at_the_screen().reach(), PromptReach::Here);
    assert_eq!(
        SessionSignals::default().reach(),
        PromptReach::Here,
        "nothing known blocks nothing"
    );

    let PromptReach::Unreachable { why } = ssh_with_another_console_user().reach() else {
        panic!("an SSH session outside the GUI session cannot answer the prompt");
    };
    assert!(why.contains("SSH session"), "{why}");

    let other_user = SessionSignals {
        console_uid: Some(502),
        ..at_the_screen()
    };
    let PromptReach::Unreachable { why } = other_user.reach() else {
        panic!("another user at the screen cannot answer for this one");
    };
    assert!(why.contains("another user (uid 502)"), "{why}");

    let login_window = SessionSignals {
        console_uid: Some(0),
        ..at_the_screen()
    };
    let PromptReach::Unreachable { why } = login_window.reach() else {
        panic!("nobody is logged in at the screen");
    };
    assert!(why.contains("login window"), "{why}");

    let background = SessionSignals {
        gui_session: Some(false),
        ..at_the_screen()
    };
    assert!(matches!(
        background.reach(),
        PromptReach::Unreachable { .. }
    ));

    // Remote-looking, but this user is at the screen: attempted, and the
    // operator is told where the prompt is.
    let ssh_in_aqua = SessionSignals {
        ssh_env: true,
        ..at_the_screen()
    };
    assert!(matches!(
        ssh_in_aqua.reach(),
        PromptReach::OnTheMacsScreen { .. }
    ));
    let tmux_over_ssh = SessionSignals {
        tmux_attached_over_ssh: true,
        ..at_the_screen()
    };
    let PromptReach::OnTheMacsScreen { why } = tmux_over_ssh.reach() else {
        panic!("a tmux session attached over SSH");
    };
    assert!(why.contains("tmux"), "{why}");
}

#[test]
#[serial_test::parallel(env)]
fn the_session_probe_helpers_read_sudo_and_tmux() {
    assert_eq!(acting_uid(USER, None), USER);
    assert_eq!(acting_uid(USER, Some("0")), USER, "SUDO_UID only for root");
    assert_eq!(acting_uid(0, Some("501")), USER);
    assert_eq!(acting_uid(0, Some("junk")), 0);
    assert_eq!(acting_uid(0, None), 0);

    assert!(tmux_environment_has_ssh(
        "SSH_CONNECTION=192.0.2.1 50000 192.0.2.2 22\n"
    ));
    assert!(!tmux_environment_has_ssh("-SSH_CONNECTION\n"));
    assert!(!tmux_environment_has_ssh(""));
}

#[test]
#[serial_test::parallel(env)]
fn a_failed_trust_call_is_diagnosed_from_its_error_code() {
    let needs_screen = [
        TrustCallError {
            code: Some(ERR_AUTHORIZATION_INTERACTION_NOT_ALLOWED),
            output: String::new(),
        },
        TrustCallError {
            code: Some(ERR_SEC_INTERACTION_NOT_ALLOWED),
            output: "User interaction is not allowed.".to_string(),
        },
        // `security` prints the framework's message without the code: the
        // fleet Mac's failure.
        TrustCallError::from_output(
            "SecTrustSettingsSetTrustSettings: The authorization was denied since no user \
             interaction was possible.\n",
        ),
    ];
    assert_eq!(needs_screen[2].code, None);
    for error in &needs_screen {
        // With the user at the screen in the graphical session, not blamed
        // on an absent user; the message names what else keeps the dialog
        // away (decision Q107).
        let diagnosis = diagnose(error, &at_the_screen());
        assert_eq!(
            diagnosis.reason,
            Some(FailureReason::InteractionNotPossible),
            "{error:?}"
        );
        assert!(
            diagnosis
                .message
                .contains("could not present the macOS trust-settings authorization")
                && diagnosis.message.contains("nobody being at the screen is not the cause")
                && diagnosis.message.contains("without sudo and outside tmux or screen")
                && diagnosis.message.contains("ah health fix-proxy-trust"),
            "{}",
            diagnosis.message
        );
        assert!(
            !diagnosis.message.contains("Screen Sharing")
                && !diagnosis.message.contains("does not help"),
            "{}",
            diagnosis.message
        );

        // A remote-looking session, or one whose signals could not be read.
        for session in [
            ssh_with_another_console_user(),
            SessionSignals {
                ssh_env: true,
                ..at_the_screen()
            },
            SessionSignals::default(),
        ] {
            let diagnosis = diagnose(error, &session);
            assert_eq!(
                diagnosis.reason,
                Some(FailureReason::InteractionNotPossible),
                "{error:?}"
            );
            assert!(
                diagnosis
                    .message
                    .contains("could not present the macOS trust-settings authorization")
                    && diagnosis.message.contains("when nobody is at the Mac's screen")
                    && diagnosis.message.contains("without sudo")
                    && diagnosis.message.contains("Screen Sharing")
                    && diagnosis.message.contains("ah health fix-proxy-trust"),
                "{}",
                diagnosis.message
            );
            assert!(
                !diagnosis.message.contains("is not the cause"),
                "{}",
                diagnosis.message
            );
        }
    }
    // The reason name is what `--json` carries.
    assert_eq!(
        serde_json::to_value(FailureReason::InteractionNotPossible).expect("json"),
        "interaction-not-possible"
    );

    // Cancelled (`security`'s message for -60006): a distinct message, which
    // names the Mac's screen only when the session looks remote.
    let cancelled = TrustCallError::from_output(
        "SecTrustSettingsSetTrustSettings: The authorization was canceled by the user.\n",
    );
    assert_eq!(cancelled.code, None);
    let here = diagnose(&cancelled, &at_the_screen());
    assert_eq!(here.reason, Some(FailureReason::AuthorizationCanceled));
    assert!(here.message.contains("was cancelled"), "{}", here.message);
    assert!(
        !here.message.contains("Mac's own screen"),
        "{}",
        here.message
    );
    let remote = diagnose(
        &cancelled,
        &SessionSignals {
            tmux_attached_over_ssh: true,
            ..at_the_screen()
        },
    );
    assert_eq!(remote.reason, Some(FailureReason::AuthorizationCanceled));
    assert!(
        remote.message.contains("was cancelled") && remote.message.contains("Mac's own screen"),
        "{}",
        remote.message
    );
    let canceled_by_code = TrustCallError {
        code: Some(ERR_AUTHORIZATION_CANCELED),
        output: String::new(),
    };
    assert_eq!(
        diagnose(&canceled_by_code, &at_the_screen()).reason,
        Some(FailureReason::AuthorizationCanceled)
    );

    // Denied: by code, and by `security`'s messages for -60005 and -25293.
    for denied in [
        TrustCallError {
            code: Some(ERR_AUTHORIZATION_DENIED),
            output: String::new(),
        },
        TrustCallError::from_output(
            "SecTrustSettingsSetTrustSettings: The authorization was denied.\n",
        ),
        TrustCallError::from_output(
            "SecTrustSettingsSetTrustSettings: The user name or passphrase you entered is not \
             correct.\n",
        ),
    ] {
        let diagnosis = diagnose(&denied, &at_the_screen());
        assert_eq!(
            diagnosis.reason,
            Some(FailureReason::AuthorizationDenied),
            "{denied:?}"
        );
        assert!(
            diagnosis.message.contains("administrator"),
            "{}",
            diagnosis.message
        );
    }

    let other = TrustCallError::from_output("security: SecCertificateAddToKeychain: disk full");
    assert_eq!(other.code, None);
    let diagnosis = diagnose(&other, &at_the_screen());
    assert_eq!(diagnosis.reason, None);
    assert!(
        diagnosis.message.contains("disk full"),
        "{}",
        diagnosis.message
    );
}

/// The fleet report (decision Q102): both CAs fail to be trusted with
/// "no user interaction was possible" while the operator is at the Mac's
/// screen in its graphical session. The run exits `1`, says that the call
/// could not present the authorization without blaming an absent user, and
/// the summary is a warning.
#[tokio::test]
#[serial_test::parallel(env)]
async fn both_cas_failing_to_be_trusted_exit_non_zero_and_say_why() {
    let mut fixture = mac(store());
    fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    let pem = remote_ca_pem();
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(pem.clone()),
        verified: Ok(pem),
    }));
    *fixture.trust.session.lock().expect("lock") = at_the_screen();
    *fixture.trust.failure.lock().expect("lock") = Some(TrustCallError::from_output(
        "SecTrustSettingsSetTrustSettings: The authorization was denied since no user \
         interaction was possible.",
    ));

    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    let trust: Vec<&Change> = report
        .changes
        .iter()
        .filter(|change| change.action == Action::TrustCa)
        .collect();
    assert_eq!(trust.len(), 2, "{:#?}", report.changes);
    for change in &trust {
        assert_eq!(change.outcome, Outcome::Failed);
        assert_eq!(change.reason, Some(FailureReason::InteractionNotPossible));
    }
    assert_eq!(report.exit_code(), 1, "{:#?}", report.checks);
    assert!(super::format_human(&report.checks).contains("Proxy trust: WARNING"));
    let explanations = report.failure_explanations();
    assert_eq!(explanations.len(), 1, "said once: {explanations:?}");
    assert!(
        explanations[0].contains("could not present the macOS trust-settings authorization")
            && explanations[0].contains("nobody being at the screen is not the cause"),
        "{}",
        explanations[0]
    );
    let json = serde_json::to_value(&report).expect("json");
    let trust_reasons: Vec<Option<&str>> = json["changes"]
        .as_array()
        .expect("changes")
        .iter()
        .filter(|change| change["action"] == "trust-ca")
        .map(|change| change["reason"].as_str())
        .collect();
    assert_eq!(
        trust_reasons,
        [
            Some("interaction-not-possible"),
            Some("interaction-not-possible")
        ]
    );
}

/// One CA trusted, the other not: still `1`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_partly_trusted_device_exits_non_zero() {
    let mut fixture = mac(store());
    fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    let pem = remote_ca_pem();
    fixture.trust.set(&pem, TrustState::Trusted);
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(pem.clone()),
        verified: Ok(pem),
    }));
    *fixture.trust.session.lock().expect("lock") = at_the_screen();
    *fixture.trust.failure.lock().expect("lock") = Some(TrustCallError::from_output(
        "SecTrustSettingsSetTrustSettings: The authorization was canceled by the user.",
    ));
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert!(check_of(&report.checks, CaRole::Remote).passes());
    assert!(!check_of(&report.checks, CaRole::Local).passes());
    let change = &report.changes[0];
    assert_eq!(change.outcome, Outcome::Failed);
    assert_eq!(change.reason, Some(FailureReason::AuthorizationCanceled));
    assert!(
        change.detail.as_deref().unwrap_or_default().contains("was cancelled"),
        "{change:?}"
    );
    assert_eq!(report.exit_code(), 1);
}

/// Nobody can answer the prompt: the trust changes are not asked about and
/// not attempted (no remote fetch either), each fails with the reason, the
/// message is said up front and repeated after the summary, and the run
/// exits `1`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_unanswerable_prompt_fails_fast_naming_the_macs_screen() {
    let mut fixture = mac(store());
    let device = fixture.ctx.device_ca();
    let (old, _) = device.load_or_generate(&[]).expect("old CA");
    fixture.trust.set(old.cert_pem(), TrustState::Trusted);
    let mut record = TrustRecord::default();
    record.add(CaRole::Local, &old.metadata().sha256, old.cert_pem());
    record.save(&fixture.ctx.record_path()).expect("record");
    device.rotate(&[]).expect("rotate");
    fixture.ctx.remote = Some(Arc::new(FakeRemote {
        cached: Some(remote_ca_pem()),
        verified: Err("must not be fetched: nothing can be trusted".to_string()),
    }));
    *fixture.trust.session.lock().expect("lock") = ssh_with_another_console_user();

    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert!(
        fixture.trust.calls().is_empty(),
        "no trust call: {:?}",
        fixture.trust.calls()
    );
    assert!(
        !operator
            .asked
            .iter()
            .any(|action| matches!(action, Action::TrustCa | Action::UntrustStaleCa)),
        "{:?}",
        operator.asked
    );
    let trust: Vec<&Change> = report
        .changes
        .iter()
        .filter(|change| matches!(change.action, Action::TrustCa | Action::UntrustStaleCa))
        .collect();
    assert_eq!(
        trust.len(),
        3,
        "the stale, local and remote CA: {:#?}",
        report.changes
    );
    for change in &trust {
        assert_eq!(change.outcome, Outcome::Failed, "{change:?}");
        assert_eq!(change.reason, Some(FailureReason::NeedsConsoleUser));
        let detail = change.detail.as_deref().unwrap_or_default();
        assert!(
            detail.contains("the Mac's own screen")
                && detail.contains("Screen Sharing")
                && detail.contains("this terminal is an SSH session"),
            "{detail}"
        );
    }
    let up_front: Vec<&String> =
        operator.said.iter().filter(|line| line.contains("Screen Sharing")).collect();
    assert_eq!(
        up_front.len(),
        1,
        "said once, up front: {:?}",
        operator.said
    );
    assert_eq!(report.failure_explanations().len(), 1);
    assert_eq!(report.exit_code(), 1);
}

/// A remote-looking session whose user is at the screen: the change is
/// attempted, the operator is told where the prompt appears, and success
/// leaves no failure to explain.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_remote_looking_session_is_told_where_the_prompt_appears() {
    let fixture = mac(store());
    fixture.ctx.device_ca().load_or_generate(&[]).expect("device CA");
    *fixture.trust.session.lock().expect("lock") = SessionSignals {
        tmux_attached_over_ssh: true,
        ..at_the_screen()
    };
    let mut operator = Operator::yes_to_all();
    let report = repair(&fixture.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(operator.asked, vec![Action::TrustCa]);
    assert!(
        operator.said.iter().any(|line| line
            .contains("macOS shows in its own dialog on the Mac's screen")
            && line.contains("tmux session was last attached over SSH")),
        "{:?}",
        operator.said
    );
    assert_eq!(report.changes[0].outcome, Outcome::Done);
    assert_eq!(report.changes[0].reason, None);
    assert!(report.failure_explanations().is_empty());
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
}
