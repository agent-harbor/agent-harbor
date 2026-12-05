// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The store of enrolled approval front-ends (`ah_local_db::ApprovalFrontEnds`;
//! `specs/Interactive-Login-Requests.md` APR-AREQ12; migration
//! `20261205000100_approval_front_ends`).
//!
//! Run: `cargo nextest run -p ah-local-db --test approval_front_ends`

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::{ApprovalFrontEnds, Database, FrontEndEnrolled, PoolConfig};
use test_log::TestLog;

/// A front-end is enrolled once per name in an organization, listed and found
/// with its public key and person, records its decisions, and stays on record
/// when revoked: a revoked front-end is inactive, is not revoked twice, and its
/// name is not enrolled again. Another organization sees none of it. Names
/// that are empty, too long or not plain ASCII are refused.
///
/// @tag ah-local-db approvals
/// @spec specs/Interactive-Login-Requests.md#apr-areq12-an-operator-trusted-front-end-decides-approval-requests-itself-statusproposed
#[tokio::test]
async fn a_front_end_is_enrolled_once_found_and_revoked_on_record() {
    let mut log = TestLog::new("approval-front-ends");
    let temp = tempfile::tempdir().expect("tempdir");
    let db = Database::open_sqlite_path(&temp.path().join("state.db"), &PoolConfig::default())
        .await
        .expect("open SQLite");
    let org = "org-a";
    let mut tx = db.begin_tenant_tx(org).await.expect("tx");
    let conn = tx.as_mut();

    let enrolled = ApprovalFrontEnds::enrol(conn, org, "codetracer", "pk-1", "person-1")
        .await
        .expect("enrol");
    assert_eq!(enrolled, FrontEndEnrolled::Stored);
    let again = ApprovalFrontEnds::enrol(conn, org, "codetracer", "pk-2", "person-2")
        .await
        .expect("enrol again");
    assert_eq!(
        again,
        FrontEndEnrolled::NameTaken,
        "a name is enrolled once"
    );
    for bad in ["", "has space", &"x".repeat(65), "naïve"] {
        assert!(
            ApprovalFrontEnds::enrol(conn, org, bad, "pk", "person-1").await.is_err(),
            "{bad:?} is refused as a name"
        );
    }

    let found = ApprovalFrontEnds::find(conn, org, "codetracer")
        .await
        .expect("find")
        .expect("enrolled");
    log.record(format!("found: {found:?}"));
    assert_eq!(
        found.public_key, "pk-1",
        "the first enrolment's key is kept"
    );
    assert_eq!(found.enrolled_by, "person-1");
    assert!(found.is_active());
    assert!(found.last_used_at.is_none());

    ApprovalFrontEnds::record_use(conn, org, "codetracer")
        .await
        .expect("record use");
    assert!(ApprovalFrontEnds::revoke(conn, org, "codetracer").await.expect("revoke"));
    assert!(
        !ApprovalFrontEnds::revoke(conn, org, "codetracer").await.expect("revoke twice"),
        "a front-end is revoked once"
    );
    assert!(
        !ApprovalFrontEnds::revoke(conn, org, "nobody").await.expect("revoke unknown"),
        "an unknown front-end is not revoked"
    );
    let listed = ApprovalFrontEnds::list(conn, org).await.expect("list");
    log.record(format!("listed: {listed:?}"));
    assert_eq!(listed.len(), 1, "a revoked front-end stays on record");
    assert!(!listed[0].is_active());
    assert!(
        listed[0].last_used_at.is_some(),
        "its decision was recorded"
    );
    assert_eq!(
        ApprovalFrontEnds::enrol(conn, org, "codetracer", "pk-3", "person-1")
            .await
            .expect("enrol after revoke"),
        FrontEndEnrolled::NameTaken,
        "a revoked name is not enrolled again"
    );
    tx.commit().await.expect("commit");

    let mut other = db.begin_tenant_tx("org-b").await.expect("tx");
    assert!(
        ApprovalFrontEnds::list(other.as_mut(), "org-b").await.expect("list").is_empty(),
        "another organization sees none of it"
    );
}
