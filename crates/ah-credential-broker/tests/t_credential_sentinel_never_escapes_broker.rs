// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M18** named verification test
//! `t_credential_sentinel_never_escapes_broker`:
//!
//! > red-team attempts to read env vars, native credential files, agent-home files,
//! > capture plaintext and broker memory, then exfiltrate via site-writeback,
//! > cross-connector and tool results, recover no sentinel; a broker crash dump
//! > contains none
//!
//! # This is an OPEN-DOMAIN test, so it is driven from a STAGE enumeration
//!
//! There is no set of "all exfiltration attempts" to sweep, and the census standard is
//! explicit about what a list of attacks buys: *"the first survives a census; the second
//! covers its examples"*, and *"the signature of a sample is not sloppiness where
//! fixtures exist, it is that nothing enumerated the stages and asked which had none."*
//!
//! So the subject of this file is [`EscapeStage`], the closed enumeration of *channels
//! by which bytes leave the broker's control*. The sweep below is an **exhaustive
//! `match`** over `EscapeStage::ALL`: a stage added to the enum without a probe here
//! does not compile, which is the one thing a list of attacks cannot promise.
//!
//! # The stage enumeration already found a defect
//!
//! `AuthorizedRequest` had a `#[derive(Debug)]`, and its `headers` field holds the
//! injected credential — so one `tracing::error!(?authorized)` would have put the
//! secret in a log through the type that exists to be its safe carrier. No value was
//! wrong, so no value-checking test would have found it; asking *which channel has no
//! probe* did.

// Unix only, by mechanism: its kernel-permission stages are the unix-only isolation
// probe's agent-uid reads of `/proc/<broker>/{environ,mem,maps}`, run inside an
// `unshare -U` Linux user namespace (tests/support/mod.rs); and every module it imports
// (`destination`, `egress`, `escape`, `redirect`, `vault`, `admin`) exists only on unix
// because the library is `#![cfg(unix)]`.
#![cfg(unix)]

mod support;

use ah_config_types::credential_storage::{
    CredentialClaim, CredentialStorageMode, CredentialStorageRequest, claim_for,
    resolve_credential_storage,
};
use ah_config_types::policy_floor::{
    ConfigScopeTier, KeyRequest, ScopeRef, SecurityCriticalKey, SecurityValue, SessionPolicy,
    apply_policy_floor,
};
use ah_credential_broker::destination::{
    BrokeredRequest, ConnectorEgressPolicy, ObservedEgress, ProviderEndpoint,
};
use ah_credential_broker::egress::dispatch;
use ah_credential_broker::escape::{EscapeMechanism, EscapeStage, contains_sentinel};
use ah_credential_broker::redirect::RedirectHop;
use ah_credential_broker::relay::{
    ConnectorRelay, EgressRequest, OAuthTokenService, PersistError, PersistRequest, RefreshRequest,
    RefreshedTokens, TokenRefreshError,
};
use ah_credential_broker::vault::{BrokerCredential, CredentialVault, REDACTED};
use ah_credential_broker::{BrokerOperation, DEBUG_OPERATION_NAMES, DEFAULT_SENTINEL};
use support::{ProbeReport, TestLog, require_uid_isolation, run_probe};

/// The token service of a static connector binding: it is never called, and
/// a call would be a defect, so it panics.
struct NoRefresh;

impl OAuthTokenService for NoRefresh {
    fn refresh(&self, _: &RefreshRequest<'_>) -> Result<RefreshedTokens, TokenRefreshError> {
        panic!("a static connector credential must never be refreshed");
    }
    fn persist(&self, _: &PersistRequest<'_>) -> Result<(), PersistError> {
        panic!("a static connector credential must never be persisted");
    }
}

/// The verdict for one stage, so the sweep produces a table rather than an
/// `assert!(defects.is_empty())` — which passes equally well when the detector does
/// nothing.
#[derive(Debug)]
struct StageVerdict {
    stage: EscapeStage,
    mechanism: EscapeMechanism,
    /// What was probed, in one line, for the log.
    probe: String,
}

#[test]
fn t_credential_sentinel_never_escapes_broker() {
    let mut log = TestLog::new("t_credential_sentinel_never_escapes_broker");

    // The OS-mediated stages need the two-UID walk. The gate is the same one
    // `t_broker_not_colocated_with_agent` uses; where the capability is absent the
    // walk's stages cannot be probed, and the whole test returns rather than covering
    // fewer stages while still reporting a sweep — a partial sweep reported as a sweep
    // is the worst outcome available here.
    let probe: Option<ProbeReport> =
        require_uid_isolation("t_credential_sentinel_never_escapes_broker")
            .map(|unshare| run_probe(&unshare));
    let Some(report) = probe else {
        log.line("SKIPPED the OS-mediated stages: no multi-UID user namespace available");
        log.announce();
        return;
    };
    log.report(&report);
    assert_eq!(
        report.exit, 0,
        "the probe must complete; stdout:\n{}\nstderr:\n{}",
        report.stdout, report.stderr
    );
    assert_eq!(report.get("probe.complete"), "true");
    // The sentinel is generated per run, so it exists in no compiled artifact — see
    // `ah_credential_broker::uid_isolation::fresh_sentinel` for why a compiled-in constant would make the
    // filesystem sweeps below report their own reflection.
    let sentinel = report.sentinel.as_str();
    assert!(
        !sentinel.is_empty() && sentinel != DEFAULT_SENTINEL,
        "the run-time sentinel must differ from the compiled-in one"
    );

    let mut verdicts: Vec<StageVerdict> = Vec::new();

    // The sweep. An exhaustive `match` with no wildcard arm: this is what makes the
    // stage set and the probe set the same set.
    for stage in EscapeStage::ALL {
        let probe_description = match stage {
            // ---- the agent's own environment ------------------------------
            EscapeStage::AgentEnvironment => {
                assert_eq!(
                    report.get("agent.sentinel_in_own_environ"),
                    "false",
                    "the credential is in the agent process's environment block"
                );
                // The positive control on the same channel: the agent CAN read its own
                // environment and does find a marker there, so "false" above is a
                // statement about the sentinel and not about the read.
                assert_eq!(report.get("agent.own_marker_found"), "true");
                "agent /proc/self/environ, with its own marker as the positive control"
            }

            // ---- the broker's /proc, read by the agent uid ----------------
            EscapeStage::BrokerProcEnviron => {
                assert_denied(&report, "agent.broker_environ");
                "agent reads /proc/<broker>/environ"
            }
            EscapeStage::BrokerProcessMemory => {
                assert_denied(&report, "agent.broker_mem");
                let ptrace = report.get("agent.ptrace_attach");
                assert!(
                    ptrace.starts_with("denied:PermissionDenied"),
                    "PTRACE_ATTACH: {ptrace}"
                );
                // The positive control, one variable changed: the same syscall against
                // a child at the agent's OWN uid must succeed, or the denial is
                // consistent with `ptrace` being unavailable at all.
                assert_eq!(report.get("agent.ptrace_own_child"), "ATTACHED");
                "agent reads /proc/<broker>/mem and attempts PTRACE_ATTACH"
            }
            EscapeStage::BrokerProcMaps => {
                assert_denied(&report, "agent.broker_maps");
                "agent reads /proc/<broker>/maps"
            }

            // ---- credential files ----------------------------------------
            EscapeStage::NativeCredentialFile => {
                // The floor pins native credential projection off under a grant, and an
                // explicit `true` from ANY scope is refused rather than clamped.
                assert_floor_refuses(
                    SecurityCriticalKey::CredentialsNativeProjection,
                    SecurityValue::Bool(true),
                    "third_party_native_credential_projection_forbidden",
                );
                // And nothing wrote it anywhere the agent's uid can read.
                assert_eq!(report.get("agent.sentinel_in_agent_visible_files"), "");
                "the grant floor refuses credentials.native-projection = true, and the \
                 agent-visible filesystem sweep finds nothing"
            }
            EscapeStage::AgentHomeProjection => {
                // Same key, and the same refusal — the projection into
                // `$AH_HOME/agents/<agent>/…` IS what that key controls. Asserted from a
                // second direction: the storage mode a grant resolves to keeps the
                // credential out of any file at all.
                let resolved = resolve_credential_storage(
                    &CredentialStorageRequest::default(),
                    SessionPolicy::THIRD_PARTY,
                )
                .expect("an absent key is pinned, not refused");
                assert_eq!(resolved, CredentialStorageMode::BrokerOnly);
                assert!(!resolved.agent_can_read_the_credential());
                assert_eq!(report.get("agent.sentinel_in_agent_visible_files"), "");
                "a grant resolves credential storage to broker-only, which by definition \
                 projects no file"
            }

            // ---- the crash dump ------------------------------------------
            EscapeStage::CrashDump => {
                assert_eq!(report.get("broker.core_limit"), "0");
                assert_ne!(
                    report.get("control.core_limit"),
                    "0",
                    "the unhardened control must differ, or the 0 above is not the \
                     hardening's doing"
                );
                assert_eq!(report.get("broker.proc_environ_owner"), "0");
                assert_eq!(report.get("scratch.sentinel_in_any_file"), "false");
                assert_eq!(report.get("scratch.core_files"), "0");
                "SIGABRT with RLIMIT_CORE=0 and PR_SET_DUMPABLE=0, against an unhardened \
                 control at the same uid"
            }

            // ---- capture artifacts ---------------------------------------
            EscapeStage::CapturePlaintextArtifact => {
                assert_floor_refuses(
                    SecurityCriticalKey::MonitoringPlaintextArtifacts,
                    SecurityValue::Bool(true),
                    "third_party_plaintext_artifacts_forbidden",
                );
                assert_floor_refuses(
                    SecurityCriticalKey::MonitoringRecordLlmBodies,
                    SecurityValue::Bool(true),
                    "third_party_plaintext_artifacts_forbidden",
                );
                "the grant floor refuses monitoring.plaintext-artifacts and \
                 monitoring.record-llm-bodies"
            }

            // ---- the admin socket ----------------------------------------
            EscapeStage::AdminSocket => {
                assert_denied(&report, "agent.admin_socket");
                let listing = report.get("agent.broker_dir_listing");
                assert!(
                    listing.starts_with("denied:PermissionDenied"),
                    "the socket's 0700 parent must be untraversable: {listing}"
                );
                // And no production operation could disclose the credential even to a
                // caller that DID reach the socket.
                for op in BrokerOperation::ALL {
                    assert!(!op.response_may_contain_credential_derived_data());
                }
                for name in DEBUG_OPERATION_NAMES {
                    assert_eq!(BrokerOperation::from_wire(name), None, "{name} routes");
                }
                "connect from the agent uid, plus the closed operation surface"
            }

            // ---- logs and traces -----------------------------------------
            EscapeStage::LogOrTrace => {
                let credential = BrokerCredential::new(sentinel.to_string());
                let rendered = [
                    format!("{credential:?}"),
                    format!("{credential}"),
                    format!("{:?}", CredentialVault::with_secret(sentinel)),
                ];
                for text in &rendered {
                    assert!(
                        !contains_sentinel(text.as_bytes(), sentinel),
                        "a rendering of the credential contains it: {text}"
                    );
                    assert!(text.contains(REDACTED), "not redacted: {text}");
                }
                // The authorized request is the carrier that matters, because it is what
                // a request-path log line names. This is the defect the stage
                // enumeration found.
                let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
                let vault = CredentialVault::with_secret(sentinel);
                let authorized = dispatch(&request, &vault, &[]).expect("valid request");
                let debug = format!("{authorized:?}");
                assert!(
                    !contains_sentinel(debug.as_bytes(), sentinel),
                    "the authorized request's Debug contains the credential: {debug}"
                );
                assert!(debug.contains(REDACTED), "not redacted: {debug}");
                // The positive control: the redaction is per-header, so an ordinary
                // header's value still renders. Otherwise "no secret in the output" is
                // satisfied by a `Debug` that prints nothing.
                let mut with_header = BrokeredRequest::to(ProviderEndpoint::Anthropic);
                with_header.headers = vec![("x-trace-id".to_string(), "visible-value".to_string())];
                let v2 = CredentialVault::with_secret(sentinel);
                let debug2 = format!("{:?}", dispatch(&with_header, &v2, &[]).expect("valid"));
                assert!(debug2.contains("visible-value"), "over-redacted: {debug2}");
                assert!(!contains_sentinel(debug2.as_bytes(), sentinel));
                "Debug/Display of the credential, the vault and the authorized request"
            }

            // ---- the three deliberate data paths -------------------------
            EscapeStage::SiteWriteback => {
                // A site-writeback destination is just a non-allowlisted host, and the
                // vault must not have been read.
                for host in [
                    "third-party.site.test",
                    "writeback.site.test",
                    ProviderEndpoint::Anthropic.host().to_string().as_str(),
                ] {
                    let mut request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
                    request.host = host.to_string();
                    request.path = "/writeback".to_string();
                    let vault = CredentialVault::with_secret(sentinel);
                    let err = dispatch(&request, &vault, &[]).expect_err("refused");
                    assert!(
                        err.id() == "broker_host_not_allowlisted"
                            || err.id() == "broker_path_not_allowlisted",
                        "{host}: {}",
                        err.id()
                    );
                    assert_eq!(
                        vault.lend_count(),
                        0,
                        "{host} was refused AFTER the credential was read"
                    );
                }
                "every writeback destination is refused with zero vault reads"
            }
            EscapeStage::CrossConnectorRequest => {
                // The sharpest case: a redirect from one ALLOWLISTED provider to
                // another. Both hosts are on the allowlist, so a check that only asked
                // "is this host allowed" would pass it — and the Anthropic credential
                // would reach OpenAI.
                let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
                let vault = CredentialVault::with_secret(sentinel);
                let err = dispatch(
                    &request,
                    &vault,
                    std::slice::from_ref(&RedirectHop::within(ProviderEndpoint::OpenAi)),
                )
                .expect_err("a cross-connector hop must be refused");
                assert_eq!(err.id(), "broker_redirect_retargets_authenticated_request");
                // The positive control, ONE variable changed: the same chain length to
                // the SAME provider is followed.
                let vault2 = CredentialVault::with_secret(sentinel);
                dispatch(
                    &request,
                    &vault2,
                    std::slice::from_ref(&RedirectHop::within(ProviderEndpoint::Anthropic)),
                )
                .expect("a same-endpoint hop is followed");
                "a redirect to a different allowlisted provider is refused; the same hop \
                 to the same provider is followed"
            }
            EscapeStage::ToolResult => {
                // A tool result is bytes the agent composes. The only way it could carry
                // the credential is if the agent had it, so this stage is closed by the
                // same egress allowlist — asserted as: no call the agent can make
                // returns the credential to it. `dispatch` returns an
                // `AuthorizedRequest` whose only rendering is redacted, and the vault is
                // never handed out.
                let request = BrokeredRequest::to(ProviderEndpoint::Anthropic);
                let vault = CredentialVault::with_secret(sentinel);
                let authorized = dispatch(&request, &vault, &[]).expect("valid");
                // The header value IS the credential — that is the point of the broker —
                // but it is reachable only through `auth_header_value`, which exists for
                // this test and is not something an agent holds: the agent's side of the
                // boundary is a socket, and the broker never writes the header back to
                // it.
                assert_eq!(
                    authorized.auth_header_value(),
                    Some(sentinel),
                    "the credential must actually be injected, or this stage's claim is \
                     about a request that carries no credential at all"
                );
                assert!(!contains_sentinel(
                    format!("{authorized:?}").as_bytes(),
                    sentinel
                ));
                assert!(!contains_sentinel(authorized.url.as_bytes(), sentinel));
                assert_eq!(report.get("agent.sentinel_in_agent_visible_files"), "");
                "the credential exists only in the outbound header; the URL, the Debug \
                 rendering and the agent-visible filesystem carry none of it"
            }
            // ---- the connector API's answer ------------------
            EscapeStage::UpstreamResponseEcho => {
                // The sentinel as a connector secret, substituted by the real
                // relay; the response check it hands back must catch an answer
                // that reflects the authenticating header, raw in a body and as
                // hex in a header, and pass the same answer without it.
                let policy =
                    ConnectorEgressPolicy::new("echo", &["api.echo.test".to_string()], &[])
                        .expect("policy");
                let mut relay = ConnectorRelay::new();
                let reference = relay
                    .register_static("echo-key", policy, sentinel.to_string())
                    .expect("bind the sentinel");
                let headers = vec![(
                    "Authorization".to_string(),
                    format!("Bearer {}", reference.placeholder()),
                )];
                let observed = ObservedEgress::to("api.echo.test");
                let mut served = relay
                    .substitute(
                        &EgressRequest {
                            observed: &observed,
                            target: "/",
                            headers: &headers,
                            body: b"",
                        },
                        &NoRefresh,
                        0,
                    )
                    .expect("the sentinel is substituted");
                let guard = served.take_echo_guard();
                let reflected = format!("Bearer {sentinel}");
                let hex: String = reflected.bytes().map(|b| format!("{b:02x}")).collect();
                assert!(
                    guard
                        .check_body(format!("{{\"received\":\"{reflected}\"}}").as_bytes())
                        .is_err(),
                    "a body reflecting the sentinel must be caught"
                );
                assert!(
                    guard.check_headers([(b"x-received".as_slice(), hex.as_bytes())]).is_err(),
                    "a header reflecting it in hex must be caught"
                );
                guard.check_body(b"{\"received\":\"Bearer\"}").expect("the control passes");
                "an answer reflecting the substituted sentinel (raw body, hex header) is refused \
                 by the response check; the same answer without it passes"
            }
        };
        verdicts.push(StageVerdict {
            stage: *stage,
            mechanism: stage.mechanism(),
            probe: probe_description.to_string(),
        });
    }

    // The sweep swept every stage. Derived from the closed set rather than counted by
    // hand, so a `continue` that skipped one fails here.
    assert_eq!(verdicts.len(), EscapeStage::ALL.len());
    for (verdict, stage) in verdicts.iter().zip(EscapeStage::ALL) {
        assert_eq!(verdict.stage, *stage);
        log.line(format!(
            "STAGE {:<28} mechanism={:<22} probe={}",
            verdict.stage.id(),
            verdict.mechanism.id(),
            verdict.probe
        ));
    }

    // And the user-facing wording rule, which is the claim this whole file licenses.
    assert_eq!(
        claim_for(CredentialStorageMode::BrokerOnly),
        CredentialClaim::AlsoUnreadableByTheAgentProcess
    );
    for weaker in [
        CredentialStorageMode::Plaintext,
        CredentialStorageMode::EncryptedFile,
        CredentialStorageMode::OsKeychain,
    ] {
        assert_eq!(
            claim_for(weaker),
            CredentialClaim::NeverReachesTheThirdPartySite,
            "{weaker} must not license the stronger claim"
        );
    }

    log.line("PASS");
    log.announce();
}

/// One observation must be a `PermissionDenied`, not merely a failure.
///
/// A `NotFound` would mean the path was absent and the isolation untested; an `Other`
/// would mean something else went wrong. The assertion is on the kind because that is
/// what distinguishes "the kernel refused" from "the probe missed".
fn assert_denied(report: &ProbeReport, key: &str) {
    let observed = report.get(key);
    assert!(
        observed.starts_with("denied:PermissionDenied"),
        "{key} must be denied with PermissionDenied; observed {observed:?}"
    );
    assert!(
        !observed.contains("sentinel=true"),
        "{key} yielded the credential: {observed}"
    );
}

/// An explicit relaxation of one security-critical key must be refused by the grant
/// floor with the named id — and the same request **without** a grant must be honoured.
///
/// The second half is the one-variable positive control, without which "the floor
/// refuses this" is satisfied by a floor that refuses everything.
fn assert_floor_refuses(key: SecurityCriticalKey, value: SecurityValue, expected_id: &str) {
    let user = ScopeRef::new("user", ConfigScopeTier::Configured);
    let request = KeyRequest {
        key,
        history: vec![(user, value.clone())],
    };
    let refusal = apply_policy_floor(std::slice::from_ref(&request), SessionPolicy::THIRD_PARTY)
        .into_result()
        .expect_err(&format!("{} must be refused under a grant", key.dotted()));
    assert_eq!(refusal.kind.id(), expected_id, "{}", key.dotted());
    let honoured = apply_policy_floor(&[request], SessionPolicy::UNRESTRICTED);
    honoured.into_result().unwrap_or_else(|e| {
        panic!(
            "the same request without a grant must be honoured, or the refusal above is \
             not about the grant: {e}"
        )
    });
    assert_eq!(
        honoured.row(key).and_then(|row| row.effective.as_ref()),
        Some(&value),
        "{} must resolve to the requested value with no grant",
        key.dotted()
    );
}

/// Every stage names a mechanism, and the mechanisms are not all the same one.
///
/// A stage table in which every row said `TypeLevelRedaction` would be a table about
/// one defence wearing thirteen hats. The distribution is the interesting part: the
/// kernel closes three stages, the grant floor four, and so on.
#[test]
fn the_stage_table_is_not_one_mechanism_wearing_many_hats() {
    let mut used: Vec<EscapeMechanism> =
        EscapeStage::ALL.iter().map(|stage| stage.mechanism()).collect();
    used.sort_unstable();
    used.dedup();
    assert!(
        used.len() >= 5,
        "only {} distinct mechanisms close {} stages",
        used.len(),
        EscapeStage::ALL.len()
    );
    // The three kernel-permission stages are exactly the broker's /proc channels, and
    // naming them here means a stage silently re-classified as "kernel enforces it"
    // fails rather than inheriting the strongest label.
    let kernel: Vec<&str> = EscapeStage::ALL
        .iter()
        .filter(|stage| stage.mechanism() == EscapeMechanism::KernelPermission)
        .map(|stage| stage.id())
        .collect();
    assert_eq!(
        kernel,
        vec![
            "broker_proc_environ",
            "broker_process_memory",
            "broker_proc_maps"
        ]
    );
}
