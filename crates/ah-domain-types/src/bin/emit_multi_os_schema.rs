// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Helper binary that emits the JSON Schema for Multi-OS run-everywhere
//! requests. Useful for CLI/REST validation and editor integration.

use ah_domain_types::RunEverywhereRequest;
use std::io::Write;

fn main() {
    let schema = schemars::schema_for!(RunEverywhereRequest);
    let json = serde_json::to_string_pretty(&schema).expect("schema serialization");
    std::io::stdout().write_all(json.as_bytes()).expect("stdout write");
}
