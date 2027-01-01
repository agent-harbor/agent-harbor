// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Capability discovery endpoints

use std::collections::HashSet;

use crate::config::DeploymentMode;
use crate::fleet_assignment::HostRegistry;
use crate::handlers::executors::{
    ExecutorBinding, FleetCaller, executor_inventory, executor_use_entitlement, fleet_entitlement,
    project_executor_capabilities,
};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;
use crate::{ServerError, ServerResult};
use ah_domain_types::executor_features::FeatureDescriptor;
use ah_domain_types::executor_features::session_root::SessionRootReport;
use ah_local_db::{
    DEFAULT_CELL_ID, ExecutorFeaturesStore, ExecutorGatewayStore, TeamContext, TenantContext,
};
use ah_rest_api_contract::{
    AgentCapability, Executor, ExecutorInventory, PaginationQuery, RuntimeCapability, RuntimeType,
};
use axum::Json;
use axum::extract::{Extension, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};

/// Response wrapper for list endpoints to match client expectations.
/// The TypeScript client expects all list endpoints to return `{ items: [...] }` structure.
#[derive(Serialize)]
pub struct AgentsListResponse {
    pub items: Vec<AgentCapability>,
}

/// Response wrapper for runtimes list endpoint
#[derive(Serialize)]
pub struct RuntimesListResponse {
    pub items: Vec<RuntimeCapability>,
}

/// Response wrapper for the executors list endpoint.
///
/// Agentic-UX M9 moved this to [`ExecutorInventory`] in the contract crate,
/// because three readers need the same shape: the handler that writes it, the
/// REST client `ah executor list` reads it with, and the stub the CLI suite
/// answers with. A local struct would have let the stub drift from the server
/// and made the CLI cells assert against a shape nothing serves. The alias is
/// kept so existing callers of the name still resolve.
pub type ExecutorsListResponse = ExecutorInventory;

/// List available agents
pub async fn list_agents() -> ServerResult<Json<AgentsListResponse>> {
    let agents = vec![
        AgentCapability {
            agent_type: "codex".to_string(),
            versions: vec!["latest".to_string()],
        },
        AgentCapability {
            agent_type: "claude-code".to_string(),
            versions: vec!["latest".to_string()],
        },
        AgentCapability {
            agent_type: "openhands".to_string(),
            versions: vec!["latest".to_string()],
        },
    ];

    Ok(Json(AgentsListResponse { items: agents }))
}

/// List available runtimes
pub async fn list_runtimes() -> ServerResult<Json<RuntimesListResponse>> {
    let runtimes = vec![
        RuntimeCapability {
            runtime_type: RuntimeType::Devcontainer,
            images: vec!["ghcr.io/devcontainers/base:ubuntu".to_string()],
            paths: vec![".devcontainer/devcontainer.json".to_string()],
            sandbox_profiles: vec!["disabled".to_string(), "local".to_string()],
        },
        RuntimeCapability {
            runtime_type: RuntimeType::Local,
            images: vec![],
            paths: vec![],
            sandbox_profiles: vec!["disabled".to_string(), "local".to_string()],
        },
    ];

    Ok(Json(RuntimesListResponse { items: runtimes }))
}

/// Query parameters carried by the M8.g
/// `GET /api/v1/executors?features=<name>&healthy=true` view of this
/// endpoint.
///
/// Parsed loosely (every field optional) so the legacy pagination view
/// is unaffected.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExecutorsListQuery {
    /// Comma-separated feature names. When non-empty, dispatch to
    /// the M8.g feature-filtered handler in
    /// `handlers::executor_features::list_executors_by_features` and
    /// return the inventory shape `{ "executors": [...] }` instead
    /// of the legacy `ExecutorsListResponse` shape.
    #[serde(default)]
    pub features: Option<String>,
    /// M8.g: only Available rows when set.
    #[serde(default)]
    pub healthy: Option<bool>,
    /// Legacy pagination — only honoured on the legacy code path.
    #[serde(default)]
    pub page: Option<u32>,
    /// Legacy pagination — only honoured on the legacy code path.
    #[serde(default, rename = "perPage")]
    pub per_page: Option<u32>,
}

/// List available executors.
///
/// Returns executors from the dynamic host registry by default. When
/// the M8.g `features=` query parameter is supplied, dispatches to
/// the capability inventory handler and returns the M8.g shape
/// `{ "executors": [ids] }` instead.
///
/// In multi-tenant mode, the legacy view filters by the calling
/// tenant via the host registry and the signed-org BYO gateway authority.
/// The M8.g inventory view reads the org-keyed `executor_features` in the
/// caller's signed org transaction (see the `handlers::executor_features`
/// module docs), so it lists the caller's executors only.
pub async fn list_executors(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Query(query): Query<ExecutorsListQuery>,
) -> axum::response::Response {
    // M8.g dispatch: when the caller passes the `features=` query
    // parameter at all (even empty), they are asking the
    // capability-inventory question and expect the M8.g response
    // shape (`{ "executors": [ids] }`). With no `features=` we fall
    // through to the legacy host-registry view that returns
    // `{ items: Executor[] }` with pagination metadata.
    //
    // The "empty features" case is meaningful: callers use it to
    // ask "which executors have anything advertised at all?", and
    // the M8.g handler's `list_known_executors` path answers that.
    let dispatch_to_features = query.features.is_some();

    if dispatch_to_features {
        // Agentic-UX M9: the fleet-level entitlement is a property of the
        // ROUTE, not of one of its two arms. The legacy arm below applies the
        // verdict where it assembles its envelope (`executor_inventory`), and
        // before this guard the M8.g arm applied none at all -- so a caller
        // whose credential resolved no organization membership was refused
        // `GET /api/v1/executors` and served the very same inventory by
        // `GET /api/v1/executors?features=`, which is the "show me everyone
        // you know about" form. One extra query parameter is not an
        // authorization boundary.
        //
        // The refusal is a status and not an empty list on purpose: this arm's
        // shape is a bare `{ "executors": [ids] }` with nowhere to carry a
        // verdict, and an empty list is exactly the answer M9 exists to stop
        // conflating with "you may not look".
        let entitlement =
            fleet_entitlement(state.config.deployment_mode, principal.role.as_deref());
        if let ah_rest_api_contract::FleetEntitlement::NotEntitled {
            missing_entitlement,
            role,
        } = &entitlement
        {
            return ServerError::Forbidden(format!(
                "not entitled to enumerate this organization's executors: {} grants no \
                 '{missing_entitlement}'. This says nothing about how many executors exist.",
                match role {
                    Some(role) => format!("the role '{role}'"),
                    None =>
                        "this credential, which carries no organization membership,".to_string(),
                }
            ))
            .into_response();
        }
        return crate::handlers::executor_features::list_executors_by_features(
            Extension(tenant_ctx),
            State(state),
            Query(crate::handlers::executor_features::ListExecutorsQuery {
                features: query.features,
                healthy: query.healthy,
            }),
        )
        .await
        .into_response();
    }

    let pagination = PaginationQuery {
        page: query.page,
        per_page: query.per_page,
    };
    match list_executors_legacy(team_ctx, principal, state, pagination).await {
        Ok(json) => json.into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

pub(crate) async fn list_executors_legacy(
    team_ctx: TeamContext,
    principal: AuthenticatedTenantPrincipal,
    state: AppState,
    pagination: PaginationQuery,
) -> ServerResult<Json<ExecutorsListResponse>> {
    let org_id = team_ctx.org_id().as_str();
    let team_id = team_ctx.team().map(|team| team.as_str());

    // Agentic-UX M9: resolve the fleet-level entitlement FIRST, so an empty
    // list and a forbidden one are different responses rather than the same
    // bytes. A caller who may not enumerate is not asked about, either: the
    // reads below are skipped entirely.
    let entitlement = fleet_entitlement(state.config.deployment_mode, principal.role.as_deref());
    let caller = FleetCaller {
        mode: state.config.deployment_mode,
        org_id,
        user_id: principal.user_id.as_deref(),
    };
    let page = pagination.page.unwrap_or(1).max(1);
    let per_page = pagination.per_page.unwrap_or(50).clamp(1, 200);
    // A caller who may not enumerate is not asked about either: neither read
    // below runs for one.
    //
    // **This guard and `executor_inventory`'s own check mask each other, and
    // the verification pass measured it rather than reasoning about it.**
    // Removing this guard alone changes nothing a caller sees (every cell
    // stays green) because the assembler still empties the list; removing the
    // assembler's check alone changes nothing *this handler's* cell sees,
    // because the list reaching it is already empty. Only removing BOTH
    // discloses an executor id, and only then does the disclosure assertion in
    // `test_the_list_handler_applies_the_requests_own_entitlement` fail. So
    // the assembler is not "the one place the verdict is applied": it is one
    // of two, and the safety of an unentitled response rests on both. Each is
    // separately pinned -- the assembler by
    // `test_an_empty_fleet_and_an_unentitled_caller_are_different_responses`,
    // which calls it directly with a NON-empty vector, and this guard by
    // nothing, which is why it is documented as a cost guard rather than
    // claimed as an enforcement point.
    //
    // What a single *decision* buys is still real, and it is what the mutation
    // pass found: the verdict used to be re-DECIDED at an early return beside
    // a final `executor_inventory` call, so each site was observationally
    // identical to a constant on its own and a build in which entitlement was
    // a constant `entitled` passed every cell. There is one `fleet_entitlement`
    // call on this path now, and mutating it is observable.
    let hosts = if entitlement.is_entitled() {
        state.host_registry.get_available_hosts()
    } else {
        Vec::new()
    };
    let mut all_executors: Vec<Executor> = hosts
        .into_iter()
        .filter(|host| {
            state.config.deployment_mode == DeploymentMode::SingleUser
                || host.org_id.as_deref() == Some(org_id)
        })
        .map(|h| {
            let os = format!("{:?}", h.os).to_lowercase();
            // `Ok(())` at this site, **by construction**, and the mutation
            // campaign measured that: replacing the verdict here with a
            // constant killed nothing. The filter above has already dropped a
            // host of another organization in multi-tenant mode, registry
            // hosts carry no owner, and an unentitled caller never reaches
            // this mapping — so none of the three denials is reachable. The
            // call is kept rather than short-circuited so that the visibility
            // filter and the entitlement verdict cannot develop two answers
            // if the filter is ever widened; it is documented as constant so
            // nobody reads it as a live check.
            let binding = ExecutorBinding {
                org_id: h.org_id.as_deref(),
                owner_user_id: None,
            };
            Executor {
                id: h.name.clone(),
                // Agentic-UX M9: the legacy display strings are unchanged for
                // the readers that already parse them, and the matchable
                // projection beside them tells the truth about the arch — the
                // in-memory registry records an OS and NOT an architecture, so
                // `capabilities.arch` is absent while this field keeps the
                // `x86_64` the WebUI has always been shown.
                capabilities: project_executor_capabilities(
                    Some(&os),
                    None,
                    &[],
                    executor_use_entitlement(&entitlement, caller, binding),
                ),
                os,
                arch: "x86_64".to_string(),
                snapshot_capabilities: vec![],
                health: "healthy".to_string(),
                overlay: None,
                org_id: h.org_id.clone(),
                // The in-memory host registry predates enrollment provenance and
                // holds no evidence either way; saying nothing is the honest
                // answer, and Fleet Connect M2 does not invent one.
                source: None,
                // The registry holds no advertised features either: unknown,
                // unless a gateway row below fills it in.
                session_root: Default::default(),
            }
        })
        .collect();

    // Hosted BYO gateways and the public REST server are separate processes,
    // so the REST process's in-memory host/presence registries cannot describe
    // live operator executors. Use the same durable org/team-scoped authority as
    // task placement: a current gateway lease bound to an active issued SVID.
    // This makes the WebUI inventory agree with the scheduler without trusting
    // cleartext executor claims or leaking another org/team's executor ids.
    //
    // Fleet Connect M2 widened this from multi-tenant-only to "wherever BYO
    // executors are enabled". The gate was never about tenancy — the query
    // below is org-scoped in every mode, and in a single-user deployment the
    // one org is the caller's — it was about which deployments had hosted
    // gateways at all. A single-user `ah server start` with the fleet listener
    // up has exactly the same split-process problem, and before this the
    // machine a user had just enrolled by signing in was invisible in the very
    // endpoint that answers "what is in my fleet?".
    //
    // Every read below runs in the caller's signed org transaction: the team
    // predicate reads `executor_team_authorizations` (forced-RLS on hosted
    // PostgreSQL, so an executor authorized into the active team is invisible
    // on the bare request pool), and the provenance lookup reads the SVID
    // qualified by the same org. The transaction only reads.
    if entitlement.is_entitled() && state.config.platform.byo_executor_enabled {
        let inventory_unavailable = |err: String| {
            tracing::error!(
                org_id,
                team_id = team_id.unwrap_or("<org-level>"),
                error = %err,
                "hosted BYO executor inventory authority is unavailable"
            );
            ServerError::Internal(
                "Hosted BYO executor inventory is temporarily unavailable".to_string(),
            )
        };
        let mut tx = state
            .db
            .begin_tenant_tx(org_id)
            .await
            .map_err(|err| inventory_unavailable(err.to_string()))?;
        let gateways = ExecutorGatewayStore::list_active_for_team_on(
            &mut tx,
            DEFAULT_CELL_ID,
            org_id,
            team_id,
            chrono::Utc::now().timestamp(),
        )
        .await
        .map_err(|err| inventory_unavailable(err.to_string()))?;
        let mut known_ids: HashSet<String> =
            all_executors.iter().map(|executor| executor.id.clone()).collect();
        for gateway in gateways {
            // Fleet Connect M2 §2.4.4: provenance comes off the issued SVID,
            // not off anything the executor claims. `owner_user_id` is written
            // at redemption from the signed bootstrap token's scope, and only
            // the self-enroll mint puts an owner on a token — so a bound owner
            // *is* the record that a user's own daemon enrolled this device.
            //
            // Fleet Connect M3 routes the derivation through
            // `EnrollmentProvenance`, which the presence registry also uses, so
            // the provenance a user READS here and the provenance an operator
            // alert hangs off (§6.7.1) cannot develop two answers.
            // Agentic-UX M9 reads the SVID row once for TWO facts, not one:
            // the provenance Fleet Connect M3 derives from a bound owner, and
            // the owner id itself, which is what decides whether this caller
            // may *use* the executor or is merely looking at somebody else's
            // laptop. Reading it twice would let the fleet listing and the
            // entitlement verdict disagree about the same row.
            //
            // Resolved BEFORE the de-duplication check below, because a
            // self-enrolled executor can ALSO appear in the in-memory
            // host/presence registry under the same id but WITHOUT provenance
            // (that registry predates enrollment provenance and emits
            // `source: null`). The gateway lease is the authoritative record of
            // who enrolled the device, so a collision must FILL IN the
            // provenance-less entry rather than drop the gateway's — otherwise a
            // daemon self-enrolled executor (e.g. on a single-user server, where
            // the machine the user just signed in on is both live-present and
            // gateway-leased) would list without its `auto` origin.
            let issuance = match gateway.svid_serial.as_deref() {
                Some(serial) => match ah_local_db::IssuedSvidStore::get_by_serial_for_tenant_on(
                    &mut tx, org_id, serial,
                )
                .await
                {
                    Ok(Some(row)) => Some(row),
                    // No row, or an unreadable one: report nothing rather than
                    // guessing. A wrong provenance is worse than none, because
                    // §2.4.4 hangs an alerting decision off it.
                    Ok(None) => None,
                    Err(err) => {
                        tracing::warn!(
                            executor_id = %gateway.executor_id,
                            error = %err,
                            "could not read the issued SVID backing this gateway; \
                             reporting its enrollment provenance as unknown"
                        );
                        None
                    }
                },
                None => None,
            };
            // K2b: a managed host bound to one principal has an owner but is
            // no self-enrolled device (`EnrollmentProvenance::from_issuance`).
            let source = issuance
                .as_ref()
                .map_or(
                    crate::executor_presence::EnrollmentProvenance::Operator,
                    crate::executor_presence::EnrollmentProvenance::from_issuance,
                )
                .as_wire_str()
                .map(str::to_string);
            let owner_user_id = issuance.and_then(|row| row.owner_user_id);

            // The executor's own advertised capabilities (Executor-Enrollment
            // §6.8), read in the SAME signed transaction as the gateway lease
            // so the capability list and the lease cannot describe different
            // moments. An executor that has announced nothing yields an empty
            // feature set, which projects to an empty provider list rather
            // than to a guess.
            let features: Vec<FeatureDescriptor> =
                match ExecutorFeaturesStore::list_for_executor_on(&mut tx, &gateway.executor_id)
                    .await
                {
                    Ok(features) => features,
                    Err(err) => {
                        tracing::warn!(
                            executor_id = %gateway.executor_id,
                            error = %err,
                            "could not read this executor's advertised features; \
                             reporting no capabilities rather than guessing"
                        );
                        Vec::new()
                    }
                };
            // Gateway ownership does not durably persist the Hello platform
            // labels, but the feature inventory it persists carries the
            // always-emitted `os.*` feature (Executor-Enrollment §6.8), whose
            // name is the OS and whose `arch` attribute is the architecture
            // (Self-Hosted-Fleet M4). Without one the platform is unknown.
            let os = ah_domain_types::executor_features::capability_vocabulary::operating_system(
                &features,
            );
            let arch =
                ah_domain_types::executor_features::capability_vocabulary::architecture(&features);

            let binding = ExecutorBinding {
                org_id: Some(org_id),
                owner_user_id: owner_user_id.as_deref(),
            };
            // A registry/presence entry for the same id already exists (on a
            // single-user hub, the live executor is both): fill in what only
            // the gateway row knows instead of dropping it — the authoritative
            // provenance, and (Self-Hosted-Fleet M4) the capabilities its
            // advertised features project, which the registry entry, holding
            // only an OS label, cannot. The entitlement verdict is the gateway
            // row's too, because only it knows the owner: keeping the
            // registry's owner-less verdict made a machine's verdict depend on
            // whether it happened to be in the registry, which changes with
            // every reconnect
            // (`issues/2026-11-17-a-single-user-hub-lists-the-owners-own-self-enrolled-executor-as-owned-by-another-principal.org`).
            // A new id falls through to the full projection.
            if !known_ids.insert(gateway.executor_id.clone()) {
                if let Some(existing) =
                    all_executors.iter_mut().find(|executor| executor.id == gateway.executor_id)
                {
                    if existing.source.is_none() {
                        existing.source = source.clone();
                    }
                    existing.capabilities = project_executor_capabilities(
                        existing.capabilities.os.as_deref().or(os.as_deref()),
                        existing.capabilities.arch.as_deref().or(arch.as_deref()),
                        &features,
                        executor_use_entitlement(&entitlement, caller, binding),
                    );
                    existing.session_root = SessionRootReport::from_features(&features);
                }
                continue;
            }

            all_executors.push(Executor {
                id: gateway.executor_id,
                // Agentic-UX M9: `capabilities` is what a machine acts on. The
                // display fields keep the literal `"unknown"` their readers
                // expect when the platform is not known; the projection OMITS
                // the field, because a matcher cannot tell a sentinel from a
                // value.
                capabilities: project_executor_capabilities(
                    os.as_deref(),
                    arch.as_deref(),
                    &features,
                    executor_use_entitlement(&entitlement, caller, binding),
                ),
                os: os.unwrap_or_else(|| "unknown".to_string()),
                arch: arch.unwrap_or_else(|| "unknown".to_string()),
                snapshot_capabilities: vec![],
                health: "healthy".to_string(),
                overlay: None,
                // The presence resolver returned only rows bound to an SVID
                // of this signed organization.
                org_id: Some(org_id.to_string()),
                source,
                // Executor-Enrollment §3.1.1: what the executor reported in
                // its Hello's feature inventory, read in the same signed
                // transaction; unknown when it reports nothing.
                session_root: SessionRootReport::from_features(&features),
            });
        }
        tx.commit().await.map_err(|err| inventory_unavailable(err.to_string()))?;
    }

    Ok(Json(executor_inventory(
        entitlement,
        all_executors,
        page,
        per_page,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every sandbox profile the runtimes advertise is one a task may name.
    #[tokio::test]
    async fn an_advertised_sandbox_profile_is_a_supported_one() {
        let runtimes = list_runtimes().await.expect("the runtimes").0.items;
        assert!(!runtimes.is_empty());
        for runtime in runtimes {
            assert!(!runtime.sandbox_profiles.is_empty(), "{runtime:?}");
            for name in &runtime.sandbox_profiles {
                assert_eq!(
                    ah_core::agent_executor::server_sandbox_profile_refusal(name),
                    None,
                    "{runtime:?}"
                );
            }
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn agent_catalog_includes_codex_for_webui_byo_tasks() {
        let Json(response) = list_agents().await.expect("list agent capabilities");
        assert!(
            response.items.iter().any(|agent| {
                agent.agent_type == "codex" && agent.versions.iter().any(|v| v == "latest")
            }),
            "the WebUI catalog must expose Codex latest for an enrolled BYO executor"
        );
    }

    /// **Claim 2, measured on the route rather than on one of its two arms.**
    ///
    /// `GET /api/v1/executors` has two code paths behind one URL: the legacy
    /// inventory view, and the M8.g feature-filtered view that
    /// `?features=` dispatches to. The entitlement verdict is applied in the
    /// first and the dispatch happens *before* it, so a caller whose
    /// credential resolved no organization membership could ask the same
    /// route for the same inventory with one extra query parameter and be
    /// answered. `?features=` with an empty value is the "show me everyone
    /// you know about" form, so it is the whole inventory.
    ///
    /// Fails if an unentitled caller receives any executor id from either
    /// arm. The control -- a member role on the same arm -- is what makes
    /// that assertion about entitlement rather than about an empty store.
    ///
    /// @tag ah-rest-server
    /// @tag fleet-connect
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_unentitled_caller_receives_no_inventory_from_either_arm_of_the_route() {
        use ah_domain_types::executor_features::{
            FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
        };
        use axum::body::to_bytes;

        let org = ah_local_db::TenantId::default().to_string();
        let mut config = crate::config::ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            ..Default::default()
        };
        config.platform.byo_executor_enabled = false;
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock dependencies");
        let state = deps.into_state();

        // One executor in the org's own §6.8 inventory, which is what the
        // `?features=` arm reads.
        ExecutorFeaturesStore::new(state.db.pool())
            .replace_features_for_org(
                "exec-secret-01",
                &org,
                &[FeatureDescriptor {
                    name: FeatureName::new("vm.kvm").expect("feature name"),
                    version: "1.0.0".to_string(),
                    attributes: std::collections::BTreeMap::new(),
                    scope: FeatureScope::SystemWide,
                    health: FeatureHealth::Available,
                }],
            )
            .await
            .expect("advertise a feature");

        let tenant = TenantContext::new(ah_local_db::TenantId::new(&org).expect("tenant id"));
        let team_ctx = TeamContext::new(tenant.clone(), None);
        let ask = |role: Option<&'static str>, features: Option<&'static str>| {
            let state = state.clone();
            let tenant = tenant.clone();
            let team_ctx = team_ctx.clone();
            async move {
                let response = list_executors(
                    Extension(tenant),
                    Extension(team_ctx),
                    Extension(AuthenticatedTenantPrincipal {
                        user_id: Some("user-me".to_string()),
                        role: role.map(str::to_string),
                    }),
                    State(state),
                    Query(ExecutorsListQuery {
                        features: features.map(str::to_string),
                        ..Default::default()
                    }),
                )
                .await;
                let status = response.status();
                let bytes = to_bytes(response.into_body(), 1 << 20).await.expect("body");
                (status, String::from_utf8_lossy(&bytes).to_string())
            }
        };

        // The premise: a member really is served this executor from the
        // `?features=` arm. Without it the refusal below would be true of an
        // empty store.
        let (status, body) = ask(Some("viewer"), Some("")).await;
        assert!(
            status.is_success(),
            "a member must be served: {status} {body}"
        );
        assert!(
            body.contains("exec-secret-01"),
            "the premise fails: the feature arm served a member nothing: {body}"
        );

        // The conclusion, on both arms of the one route.
        for features in [None, Some("")] {
            let (status, body) = ask(None, features).await;
            assert!(
                !body.contains("exec-secret-01"),
                "an unentitled caller received an executor id from \
                 `GET /api/v1/executors{}`: {status} {body}",
                features.map(|_| "?features=").unwrap_or("")
            );
        }

        // The feature arm refuses with a STATUS, and names the verb to ask
        // for. Asserted separately from the disclosure above because an
        // empty-list 200 would satisfy that assertion while re-creating
        // exactly the ambiguity this milestone exists to remove -- and
        // because a 500 would satisfy it too.
        let (status, body) = ask(None, Some("")).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "the feature arm must refuse an unentitled caller outright: {body}"
        );
        assert!(
            body.contains(super::super::executors::FLEET_VIEW_ENTITLEMENT),
            "the refusal must name the entitlement the caller lacks: {body}"
        );
    }
}
