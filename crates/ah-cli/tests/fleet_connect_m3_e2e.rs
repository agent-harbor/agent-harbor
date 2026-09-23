// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Fleet Connect M3's end-to-end verification entry,
//! `e2e_revoked_auto_executor_re_enrolls_as_same_row`.
//!
//! This is Executor-Enrollment.md §2.4.1's "long absence", played out for real:
//! the laptop sleeps, the server reaps it and revokes its SVID, and a day later
//! the machine wakes up and must come back **as itself**, without a human.
//!
//! Nothing on the fleet path is faked. The platform is a real `ah server start`
//! process with a real REST listener and a real fleet QUIC service over one
//! shared in-process SVID CA; the executor is a real per-user daemon process
//! running the production `EnrollmentPool` connector; the revocation is the real
//! `POST /api/v1/executors/{id}/revoke` route; the refusal is the real access
//! point's `HelloAck`; the re-mint is the real
//! `POST /api/v1/executors/self-enroll`, redeemed at the real
//! `POST /api/v1/executors/enroll`; and the connection that follows is a real
//! mTLS QUIC handshake. Every assertion is read out of the **server's own
//! SQLite database from outside both processes**, so nothing the test
//! constructs can satisfy it. The single stand-in — the RFC 8628 device grant,
//! which is served by the hosted control plane and not by `ah server start` at
//! all — is documented on `common/fleet_connect_harness.rs`.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::Value;

/// The harness is M2's, shared rather than re-derived — see
/// `common/fleet_connect_harness.rs`.
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ENROLL_TIMEOUT, READY_TIMEOUT, TestLog, UserHost, all_gateways, assert_no_enroll_invocation,
    canonical_root, issued_svids_for, server_db, signal_daemon_stop, spawn_user_daemon,
    start_auth_proxy, start_platform, wait_for_claimed_gateway, wait_for_pid_file, wait_until,
};

/// The subdirectory under `target/test-logs/ah-cli/` this suite's logs land in.
const SUITE: &str = "fleet-connect-m3-e2e";

/// Fleet Connect M3 verification entry.
///
/// Revoking a self-enrolled executor's SVID server-side and reconnecting yields
/// a fresh SVID bound to the **same** `executor_id`, with continuous history and
/// no human step.
///
/// The shape of the test is the shape of §2.4.1's second case:
///
/// 1. Sign in once. That is the only human act in the whole test.
/// 2. The daemon self-enrolls and connects; record the executor id and the SVID
///    serial the access point read off the verified peer certificate.
/// 3. The laptop sleeps: the daemon stops.
/// 4. The server revokes that executor's identity — the same thing §6.7.1's
///    reaper does when the `reattach_window` expires, reached here through the
///    operator route so the revocation is the server's decision and not a row
///    the test wrote.
/// 5. The laptop wakes: the daemon comes back, exactly as `ensure_daemon_running`
///    starts it.
/// 6. It must rejoin **as the same executor**, with a **different** SVID, having
///    minted exactly once more and having run no `ah enroll` anywhere.
///
/// Step 6's two halves are what make the test falsifiable in both directions. A
/// daemon that did not re-mint would never reconnect (its SVID is refused
/// forever) and the reclaim assertion fails. A daemon that re-enrolled from
/// scratch would produce a second `executor_gateways` row, and the
/// "one row, same id" assertion fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn e2e_revoked_auto_executor_re_enrolls_as_same_row() -> Result<()> {
    let mut log = TestLog::create(SUITE, "e2e_revoked_auto_executor_re_enrolls_as_same_row")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let mut platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    let pool = server_db(&platform.db_path).await?;

    // --- 1 & 2: the only human act, and the enrollment it produces ----------
    let login = user.run_ah(
        &["login", "--server", &proxy.base, "--device-code", "--json"],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("`ah login` must spawn the daemon; {}", log.context()))?;

    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    let executor_id = gateway.executor_id.clone();
    let original_serial = gateway
        .svid_serial
        .clone()
        .context("a claimed gateway row carries an SVID serial")?;
    log.record(format!(
        "enrolled executor_id={executor_id} serial={original_serial}"
    ));
    assert_eq!(
        proxy.mints(),
        1,
        "signing in mints exactly one self-enroll capability; {}",
        log.context()
    );
    let svids_before = issued_svids_for(&pool, &executor_id).await?;
    assert_eq!(
        svids_before.len(),
        1,
        "the executor holds exactly one issued SVID before the revocation; \
         rows={svids_before:?}; {}",
        log.context()
    );
    assert!(
        svids_before[0].owner_user_id.is_some(),
        "the SVID must be owner-scoped — that is what makes this a SELF-enrollment, \
         and therefore what makes the daemon entitled to re-mint it (§2.4.5); {}",
        log.context()
    );

    // --- 3: the lid closes -------------------------------------------------
    let daemon_pid = signal_daemon_stop(&user)?;
    let stopped = wait_until(Duration::from_secs(60), || {
        !ah_cli::daemon::is_pid_alive(daemon_pid)
    })
    .await;
    assert!(
        stopped,
        "the daemon must exit before the revocation, or the reconnect below would be \
         an existing connection rather than a new one; {}",
        log.context()
    );

    // --- 4: the server revokes the identity --------------------------------
    //
    // §6.7.1: "The reaped executor's SVID is revoked so a stale process
    // resurfacing on the original host can't re-attach as the same identity."
    // Driving it through the operator route rather than an UPDATE means the
    // revocation is the real server's, recorded by the real handler, and the
    // executor meets it exactly as it would in production.
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build HTTP client")?;
    let revoke = http
        .post(format!(
            "{}/api/v1/executors/{executor_id}/revoke",
            platform.rest_base
        ))
        .send()
        .await
        .context("POST /api/v1/executors/{id}/revoke")?;
    let revoke_status = revoke.status();
    let revoke_body: Value = revoke.json().await.unwrap_or(Value::Null);
    log.record(format!("revoke status={revoke_status} body={revoke_body}"));
    assert!(
        revoke_status.is_success(),
        "the server-side revoke must succeed (status={revoke_status}, body={revoke_body}); {}",
        log.context()
    );
    assert_eq!(
        revoke_body.get("revoked_svids").and_then(Value::as_u64),
        Some(1),
        "exactly the executor's one outstanding SVID must be revoked; body={revoke_body}; {}",
        log.context()
    );

    // Confirmed in the server's own table, not just in its reply.
    let svids_after_revoke = issued_svids_for(&pool, &executor_id).await?;
    assert!(
        svids_after_revoke.iter().all(|row| row.revoked_at.is_some()),
        "every SVID this executor holds must now be revoked; rows={svids_after_revoke:?}; {}",
        log.context()
    );

    // --- 5: the lid opens --------------------------------------------------
    //
    // Nothing here is a fleet command: this is the same `ah server start` argv
    // `ensure_daemon_running` uses, which is what every `ah` command brings up.
    // The re-enrollment that follows has to be the daemon's own doing.
    let mints_before_wake = proxy.mints();
    let mut daemon = spawn_user_daemon(&user, &mut log).await?;
    log.record("per-user daemon restarted after the revocation");

    // --- 6: it comes back as itself ----------------------------------------
    let reclaimed = {
        let deadline = Instant::now() + ENROLL_TIMEOUT;
        let mut found = None;
        while Instant::now() < deadline {
            let rows = all_gateways(&pool).await?;
            if let Some(row) = rows.iter().find(|row| {
                row.executor_id == executor_id
                    && row.owner_node.is_some()
                    && row.svid_serial.as_deref().is_some_and(|serial| serial != original_serial)
            }) {
                found = Some(row.svid_serial.clone().expect("just matched"));
                break;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        found
    };
    let new_serial = reclaimed.with_context(|| {
        format!(
            "the woken daemon must re-attach as executor {executor_id} with a FRESH SVID: \
             the old one is revoked, so reconnecting with it is refused forever and only a \
             transparent re-mint can get it back; {}",
            log.context()
        )
    })?;
    log.record(format!("re-enrolled serial={new_serial}"));
    assert_ne!(
        new_serial,
        original_serial,
        "the recovered connection must present a different SVID; {}",
        log.context()
    );

    // The identity is new; the executor is not. This is the assertion the
    // milestone's Goal sentence reduces to.
    let gateways = all_gateways(&pool).await?;
    assert_eq!(
        gateways.len(),
        1,
        "the machine must reappear as ITSELF, not as a second fleet entry; \
         rows={gateways:?}; {}",
        log.context()
    );
    assert_eq!(
        gateways[0].executor_id,
        executor_id,
        "the executor id must be identical before and after the revocation; {}",
        log.context()
    );

    // Continuous history: the old SVID row is still there, revoked, next to the
    // new one. §2.4.1's "its history is continuous" is exactly this — the fleet
    // keeps one machine's record rather than starting a new one.
    let svids_after = issued_svids_for(&pool, &executor_id).await?;
    assert_eq!(
        svids_after.len(),
        2,
        "the executor's issuance history must gain a row rather than be replaced; \
         rows={svids_after:?}; {}",
        log.context()
    );
    let old = svids_after
        .iter()
        .find(|row| row.serial_hex == original_serial)
        .context("the revoked SVID must still be on record")?;
    assert!(
        old.revoked_at.is_some(),
        "the superseded SVID stays revoked; {}",
        log.context()
    );
    let fresh = svids_after
        .iter()
        .find(|row| row.serial_hex == new_serial)
        .context("the fresh SVID must be on record")?;
    assert!(
        fresh.revoked_at.is_none(),
        "the fresh SVID must be live; {}",
        log.context()
    );
    assert_eq!(
        fresh.owner_user_id,
        svids_before[0].owner_user_id,
        "the replacement must be bound to the SAME owner — a re-mint that changed the \
         owner would be a different user's executor wearing the same id; {}",
        log.context()
    );

    // --- …and no human was involved ----------------------------------------
    assert_eq!(
        proxy.mints(),
        mints_before_wake + 1,
        "recovery must cost exactly one re-mint: none would mean the daemon never \
         recovered, more would mean it minted per retry rather than under the §2.4.5 \
         rate limit; {}",
        log.context()
    );
    assert_no_enroll_invocation(&user, &log);
    let logins = user
        .invocations()
        .into_iter()
        .filter(|line| line.split_whitespace().next() == Some("login"))
        .count();
    assert_eq!(
        logins,
        1,
        "the machine must come back without a second sign-in; invocations={:?}; {}",
        user.invocations(),
        log.context()
    );

    // The fleet view agrees. The count is taken over **daemon-enrolled**
    // executors rather than over the whole list: `GET /api/v1/executors` also
    // reports the server's statically configured executors, which have nothing
    // to do with this machine. One `source = "auto"` entry is the claim that
    // matters — a daemon that re-enrolled from scratch would add a second one —
    // and `executor_gateways` above already pinned the strict single row.
    let executors: Vec<Value> = reqwest::get(format!("{}/api/v1/executors", platform.rest_base))
        .await
        .context("GET /api/v1/executors")?
        .json::<Value>()
        .await
        .context("decode /api/v1/executors")?
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    log.record(format!("fleet view = {executors:?}"));
    let auto: Vec<&Value> = executors
        .iter()
        .filter(|item| item.get("source").and_then(Value::as_str) == Some("auto"))
        .collect();
    assert_eq!(
        auto.len(),
        1,
        "the fleet view must show exactly one daemon-enrolled machine; view={executors:?}; {}",
        log.context()
    );
    assert_eq!(
        auto[0].get("id").and_then(Value::as_str),
        Some(executor_id.as_str()),
        "…and it must be the same one, still reported as `auto` because the re-mint went \
         through the same self-enroll route and kept the owner binding; {}",
        log.context()
    );

    if let Some(mut child) = daemon.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    proxy.stop();
    Ok(())
}
