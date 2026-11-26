// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros.
#![allow(clippy::disallowed_methods)]

//! The Manager on a multi-tenant PostgreSQL hub (FM22, Bridge Manager BRM1;
//! `specs/Manager-Agent.md` FM-AREQ51, operator decision D1, 2026-11-24: "I
//! don't understand why the manager is refusing to install on a PostgreSQL
//! instance. This should be possible."): a multi-tenant server installs a
//! Manager for each tenant, and one tenant's request, listing or status never
//! shows another tenant's Manager, conversation or session.
//!
//! The hub is the production hosted server in multi-tenant mode on the real
//! ephemeral PostgreSQL (`DATABASE_URL`, provided by
//! `scripts/with-ephemeral-postgres.sh`; its absence fails the tests rather
//! than skipping them): a multi-tenant server cannot start on PostgreSQL
//! without the forced-RLS foundation, so `common/hosted_pg_hub.rs` builds the
//! shape `hosted_boot_pg.rs` builds (one-shot migration, restricted logins,
//! `platform.byo_executor_enabled`, a user, organization, team and live
//! executor per tenant) and serves it through `DefaultServerDependencies` and
//! `Server`, as production boots it. Requests carry each tenant's bearer,
//! `X-AH-Tenant` and `X-AH-Team`.
//!
//! # Mocks
//!
//! The executors are a database fleet nothing claims work from (no agent
//! runs): what is under test is whether a Manager exists for a tenant and
//! where its records and sessions are visible, not what an agent says.

mod common;
#[path = "common/hosted_pg_hub.rs"]
mod hosted_pg_hub;
#[path = "common/manager_hub.rs"]
mod manager_hub;

use manager_hub::{
    DUE, Findings, Hub, HubSpec, Shape, commit_journal_entry, default_org, run_large,
};

/// FM-AREQ51, "Any server": a hub in multi-tenant mode on the PostgreSQL
/// backend installs the Manager for a tenant and reports it in
/// `GET /api/v1/manager/status`; it is not refused with
/// `manager_session_unavailable`.
///
/// Negative control: a multi-tenant PostgreSQL hub with no Manager agent
/// configured still reports why nothing is installed.
#[test]
fn manager_installs_on_a_postgresql_backed_multi_tenant_hub() {
    run_large("manager-install-pg", || async {
        // The negative control first: with no Manager configured the status
        // says so, and says why.
        // Only one hosted fixture may be alive at a time (the cluster-global
        // crypto executor role admits one owner), so the control's is dropped
        // before the next starts.
        {
            let (unconfigured, tenants) = hosted_pg_hub::start(1, false).await;
            let status = unconfigured.manager_status(&tenants[0].org_id).await;
            assert_eq!(status["evaluation"]["running"], false, "{status}");
            assert_eq!(
                status["evaluation"]["reason"]["code"], "manager_session_unavailable",
                "{status}"
            );
            assert!(
                status["evaluation"]["reason"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("without a Manager configuration")),
                "a server with no Manager agent says it was started without one: {status}"
            );
        }

        let (hub, tenants) = hosted_pg_hub::start(1, true).await;
        let org = &tenants[0].org_id;
        let status = hub.manager_status(org).await;
        assert_eq!(
            status["evaluation"]["running"], true,
            "the multi-tenant PostgreSQL hub installs the Manager for tenant {org}; its status \
             is {status}"
        );
        assert_ne!(
            status["evaluation"]["reason"]["code"], "manager_session_unavailable",
            "{status}"
        );
        assert_eq!(
            status["tenant"],
            org.as_str(),
            "the status names the tenant the Manager runs for: {status}"
        );
    });
}

/// FM-AREQ51, "Any server": two tenants each have a Manager, and tenant A's
/// status, conversations and sessions never appear to tenant B; B's request
/// for A's conversation is `404`. The same requests by the owning tenant
/// succeed.
///
/// The journal has no REST route: the seed a tenant's Manager session reads
/// it through is the session's prompt, and each tenant's session carries its
/// own tenant's conversation only (below). A per-tenant journal location is
/// the seam FM22's tenant-scoping commit adds; its own check follows it
/// (`a_tenants_manager_is_seeded_from_its_own_journal`).
#[test]
fn a_tenant_cannot_see_another_tenants_manager() {
    run_large("manager-tenants-pg", || async {
        let (hub, tenants) = hosted_pg_hub::start(2, true).await;
        let tenant_a = tenants[0].org_id.clone();
        let tenant_b = tenants[1].org_id.clone();
        let mut findings = Findings::default();

        // Each tenant has a Manager.
        for (label, org) in [("A", &tenant_a), ("B", &tenant_b)] {
            let state = hub.manager_state(org).await;
            findings.check(state == "running", || {
                format!("tenant {label} has no Manager: {state}")
            });
        }

        // Each tenant talks to its Manager.
        let marker_a = format!("ALPHA-{}", uuid::Uuid::new_v4().simple());
        let marker_b = format!("BRAVO-{}", uuid::Uuid::new_v4().simple());
        let conversation_a = hub
            .start_conversation(
                &tenant_a,
                &format!("{marker_a}: what is the state of the train?"),
            )
            .await;
        let conversation_b = hub
            .start_conversation(
                &tenant_b,
                &format!("{marker_b}: what is blocking the release?"),
            )
            .await;

        // The owning tenant's requests succeed (the negative control) ...
        let (status, body) = hub
            .get(
                &tenant_a,
                &format!("/manager/conversations/{conversation_a}"),
            )
            .await;
        findings.check(status == 200, || {
            format!("tenant A cannot read its own conversation: {status} {body}")
        });
        let (status, body) = hub
            .get(
                &tenant_a,
                &format!("/manager/conversations/{conversation_a}/turns"),
            )
            .await;
        findings.check(status == 200, || {
            format!("tenant A cannot read its own turns: {status} {body}")
        });

        // ... and another tenant's request for it is a 404.
        for path in [
            format!("/manager/conversations/{conversation_a}"),
            format!("/manager/conversations/{conversation_a}/turns"),
            format!("/manager/conversations/{conversation_a}/feedback"),
        ] {
            let (status, body) = hub.get(&tenant_b, &path).await;
            findings.check(status == 404, || {
                format!("tenant B's GET {path} is {status}, not 404: {body}")
            });
        }
        let (status, body) = hub
            .post(
                &tenant_b,
                &format!("/manager/conversations/{conversation_a}/turns"),
                &serde_json::json!({ "text": "a turn in somebody else's conversation" }),
            )
            .await;
        findings.check(status == 404, || {
            format!("tenant B posted a turn to tenant A's conversation: {status} {body}")
        });

        // Listings hold a tenant's own conversations only.
        for (label, org, own, other) in [
            ("A", &tenant_a, &conversation_a, &conversation_b),
            ("B", &tenant_b, &conversation_b, &conversation_a),
        ] {
            let (status, listing) = hub.get(org, "/manager/conversations?state=all").await;
            let ids: Vec<&str> = listing["items"]
                .as_array()
                .map(|items| items.iter().filter_map(|item| item["id"].as_str()).collect())
                .unwrap_or_default();
            findings.check(status == 200 && ids.contains(&own.as_str()), || {
                format!("tenant {label}'s listing lacks its own conversation: {status} {listing}")
            });
            findings.check(!ids.contains(&other.as_str()), || {
                format!("tenant {label}'s listing shows the other tenant's conversation: {listing}")
            });
        }

        // The status never names the other tenant.
        for (label, org, other_org) in [("A", &tenant_a, &tenant_b), ("B", &tenant_b, &tenant_a)] {
            let status = hub.manager_status(org).await.to_string();
            findings.check(!status.contains(other_org.as_str()), || {
                format!("tenant {label}'s Manager status names the other tenant: {status}")
            });
        }

        // The Manager's sessions are the tenant's own: each tenant lists the
        // session that answers its conversation, whose prompt carries its own
        // conversation and never the other's.
        let sessions_a = hub.manager_sessions_within(&tenant_a, 1, DUE).await;
        let sessions_b = hub.manager_sessions_within(&tenant_b, 1, DUE).await;
        for (label, sessions, own, other) in [
            ("A", &sessions_a, &marker_a, &marker_b),
            ("B", &sessions_b, &marker_b, &marker_a),
        ] {
            findings.check(!sessions.is_empty(), || {
                format!("tenant {label} lists no Manager session after its conversation turn")
            });
            findings.check(
                sessions
                    .iter()
                    .any(|s| s["task"]["prompt"].as_str().is_some_and(|p| p.contains(own.as_str()))),
                || format!("no Manager session of tenant {label} carries its conversation: {sessions:?}"),
            );
            findings.check(
                sessions
                    .iter()
                    .all(|s| s["task"]["prompt"].as_str().is_none_or(|p| !p.contains(other.as_str()))),
                || format!("a Manager session of tenant {label} carries the other tenant's conversation"),
            );
        }
        let ids_a: Vec<&str> = sessions_a.iter().filter_map(|s| s["id"].as_str()).collect();
        findings.check(
            sessions_b
                .iter()
                .filter_map(|s| s["id"].as_str())
                .all(|id| !ids_a.contains(&id)),
            || "a Manager session is listed by both tenants".to_string(),
        );
        findings.finish();
    });
}

/// The journal entry the default organization's workspace holds
/// (`common/manager_hub.rs` `journal_workspace` callers).
const DEFAULT_JOURNAL_MARKER: &str = "The release train left on time";

/// The prompt of the Manager session that answers the conversation turn
/// carrying `turn_marker` as `org`: the seed (the journal's entries) then the
/// event, as the host hands them to the agent.
async fn session_prompt(hub: &Hub, org: &str, turn_marker: &str) -> Option<String> {
    hub.manager_sessions_within(org, 1, DUE)
        .await
        .iter()
        .filter_map(|s| s["task"]["prompt"].as_str())
        .find(|p| p.contains(turn_marker))
        .map(str::to_string)
}

/// FM-AREQ51, "Any server" (the seed): a tenant's Manager session is seeded
/// from the journal under that tenant's own feed state
/// (`<feed_state>/<tenant>/journal`), never another tenant's and never the
/// default organization's.
///
/// Each tenant's journal gets an entry with a marker of its own before the
/// tenant posts a turn; the Manager session's prompt (the seed the host
/// hands the agent) must hold that tenant's marker, and neither the other
/// tenant's nor the default organization's.
///
/// Negative control: on a self-hosted (single-user) server the default
/// organization's journal still seeds the default tenant's Manager.
#[test]
fn a_tenants_manager_is_seeded_from_its_own_journal() {
    run_large("manager-seed-tenants-pg", || async {
        let mut findings = Findings::default();
        let journal_a = format!("JOURNAL-ALPHA-{}", uuid::Uuid::new_v4().simple());
        let journal_b = format!("JOURNAL-BRAVO-{}", uuid::Uuid::new_v4().simple());
        let turn_a = format!("TURN-ALPHA-{}", uuid::Uuid::new_v4().simple());
        let turn_b = format!("TURN-BRAVO-{}", uuid::Uuid::new_v4().simple());
        {
            let (hub, tenants) = hosted_pg_hub::start(2, true).await;
            let tenant_a = tenants[0].org_id.clone();
            let tenant_b = tenants[1].org_id.clone();
            let feed_state = hub.feed_state.clone().expect("the hub has a Manager");
            // A tenant's Manager, and with it its journal, exists once the
            // tenant needs it.
            for org in [&tenant_a, &tenant_b] {
                assert_eq!(hub.manager_state(org).await, "running");
            }
            for (org, name, marker) in [
                (&tenant_a, "alpha", &journal_a),
                (&tenant_b, "bravo", &journal_b),
            ] {
                let journal = feed_state.join(org).join("journal");
                assert!(
                    journal.join(".git").exists(),
                    "tenant {org}'s journal is a repository of its own at {}",
                    journal.display()
                );
                commit_journal_entry(&journal, name, &format!("* {marker}\n"));
            }
            hub.start_conversation(&tenant_a, &format!("{turn_a}: where are we?")).await;
            hub.start_conversation(&tenant_b, &format!("{turn_b}: where are we?")).await;
            for (label, org, turn, own, other) in [
                ("A", &tenant_a, &turn_a, &journal_a, &journal_b),
                ("B", &tenant_b, &turn_b, &journal_b, &journal_a),
            ] {
                let Some(prompt) = session_prompt(&hub, org, turn).await else {
                    findings.note(format!(
                        "tenant {label} has no Manager session for its turn"
                    ));
                    continue;
                };
                findings.check(prompt.contains(own.as_str()), || {
                    format!("tenant {label}'s seed lacks its own journal entry {own}")
                });
                findings.check(!prompt.contains(other.as_str()), || {
                    format!("tenant {label}'s seed holds the other tenant's journal entry {other}")
                });
                findings.check(!prompt.contains(DEFAULT_JOURNAL_MARKER), || {
                    format!("tenant {label}'s seed holds the default organization's journal")
                });
            }
        }

        // The negative control: the default tenant's journal seeds the
        // default tenant's Manager.
        let hub = Hub::start(HubSpec::new(Shape::SingleUser)).await;
        let org = default_org();
        let turn = format!("TURN-DEFAULT-{}", uuid::Uuid::new_v4().simple());
        hub.start_conversation(org, &format!("{turn}: where are we?")).await;
        match session_prompt(&hub, org, &turn).await {
            Some(prompt) => findings.check(prompt.contains(DEFAULT_JOURNAL_MARKER), || {
                "the default tenant's seed lacks the default journal's entry".to_string()
            }),
            None => findings.note("the default tenant has no Manager session".to_string()),
        }
        findings.finish();
    });
}
