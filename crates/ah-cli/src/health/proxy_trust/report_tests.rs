// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Decision Q105 (`specs/Remote-LLM-Proxy-Trust.md` § The server's CA report
//! is unavailable): a remote proxy CA Agent Harbor trusted earlier is stale,
//! and its trust removable, only when a valid server CA report names
//! another CA. Every way the report is unavailable keeps the trust, offers
//! no removal and fails no check.
//!
//! Fakes only: an in-memory key store, in-memory trust settings and a
//! scripted operator; the reports are what
//! [`crate::llm_proxy_client::classify_ca_report`] makes of real answers.

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ah_proxy_ca_custody::{CustodyPlatform, KeyringCaKeyStore};
use llm_api_proxy::remote::ca::{self, PublicName};
use reqwest::StatusCode;

use super::record::TrustRecord;
use super::repair::{Action, Conversation, Mode, Outcome, repair};
use super::system_trust::{SessionSignals, SystemTrust, TrustCallError, TrustState};
use super::{
    CaRole, ProxyTrustContext, RemoteCaSource, ServerCaReport, checks, format_human, inspect,
};
use crate::llm_proxy_client::classify_ca_report;

/// Trust settings in memory, keyed by DER.
#[derive(Default)]
struct Trust {
    trusted: Mutex<HashSet<Vec<u8>>>,
    calls: Mutex<Vec<String>>,
}

impl Trust {
    fn trust_pem(&self, pem: &str) {
        let der = super::pem_to_der(pem).expect("der");
        self.trusted.lock().expect("lock").insert(der);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().expect("lock").clone()
    }
}

impl SystemTrust for Trust {
    fn state(&self, cert_der: &[u8]) -> Result<TrustState, String> {
        Ok(if self.trusted.lock().expect("lock").contains(cert_der) {
            TrustState::Trusted
        } else {
            TrustState::NotTrusted
        })
    }

    fn trust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError> {
        self.calls.lock().expect("lock").push(format!("trust {sha256}"));
        self.trust_pem(cert_pem);
        Ok(())
    }

    fn untrust(&self, cert_pem: &str, sha256: &str) -> Result<(), TrustCallError> {
        self.calls.lock().expect("lock").push(format!("untrust {sha256}"));
        let der = super::pem_to_der(cert_pem).map_err(TrustCallError::other)?;
        self.trusted.lock().expect("lock").remove(&der);
        Ok(())
    }

    fn session(&self) -> SessionSignals {
        // The user is at the Mac's own screen: trust changes are possible.
        SessionSignals {
            gui_session: Some(true),
            console_uid: Some(501),
            user_uid: Some(501),
            ..SessionSignals::default()
        }
    }
}

/// The configured remote proxy: a cached CA and a scripted report.
struct Remote {
    cached: Option<String>,
    report: ServerCaReport,
    asked: AtomicUsize,
}

#[async_trait::async_trait]
impl RemoteCaSource for Remote {
    fn proxy_url(&self) -> String {
        "https://proxy.example.com:18443".to_string()
    }

    fn cached(&self) -> Option<String> {
        self.cached.clone()
    }

    async fn verified(&self) -> Result<String, String> {
        self.cached.clone().ok_or_else(|| "nothing cached".to_string())
    }

    async fn ca_report(&self) -> ServerCaReport {
        self.asked.fetch_add(1, Ordering::SeqCst);
        self.report.clone()
    }
}

/// Answers yes to everything, and keeps what was asked and said.
#[derive(Default)]
struct Operator {
    asked: Vec<Action>,
    said: Vec<String>,
}

impl Conversation for Operator {
    fn say(&mut self, text: &str) {
        self.said.push(text.to_string());
    }

    fn confirm(&mut self, action: Action, _question: &str) -> bool {
        self.asked.push(action);
        true
    }
}

/// A remote proxy CA, as the proxy at `proxy.example.com` would serve it.
struct RemoteCa {
    pem: String,
    sha256: String,
}

fn remote_ca() -> RemoteCa {
    let names: Vec<PublicName> = vec!["proxy.example.com".parse().expect("name")];
    let pem = ca::generate("Agent Harbor Remote LLM Proxy CA", &names).expect("CA").cert_pem;
    let sha256 = ca::inspect(&pem).expect("inspect").sha256;
    RemoteCa { pem, sha256 }
}

/// A device that trusted `earlier` (recorded as the remote CA, still
/// trusted), with `cached` as the CA it last verified (also trusted), and a
/// remote whose report is `report`. Only the remote entry is checked (the
/// Linux policy, with trust settings to read).
struct Device {
    _temp: tempfile::TempDir,
    ctx: ProxyTrustContext,
    trust: Arc<Trust>,
    remote: Option<Arc<Remote>>,
}

fn device(earlier: &RemoteCa, cached: Option<&RemoteCa>, report: Option<ServerCaReport>) -> Device {
    let temp = tempfile::tempdir().expect("tempdir");
    let trust = Arc::new(Trust::default());
    let remote = report.map(|report| {
        Arc::new(Remote {
            cached: cached.map(|ca| ca.pem.clone()),
            report,
            asked: AtomicUsize::new(0),
        })
    });
    let ctx = ProxyTrustContext {
        platform: CustodyPlatform::Linux,
        key_store: Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store")),
        launch_key_store: Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store")),
        system_trust: Some(trust.clone()),
        state_dir: temp.path().join("llm-proxy"),
        remote: remote.clone().map(|remote| remote as Arc<dyn RemoteCaSource>),
        serve_remote_dir: None,
        systemd_credential: None,
    };
    let mut record = TrustRecord::default();
    record.add(CaRole::Remote, &earlier.sha256, &earlier.pem);
    trust.trust_pem(&earlier.pem);
    if let Some(cached) = cached {
        record.add(CaRole::Remote, &cached.sha256, &cached.pem);
        trust.trust_pem(&cached.pem);
    }
    record.save(&ctx.record_path()).expect("record");
    Device {
        _temp: temp,
        ctx,
        trust,
        remote,
    }
}

/// What the client makes of each answer that is no report (the WebUI's
/// page in its place, a 404, malformed JSON, another schema), plus a
/// timeout and a server that is down, as the client words them.
fn unavailable_reports() -> Vec<(&'static str, String)> {
    let html = "<!doctype html><html><body><div id=\"app\"></div></body></html>";
    let mut reports: Vec<(&'static str, String)> = [
        ("html 200", StatusCode::OK, Some("text/html"), html),
        (
            "404",
            StatusCode::NOT_FOUND,
            Some("application/problem+json"),
            r#"{"status":404}"#,
        ),
        (
            "malformed json",
            StatusCode::OK,
            Some("application/json"),
            r#"{"sha256": "#,
        ),
        (
            "schema mismatch",
            StatusCode::OK,
            Some("application/json"),
            r#"{"fingerprint": "ab"}"#,
        ),
    ]
    .into_iter()
    .map(|(label, status, media_type, body)| {
        let reason = classify_ca_report(status, media_type, body).expect_err("not a report");
        (label, reason)
    })
    .collect();
    reports.push((
        "timeout",
        "the server http://hub.example.test:8080 did not answer within 20s".to_string(),
    ));
    reports.push((
        "network error",
        "the server http://hub.example.test:8080 could not be reached: connection refused"
            .to_string(),
    ));
    reports
}

/// The operator's case: the hub answers the report with something that is
/// not one. The CA trusted earlier is kept trusted, no removal is offered,
/// the operator is told why, and the run fails nothing.
#[tokio::test]
#[serial_test::parallel(env)]
async fn an_unavailable_report_never_marks_a_trusted_ca_replaced() {
    for (label, reason) in unavailable_reports() {
        for cached in [false, true] {
            let earlier = remote_ca();
            let current = remote_ca();
            let device = device(
                &earlier,
                cached.then_some(&current),
                Some(ServerCaReport::Unavailable(reason.clone())),
            );
            for mode in [Mode::Explain, Mode::Apply] {
                let case = format!("{label}, cached {cached}, {mode:?}");
                let mut operator = Operator::default();
                let report = repair(&device.ctx, &mut operator, mode).await;
                assert!(
                    !report.changes.iter().any(|change| change.action == Action::UntrustStaleCa),
                    "{case}: no removal offered: {:#?}",
                    report.changes
                );
                assert!(!operator.asked.contains(&Action::UntrustStaleCa), "{case}");
                assert!(
                    !report.checks.iter().any(|check| check.stale),
                    "{case}: nothing stale: {:#?}",
                    report.checks
                );
                let kept = report
                    .checks
                    .iter()
                    .find(|check| check.sha256.as_deref() == Some(earlier.sha256.as_str()))
                    .unwrap_or_else(|| panic!("{case}: the earlier CA is listed"));
                assert_eq!(kept.trusted, Some(true), "{case}");
                assert!(kept.passes(), "{case}: {kept:?}");
                assert_eq!(kept.report_unavailable.as_deref(), Some(reason.as_str()));
                let human = format_human(&report.checks);
                assert!(
                    human.contains(&format!("the server's CA report is unavailable ({reason})"))
                        && human.contains("Its trust is kept"),
                    "{case}: {human}"
                );
                if cached {
                    // Nothing else needed fixing: the run succeeds, and the
                    // summary is no WARNING, which goes with exit 1 (Q102).
                    assert_eq!(report.exit_code(), 0, "{case}: {:#?}", report.checks);
                    assert!(
                        human.starts_with(
                            "\nProxy trust: OK, but the server's CA report is unavailable"
                        ),
                        "{case}: {human}"
                    );
                } else {
                    // The remote proxy's CA was never verified: that fails.
                    assert_eq!(report.exit_code(), 1, "{case}: {:#?}", report.checks);
                    assert!(human.contains("Proxy trust: WARNING"), "{case}: {human}");
                }
            }
            assert!(
                !device.trust.calls().iter().any(|call| call.starts_with("untrust")),
                "{label}: {:?}",
                device.trust.calls()
            );
            assert!(
                TrustRecord::load(&device.ctx.record_path())
                    .expect("record")
                    .contains(&earlier.sha256),
                "{label}: the record keeps the earlier CA"
            );
        }
    }
}

/// A valid report naming another CA still marks the earlier one stale, and
/// the repair offers and makes the removal.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_valid_report_naming_another_ca_offers_removal() {
    let earlier = remote_ca();
    let current = remote_ca();
    let device = device(
        &earlier,
        Some(&current),
        Some(ServerCaReport::Current(current.sha256.clone())),
    );

    let mut operator = Operator::default();
    let explained = repair(&device.ctx, &mut operator, Mode::Explain).await;
    let stale = explained.checks.iter().find(|check| check.stale).expect("a stale entry");
    assert_eq!(stale.sha256.as_deref(), Some(earlier.sha256.as_str()));
    assert_eq!(stale.report_unavailable, None);
    assert!(
        explained
            .changes
            .iter()
            .any(|change| change.action == Action::UntrustStaleCa
                && change.outcome == Outcome::Skipped),
        "{:#?}",
        explained.changes
    );

    let mut operator = Operator::default();
    let report = repair(&device.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(operator.asked, vec![Action::UntrustStaleCa]);
    assert_eq!(report.changes[0].outcome, Outcome::Done);
    assert_eq!(
        device.trust.calls(),
        vec![format!("untrust {}", earlier.sha256)]
    );
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
}

/// A valid report naming the CA trusted earlier (the cache is behind):
/// it is current, so it is neither stale nor listed.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_valid_report_naming_the_trusted_ca_keeps_it() {
    let earlier = remote_ca();
    let cached = remote_ca();
    let device = device(
        &earlier,
        Some(&cached),
        Some(ServerCaReport::Current(earlier.sha256.clone())),
    );
    let mut operator = Operator::default();
    let report = repair(&device.ctx, &mut operator, Mode::Apply).await;
    assert!(report.changes.is_empty(), "{:#?}", report.changes);
    assert!(
        !report
            .checks
            .iter()
            .any(|check| check.sha256.as_deref() == Some(earlier.sha256.as_str())),
        "{:#?}",
        report.checks
    );
    assert!(device.trust.calls().is_empty());
}

/// With no remote proxy configured there is nothing to ask: a remote CA
/// trusted earlier is kept, with the reason.
#[tokio::test]
#[serial_test::parallel(env)]
async fn no_configured_remote_keeps_the_trusted_ca() {
    let earlier = remote_ca();
    let device = device(&earlier, None, None);
    let mut operator = Operator::default();
    let report = repair(&device.ctx, &mut operator, Mode::Apply).await;
    assert!(report.changes.is_empty(), "{:#?}", report.changes);
    let kept = &report.checks[0];
    assert!(!kept.stale);
    assert!(
        kept.report_unavailable
            .as_deref()
            .is_some_and(|reason| reason.contains("configured")),
        "{kept:?}"
    );
    assert_eq!(report.exit_code(), 0);
    assert!(device.trust.calls().is_empty());
}

/// `ah health` asks no server. It judges by the CA the device last verified
/// (its cache): with one cached, a different CA trusted earlier is stale;
/// with none, the earlier CA is kept and the report named unavailable.
#[test]
#[serial_test::parallel(env)]
fn health_judges_by_the_last_verified_ca_and_asks_no_server() {
    let earlier = remote_ca();
    let current = remote_ca();

    let device_with_cache = device(
        &earlier,
        Some(&current),
        Some(ServerCaReport::Unavailable("unused".into())),
    );
    let report = checks(&device_with_cache.ctx, &inspect(&device_with_cache.ctx));
    let stale = report.iter().find(|check| check.stale).expect("a stale entry");
    assert_eq!(stale.sha256.as_deref(), Some(earlier.sha256.as_str()));

    let device_without = device(
        &earlier,
        None,
        Some(ServerCaReport::Unavailable("unused".into())),
    );
    let report = checks(&device_without.ctx, &inspect(&device_without.ctx));
    assert!(!report.iter().any(|check| check.stale), "{report:#?}");
    let kept = report
        .iter()
        .find(|check| check.sha256.as_deref() == Some(earlier.sha256.as_str()))
        .expect("the earlier CA is listed");
    assert!(kept.passes(), "{kept:?}");
    assert!(
        kept.report_unavailable
            .as_deref()
            .is_some_and(|reason| reason.contains("holds no CA")),
        "{kept:?}"
    );

    for device in [&device_with_cache, &device_without] {
        let asked = device.remote.as_ref().expect("remote").asked.load(Ordering::SeqCst);
        assert_eq!(asked, 0, "ah health asks no server");
    }
}

/// The repair asks the server only when the report decides something: here
/// the only CA trusted earlier is the one the device last verified.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_report_is_asked_only_when_it_decides_something() {
    let current = remote_ca();
    let mut device = device(&current, None, None);
    let remote = Arc::new(Remote {
        cached: Some(current.pem.clone()),
        report: ServerCaReport::Unavailable("must not be asked".into()),
        asked: AtomicUsize::new(0),
    });
    device.ctx.remote = Some(remote.clone());
    let mut operator = Operator::default();
    let report = repair(&device.ctx, &mut operator, Mode::Apply).await;
    assert_eq!(remote.asked.load(Ordering::SeqCst), 0);
    assert!(report.changes.is_empty(), "{:#?}", report.changes);
    assert_eq!(report.exit_code(), 0, "{:#?}", report.checks);
}

/// A valid report that the configured `ca-sha256` pin refuses is no
/// evidence of a replacement, so nothing is removed; unlike an unavailable
/// report it is a problem: the entry fails, naming the pin, and the run
/// exits `1` with a WARNING (Q102), because launches through the remote
/// proxy are refused while the pin and the server disagree.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_report_the_pin_refuses_keeps_the_trust_and_fails_loudly() {
    let earlier = remote_ca();
    let current = remote_ca();
    let pinned = "1".repeat(64);
    let device = device(
        &earlier,
        Some(&current),
        Some(ServerCaReport::PinRefused {
            pinned: pinned.clone(),
            reported: current.sha256.clone(),
        }),
    );
    for mode in [Mode::Explain, Mode::Apply] {
        let mut operator = Operator::default();
        let report = repair(&device.ctx, &mut operator, mode).await;
        assert!(
            !report.changes.iter().any(|change| change.action == Action::UntrustStaleCa),
            "{mode:?}: no removal offered: {:#?}",
            report.changes
        );
        assert!(
            !operator.asked.contains(&Action::UntrustStaleCa),
            "{mode:?}"
        );
        let kept = report
            .checks
            .iter()
            .find(|check| check.sha256.as_deref() == Some(earlier.sha256.as_str()))
            .expect("the earlier CA is listed");
        assert!(!kept.stale, "{mode:?}: {kept:?}");
        assert_eq!(kept.trusted, Some(true), "{mode:?}");
        assert!(
            !kept.passes(),
            "{mode:?}: the refusal is a problem: {kept:?}"
        );
        assert!(
            kept.problems.iter().any(|problem| problem.contains(&pinned)
                && problem.contains("ca-sha256 pin")
                && problem.contains("no trust was removed")),
            "{mode:?}: {kept:?}"
        );
        assert!(
            kept.report_unavailable
                .as_deref()
                .is_some_and(|reason| reason.contains(&pinned)),
            "{mode:?}: {kept:?}"
        );
        assert_eq!(report.exit_code(), 1, "{mode:?}: {:#?}", report.checks);
        assert!(
            format_human(&report.checks).contains("Proxy trust: WARNING"),
            "{mode:?}"
        );
    }
    assert!(
        !device.trust.calls().iter().any(|call| call.starts_with("untrust")),
        "{:?}",
        device.trust.calls()
    );
}
