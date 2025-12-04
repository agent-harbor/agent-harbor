// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stub entry point for the cloud automation worker binary.
//! M0 initializes the workspace structure; functional behavior will land in M1+.

use tracing_subscriber::FmtSubscriber;

fn main() {
    let _subscriber = FmtSubscriber::builder().with_env_filter("info").without_time().finish();
    tracing::info!("cloud-worker stub initialized (M0 placeholder)");
}
