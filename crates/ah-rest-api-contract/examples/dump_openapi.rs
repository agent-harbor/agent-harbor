// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dump the OpenAPI schema. Run with:
//!   cargo run --example dump_openapi -p ah-rest-api-contract --features utoipa

fn main() {
    let schema = ah_rest_api_contract::openapi_schema();
    let json = serde_json::to_string_pretty(&schema).expect("serialize");
    // CLI tooling intentionally writes to stdout; `println!` is the
    // simplest way to do that in an example binary. The example is
    // not subject to the workspace-wide logging conventions.
    #[allow(clippy::disallowed_methods)]
    {
        println!("{}", json);
    }
}
