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
use super::system_trust::{SystemTrust, TrustState};
use super::{CaCheck, CaRole, KeyStorage, ProxyTrustContext, RemoteCaSource, checks, inspect};

/// The system trust settings, in memory, keyed by DER.
#[derive(Default)]
struct FakeTrust {
    trusted: Mutex<HashMap<Vec<u8>, TrustState>>,
    calls: Mutex<Vec<String>>,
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

    fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), String> {
        self.calls.lock().expect("lock").push(format!("trust {sha256}"));
        self.set(cert_pem, TrustState::Trusted);
        Ok(())
    }

    fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), String> {
        self.calls.lock().expect("lock").push(format!("untrust {sha256}"));
        self.set(cert_pem, TrustState::NotTrusted);
        Ok(())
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
        key_store: store,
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
    fn trust(&self, _cert_pem: &str, _sha256: &str) -> Result<(), String> {
        panic!("a health check never changes trust");
    }
    fn untrust(&self, _cert_pem: &str, _sha256: &str) -> Result<(), String> {
        panic!("a health check never changes trust");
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

// ---- The privileged command lines -------------------------------------------

#[test]
#[serial_test::parallel(env)]
fn trust_commands_trust_for_ssl_only_in_the_system_keychain() {
    use super::system_trust::{
        Elevation, choose_elevation, elevated_argv, trust_commands, untrust_commands,
    };
    let commands = trust_commands("/tmp/x/proxy-ca.pem");
    assert_eq!(
        commands[0],
        [
            "/usr/bin/security",
            "add-trusted-cert",
            "-d",
            "-r",
            "trustRoot",
            "-p",
            "ssl",
            "-k",
            "/Library/Keychains/System.keychain",
            "/tmp/x/proxy-ca.pem"
        ]
    );
    let untrust = untrust_commands("/tmp/x/proxy-ca.pem", "ABCD");
    assert_eq!(untrust[0][1], "remove-trusted-cert");
    assert_eq!(untrust[1][1..4], ["delete-certificate", "-Z", "ABCD"]);

    assert_eq!(
        choose_elevation(true, false),
        Elevation::AuthorizationPrompt
    );
    assert_eq!(choose_elevation(true, true), Elevation::Sudo);
    assert_eq!(choose_elevation(false, false), Elevation::Sudo);

    let sudo = elevated_argv(&commands, Elevation::Sudo, "why");
    assert_eq!(sudo[..3], ["/usr/bin/sudo", "/bin/sh", "-c"]);
    assert!(
        sudo[3].starts_with("'/usr/bin/security' 'add-trusted-cert' '-d'"),
        "{}",
        sudo[3]
    );
    // A path with a quote cannot break out of the shell word.
    let tricky = elevated_argv(&trust_commands("/tmp/it's.pem"), Elevation::Sudo, "why");
    assert!(tricky[3].ends_with(r"'/tmp/it'\''s.pem'"), "{}", tricky[3]);
    let prompt = elevated_argv(
        &commands,
        Elevation::AuthorizationPrompt,
        "Agent \"Harbor\"",
    );
    assert_eq!(prompt[0], "/usr/bin/osascript");
    assert!(
        prompt[2].contains("with administrator privileges"),
        "{}",
        prompt[2]
    );
    assert!(prompt[2].contains(r#"Agent \"Harbor\""#), "{}", prompt[2]);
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
