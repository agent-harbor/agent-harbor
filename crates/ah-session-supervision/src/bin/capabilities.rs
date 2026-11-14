// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::io::{self, Write};

use anyhow::Context;

fn main() -> anyhow::Result<()> {
    ah_session_supervision::validate_agent_inventory(
        ah_session_supervision::AGENT_RECOVERY_INVENTORY,
    )
    .map_err(anyhow::Error::msg)?;
    ah_session_supervision::validate_inventory_against_registry(
        ah_session_supervision::AGENT_RECOVERY_INVENTORY,
    )
    .map_err(anyhow::Error::msg)?;
    let report = ah_session_supervision::render_capability_report_markdown();
    io::stdout()
        .lock()
        .write_all(report.as_bytes())
        .context("write generated capability report to stdout")
}
