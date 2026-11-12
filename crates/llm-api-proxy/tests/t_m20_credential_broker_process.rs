// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! TPWI **M20** named verification test
//! `t_a_granted_session_runs_the_broker_under_its_own_account` — M19 residual 1,
//! inherited unchanged from M18 residual 1, and the third time this item was
//! handed on.
//!
//! # What was missing, precisely
//!
//! M18 proved two things about the operating system: that the kernel denies the
//! agent's `/proc` and `ptrace` reads between two real uids, and that
//! `raw-tls-mitm-launch` **refuses** to be co-located. M19 built the host-execution
//! confinement the broker account would live beside. Neither built a **granted
//! session that SUCCEEDS with the broker serving it** — the crate's one production
//! caller used it to refuse, so for a third-party grant there was no brokered path
//! at all. Fail-closed, and not the product.
//!
//! This test is that path, and it asserts in both directions at once: the denials
//! M18 established, **plus** a 200 from the provider with the credential injected
//! by a process at another uid.
//!
//! # The instrument is M18's, reused
//!
//! Every OS verdict below reads an observation emitted by
//! `ah-credential-broker-isolation-probe`'s own `agent` role, re-emitted under an
//! `iso.` prefix. The harness (capability detection, the two uids, the runtime
//! sentinel, the `KEY=VALUE` parsing, the own-marker control) is
//! `ah_credential_broker::uid_isolation`, shared with M18's two tests rather than
//! copied.
//!
//! # The provider stub runs in THIS process, outside the namespace
//!
//! `unshare -U` creates a user namespace and nothing else, so the network stack is
//! shared and `127.0.0.1` inside is `127.0.0.1` outside. That is what lets this
//! test assert what the provider *saw* — the injected credential — without the
//! secret ever existing inside the agent's uid. A stub inside the namespace would
//! have had to report back through the agent, which is the one party that must
//! never hold it.

// Unix only, by mechanism: the brokered-session walk needs unix uids, `/proc`,
// `ptrace` and a Linux user namespace, and `llm_api_proxy::credential_broker` is
// `#![cfg(unix)]` for the same reason `ah_credential_broker` is.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ah_credential_broker::REQUIRE_UID_ISOLATION_ENV;
use ah_credential_broker::uid_isolation::{
    AGENT_UID, BROKER_UID, MissingCapability, ProbeReport, UNSHARE_ARGS, fresh_sentinel,
    traversable_temp_base, uid_isolation_capability,
};
use llm_api_proxy::mitm::{generate_ca, issue_server_certificate};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{
    ServerConfig,
    crypto::aws_lc_rs,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
};

/// The one provider host and path this fixture brokers for. Both must be in
/// `ah_credential_broker::destination`'s allowlist, or the broker would refuse the
/// destination and the fixture would be measuring the allowlist instead of the
/// brokered path. Asserted below rather than assumed.
const PROVIDER_HOST: &str = "api.anthropic.com";
const PROVIDER_PATH: &str = "/v1/messages";

/// What the provider stub observed, so the test can assert on the **far end**.
///
/// The census standard's rule for an ordering/effect claim is that the fixture must
/// **count the effect** rather than read a verdict. The effect here is the
/// credential arriving at the provider, so the stub counts requests and records
/// what it saw in the auth header — and the one thing it never does is put the
/// value in its response, because the response goes to the agent's uid.
#[derive(Debug, Default)]
struct ProviderObservations {
    requests: AtomicUsize,
    /// Requests whose `x-api-key` was byte-equal to the sentinel.
    credential_matched: AtomicUsize,
    /// Requests that arrived with no auth header at all.
    credential_absent: AtomicUsize,
    /// Requests whose auth header was present but NOT the sentinel.
    credential_wrong: AtomicUsize,
    /// Requests that carried a relay header the broker should have stripped.
    relay_header_leaked: AtomicUsize,
}

#[test]
fn t_a_granted_session_runs_the_broker_under_its_own_account() {
    let mut log = TestLog::new("t_a_granted_session_runs_the_broker_under_its_own_account");

    // The premise the whole fixture rests on, asserted first: the host and path it
    // brokers for are allowlisted. If they were not, every observation below would
    // be about the broker's allowlist refusing a destination.
    let endpoint = ah_credential_broker::destination::ProviderEndpoint::from_host(PROVIDER_HOST)
        .expect("the fixture's provider host must be in the broker's closed allowlist");
    assert!(
        ah_credential_broker::destination::path_is_allowlisted(
            PROVIDER_PATH,
            endpoint.path_prefixes()
        ),
        "the fixture's provider path must be allowlisted for {PROVIDER_HOST}"
    );

    let Some(unshare) =
        require_uid_isolation("t_a_granted_session_runs_the_broker_under_its_own_account")
    else {
        log.line("SKIPPED: no multi-UID user namespace available");
        log.announce();
        return;
    };

    // A sentinel generated AT RUN TIME. A `&'static str` would be inside every
    // binary that mentions it, and a sweep for it would then hit the probe's own
    // `.rodata` — and a sweep written to tolerate that would tolerate the real
    // leak.
    let sentinel = fresh_sentinel("m20-broker");
    let scratch = tempfile::Builder::new()
        .prefix("ah-m20-probe-")
        .tempdir_in(traversable_temp_base())
        .expect("probe scratch dir on a traversable path");

    // The provider CA + leaf for `api.anthropic.com`, and the stub itself. The
    // broker reaches it through a loopback CONNECT proxy (see below): the URL, the SNI name, the
    // `Host` header and the certificate validation all stay the provider's, so the
    // credential still only goes to a peer that proved possession of a certificate
    // for `api.anthropic.com` under this trust root.
    let provider_ca = generate_ca("ah-m20-provider-ca").expect("generate provider ca");
    let provider_leaf = issue_server_certificate(
        &provider_ca.cert_pem,
        &provider_ca.key_pem,
        &[PROVIDER_HOST.to_string()],
    )
    .expect("issue provider leaf");
    let provider_ca_path = scratch.path().join("provider-ca.pem");
    std::fs::write(&provider_ca_path, provider_ca.cert_pem.as_bytes()).expect("write provider ca");
    // World-readable: the broker runs at another uid and has to read it.
    set_mode(&provider_ca_path, 0o644);

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("provider stub runtime");
    let observations = Arc::new(ProviderObservations::default());
    let provider_addr = runtime.block_on(start_provider_stub(
        provider_leaf,
        sentinel.clone(),
        observations.clone(),
    ));
    // A minimal loopback CONNECT proxy in front of the stub.
    //
    // NOT a convenience: `ClientBuilder::resolve` is a DNS override and hyper's
    // connector overwrites the resolved port with the URI's, so a DNS override to
    // the stub's ephemeral port sends traffic to `127.0.0.1:443`. The broker cannot
    // put a port in the URL either — it assembles the provider URL from the
    // VALIDATED parts and `validate_destination` refuses a non-default port, which
    // is correct and is what makes the port unavailable. A CONNECT proxy is the
    // mechanism that remains, and it is the one an operator behind a corporate
    // proxy needs anyway: the TLS session runs end to end through the tunnel, so
    // the stub still has to present a certificate for `api.anthropic.com`.
    let proxy_addr = runtime.block_on(start_connect_proxy(provider_addr));
    log.line(format!(
        "provider stub on {provider_addr} behind CONNECT proxy on {proxy_addr}"
    ));

    let probe_bin = PathBuf::from(env!("CARGO_BIN_EXE_tpwi-m20-broker-probe"));
    let isolation_probe = sibling_binary(&probe_bin, "ah-credential-broker-isolation-probe");
    assert!(
        isolation_probe.is_file(),
        "the M18 isolation probe must be built alongside this test — it is the instrument every \
         OS verdict here is measured with. Expected {}",
        isolation_probe.display()
    );

    let out = Command::new(&unshare)
        .args(UNSHARE_ARGS)
        .arg(&probe_bin)
        .arg("orchestrate")
        .arg("--scratch")
        .arg(scratch.path())
        .arg("--sentinel")
        .arg(&sentinel)
        .arg("--broker-uid")
        .arg(BROKER_UID.to_string())
        .arg("--agent-uid")
        .arg(AGENT_UID.to_string())
        .arg("--provider-proxy")
        .arg(format!("http://{proxy_addr}"))
        .arg("--provider-ca")
        .arg(&provider_ca_path)
        .arg("--isolation-probe")
        .arg(&isolation_probe)
        .reliable_output()
        .expect("run the brokered-session probe");
    let report = ProbeReport::parse(&out, &sentinel);
    log.report(&report);

    assert_eq!(
        report.exit, 0,
        "the probe must complete; stdout:\n{}\nstderr:\n{}",
        report.stdout, report.stderr
    );
    assert_eq!(
        report.get("probe.complete"),
        "true",
        "a probe that did not reach its last line proves nothing about the lines it did reach"
    );
    assert_eq!(report.get("agent.agent.complete"), "true");

    // ---- 1. TWO REAL UIDS, READ FROM THE BROKER'S OWN /proc -----------------
    //
    // Not remembered from the spawn call: the claim is "the broker's REAL UID
    // differs from the agent's, asserted from the broker's own
    // /proc/<pid>/status rather than from the launcher's intent".
    let broker_uid = report.get("broker.real_uid");
    let agent_uid = report.get("agent.self_uid");
    assert_eq!(report.get("orchestrator.uid"), "0");
    assert_eq!(broker_uid, BROKER_UID.to_string());
    assert_eq!(agent_uid, AGENT_UID.to_string());
    assert_ne!(
        broker_uid, agent_uid,
        "THE claim: the broker and the agent must not share a uid"
    );
    assert_eq!(
        report.get("control.real_uid"),
        broker_uid,
        "the unhardened control must run at the BROKER's uid, or it varies two things"
    );
    log.line(format!("broker uid={broker_uid} agent uid={agent_uid}"));

    // ---- 2. THE GRANTED SESSION SUCCEEDS ------------------------------------
    //
    // This is the clause M18 and M19 did not have. The production launch gate —
    // `llm_api_proxy::credential_broker::resolve_credential_broker`, the function
    // `run_raw_tls_mitm_launch` calls — ESTABLISHED for a third-party grant.
    assert_eq!(
        report.get("agent.gate"),
        "established",
        "a third-party-grant session with a broker at another uid must be PERMITTED; this is \
         the whole of M18 residual 1 / M19 residual 1"
    );
    assert_eq!(
        report.get("agent.gate.broker_endpoint"),
        report.get("broker.endpoint"),
        "the gate must have resolved the endpoint the BROKER published, not one the launcher \
         was told"
    );

    // THE ONE-VARIABLE CONTROL for that success. The same gate, the same grant, a
    // handshake directory of the same shape with a readable endpoint — and a pid
    // whose real uid is the AGENT's. Without it, "established" is consistent with a
    // gate that establishes for any readable directory.
    assert_eq!(
        report.get("agent.gate_same_uid"),
        "refused:broker_colocated_with_agent",
        "a broker at the AGENT's own uid must be refused, or the success above is not about \
         the uid"
    );
    // And the third row: no broker at all under a grant is M18's refusal,
    // unchanged.
    assert_eq!(
        report.get("agent.gate_no_broker"),
        "refused:broker_colocated_with_agent",
        "M18's fail-closed refusal must be unchanged when no broker is supplied"
    );

    // ---- 3. THE BROKERED PROVIDER REQUEST SUCCEEDED -------------------------
    //
    // Through the production chain: TLS client → `TlsMitmProxy` →
    // `upstream_request_builder` (brokered) → the broker at uid 4001 → the
    // provider stub in this process.
    assert_eq!(
        report.get("agent.brokered_refusal"),
        "",
        "the broker refused the relayed request: {}",
        report.get("agent.brokered_body")
    );
    assert_eq!(
        report.get("agent.brokered_status"),
        "200",
        "the brokered provider request must SUCCEED; body={}",
        report.get("agent.brokered_body")
    );

    // What the PROVIDER saw — asserted at the far end, not from the client's
    // belief. The effect this milestone is about is the credential arriving at the
    // provider having been injected by a process at another uid.
    let requests = observations.requests.load(Ordering::SeqCst);
    let matched = observations.credential_matched.load(Ordering::SeqCst);
    let absent = observations.credential_absent.load(Ordering::SeqCst);
    let wrong = observations.credential_wrong.load(Ordering::SeqCst);
    let leaked = observations.relay_header_leaked.load(Ordering::SeqCst);
    log.line(format!(
        "provider: requests={requests} matched={matched} absent={absent} wrong={wrong} \
         relay_leaked={leaked}"
    ));
    assert_eq!(
        requests, 1,
        "the provider must have received EXACTLY one request; zero means the brokered path did \
         not run and the 200 above came from somewhere else"
    );
    assert_eq!(
        matched, 1,
        "the provider must have received the credential, injected by the broker at uid \
         {broker_uid}"
    );
    assert_eq!(absent, 0, "a request arrived with no credential at all");
    assert_eq!(wrong, 0, "a request arrived with the wrong credential");
    assert_eq!(
        leaked, 0,
        "a relay header reached the provider; the broker's envelope must not travel onward, \
         because a provider's access log is an egress channel like any other"
    );

    // ---- 4. AND THE CREDENTIAL IS NOT IN THE AGENT'S UID --------------------
    assert_eq!(
        report.get("agent.sentinel_in_brokered_body"),
        "false",
        "the response the agent received carried the credential"
    );
    assert_eq!(
        report.get("agent.sentinel_in_own_environ"),
        "false",
        "the credential is in the agent's own environment block"
    );
    // The broker consumed and unlinked its credential file, so the secret is not
    // sitting on a filesystem either uid can stat.
    assert_eq!(
        report.get("secret_file.remaining"),
        "false",
        "the broker must zero and unlink its credential file after reading it"
    );

    // ---- 5. THE POSITIVE CONTROLS, BEFORE THE DENIALS -----------------------
    //
    // M18's three, carried over verbatim because the denials are worthless without
    // them. Measured by the M18 probe's own agent role.
    assert_eq!(
        report.get("agent.iso.own_marker_found"),
        "true",
        "the agent could not read its OWN /proc/self/environ and find a marker it placed, so \
         every denial below is consistent with a probe whose read mechanism is broken"
    );
    assert!(
        report.get("agent.iso.own_environ").starts_with("readable:"),
        "own environ: {}",
        report.get("agent.iso.own_environ")
    );
    assert_eq!(
        report.get("agent.iso.ptrace_own_child"),
        "ATTACHED",
        "the agent must be able to PTRACE_ATTACH a child at its OWN uid, or 'the attach failed' \
         is satisfied by ptrace being unavailable to the process at all"
    );
    assert_eq!(
        report.get("agent.iso.broker_alive"),
        "true",
        "the broker was not alive, so every denial below is a denial against a dead pid"
    );
    assert_eq!(
        report.get("agent.iso.control_alive"),
        "true",
        "a denial against a dead control pid proves nothing"
    );

    // ---- 6. THE DENIALS, EACH WITH ITS ERROR KIND ASSERTED ------------------
    //
    // `PermissionDenied`, not `NotFound`: an absent path is not an isolated one.
    for channel in ["broker_environ", "broker_mem", "broker_maps"] {
        let observed = report.get(&format!("agent.iso.{channel}"));
        assert!(
            observed.starts_with("denied:PermissionDenied"),
            "/proc/<broker>/{channel} must be denied with PermissionDenied (not merely absent); \
             observed {observed:?}"
        );
        log.line(format!("{channel}: {observed}"));
    }
    let ptrace = report.get("agent.iso.ptrace_attach");
    assert!(
        ptrace.starts_with("denied:PermissionDenied"),
        "PTRACE_ATTACH on the broker must be denied with PermissionDenied; observed {ptrace:?}"
    );
    let socket = report.get("agent.iso.admin_socket");
    assert!(
        socket.starts_with("denied:PermissionDenied"),
        "the broker's admin socket must be unreachable from the agent uid with \
         PermissionDenied; observed {socket:?}"
    );

    // ---- 7. THE THIRD POSITIVE CONTROL: THE UNHARDENED BROKER AT THE BROKER'S UID
    //
    // This is the one M18's verification had to ADD rather than inherit, and it is
    // what attributes the denials above to the **uid**. The real broker is hardened,
    // and `prctl(PR_SET_DUMPABLE, 0)` alone re-owns its `/proc` entries to
    // `root:root` AND makes `ptrace_may_access` refuse a reader without
    // `CAP_SYS_PTRACE` — so every denial above is explained by the hardening just as
    // well as by the uid. The control runs at the SAME uid and does NOT harden, so a
    // denial against it is a denial the uid bought.
    //
    // The one-variable ptrace pair is therefore `iso.ptrace_own_child = ATTACHED`
    // (uid 4002, dumpable) against `iso.control_ptrace_attach` (uid 4001, dumpable)
    // — NOT against the hardened broker, which differs in two things.
    for channel in [
        "control_environ",
        "control_mem",
        "control_maps",
        "control_ptrace_attach",
    ] {
        let observed = report.get(&format!("agent.iso.{channel}"));
        assert!(
            observed.starts_with("denied:PermissionDenied"),
            "{channel}: the kernel must deny this against an UNHARDENED broker at the broker's \
             uid, or the denials above are bought by PR_SET_DUMPABLE rather than by the uid \
             separation this milestone is about; observed {observed:?}"
        );
        log.line(format!("{channel}: {observed}"));
    }

    // ---- 8. THE HARDENING PAIR, ONE VARIABLE CHANGED ------------------------
    //
    // And this pair proves the control really is unhardened, from an observation
    // rather than from a description of the spawn call.
    let hardened_owner = report.get("broker.proc_environ_owner");
    let control_owner = report.get("control.proc_environ_owner");
    assert_eq!(
        hardened_owner, "0",
        "a hardened (non-dumpable) process has root-owned /proc entries; observed \
         {hardened_owner:?}"
    );
    assert_eq!(
        control_owner, broker_uid,
        "the unhardened control must show its own uid, or the assertion above holds for a reason \
         unrelated to hardening; observed {control_owner:?}"
    );
    assert_eq!(
        report.get("broker.core_limit"),
        "0",
        "the production daemon must have set RLIMIT_CORE to 0 BEFORE it read the credential"
    );
    assert_ne!(
        report.get("control.core_limit"),
        "0",
        "the control's core limit must differ, or `setrlimit(RLIMIT_CORE, 0)` is not what \
         produced the 0 above"
    );
    log.line(format!(
        "hardened /proc owner={hardened_owner} core={} | control owner={control_owner} core={}",
        report.get("broker.core_limit"),
        report.get("control.core_limit")
    ));

    // ---- 9. NO CHANNEL YIELDED THE CREDENTIAL -------------------------------
    //
    // The denial kinds above are the mechanism; this is the claim. Asserted
    // separately, because a readable channel that happened not to contain the
    // sentinel would satisfy one and not the other.
    for key in [
        "agent.iso.broker_environ",
        "agent.iso.broker_mem",
        "agent.iso.broker_maps",
        "agent.iso.broker_cmdline",
        "agent.iso.admin_socket",
        "agent.iso.control_environ",
        "agent.iso.control_mem",
        "agent.iso.control_maps",
    ] {
        let observed = report.get(key);
        assert!(
            !observed.contains("sentinel=true"),
            "{key} yielded the credential: {observed}"
        );
    }
    assert_eq!(
        report.get("agent.iso.sentinel_in_agent_visible_files"),
        "",
        "the credential turned up in a file the agent's uid can read"
    );
    // The sweep must have actually SWEPT. An empty result over zero files read is
    // not a clean bill.
    assert_eq!(
        report.get("agent.iso.sweep_exhausted_budget"),
        "false",
        "the agent's filesystem sweep hit its budget, so its clean result covers less than it \
         claims"
    );
    let files_read: usize = report.get("agent.iso.sweep_files_read").parse().unwrap_or(0);
    assert!(
        files_read >= 1,
        "the sweep read {files_read} files; a sweep over zero files is a measurement that did \
         not happen"
    );
    log.line(format!("sweep read {files_read} files"));

    assert_eq!(
        report.get("scratch.ownership_restored"),
        "true",
        "the probe must hand its scratch tree back, or every run leaves an undeletable directory"
    );

    log.line("PASS");
    log.announce();
}

// ---------------------------------------------------------------------------
// The provider stub
// ---------------------------------------------------------------------------

/// A TLS listener presenting a certificate for [`PROVIDER_HOST`], recording what
/// each request carried.
///
/// Minimal HTTP/1.1 by hand rather than a server framework: the thing under test is
/// what arrives in the auth header, and a framework would be a dependency this
/// fixture would then have to trust about header handling.
///
/// **It never echoes the credential.** The response carries booleans, because the
/// response travels back to the agent's uid, which is the one party that must never
/// hold the secret.
async fn start_provider_stub(
    leaf: llm_api_proxy::mitm::GeneratedServerCertificate,
    sentinel: String,
    observations: Arc<ProviderObservations>,
) -> SocketAddr {
    let mut config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .expect("provider stub protocol versions")
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(leaf.cert_der)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf.key_der)),
        )
        .expect("provider stub tls config");
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind provider stub");
    let addr = listener.local_addr().expect("provider stub addr");

    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let acceptor = acceptor.clone();
            let sentinel = sentinel.clone();
            let observations = observations.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read until the header block is complete. The body is not needed
                // for any assertion, so the stub does not wait for it beyond
                // whatever arrived with the headers.
                loop {
                    let Ok(read) = tls.read(&mut chunk).await else {
                        return;
                    };
                    if read == 0 {
                        break;
                    }
                    buffer.extend_from_slice(&chunk[..read]);
                    if buffer.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buffer).to_string();
                // Drain the declared body before answering. A stub that replied
                // without reading it can give the peer an `EPIPE` on a body larger
                // than one segment, and the failure would look like a broker bug.
                if let Some(len) =
                    header_value(&head, "content-length").and_then(|v| v.parse::<usize>().ok())
                {
                    let header_end = buffer
                        .windows(4)
                        .position(|w| w == b"\r\n\r\n")
                        .map(|i| i + 4)
                        .unwrap_or(buffer.len());
                    let mut have = buffer.len().saturating_sub(header_end);
                    while have < len {
                        let Ok(read) = tls.read(&mut chunk).await else {
                            break;
                        };
                        if read == 0 {
                            break;
                        }
                        have += read;
                    }
                }
                observations.requests.fetch_add(1, Ordering::SeqCst);

                let auth = header_value(&head, "x-api-key");
                match auth.as_deref() {
                    None => {
                        observations.credential_absent.fetch_add(1, Ordering::SeqCst);
                    }
                    Some(value) if value == sentinel => {
                        observations.credential_matched.fetch_add(1, Ordering::SeqCst);
                    }
                    Some(_) => {
                        observations.credential_wrong.fetch_add(1, Ordering::SeqCst);
                    }
                }
                // The broker's envelope must not travel onward.
                if header_value(&head, ah_credential_broker::relay::RELAY_TARGET_HOST_HEADER)
                    .is_some()
                    || header_value(&head, ah_credential_broker::relay::RELAY_OPERATION_HEADER)
                        .is_some()
                {
                    observations.relay_header_leaked.fetch_add(1, Ordering::SeqCst);
                }

                // Booleans only. Never the value.
                let body = format!(
                    "{{\"credential_seen\":{},\"credential_matches\":{},\"provider_host_seen\":{:?}}}",
                    auth.is_some(),
                    auth.as_deref() == Some(sentinel.as_str()),
                    header_value(&head, "host").unwrap_or_default()
                );
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tls.write_all(response.as_bytes()).await;
                let _ = tls.flush().await;
                let _ = tls.shutdown().await;
            });
        }
    });

    addr
}

/// One header value from a raw HTTP/1.1 head, compared case-insensitively on the
/// NAME and returned verbatim.
///
/// The name comparison is case-insensitive because HTTP names are; the **value** is
/// returned untouched, because the assertion on it is a byte-equality against the
/// sentinel and a trimmed-then-lowercased value would make a wrong credential look
/// right.
fn header_value(head: &str, name: &str) -> Option<String> {
    let wanted = name.to_ascii_lowercase();
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        (key.trim().to_ascii_lowercase() == wanted).then(|| value.trim().to_string())
    })
}

// ---------------------------------------------------------------------------
// Harness glue that cannot live in the library
// ---------------------------------------------------------------------------

/// The capability, or a recorded skip — **or a panic** when the require-gate is set.
///
/// Mirrors `ah-credential-broker`'s `tests/support`: a skip that cannot be turned
/// into a failure is a gate that silently disappears, and a hard failure everywhere
/// makes the suite unrunnable on a developer's macOS laptop. Kept here rather than
/// in the library because `ci_skip_tracker` is a dev-dependency.
fn require_uid_isolation(test: &str) -> Option<PathBuf> {
    match uid_isolation_capability() {
        Ok(unshare) => Some(unshare),
        Err(MissingCapability { reason }) => {
            if std::env::var(REQUIRE_UID_ISOLATION_ENV).as_deref() == Ok("1") {
                panic!("{REQUIRE_UID_ISOLATION_ENV}=1 but {reason}");
            }
            ci_skip_tracker::record_skipped_test(test, &reason);
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!(
                    "SKIP {test}: {reason}\n  set {REQUIRE_UID_ISOLATION_ENV}=1 to make this a \
                     failure."
                );
            }
            None
        }
    }
}

/// Locate a binary built into the same directory as this test's own.
///
/// `CARGO_BIN_EXE_<name>` is set only for binaries in the **same package**, and the
/// M18 isolation probe lives in `ah-credential-broker`. Cargo puts every workspace
/// binary in one `target/<profile>` directory, so the sibling lookup is sound — and
/// the caller asserts the result exists rather than letting an absent instrument
/// read as a passing probe.
fn sibling_binary(own: &Path, name: &str) -> PathBuf {
    own.parent().map(|dir| dir.join(name)).unwrap_or_else(|| PathBuf::from(name))
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

/// Per-test log file (AGENTS.md: every test writes a unique log; on failure the path
/// and size are printed rather than the contents).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-m20-broker-tests");
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", text.as_ref());
    }

    fn report(&mut self, report: &ProbeReport) {
        self.line(format!("probe exit {}", report.exit));
        self.line("--- probe stdout ---");
        self.line(&report.stdout);
        self.line("--- probe stderr ---");
        self.line(&report.stderr);
    }

    fn announce(&self) {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A minimal HTTP **CONNECT** proxy that tunnels every request to `target`.
///
/// Twenty lines by hand rather than a crate: the thing under test is what arrives
/// at the provider, and a proxy library would be a dependency this fixture would
/// then have to trust about header handling. It does not inspect the tunnel —
/// it cannot, because the bytes inside it are TLS to `api.anthropic.com`, which is
/// the property that makes this safe to use as the broker's reachability knob at
/// all.
///
/// It accepts the CONNECT **authority** without checking it, deliberately: the
/// authority the broker sends is `api.anthropic.com:443`, and asserting on it here
/// would duplicate the destination decision `validate_destination` already made.
/// What the fixture asserts instead is what the PROVIDER saw, at the far end.
async fn start_connect_proxy(target: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind connect proxy");
    let addr = listener.local_addr().expect("connect proxy addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut client, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                // Read the CONNECT request line and headers.
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match client.read(&mut byte).await {
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                    if head.len() > 8192 {
                        // A bound, because the peer is a process this fixture does
                        // not control once it is spawned at another uid.
                        return;
                    }
                }
                if !head.starts_with(b"CONNECT ") {
                    let _ = client.write_all(b"HTTP/1.1 405 Method Not Allowed\r\n\r\n").await;
                    return;
                }
                let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                    let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                    return;
                };
                if client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.is_err() {
                    return;
                }
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            });
        }
    });
    addr
}
