// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8 tray-icon SSE endpoint at `GET /api/v1/metrics/tokens`.
//!
//! Emits one [`TrayActivity`](crate::tray_metrics::TrayActivity) frame
//! every 2 seconds. The shape is fixed by `Agent-Harbor-GUI.md`
//! §_Data source_; the daemon constructs the underlying
//! [`TokenRateAggregator`](crate::tray_metrics::TokenRateAggregator)
//! and shares it with this handler via [`AppState::tray_metrics`].

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;
use crate::tray_metrics::TokenRateAggregator;
use axum::{
    extract::State,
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

pub async fn tokens_stream(State(state): State<AppState>) -> ServerResult<Sse<MetricsSseStream>> {
    let aggregator = state
        .tray_metrics
        .clone()
        .ok_or_else(|| ServerError::NotImplemented("tray metrics not available".into()))?;

    let stream = build_stream(aggregator);
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive")))
}

fn build_stream(aggregator: Arc<TokenRateAggregator>) -> MetricsSseStream {
    let interval = tokio::time::interval(TRAY_FRAME_INTERVAL);
    let stream = IntervalStream::new(interval).map(move |_| {
        let snap = aggregator.snapshot();
        // Serialization of `TrayActivity` is infallible (plain numeric +
        // optional fields), so panic on the unreachable error path.
        let event = Event::default()
            .json_data(&snap)
            .expect("TrayActivity serialization must succeed");
        Ok(event)
    });
    Box::pin(stream)
}
