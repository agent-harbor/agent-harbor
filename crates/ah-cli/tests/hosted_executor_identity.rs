// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor identity on a live connection (Batch K1 of the executor
//! identity-key hardening; `specs/Executor-Enrollment.md` §3.1 "Identity
//! domains" and §6.7.1, `specs/Durable-Execution-State-and-HA.md` §4).
//!
//! Every test runs a served, real-hosted, BYO-gated server (forced-RLS
//! PostgreSQL migrated by `ah-migrate`, the restricted request / maintenance /
//! worker / gateway logins) and an in-process executor gateway: the production
//! access-point connection handler ([`handle_executor_connection`]) on the
//! restricted gateway login and the production command-dispatch pass
//! ([`command_dispatch_worker::drain_once_concurrent`]). The executors are mTLS
//! QUIC clients presenting SVIDs chained to the deployment's executor CA.
//!
//! What the tests prove:
//!
//! - a revoked SVID's live connection is closed, and nothing is delivered on
//!   it after the revocation: no command, no credential grant;
//! - a service executor renews its SVID over the existing rotation path and
//!   keeps its live connection past the old certificate's expiry;
//! - a per-session VM's identity (the bootstrap scope `/vm-sessions/launch`
//!   mints) never joins the organization's executor pool: another member's
//!   task is never placed on it, and the gateway delivers it nothing but its
//!   own session's work;
//! - a renewal and a revocation of one identity serialize, so no renewed
//!   serial outlives a revocation, and a renewal proof is spent by its
//!   statement, so a malleated copy of its signature renews nothing;
//! - the dedicated gateway issues recording-upload tokens for live placements
//!   on the asking executor through the session-placement predicate, and its
//!   login reads no placement row.

#![allow(clippy::too_many_lines)]

// The hosted gateway harness (`Hosted`, `Link`, the test CA and SVIDs, the
// sealed credential grants), shared with `guest_session_kvm_e2e.rs`.
include!("common/hosted_gateway_harness.rs");

/// The other valid encoding of an ASN.1 DER ECDSA P-256 signature `(r, s)`:
/// `(r, n - s)`, which verifies for the same statement and key (SEC 1 v2
/// §4.1.4, <https://www.secg.org/sec1-v2.pdf>; `ring` does not require a
/// low `s`). A verifier that spends the signature bytes would take it for a
/// fresh proof.
fn malleated_signature(der: &[u8]) -> Vec<u8> {
    // The order n of the P-256 group (FIPS 186-4 D.1.2.3).
    const N: [u8; 32] = [
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63,
        0x25, 0x51,
    ];
    fn integer(bytes: &[u8]) -> (&[u8], &[u8]) {
        assert_eq!(bytes[0], 0x02, "an INTEGER");
        let len = usize::from(bytes[1]);
        (&bytes[2..2 + len], &bytes[2 + len..])
    }
    fn encode(value: &[u8]) -> Vec<u8> {
        let start = value.iter().position(|byte| *byte != 0).unwrap_or(value.len() - 1);
        let mut content = value[start..].to_vec();
        if content[0] & 0x80 != 0 {
            content.insert(0, 0);
        }
        let mut out = vec![0x02, u8::try_from(content.len()).expect("short")];
        out.extend(content);
        out
    }
    assert_eq!(der[0], 0x30, "a SEQUENCE");
    let (r, rest) = integer(&der[2..]);
    let (s, _) = integer(rest);
    let mut s32 = [0u8; 32];
    let s = &s[s.len().saturating_sub(32)..];
    s32[32 - s.len()..].copy_from_slice(s);
    // n - s, big-endian, with borrow.
    let mut flipped = [0u8; 32];
    let mut borrow = 0i16;
    for i in (0..32).rev() {
        let mut digit = i16::from(N[i]) - i16::from(s32[i]) - borrow;
        borrow = 0;
        if digit < 0 {
            digit += 256;
            borrow = 1;
        }
        flipped[i] = u8::try_from(digit).expect("a byte");
    }
    assert_eq!(borrow, 0, "s < n");
    let body: Vec<u8> = [encode(r), encode(&flipped)].concat();
    let mut out = vec![0x30, u8::try_from(body.len()).expect("short")];
    out.extend(body);
    out
}

// ---------------------------------------------------------------------------
// Item 2: renewal keeps a service executor's live connection
// ---------------------------------------------------------------------------

/// A service executor renews the SVID it redeemed itself over the rotation
/// path (the production daemon renewal, `ah_cli::server::svid_renewal`) and
/// tells the gateway over its live connection, which adopts the renewed
/// serial: the connection outlives the old SVID's expiry and keeps getting
/// work. The renewal path refuses a replayed proof (byte for byte, or under
/// the other valid encoding of its ECDSA signature), a stale one, one signed
/// by another key and a certificate the deployment's CA did not sign.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_service_executor_renews_its_svid_and_keeps_its_connection() {
    let hosted = Hosted::new("renewal-keeps-connection").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "svc").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;

    // The daemon's identity directory, as its bootstrap redemption wrote it.
    let identity_dir = tempfile::tempdir().expect("identity dir");
    std::fs::write(
        identity_dir.path().join("cert.pem"),
        cert_pem(&svid.cert_der),
    )
    .expect("write the certificate");
    std::fs::write(identity_dir.path().join("key.pem"), key_pem(&svid.key_der))
        .expect("write the key");
    std::fs::write(identity_dir.path().join("ca.pem"), hosted.ca.cert.pem()).expect("write the CA");
    let identity = ah_cli::server::svid_renewal::RenewableIdentity::in_identity_dir(
        identity_dir.path(),
        hosted.base.clone(),
        org.org_id.clone(),
    );
    let renewed = identity.renew().await.expect("the daemon renews its SVID");
    ah_cli::server::svid_renewal::announce(&link.connection, &renewed.serial_hex)
        .await
        .expect("the gateway adopts the renewed SVID");
    let lease_serial = ExecutorGatewayStore::new(&hosted.admin)
        .get(DEFAULT_CELL_ID, &executor_id, &org.org_id)
        .await
        .expect("read the lease")
        .and_then(|lease| lease.svid_serial);
    let on_disk = std::fs::read_to_string(identity_dir.path().join("cert.pem")).expect("cert");

    // The old SVID expires.
    sqlx::query("UPDATE issued_svids SET expires_at = $1 WHERE serial_hex = $2")
        .bind(chrono::Utc::now().timestamp() - 1)
        .bind(&svid.serial_hex)
        .execute(&hosted.admin)
        .await
        .expect("expire the old SVID");
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    let session_id = format!("k1-after-renewal-{}", uniq());
    let after = if closed {
        None
    } else {
        let command = hosted
            .enqueue(
                &org.org_id,
                &executor_id,
                &session_id,
                "get_session_diff",
                json!({ "session_id": session_id }),
                None,
            )
            .await;
        Some(timeout(Duration::from_secs(20), link.wait_delivered(&command)).await.is_ok())
    };

    // The refusals.
    let renewed_svid = Svid {
        cert_der: rustls_pemfile::certs(&mut on_disk.as_bytes())
            .next()
            .expect("a certificate")
            .expect("decode")
            .as_ref()
            .to_vec(),
        key_der: rustls_pemfile::private_key(
            &mut std::fs::read_to_string(identity_dir.path().join("key.pem"))
                .expect("key")
                .as_bytes(),
        )
        .expect("decode the key")
        .expect("a key")
        .secret_der()
        .to_vec(),
        serial_hex: renewed.serial_hex.clone(),
    };
    let now = chrono::Utc::now().timestamp();
    let replayed_body = renewal_body(&org, &renewed_svid, now);
    // The same statement under the other valid encoding of its signature.
    let malleate = |body: &Value| {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD;
        let signature = b64
            .decode(body["proof"]["signature"].as_str().expect("signature"))
            .expect("base64");
        let mut body = body.clone();
        body["proof"]["signature"] = json!(b64.encode(malleated_signature(&signature)));
        body
    };
    let malleated_body = malleate(&replayed_body);
    let first = hosted.post("/api/v1/executors/enroll", None, replayed_body.clone()).await;
    let replay = hosted.post("/api/v1/executors/enroll", None, replayed_body).await;
    let malleated_replay = hosted.post("/api/v1/executors/enroll", None, malleated_body).await;
    // A malleated signature does verify: over a statement never spent, it
    // renews, so the refusal above is the replay's.
    let malleated_fresh = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            malleate(&renewal_body(&org, &renewed_svid, now + 1)),
        )
        .await;
    let stale = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            renewal_body(&org, &renewed_svid, now - 3_600),
        )
        .await;
    let other_key = issue_leaf(&hosted.ca, &executor_spiffe_id(&executor_id), &[], true);
    let wrong_key = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            renewal_body(
                &org,
                &Svid {
                    key_der: other_key.key_der,
                    ..renewed_svid.clone()
                },
                now,
            ),
        )
        .await;
    // A certificate another CA signed, repeating the live serial.
    let foreign_ca = generate_test_ca();
    let forged = {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params.subject_alt_names.push(SanType::URI(
            executor_spiffe_id(&executor_id).try_into().expect("SAN"),
        ));
        let serial: Vec<u8> = (0..renewed.serial_hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&renewed.serial_hex[i..i + 2], 16).expect("hex"))
            .collect();
        params.serial_number = Some(SerialNumber::from_slice(&serial));
        let key = KeyPair::generate().expect("key");
        let cert = params.signed_by(&key, &foreign_ca.cert, &foreign_ca.key).expect("sign");
        Svid {
            cert_der: cert.der().to_vec(),
            key_der: key.serialize_der(),
            serial_hex: renewed.serial_hex.clone(),
        }
    };
    let foreign = hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            renewal_body(&org, &forged, now),
        )
        .await;
    hosted.record(format!(
        "renewed={renewed:?} lease_serial={lease_serial:?} closed={closed} after={after:?}          first={} replay={} malleated_replay={} malleated_fresh={} stale={} wrong_key={} foreign={}",
        first.status,
        replay.status,
        malleated_replay.status,
        malleated_fresh.status,
        stale.status,
        wrong_key.status,
        foreign.status
    ));

    assert_ne!(
        renewed.serial_hex, svid.serial_hex,
        "a renewal issues a new serial"
    );
    assert_eq!(
        lease_serial.as_deref(),
        Some(renewed.serial_hex.as_str()),
        "the gateway rebinds its lease to the renewed SVID"
    );
    assert_eq!(
        rustls_pemfile::certs(&mut on_disk.as_bytes()).count(),
        1,
        "the identity directory holds the renewed certificate"
    );
    assert!(
        !closed,
        "the live connection must outlive the old SVID's expiry once it renewed"
    );
    assert_eq!(
        after,
        Some(true),
        "the renewed connection keeps getting work"
    );
    assert_eq!(
        first.status,
        StatusCode::OK,
        "a fresh proof renews: {}",
        first.text
    );
    assert_eq!(
        malleated_fresh.status,
        StatusCode::OK,
        "a malleated signature over a fresh statement verifies: {}",
        malleated_fresh.text
    );
    for (what, response) in [
        ("a replayed proof", &replay),
        (
            "a replayed proof under its malleated signature",
            &malleated_replay,
        ),
        ("a stale proof", &stale),
        ("a proof signed by another key", &wrong_key),
        ("a certificate another CA signed", &foreign),
    ] {
        assert_eq!(
            response.status,
            StatusCode::UNAUTHORIZED,
            "{what} must be refused: {}",
            response.text
        );
        assert_eq!(
            response.body["error"], "renewal_refused",
            "{what}: {}",
            response.text
        );
    }
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Item 2: a revoked SVID's live connection
// ---------------------------------------------------------------------------

/// Revoke `executor_id` as `org`'s owner (`POST /api/v1/executors/{id}/revoke`).
async fn revoke(hosted: &Hosted, org: &Org, executor_id: &str) {
    hosted.record(format!("revoking {executor_id} as {}", org.owner.user_id));
    let revoked = hosted
        .post(
            &format!("/api/v1/executors/{executor_id}/revoke"),
            Some((&org.owner, org)),
            json!({}),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK, "revoke: {}", revoked.text);
}

/// Once an organization owner revokes an executor
/// (`POST /api/v1/executors/{id}/revoke`), its live connection is released no
/// credential grant, not even that of a run delivered before the revocation,
/// and the gateway closes the connection when it is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_revoked_svids_live_connection_is_released_no_credentials() {
    let hosted = Hosted::new("revoked-no-credentials").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "a").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let session_id = format!("k1-session-{}", uniq());
    let (command_id, reference) =
        deliver_credentialed_run(&hosted, &org, &executor_id, &session_id, &link).await;

    revoke(&hosted, &org, &executor_id).await;
    let revoked_at = Instant::now();
    // At once, before any periodic check could run, the executor redeems the
    // in-flight run's credentials.
    let redemption = link
        .ask(&ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id,
            reference,
        }))
        .await;
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    hosted.record(format!(
        "redemption={redemption:?} closed={closed} (after {:?})",
        revoked_at.elapsed()
    ));
    assert!(
        !matches!(redemption, Ok(Some(ControlMessage::CredentialsRedeemed(_)))),
        "a revoked executor's live connection must not be released a credential grant: \
         {redemption:?}"
    );
    assert!(
        closed,
        "the gateway must close a revoked executor's live connection"
    );
    hosted.finish().await;
}

/// Once an organization owner revokes an executor, no command is delivered on
/// its live connection any more, even one enqueued at once, before the
/// gateway's periodic check, and the connection is closed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_revoked_svids_live_connection_is_delivered_no_command() {
    let hosted = Hosted::new("revoked-no-command").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "a").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let session_id = format!("k1-session-{}", uniq());
    // A long-running run in flight holds the connection open from the
    // gateway's side, as a live agent does.
    deliver_credentialed_run(&hosted, &org, &executor_id, &session_id, &link).await;

    revoke(&hosted, &org, &executor_id).await;
    let revoked_at = Instant::now();
    let after = hosted
        .enqueue(
            &org.org_id,
            &executor_id,
            &session_id,
            "get_session_diff",
            json!({ "session_id": session_id }),
            None,
        )
        .await;
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    // Give the dispatcher every chance to deliver the later command.
    tokio::time::sleep(Duration::from_secs(1)).await;
    let delivered_after = link.delivered().await.iter().any(|d| d.command_id == after);
    let after_state = hosted.command_state(&after).await;
    hosted.record(format!(
        "closed={closed} (after {:?}) delivered_after={delivered_after} after_state={after_state:?}",
        revoked_at.elapsed()
    ));
    assert!(
        !delivered_after,
        "a command enqueued after the revocation must never be delivered on the revoked \
         connection"
    );
    assert!(
        closed,
        "the gateway must close a revoked executor's live connection"
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Item 3: a per-session VM identity and the pool
// ---------------------------------------------------------------------------

/// Redeem the bootstrap token `/vm-sessions/launch` mints for a per-session VM
/// of `session_id` (its production scope,
/// [`ah_rest_server::handlers::vm_sessions::vm_session_bootstrap_scope`]) at
/// `POST /api/v1/executors/enroll`, as the VM's enrollment daemon redeems it.
async fn redeem_session_vm_token(
    hosted: &Hosted,
    org: &Org,
    vm_name: &str,
    session_id: &str,
) -> Response {
    let scope = ah_rest_server::handlers::vm_sessions::vm_session_bootstrap_scope(
        vm_name,
        &org.org_id,
        Some("ah-local-default".to_string()),
        session_id,
        None,
        None,
    );
    let minted = hosted.enrollment.token_issuer.mint(scope).expect("mint the VM's token");
    hosted
        .post(
            "/api/v1/executors/enroll",
            None,
            json!({
                "method": "jwt_token",
                "proof": { "token": minted.token },
                "vm_id": vm_name,
            }),
        )
        .await
}

/// [`redeem_session_vm_token`], which must succeed: the VM's executor id and
/// SVID.
async fn enroll_session_vm(
    hosted: &Hosted,
    org: &Org,
    vm_name: &str,
    session_id: &str,
) -> (String, Svid) {
    let enrolled = redeem_session_vm_token(hosted, org, vm_name, session_id).await;
    assert_eq!(
        enrolled.status,
        StatusCode::OK,
        "the VM redeems its token: {}",
        enrolled.text
    );
    (
        enrolled.body["vm_id"].as_str().expect("vm_id").to_string(),
        svid_from_enroll_response(&enrolled.body),
    )
}

/// A per-session VM's identity is not an executor of the organization's pool:
/// another member's task, placed with no executor named, is never placed on
/// it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_per_session_vm_identity_never_joins_the_pool() {
    let hosted = Hosted::new("session-vm-not-in-pool").await;
    let org = hosted.seed_org().await;
    let other_member = hosted.seed_user(&org.org_id, &org.team_id, "member").await;
    let vm_name = format!("k1-session-vm-{}", uniq());
    let vm_session = format!("vm-session-{vm_name}-{}", uniq());
    let (vm_executor_id, vm_svid) = enroll_session_vm(&hosted, &org, &vm_name, &vm_session).await;
    let link = hosted.connect(&vm_executor_id, &org.org_id, &vm_svid).await;

    // Another member creates a task naming no executor.
    let created = hosted
        .post(
            "/api/v1/tasks",
            Some((&other_member, &org)),
            json!({
                "prompt": "k1 another member's task",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": format!("/k1-ws-{}/task", uniq()),
                "working_copy_mode": "in_place",
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "k1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"}
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let delivered = link.delivered().await;
    hosted.record(format!(
        "member={} create={} delivered={delivered:?}",
        other_member.user_id, created.status
    ));
    assert!(
        delivered.is_empty(),
        "another member's task must never be delivered to a per-session VM: {delivered:?}"
    );
    assert_ne!(
        created.status,
        StatusCode::CREATED,
        "a task with no pool executor must not be placed: {}",
        created.text
    );

    // Pinned to the VM's executor id, still nothing.
    let pinned = hosted
        .post(
            "/api/v1/tasks",
            Some((&other_member, &org)),
            json!({
                "prompt": "k1 a task naming the VM",
                "repo": {"mode": "none"},
                "runtime": {"type": "local"},
                "workspace_path": format!("/k1-ws-{}/task", uniq()),
                "working_copy_mode": "in_place",
                "output": {"format": "text", "flavor": "native"},
                "agents": [{
                    "agent": {"software": "Codex", "version": "latest"},
                    "model": "k1-model",
                    "count": 1,
                    "settings": {}
                }],
                "taskExecutor": {"engine": "native"},
                "labels": {"agentHarbor.executorId": vm_executor_id}
            }),
        )
        .await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_ne!(
        pinned.status,
        StatusCode::CREATED,
        "a task pinned to a per-session VM must not be placed on it: {}",
        pinned.text
    );
    assert!(
        link.delivered().await.is_empty(),
        "nothing may be delivered to a per-session VM but its own session's work"
    );

    // A per-session VM cannot take a pool executor's id, nor the other way
    // round.
    let (pool_executor_id, _pool_svid) = hosted.seed_pool_executor(&org, "pool").await;
    let taken =
        redeem_session_vm_token(&hosted, &org, &pool_executor_id, "vm-session-takeover").await;
    hosted.record(format!("takeover={} {}", taken.status, taken.text));
    assert_eq!(
        taken.status,
        StatusCode::CONFLICT,
        "a per-session VM must not enroll under a pool executor's id: {}",
        taken.text
    );
    assert_eq!(taken.body["error"], "executor_id_in_use", "{}", taken.text);
    hosted.finish().await;
}

/// A per-session VM's identity is delivered nothing but its own session's
/// work: a command for another session is refused at dispatch (terminal) and
/// never reaches it, the credential grant of such a command is not released
/// to it, and its own session's command is delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_per_session_identity_gets_only_its_own_sessions_work() {
    let hosted = Hosted::new("session-vm-own-work-only").await;
    let org = hosted.seed_org().await;
    let vm_name = format!("k1-session-vm-{}", uniq());
    let own_session = format!("vm-session-{vm_name}-own");
    let other_session = format!("k1-other-session-{}", uniq());
    let (vm_executor_id, vm_svid) = enroll_session_vm(&hosted, &org, &vm_name, &own_session).await;
    let link = hosted.connect(&vm_executor_id, &org.org_id, &vm_svid).await;

    let own = hosted
        .enqueue(
            &org.org_id,
            &vm_executor_id,
            &own_session,
            "get_session_diff",
            json!({ "session_id": own_session }),
            None,
        )
        .await;
    let other = hosted
        .enqueue(
            &org.org_id,
            &vm_executor_id,
            &other_session,
            "get_session_diff",
            json!({ "session_id": other_session }),
            None,
        )
        .await;
    let other_run = uuid::Uuid::new_v4().to_string();
    let sealed = credential_grant(&org.org_id, &vm_executor_id, &other_run);
    {
        let command = EnqueueCommand {
            command_id: other_run.clone(),
            executor_id: vm_executor_id.clone(),
            cell_id: DEFAULT_CELL_ID.to_string(),
            shard_id: shard_id_for(&org.org_id, "session", &other_session),
            org_id: org.org_id.clone(),
            shard_epoch: 1,
            verb: "execute_agent".to_string(),
            payload: Some(
                json!({
                    "session_id": other_session,
                    "agent": "codex",
                    "credential_reference": sealed.reference,
                })
                .to_string(),
            ),
            idempotent: false,
            priority: 0,
            expires_in_secs: Some(600),
        };
        let worker = any_pool(&hosted.worker_url).await;
        CommandStore::new(&worker)
            .enqueue_with_credential_grant(
                &command,
                &NewCredentialGrant {
                    secret_sha256: &sealed.secret_sha256,
                    sealed_bundle: &sealed.sealed_bundle,
                },
            )
            .await
            .expect("enqueue another session's credentialed run");
        worker.close().await;
    }
    link.wait_delivered(&own).await;
    // Every command has had several dispatch passes.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let redemption = link
        .ask(&ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id: other_run.clone(),
            reference: sealed.reference.clone(),
        }))
        .await;
    let delivered = link.delivered().await;
    let other_state = hosted.command_state(&other).await;
    let other_run_state = hosted.command_state(&other_run).await;
    hosted.record(format!(
        "delivered={delivered:?} other={other_state:?} other_run={other_run_state:?}          redemption={redemption:?}"
    ));
    assert!(
        delivered.iter().all(|d| d.session_id.as_deref() == Some(own_session.as_str())),
        "only the VM's own session's work may reach it: {delivered:?}"
    );
    assert!(
        matches!(other_state, Some(state) if state.is_terminal()),
        "another session's command is refused for good, not left to retry: {other_state:?}"
    );
    assert!(
        matches!(other_run_state, Some(state) if state.is_terminal()),
        "another session's run is refused for good: {other_run_state:?}"
    );
    assert!(
        !matches!(redemption, Ok(Some(ControlMessage::CredentialsRedeemed(_)))),
        "another session's credentials must never be released to a per-session VM:          {redemption:?}"
    );
    hosted.finish().await;
}

/// A per-session VM's identity lives no longer than its session: it renews
/// while the session is live, and not once the session has ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_per_session_identity_renews_only_while_its_session_is_live() {
    let hosted = Hosted::new("session-vm-renewal-bounded").await;
    let org = hosted.seed_org().await;
    let vm_name = format!("k1-session-vm-{}", uniq());
    let session_id = format!("vm-session-{vm_name}-bounded");
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) VALUES ($1, 'running', $2, $3::uuid)",
    )
    .bind(&session_id)
    .bind(chrono::Utc::now().to_rfc3339())
    .bind(&org.org_id)
    .execute(&hosted.admin)
    .await
    .expect("seed the VM's session");
    let (_, vm_svid) = enroll_session_vm(&hosted, &org, &vm_name, &session_id).await;

    let live = hosted.renew_with_proof(&org, &vm_svid).await;
    sqlx::query("UPDATE sessions SET status = 'completed' WHERE id = $1")
        .bind(&session_id)
        .execute(&hosted.admin)
        .await
        .expect("end the session");
    let renewed = svid_from_enroll_response(&live.body);
    let ended = hosted.renew_with_proof(&org, &renewed).await;
    hosted.record(format!(
        "live={} {} ended={} {}",
        live.status, live.text, ended.status, ended.text
    ));
    assert_eq!(
        live.status,
        StatusCode::OK,
        "renewal while live: {}",
        live.text
    );
    assert_eq!(
        ended.status,
        StatusCode::UNAUTHORIZED,
        "a session-scoped identity must not renew past its session: {}",
        ended.text
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Review: renewal and revocation serialize
// ---------------------------------------------------------------------------

/// Hold the issuance lock of `org`'s executor `executor_id` in a transaction
/// of the admin login ([`ah_local_db::IssuedSvidStore::lock_identity_on`]), as
/// an issuance or revocation of that identity in flight holds it.
async fn hold_identity_lock(
    hosted: &Hosted,
    org: &Org,
    executor_id: &str,
) -> sqlx::Transaction<'static, sqlx::Any> {
    let mut held = hosted.admin.begin().await.expect("begin the holding transaction");
    ah_local_db::IssuedSvidStore::lock_identity_on(&mut held, &org.org_id, executor_id)
        .await
        .expect("take the identity's issuance lock");
    held
}

/// Wait until some statement of this database waits for an advisory lock.
async fn wait_for_a_lock_waiter(hosted: &Hosted) {
    timeout(STEP_TIMEOUT, async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_catalog.pg_locks \
                 WHERE locktype = 'advisory' AND NOT granted \
                   AND database = (SELECT oid FROM pg_catalog.pg_database \
                                   WHERE datname = current_database())",
            )
            .fetch_one(&hosted.admin)
            .await
            .expect("read pg_locks");
            if waiting > 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a request must wait for the identity's issuance lock");
}

async fn live_serials(hosted: &Hosted, org: &Org, executor_id: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT serial_hex FROM issued_svids \
         WHERE tenant = $1 AND vm_id = $2 AND revoked_at IS NULL ORDER BY serial_hex",
    )
    .bind(&org.org_id)
    .bind(executor_id)
    .fetch_all(&hosted.admin)
    .await
    .expect("read the executor's live issuances")
}

/// A renewal and a revocation of one identity serialize, whichever comes
/// first, so no renewed serial outlives the revocation:
///
/// - a renewal that read the SVID as live and then waited while a revocation
///   committed is refused (it re-reads the row once it holds the lock);
/// - a revocation that waited while a renewal was being recorded revokes the
///   renewed serial too;
/// - a revoked SVID does not renew afterwards.
///
/// Without the lock, the renewal's new serial is inserted after the revoking
/// UPDATE took its snapshot (READ COMMITTED), and stays live.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_renewal_racing_a_revocation_never_outlives_it() {
    let hosted = Hosted::new("renewal-races-revocation").await;
    let org = hosted.seed_org().await;

    // A renewal waits for a revocation in flight, which then commits.
    let (first_id, first) = hosted.seed_pool_executor(&org, "renewal-waits").await;
    let held = hold_identity_lock(&hosted, &org, &first_id).await;
    let renewal = hosted.renew_with_proof(&org, &first);
    let revocation = async {
        let mut held = held;
        wait_for_a_lock_waiter(&hosted).await;
        ah_local_db::IssuedSvidStore::revoke_by_tenant_and_vm_on(
            &mut held,
            &org.org_id,
            &first_id,
            chrono::Utc::now().timestamp(),
        )
        .await
        .expect("revoke while the renewal waits");
        held.commit().await.expect("commit the revocation");
    };
    let (renewed_after_revocation, ()) = tokio::join!(renewal, revocation);
    let first_live = live_serials(&hosted, &org, &first_id).await;
    let renewed_revoked = hosted.renew_with_proof(&org, &first).await;

    // A revocation waits for a renewal being recorded, which then commits.
    let (second_id, _second) = hosted.seed_pool_executor(&org, "revocation-waits").await;
    // Hold the lock as a renewal recording its new serial holds it, revoke
    // over the REST route meanwhile, and only then let that row commit.
    let mut held = hold_identity_lock(&hosted, &org, &second_id).await;
    let in_flight = issue_leaf(&hosted.ca, &executor_spiffe_id(&second_id), &[], true);
    let now = chrono::Utc::now().timestamp();
    ah_local_db::IssuedSvidStore::record_issued_on(
        &mut held,
        &ah_local_db::IssuedSvidRow {
            serial_hex: in_flight.serial_hex.clone(),
            tenant: org.org_id.clone(),
            team_id: Some(org.team_id.clone()),
            owner_user_id: None,
            project: None,
            vm_id: second_id.clone(),
            spiffe_id: executor_spiffe_id(&second_id),
            issued_at: now,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        },
    )
    .await
    .expect("record the in-flight renewal's serial");
    let revoking = revoke(&hosted, &org, &second_id);
    let commit = async {
        wait_for_a_lock_waiter(&hosted).await;
        held.commit().await.expect("commit the in-flight renewal");
    };
    let ((), ()) = tokio::join!(revoking, commit);
    let second_live = live_serials(&hosted, &org, &second_id).await;

    hosted.record(format!(
        "renewal_after_revocation={} {} first_live={first_live:?} renewed_revoked={} \
         in_flight={} second_live={second_live:?}",
        renewed_after_revocation.status,
        renewed_after_revocation.text,
        renewed_revoked.status,
        in_flight.serial_hex
    ));
    assert_eq!(
        renewed_after_revocation.status,
        StatusCode::UNAUTHORIZED,
        "a renewal that waited for a revocation must see it: {}",
        renewed_after_revocation.text
    );
    assert_eq!(
        renewed_after_revocation.body["error"], "renewal_refused",
        "{}",
        renewed_after_revocation.text
    );
    assert!(
        first_live.is_empty(),
        "no serial of a revoked executor may stay live: {first_live:?}"
    );
    assert_eq!(
        renewed_revoked.status,
        StatusCode::UNAUTHORIZED,
        "a revoked SVID must not renew: {}",
        renewed_revoked.text
    );
    assert!(
        second_live.is_empty(),
        "a revocation that waited for a renewal must revoke the renewed serial too: \
         {second_live:?}"
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Review: recording-upload tokens on the dedicated gateway
// ---------------------------------------------------------------------------

/// A session of `org`, placed on `executor_id` with the placement `status`;
/// returns the session id and the id it runs as on the executor.
async fn place_session(
    hosted: &Hosted,
    org: &Org,
    executor_id: &str,
    status: &str,
) -> (String, String) {
    let session_id = format!("k1-placed-{}", uniq());
    let executor_session_id = format!("{session_id}-on-executor");
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) VALUES ($1, 'running', $2, $3::uuid)",
    )
    .bind(&session_id)
    .bind(&now)
    .bind(&org.org_id)
    .execute(&hosted.admin)
    .await
    .expect("seed the session");
    sqlx::query(
        "INSERT INTO hosted_executor_assignments (session_id, org_id, executor_id, \
           executor_session_id, command_id, request_payload, status, assigned_at, updated_at, \
           team_id) \
         VALUES ($1, $2, $3, $4, $5, '{}', $6, $7, $7, $8)",
    )
    .bind(&session_id)
    .bind(&org.org_id)
    .bind(executor_id)
    .bind(&executor_session_id)
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(status)
    .bind(&now)
    .bind(&org.team_id)
    .execute(&hosted.admin)
    .await
    .expect("place the session");
    (session_id, executor_session_id)
}

/// A dedicated hosted gateway issues an executor the recording-upload token of
/// a session placed live on it, through the session-placement predicate
/// (`executor_session_placement_is_live`), while its login still reads no
/// placement row. It refuses an ended placement, a session placed on another
/// executor, a session of another organization naming the same executor id,
/// and a session that does not exist.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_dedicated_gateway_issues_recording_tokens_only_for_live_placements_on_it() {
    use ah_connectivity::control_messages::IssueRecordingUploadToken;

    let hosted = Hosted::new("gateway-recording-tokens").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "recording").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    let (other_executor, _) = hosted.seed_pool_executor(&org, "elsewhere").await;
    let other_org = hosted.seed_org().await;

    let (live, live_on_executor) = place_session(&hosted, &org, &executor_id, "running").await;
    let (assigned, _) = place_session(&hosted, &org, &executor_id, "assigned").await;
    let (ended, _) = place_session(&hosted, &org, &executor_id, "succeeded").await;
    let (elsewhere, _) = place_session(&hosted, &org, &other_executor, "running").await;
    let (foreign, _) = place_session(&hosted, &other_org, &executor_id, "running").await;
    let unknown = format!("k1-never-placed-{}", uniq());

    let mut answers = Vec::new();
    for (label, session_id) in [
        ("live", &live),
        ("live-on-executor", &live_on_executor),
        ("assigned", &assigned),
        ("ended", &ended),
        ("elsewhere", &elsewhere),
        ("foreign", &foreign),
        ("unknown", &unknown),
    ] {
        let answer = link
            .ask(&ControlMessage::IssueRecordingUploadToken(
                IssueRecordingUploadToken {
                    session_id: session_id.clone(),
                },
            ))
            .await;
        answers.push((label, session_id.clone(), answer));
    }
    let direct = sqlx::query("SELECT 1 FROM hosted_executor_assignments LIMIT 1")
        .execute(hosted.gateway_db.pool())
        .await
        .map(|_| ())
        .map_err(|error| error.to_string());
    hosted.record(format!(
        "answers={answers:?} gateway_direct_read={direct:?}"
    ));

    for (label, session_id, answer) in &answers {
        let issued = matches!(
            answer,
            Ok(Some(ControlMessage::RecordingUploadTokenIssued(_)))
        );
        let expected = matches!(*label, "live" | "live-on-executor" | "assigned");
        assert_eq!(
            issued, expected,
            "{label} session {session_id}: issued={issued}, expected {expected}: {answer:?}"
        );
        if let Ok(Some(ControlMessage::RecordingUploadTokenIssued(issued))) = answer {
            let claims = hosted.recording_tokens.validate(&issued.token).expect("a valid token");
            assert_eq!(
                (
                    claims.sid.as_str(),
                    claims.executor_id.as_str(),
                    claims.org_id.as_str()
                ),
                (
                    session_id.as_str(),
                    executor_id.as_str(),
                    org.org_id.as_str()
                ),
                "the token names the session, the executor and its organization"
            );
        } else {
            assert!(
                matches!(
                    answer,
                    Ok(Some(ControlMessage::RecordingUploadTokenRefused(_)))
                ),
                "{label}: a refusal, not a broken stream: {answer:?}"
            );
        }
    }
    assert!(
        direct.as_ref().is_err_and(|error| error.contains("permission denied")),
        "the gateway login must not read the placement rows directly: {direct:?}"
    );
    hosted.finish().await;
}

// ---------------------------------------------------------------------------
// Identity-Lifetimes.md: an expired identity is renewed, a revoked one is not
// ---------------------------------------------------------------------------

/// The identity directory a daemon's bootstrap redemption writes for `svid`,
/// and the production renewal over it (`ah_cli::server::svid_renewal`).
fn identity_on_disk(
    hosted: &Hosted,
    org: &Org,
    svid: &Svid,
) -> (
    tempfile::TempDir,
    ah_cli::server::svid_renewal::RenewableIdentity,
) {
    let dir = tempfile::tempdir().expect("identity dir");
    std::fs::write(dir.path().join("cert.pem"), cert_pem(&svid.cert_der))
        .expect("write the certificate");
    std::fs::write(dir.path().join("key.pem"), key_pem(&svid.key_der)).expect("write the key");
    std::fs::write(dir.path().join("ca.pem"), hosted.ca.cert.pem()).expect("write the CA");
    let identity = ah_cli::server::svid_renewal::RenewableIdentity::in_identity_dir(
        dir.path(),
        hosted.base.clone(),
        org.org_id.clone(),
    );
    (dir, identity)
}

/// The SVID an identity directory holds now.
fn svid_on_disk(dir: &Path) -> Svid {
    let cert = std::fs::read_to_string(dir.join("cert.pem")).expect("read the certificate");
    let key = std::fs::read_to_string(dir.join("key.pem")).expect("read the key");
    let cert_der = rustls_pemfile::certs(&mut cert.as_bytes())
        .next()
        .expect("a certificate")
        .expect("decode the certificate")
        .as_ref()
        .to_vec();
    let serial_hex = {
        use x509_parser::prelude::FromDer as _;
        let (_, parsed) =
            x509_parser::certificate::X509Certificate::from_der(&cert_der).expect("parse");
        parsed.raw_serial_as_string().to_ascii_lowercase().replace(':', "")
    };
    let key_der = rustls_pemfile::private_key(&mut key.as_bytes())
        .expect("decode the key")
        .expect("a private key")
        .secret_der()
        .to_vec();
    Svid {
        cert_der,
        key_der,
        serial_hex,
    }
}

/// Mark the issuance of `serial_hex` expired, as if the executor stayed away
/// past its SVID's lifetime.
async fn expire_issuance(hosted: &Hosted, serial_hex: &str) {
    sqlx::query("UPDATE issued_svids SET expires_at = $1 WHERE serial_hex = $2")
        .bind(chrono::Utc::now().timestamp() - 1)
        .bind(serial_hex)
        .execute(&hosted.admin)
        .await
        .expect("expire the SVID");
}

/// Whether the gateway admits `svid` as `executor_id` of `org_id`: the mTLS
/// handshake completes and the `Hello` is answered with an authorized
/// `HelloAck`. Any failure on the way is a refusal.
async fn admitted(hosted: &Hosted, executor_id: &str, org_id: &str, svid: &Svid) -> bool {
    let mut endpoint = Endpoint::client("127.0.0.1:0".parse().unwrap()).expect("client endpoint");
    endpoint.set_default_client_config(executor_client_config(&hosted.ca, svid));
    let attempt = async {
        let connection = endpoint.connect(hosted.gateway_addr, "localhost").ok()?.await.ok()?;
        let (mut send, mut recv) = connection.open_bi().await.ok()?;
        let hello = Hello::new(executor_id, AuthzContext::new(org_id.to_string()));
        send.write_all(&serde_json::to_vec(&ControlMessage::Hello(hello)).ok()?)
            .await
            .ok()?;
        send.finish().ok()?;
        let ack = recv.read_to_end(1024 * 1024).await.ok()?;
        let authorized = matches!(
            serde_json::from_slice::<ControlMessage>(&ack).ok()?,
            ControlMessage::HelloAck(ack) if ack.authorized
        );
        connection.close(0u32.into(), b"done");
        Some(authorized)
    };
    timeout(STEP_TIMEOUT, attempt).await.ok().flatten().unwrap_or(false)
}

/// Identity-Lifetimes.md §2: an executor that stayed disconnected past its
/// SVID's lifetime is not stranded. Its SVID expired while no connection
/// existed to renew it over (the 2026-11-10 incident), and was not revoked:
/// the daemon renews it over REST, proving possession of the expired key, and
/// the gateway admits the renewed certificate as the same executor. The
/// expired certificate itself is still refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_an_executor_disconnected_past_its_svid_lifetime_reconnects_as_itself() {
    let hosted = Hosted::new("expired-renews-on-reconnect").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "away").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    link.connection.close(0u32.into(), b"the hub dropped us");
    drop(link);

    // It stays away past its SVID's lifetime.
    expire_issuance(&hosted, &svid.serial_hex).await;
    let expired_admitted = admitted(&hosted, &executor_id, &org.org_id, &svid).await;

    let (dir, identity) = identity_on_disk(&hosted, &org, &svid);
    let renewed = identity.renew().await;
    hosted.record(format!("renewal of the expired SVID: {renewed:?}"));
    let renewed = renewed.expect("an expired, unrevoked SVID is renewed on reconnect");
    let current = svid_on_disk(dir.path());
    let row = ah_local_db::IssuedSvidStore::new(&hosted.admin)
        .get_by_serial(&renewed.serial_hex)
        .await
        .expect("read the renewed issuance")
        .expect("the renewal is recorded");
    let renewed_admitted = admitted(&hosted, &executor_id, &org.org_id, &current).await;

    assert!(
        !expired_admitted,
        "the expired SVID itself is still refused at the gateway"
    );
    assert_ne!(
        renewed.serial_hex, svid.serial_hex,
        "a renewal issues a new serial"
    );
    assert_eq!(
        current.serial_hex, renewed.serial_hex,
        "the daemon holds the renewal"
    );
    assert_eq!(row.vm_id, executor_id, "the renewal is the same executor");
    assert_eq!(row.spiffe_id, executor_spiffe_id(&executor_id));
    assert_eq!(row.tenant, org.org_id, "the renewal keeps its organization");
    assert_eq!(row.team_id.as_deref(), Some(org.team_id.as_str()));
    assert!(
        renewed_admitted,
        "the renewed SVID reconnects as the same executor"
    );
}

/// Identity-Lifetimes.md §2: revocation, not expiry, ends an identity. A
/// revoked executor's SVID is refused renewal, whether or not it has also
/// expired, and the gateway refuses it on reconnect.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_a_revoked_identity_is_refused_renewal_and_reconnect() {
    let hosted = Hosted::new("revoked-stays-revoked").await;
    let org = hosted.seed_org().await;
    let (executor_id, svid) = hosted.seed_pool_executor(&org, "revoked").await;
    let link = hosted.connect(&executor_id, &org.org_id, &svid).await;
    revoke(&hosted, &org, &executor_id).await;
    let closed = link.closed_within(PAST_ONE_RECHECK).await;
    drop(link);

    let (dir, identity) = identity_on_disk(&hosted, &org, &svid);
    let unexpired = identity.renew().await;
    expire_issuance(&hosted, &svid.serial_hex).await;
    let expired = identity.renew().await;
    hosted.record(format!(
        "revoked renewals: unexpired={unexpired:?} expired={expired:?}"
    ));
    let reconnect = admitted(&hosted, &executor_id, &org.org_id, &svid).await;

    assert!(closed, "the revoked SVID's live connection is closed");
    assert!(unexpired.is_err(), "a revoked SVID is refused renewal");
    assert!(
        expired.is_err(),
        "a revoked SVID is refused renewal after it expired too"
    );
    assert_eq!(
        svid_on_disk(dir.path()).serial_hex,
        svid.serial_hex,
        "a refused renewal leaves the identity directory alone"
    );
    assert!(
        !reconnect,
        "the gateway refuses a revoked SVID on reconnect"
    );
}

/// Identity-Lifetimes.md §2 rule 4: only an identity's newest issuance is
/// renewed once it has expired. A superseded certificate's key renews
/// nothing, so an old key that leaked cannot mint a new identity, while the
/// executor's current one still renews.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn hosted_an_expired_superseded_svid_renews_nothing() {
    let hosted = Hosted::new("superseded-renews-nothing").await;
    let org = hosted.seed_org().await;
    let (_executor_id, svid) = hosted.seed_pool_executor(&org, "superseded").await;

    let (_old_dir, old_identity) = identity_on_disk(&hosted, &org, &svid);
    // A copy of the first identity, kept after the daemon renewed.
    let (_stale_dir, stale_identity) = identity_on_disk(&hosted, &org, &svid);
    let renewed = old_identity.renew().await.expect("the live SVID renews");

    expire_issuance(&hosted, &svid.serial_hex).await;
    expire_issuance(&hosted, &renewed.serial_hex).await;
    // A second apart: a renewal proof is spent by its signing second.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let stale = stale_identity.renew().await;
    let current = old_identity.renew().await;
    hosted.record(format!("superseded={stale:?} current={current:?}"));

    assert!(
        stale.is_err(),
        "an expired, superseded SVID renews nothing: {stale:?}"
    );
    assert!(
        current.is_ok(),
        "the identity's newest issuance renews after it expired: {current:?}"
    );
}
