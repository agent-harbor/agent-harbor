// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thin binary wrapper that delegates to the cloud-worker library, which
//! sets logging up through `ah_logging` (see [`cloud_worker::run_cli`]).

fn main() {
    cloud_worker::run_cli();
}
