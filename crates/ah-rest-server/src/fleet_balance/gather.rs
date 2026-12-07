// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The balance model's inputs for one organization, from the server's own
//! state (FBAL-M2, "Inputs gathered from executors, account verdicts and
//! window resets, and ready work; each missing input is reported under
//! `unknown` rather than guessed").
//!
//! What is read, and from where:
//!
//! | Input | Source |
//! | ----- | ------ |
//! | executors | the host registry, the presence registry, and (where BYO executors are enabled) the durable gateway leases with their issued SVIDs and advertised features, merged by executor id as `GET /api/v1/executors` merges them (`handlers::capabilities::list_executors_legacy`) |
//! | offline | presence `Lost` or `Reaped`, or no sign of life at all: no active lease, no live presence row and no available registry entry |
//! | host room | [`HostMeasuresProvider`]; with no reading a live executor is `unknown` |
//! | ownership | `managed` from a managed-class issuance, `cloud` from an active instance lease naming the executor (its `expires_at` is the auto-stop), `owned` otherwise |
//! | running work | the organization's live sessions (`provisioning`, `running`, `resuming`), by the requirement class and executor of their placement record (`AppState::placements`); an unplaced session is in the pool `any` |
//! | waiting work | the sessions in the organization's inbox, `waiting_on_operator.inbox`, and the `filed` and `provisional` issues of the hosted checkout, `waiting_on_operator.issues` of the pool `any` ([`ReadyWorkProvider`]); the other kinds (specs, plans, initiatives) are not counted by any code yet and are 0 |
//! | ready work | [`ReadyWorkProvider`]: the hosted checkout's ready milestones by their `:requires:` and its `open` issues in the pool `any`; with no source (`None`) the inputs say `ready_work_known: false` and the snapshot reports the backlog as unknown (Balance-Model.md § Backlog supply `B`) |
//! | accounts | `GET /api/v1/account-limits`'s accounts through [`super::signal2`] |
//! | operator | [`OperatorSignalsProvider`] |
//!
//! A store that cannot be read fails the gathering ([`GatherError`]): the
//! aggregator then keeps the previous snapshot, whose `at` shows its age,
//! rather than publish one in which a whole input reads as empty.
//!
//! **Team scoping is out of scope.** Every read is the organization-level
//! view (no active team), as the snapshot is one per organization;
//! narrowing it to the caller's active team is not specified by
//! Fleet-Capacity.md Surfaces and is left for a later milestone.

use std::collections::{BTreeMap, HashSet};

use ah_domain_types::executor_features::FeatureDescriptor;
use ah_fleet_balance::inputs::{BalanceInputs, ClassWork, ExecutorInput, HostMeasures};
use ah_fleet_balance::pools::RequirementClass;
use ah_rest_api_contract::fleet_balance::{ExecutorOwnership, HostRoomStatus, WaitingOnOperator};
use ah_rest_api_contract::{FilterQuery, SessionStatus};
use chrono::{DateTime, Utc};

use super::FleetBalanceSettings;
use super::providers::{HostMeasuresProvider, OperatorSignalsProvider};
use crate::config::DeploymentMode;
use crate::executor_presence::ExecutorPresence;
use crate::state::AppState;

/// A store the inputs could not be read from.
#[derive(Debug, Clone, thiserror::Error)]
#[error("fleet balance inputs: {what} could not be read: {detail}")]
pub struct GatherError {
    /// Which input.
    pub what: &'static str,
    /// The store's error.
    pub detail: String,
}

impl GatherError {
    fn new(what: &'static str, detail: impl std::fmt::Display) -> Self {
        Self {
            what,
            detail: detail.to_string(),
        }
    }
}

/// The session statuses that count as running work: a session that holds or
/// is acquiring its executor. `queued` and `paused` sessions hold none; the
/// terminal ones are done.
const LIVE_STATUSES: [SessionStatus; 3] = [
    SessionStatus::Provisioning,
    SessionStatus::Running,
    SessionStatus::Resuming,
];

/// One executor as the gathering sees it, merged from every source.
#[derive(Debug, Default)]
struct Seen {
    features: Vec<FeatureDescriptor>,
    managed: bool,
    presence: Option<ExecutorPresence>,
    lease: bool,
    registry_available: bool,
    cloud_auto_stop: Option<Option<DateTime<Utc>>>,
}

impl Seen {
    /// Offline is the part of Signal 1's `unknown` with no heartbeat within
    /// the liveness window (Snapshot additions, `fleet.machines`): presence
    /// says it is lost or reaped, or nothing says it is alive.
    fn offline(&self) -> bool {
        match self.presence {
            Some(ExecutorPresence::Lost | ExecutorPresence::Reaped) => true,
            Some(ExecutorPresence::Available | ExecutorPresence::Degraded) => false,
            None => !(self.lease || self.registry_available),
        }
    }

    fn ownership(&self) -> ExecutorOwnership {
        if self.cloud_auto_stop.is_some() {
            ExecutorOwnership::Cloud
        } else if self.managed {
            ExecutorOwnership::Managed
        } else {
            ExecutorOwnership::Owned
        }
    }
}

/// The balance model's inputs for `org_id` at `now` (module docs).
pub async fn gather_inputs(
    state: &AppState,
    settings: &FleetBalanceSettings,
    org_id: &str,
    now: DateTime<Utc>,
) -> Result<BalanceInputs, GatherError> {
    let single_user = state.config.deployment_mode == DeploymentMode::SingleUser;
    // A single-user server's one organization sees its untenanted rows, as
    // its inbox and session list do (`inbox::default_inbox_scope`).
    let allow_unscoped = single_user;

    let mut seen = gather_executors(state, org_id, single_user).await?;

    // Work: the inbox first, so a session waiting there counts as waiting
    // and not as running.
    let waiting: HashSet<String> = crate::inbox::waiting_session_ids(state, org_id, allow_unscoped)
        .await
        .map_err(|error| GatherError::new("the inbox", format!("{error:#}")))?
        .into_iter()
        .collect();
    let mut work: BTreeMap<RequirementClass, ClassWork> = BTreeMap::new();
    let mut running_on: BTreeMap<String, BTreeMap<RequirementClass, u32>> = BTreeMap::new();
    for session_id in &waiting {
        let (class, _) = placement_of(state, session_id);
        class_work(&mut work, class).waiting.inbox += 1;
    }
    // One read of the organization's sessions, filtered here: the store's
    // status filter takes one status, and each read loads every session row
    // of the organization, so a read per live status would cost three.
    let filters = FilterQuery {
        // The full list: the balance counts every live session.
        per_page: Some(0),
        ..FilterQuery::default()
    };
    let sessions = state
        .session_store
        .list_sessions_for_tenant(&filters, org_id, allow_unscoped)
        .await
        .map_err(|error| GatherError::new("the live sessions", format!("{error:#}")))?;
    let live = sessions
        .into_iter()
        .filter(|s| LIVE_STATUSES.contains(&s.status) && !waiting.contains(&s.id));
    for session in live {
        let (class, executor) = placement_of(state, &session.id);
        if let Some(executor) = executor.filter(|e| seen.contains_key(e)) {
            *running_on.entry(executor).or_default().entry(class.clone()).or_default() += 1;
        }
        class_work(&mut work, class).running += 1;
    }
    // Signal 3. A ready milestone that a live session is implementing is
    // counted twice, as running above and as ready here: nothing links a
    // session to its milestone yet (Balance-Model.md § Backlog supply `B`,
    // known limits), so `B` can exceed the distinct work.
    let ready_work = settings.ready_work.ready_work(state, org_id).await;
    let ready_work_known = ready_work.is_some();
    if let Some(ready_work) = ready_work {
        for (class, ready) in ready_work.ready {
            class_work(&mut work, class).ready += ready;
        }
        if ready_work.waiting_issues > 0 {
            class_work(&mut work, RequirementClass::any()).waiting.issues +=
                ready_work.waiting_issues;
        }
    }

    let executors = seen
        .iter_mut()
        .map(|(name, seen)| {
            executor_input(
                settings.host_measures.as_ref(),
                org_id,
                name,
                seen,
                running_on.remove(name).unwrap_or_default(),
            )
        })
        .collect();

    let max_concurrent = state
        .config
        .credential_registry
        .as_ref()
        .map(ah_credentials::CredentialsConfig::selection_weights)
        .unwrap_or_default()
        .max_concurrent_per_account;
    let accounts = crate::handlers::account_limits::served_accounts(state, org_id)
        .await
        .map_err(|error| GatherError::new("the account limits", error))?
        .iter()
        .map(|account| {
            super::signal2::account_input(account, now, max_concurrent, &settings.burn_priors)
        })
        .collect();

    Ok(BalanceInputs {
        executors,
        // No footprint is observed yet: the model falls back to its priors.
        fleet_footprint: None,
        accounts,
        work: work.into_values().collect(),
        // No source of ready work: the backlog is unknown, never zero.
        ready_work_known,
        operator: OperatorSignalsProvider::operator(settings.operator.as_ref(), org_id),
    })
}

/// The work entry of `class`, created empty.
fn class_work(
    work: &mut BTreeMap<RequirementClass, ClassWork>,
    class: RequirementClass,
) -> &mut ClassWork {
    work.entry(class.clone()).or_insert_with(|| ClassWork {
        class,
        running: 0,
        ready: 0,
        waiting: WaitingOnOperator::default(),
    })
}

/// The requirement class and executor of `session_id`'s placement; the pool
/// `any` and no executor for a session placed without a record.
fn placement_of(state: &AppState, session_id: &str) -> (RequirementClass, Option<String>) {
    match state.placements.record_for_session(session_id) {
        Some(record) => (
            RequirementClass::new(record.required_features),
            record.executor_id,
        ),
        None => (RequirementClass::any(), None),
    }
}

/// One executor's input: its verdict (offline, or the provider's reading, or
/// `unknown`), its ownership, features and running sessions.
fn executor_input(
    host_measures: &dyn HostMeasuresProvider,
    org_id: &str,
    name: &str,
    seen: &mut Seen,
    running: BTreeMap<RequirementClass, u32>,
) -> ExecutorInput {
    let reading = if seen.offline() {
        None
    } else {
        host_measures.reading(org_id, name)
    };
    let verdict = match &reading {
        _ if seen.offline() => HostRoomStatus::Offline,
        Some(reading) => reading.verdict,
        None => HostRoomStatus::Unknown,
    };
    ExecutorInput {
        name: name.to_string(),
        verdict,
        ownership: seen.ownership(),
        features: std::mem::take(&mut seen.features),
        // The measures of an `unknown` or `offline` executor are not read by
        // the model (`ah_fleet_balance::compute::executor_compute`); these
        // zeros stand for "no reading", never for an empty host.
        measures: reading.map_or(
            HostMeasures {
                cores: 0.0,
                busy_cores: 0.0,
                memory_total_bytes: 0.0,
                memory_available_bytes: 0.0,
                free_slots: None,
            },
            |reading| reading.measures,
        ),
        footprint: reading.and_then(|reading| reading.footprint),
        running,
        // No code records when an executor last ran a session, so no rented
        // executor is reported as idling (perishable `rented_compute_idling`).
        idle_since: None,
        auto_stop_at: seen.cloud_auto_stop.flatten(),
    }
}

/// Every executor `org_id` may enumerate, merged by id from the host
/// registry, the presence registry, the gateway leases and the instance
/// leases (module docs).
async fn gather_executors(
    state: &AppState,
    org_id: &str,
    single_user: bool,
) -> Result<BTreeMap<String, Seen>, GatherError> {
    let mut seen: BTreeMap<String, Seen> = BTreeMap::new();

    // The in-memory host registry; in a multi-tenant deployment only the
    // organization's own hosts, never an unscoped one
    // (`fleet_assignment::AvailableHost::org_id`).
    for host in state.host_registry.get_all_hosts() {
        if single_user || host.org_id.as_deref() == Some(org_id) {
            let entry = seen.entry(host.name).or_default();
            entry.registry_available |= host.available;
        }
    }

    // The presence FSM: the liveness the `offline` count reads.
    for record in state.executor_presence.records().await {
        if single_user || record.org_id.as_deref() == Some(org_id) {
            let entry = seen.entry(record.executor_id).or_default();
            entry.presence = Some(match entry.presence {
                // One id bound twice (a single-user server sees every
                // binding): the livelier row wins.
                Some(previous) if liveness(previous) > liveness(record.state.presence) => previous,
                _ => record.state.presence,
            });
        }
    }

    // The durable gateway leases, in the organization's signed transaction,
    // as the executor listing reads them.
    if state.config.platform.byo_executor_enabled {
        let unavailable = |error: String| GatherError::new("the executor gateway leases", error);
        let mut tx = state
            .db
            .begin_tenant_tx(org_id)
            .await
            .map_err(|error| unavailable(error.to_string()))?;
        let gateways = ah_local_db::ExecutorGatewayStore::list_active_for_team_on(
            &mut tx,
            ah_local_db::DEFAULT_CELL_ID,
            org_id,
            None,
            Utc::now().timestamp(),
        )
        .await
        .map_err(|error| unavailable(error.to_string()))?;
        for gateway in gateways {
            // The issuance says whether the host is managed (Fleet Connect
            // K2b); an unreadable one is reported as not managed rather than
            // fail the whole sample.
            let managed = match gateway.svid_serial.as_deref() {
                Some(serial) => match ah_local_db::IssuedSvidStore::get_by_serial_for_tenant_on(
                    &mut tx, org_id, serial,
                )
                .await
                {
                    Ok(row) => row.is_some_and(|row| row.managed.is_some()),
                    Err(error) => {
                        tracing::warn!(
                            executor_id = %gateway.executor_id,
                            %error,
                            "fleet balance: could not read the issued SVID behind this \
                             gateway; counting the executor as owned"
                        );
                        false
                    }
                },
                None => false,
            };
            // With the organization's predicate: SQLite has no row security,
            // and executor ids are not unique across organizations, so
            // another organization's inventory of the same id would
            // otherwise shape this one's pools.
            let features = ah_local_db::ExecutorFeaturesStore::list_for_executor_of_org_on(
                &mut tx,
                &gateway.executor_id,
                org_id,
            )
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    executor_id = %gateway.executor_id,
                    %error,
                    "fleet balance: could not read this executor's advertised features; \
                     it satisfies only the pool `any`"
                );
                Vec::new()
            });
            let entry = seen.entry(gateway.executor_id).or_default();
            entry.lease = true;
            entry.managed |= managed;
            entry.features = features;
        }
        tx.commit().await.map_err(|error| unavailable(error.to_string()))?;
    }

    // Rented compute: an active instance lease naming the executor. Read
    // with the unscoped store and filtered by organization here; on a hosted
    // database whose row security hides the leases from the bare pool none
    // is found, and the executors are reported by their issuance alone.
    match ah_local_db::LeaseStore::new(state.db.pool()).list_active().await {
        Ok(leases) => {
            for lease in leases {
                if !(single_user || lease.org_id == org_id) {
                    continue;
                }
                let Some(entry) = lease.executor_id.as_deref().and_then(|id| seen.get_mut(id))
                else {
                    continue;
                };
                let auto_stop = lease
                    .expires_at
                    .as_deref()
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.with_timezone(&Utc));
                entry.cloud_auto_stop = Some(auto_stop);
            }
        }
        Err(error) => tracing::warn!(
            %error,
            "fleet balance: could not read the instance leases; no executor is reported as cloud"
        ),
    }

    Ok(seen)
}

/// Orders presence states by how alive they say the executor is.
fn liveness(presence: ExecutorPresence) -> u8 {
    match presence {
        ExecutorPresence::Available => 3,
        ExecutorPresence::Degraded => 2,
        ExecutorPresence::Lost => 1,
        ExecutorPresence::Reaped => 0,
    }
}
