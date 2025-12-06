// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thin binary wrapper that delegates to the cloud-worker library.

use tracing_subscriber::FmtSubscriber;

fn main() {
    let subscriber = FmtSubscriber::builder().with_env_filter("info").without_time().finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    cloud_worker::run_cli();
}
