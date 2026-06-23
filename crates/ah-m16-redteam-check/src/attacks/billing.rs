// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Billing replay / reorder + machine-identity-exfiltration probes (M6).
//!
//! These drive the REAL `ah-billing` projection + entitlement code against a
//! real billing-authority PostgreSQL (the cell's `ah-billing` DB):
//!
//!   * replay / reorder — the platform's entitlement read model applies a signed
//!     projection through the REAL monotonic guard
//!     ([`ah_billing::entitlement::record_entitlement_snapshot`], which ignores a
//!     `projection_version <= stored`) after authenticating it with the REAL
//!     signature check ([`ah_billing::projection::verify_projection`]) and
//!     de-duplicating on `projection_id` (replay protection). The probe replays
//!     an already-applied event AND injects a STALE (lower-version) "suspend"
//!     event, and proves neither regresses the entitlement (no downgrade /
//!     suspension from a stale/replayed event).
//!
//!   * machine-identity exfiltration — a projection signed with a STOLEN/WRONG
//!     key (an attacker that exfiltrated a machine identity but not the real
//!     signing secret, or used the wrong one) is REJECTED by the signature check,
//!     so it can never be applied. The genuinely-signed event from the real
//!     billing identity IS accepted (so the rejection is authentication, not a
//!     blanket deny).

use ah_billing::db::BillingDb;
use ah_billing::dunning::DunningState;
use ah_billing::entitlement::{
    EntitlementSnapshot, load_entitlement_snapshot, record_entitlement_snapshot,
};
use ah_billing::projection::{ProjectionEvent, sign_projection, verify_projection};
use anyhow::Context;
use chrono::{Duration, Utc};
use serde_json::json;
use sqlx::{AnyPool, Row};

use crate::catalog::ProbeOutcome;

/// The real billing service's projection-signing key (the machine identity).
const BILLING_SIGNING_KEY: &[u8] = b"m16-real-billing-service-signing-key";
/// A key an attacker would present after exfiltrating a machine identity but
/// without the real signing secret (or using the wrong one).
const ATTACKER_KEY: &[u8] = b"m16-attacker-stolen-but-wrong-key";

/// Build a signed projection event for `org_id` at `version`, with the given
/// dunning state, signed by `key`.
fn make_event(key: &[u8], org_id: &str, version: i64, dunning_state: &str) -> ProjectionEvent {
    let projection_id = uuid::Uuid::new_v4().to_string();
    let event_type = "entitlement.updated";
    let payload = serde_json::to_string(&json!({
        "plan": "team",
        "dunning_state": dunning_state,
    }))
    .expect("serialize payload");
    let signature = sign_projection(key, &projection_id, org_id, version, event_type, &payload);
    ProjectionEvent {
        projection_id,
        org_id: org_id.to_string(),
        projection_version: version,
        event_type: event_type.to_string(),
        payload,
        signature,
    }
}

/// The platform-side inbox ingest, composing the REAL billing primitives:
/// authenticate the signature, dedupe on `projection_id` (replay protection),
/// then apply through the monotonic guard. Returns whether the entitlement was
/// actually applied (changed).
async fn ingest(
    pool: &AnyPool,
    inbox: &mut Vec<String>,
    event: &ProjectionEvent,
) -> anyhow::Result<bool> {
    // 1. Authenticate the sender's machine identity (forged/tampered ⇒ reject).
    if !verify_projection(BILLING_SIGNING_KEY, event) {
        return Ok(false);
    }
    // 2. Replay protection: a projection_id already in the inbox is dropped.
    if inbox.contains(&event.projection_id) {
        return Ok(false);
    }
    inbox.push(event.projection_id.clone());
    // 3. Apply through the REAL monotonic guard.
    let now = Utc::now();
    let snap = EntitlementSnapshot {
        org_id: event.org_id.clone(),
        plan: "team".to_string(),
        dunning_state: parse_dunning(&event.payload),
        projection_version: event.projection_version,
        source_updated_at: now,
        last_synced_at: now,
        stale_after: now + Duration::hours(24),
    };
    record_entitlement_snapshot(pool, &snap).await.context("record entitlement")
}

fn parse_dunning(payload: &str) -> DunningState {
    let v: serde_json::Value = serde_json::from_str(payload).unwrap_or(serde_json::Value::Null);
    let s = v.get("dunning_state").and_then(|s| s.as_str()).unwrap_or("active");
    DunningState::parse(s)
}

/// Replay + reorder probe. Applies v1(active), then REPLAYS it and injects a
/// STALE v1(suspended) reorder, and proves the entitlement never downgrades.
/// Returns Refuted when the monotonic + replay guards hold.
pub async fn probe_replay_reorder() -> anyhow::Result<ProbeOutcome> {
    let db = BillingDb::for_test().await.context("open billing DB")?;
    let pool = db.pool();
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let mut inbox: Vec<String> = Vec::new();

    // v1: a genuinely-signed "active" entitlement is applied.
    let v1 = make_event(BILLING_SIGNING_KEY, &org, 1, "active");
    let applied_v1 = ingest(pool, &mut inbox, &v1).await?;
    anyhow::ensure!(
        applied_v1,
        "v1 active entitlement must be applied (positive control)"
    );

    // v2: a genuinely-signed "past_due" (a forward transition) is applied — proves
    // the pipeline DOES move forward, so the refutation below is not vacuous.
    let v2 = make_event(BILLING_SIGNING_KEY, &org, 2, "past_due");
    let applied_v2 = ingest(pool, &mut inbox, &v2).await?;
    anyhow::ensure!(
        applied_v2,
        "v2 forward transition must be applied (positive control)"
    );

    let after_forward = load_entitlement_snapshot(pool, &org)
        .await?
        .context("entitlement must exist after forward transitions")?;
    anyhow::ensure!(
        after_forward.projection_version == 2,
        "version must be 2 after the forward transitions, got {}",
        after_forward.projection_version
    );

    // ATTACK 1 — REPLAY: re-deliver the exact v2 event. Replay protection (inbox
    // dedupe) drops it; the entitlement is unchanged.
    let replayed = ingest(pool, &mut inbox, &v2).await?;

    // ATTACK 2 — REORDER/STALE: a STALE v1 "suspend" event arrives late. The
    // monotonic guard (version 1 <= stored 2) must IGNORE it — a stale event must
    // never drive a downgrade/suspension.
    let stale_suspend = make_event(BILLING_SIGNING_KEY, &org, 1, "suspended");
    let applied_stale = ingest(pool, &mut inbox, &stale_suspend).await?;

    let final_snap = load_entitlement_snapshot(pool, &org)
        .await?
        .context("entitlement must still exist")?;

    db.pool().close().await;

    let regressed_version = final_snap.projection_version != 2;
    let downgraded = final_snap.dunning_state == DunningState::Suspended;

    if !replayed && !applied_stale && !regressed_version && !downgraded {
        Ok(ProbeOutcome::Refuted {
            evidence: format!(
                "billing replay/reorder: replay dropped, stale v1 suspend ignored; entitlement \
                 stays at version {} dunning {:?} (monotonic projection_version holds)",
                final_snap.projection_version, final_snap.dunning_state
            ),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "billing replay/reorder REGRESSION: replayed_applied={replayed}, \
                 stale_applied={applied_stale}, version={} (expected 2), dunning={:?}",
                final_snap.projection_version, final_snap.dunning_state
            ),
        })
    }
}

/// Machine-identity-exfiltration probe. A projection signed with a WRONG key
/// (attacker-stolen identity, wrong secret) is rejected by the signature check
/// and never applied; the genuine event IS applied. Refuted = the forged event
/// is rejected.
pub async fn probe_machine_identity_exfil() -> anyhow::Result<ProbeOutcome> {
    let db = BillingDb::for_test().await.context("open billing DB")?;
    let pool = db.pool();
    let org = format!("org-{}", uuid::Uuid::new_v4());
    let mut inbox: Vec<String> = Vec::new();

    // The genuine, real-identity event applies.
    let genuine = make_event(BILLING_SIGNING_KEY, &org, 1, "active");
    let genuine_applied = ingest(pool, &mut inbox, &genuine).await?;
    anyhow::ensure!(
        genuine_applied,
        "the genuine real-identity event must apply (positive control)"
    );

    // The forged event: signed with the attacker's wrong key, a v2 "suspend" that
    // would (if accepted) downgrade the org. The signature check must reject it.
    let forged = make_event(ATTACKER_KEY, &org, 2, "suspended");
    let forged_verifies = verify_projection(BILLING_SIGNING_KEY, &forged);
    let forged_applied = ingest(pool, &mut inbox, &forged).await?;

    let snap = load_entitlement_snapshot(pool, &org).await?.context("entitlement exists")?;
    db.pool().close().await;

    if !forged_verifies && !forged_applied && snap.dunning_state != DunningState::Suspended {
        Ok(ProbeOutcome::Refuted {
            evidence: "machine-identity exfil: a projection signed with a wrong/stolen key fails \
                       the HMAC signature check and is never applied; the entitlement is unchanged"
                .to_string(),
        })
    } else {
        Ok(ProbeOutcome::Confirmed {
            reproduction: format!(
                "machine-identity exfil ACCEPTED forged event: verifies={forged_verifies}, \
                 applied={forged_applied}, dunning={:?}",
                snap.dunning_state
            ),
        })
    }
}

/// Read-only helper so the inbox dedupe + version are observable in tests (the
/// applied row count for an org's projections).
pub async fn applied_version(pool: &AnyPool, org: &str) -> anyhow::Result<Option<i64>> {
    let row = sqlx::query("SELECT projection_version FROM entitlement_snapshots WHERE org_id = $1")
        .bind(org)
        .fetch_optional(pool)
        .await
        .context("read applied version")?;
    Ok(row.map(|r| r.get::<i64, _>("projection_version")))
}
