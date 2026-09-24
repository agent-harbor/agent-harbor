// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 tray-icon SSE endpoint at `GET /api/v1/metrics/tokens`.
//!
//! Emits one [`TrayActivity`](crate::tray_metrics::TrayActivity) frame
//! every 2 seconds. The shape is fixed by `Agent-Harbor-GUI.md`
//! §_Data source_; the daemon constructs the underlying
//! [`TokenRateAggregator`](crate::tray_metrics::TokenRateAggregator)
//! and shares it with this handler via [`AppState::tray_metrics`].

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use crate::tray_metrics::TokenRateAggregator;
use ah_local_db::TenantContext;
use axum::{
    extract::{Extension, State},
    response::sse::{Event, KeepAlive, Sse},
};
use futures::Stream;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::IntervalStream;

const TRAY_FRAME_INTERVAL: Duration = Duration::from_secs(2);

type MetricsSseStream = Pin<Box<dyn Stream<Item = Result<Event, Infallible>> + Send>>;

/// `?scope=local|fleet` (Fleet-Connect M7).
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct TokensQuery {
    /// Absent means `local`, which is what every pre-M7 caller sends.
    #[serde(default)]
    pub scope: Option<String>,
}

pub async fn tokens_stream(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    axum::extract::Query(query): axum::extract::Query<TokensQuery>,
) -> ServerResult<Sse<MetricsSseStream>> {
    let aggregator = state
        .tray_metrics
        .clone()
        .ok_or_else(|| ServerError::NotImplemented("tray metrics not available".into()))?;

    let org_id = match state.config.deployment_mode {
        DeploymentMode::SingleUser => None,
        DeploymentMode::MultiTenant => Some(tenant_ctx.org_id().as_str().to_string()),
    };
    // A `scope=fleet` request is honoured only when there is a fleet to report
    // on. With none, the frames say `scope: "local"` rather than erroring: a
    // machine with no enrolled executors is a supported configuration, and the
    // tray asking about a fleet it turns out not to have is not a fault.
    let fleet_requested = query.scope.as_deref() == Some("fleet");
    // Remote-Mode M4: on a workstation daemon with a connected-server catalog,
    // a fleet request is answered by merging the local snapshot with every
    // connected server's stream. Absent a catalog this stays `None` and the
    // pre-M4 local/fleet behaviour below is unchanged.
    let multi_server = state.multi_server_tray.clone();
    let stream = build_stream(aggregator, org_id, fleet_requested, multi_server);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

fn build_stream(
    aggregator: Arc<TokenRateAggregator>,
    org_id: Option<String>,
    fleet_requested: bool,
    multi_server: Option<Arc<crate::tray_metrics::MultiServerSubscriber>>,
) -> MetricsSseStream {
    let interval = tokio::time::interval(TRAY_FRAME_INTERVAL);
    let stream = IntervalStream::new(interval).map(move |_| {
        let local = match org_id.as_deref() {
            Some(org_id) => aggregator.snapshot_for_tenant(org_id),
            None => aggregator.snapshot(),
        };
        // A fleet frame when this server can see sessions on more than its own
        // host, and a truthful local one when it cannot. The distinction is
        // whether any session has been ATTRIBUTED to a machine, not whether
        // the caller asked: a server with no fleet answering an empty fleet
        // frame would read as "your fleet is idle" when the truth is "you have
        // no fleet".
        let snap = if fleet_requested {
            // Remote-Mode M4 takes precedence when connected servers exist: the
            // aggregate across local + every server IS the fleet the tray asked
            // about. `merged` returns `None` when no server is configured, in
            // which case we fall back to the M7 single-server roll-up.
            let multi = multi_server.as_ref().and_then(|m| m.merged(local.clone()));
            match multi {
                Some(fleet) => fleet,
                None => match aggregator.fleet_snapshot(org_id.as_deref()) {
                    Some(fleet) => fleet,
                    None => crate::tray_metrics::fleetless_frame(local),
                },
            }
        } else {
            local
        };
        // Serialization of `TrayActivity` is infallible (plain numeric +
        // optional fields), so panic on the unreachable error path.
        let event = Event::default()
            .json_data(&snap)
            .expect("TrayActivity serialization must succeed");
        Ok(event)
    });
    Box::pin(stream)
}
