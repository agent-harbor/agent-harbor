// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Thin wrapper binary for the access point daemon.
//!
//! This binary is a minimal wrapper that parses CLI arguments and delegates
//! all logic to the [`ah_access_pointd`] library. The same functionality is
//! available via `ah agent access-point --fleet-*` in the unified CLI.

use ah_access_pointd::Args;
use ah_logging::CliLogLevel;
use anyhow::Result;
use clap::Parser;

fn main() -> Result<()> {
    let args = Args::parse();
    let _logging_guard = args.logging.clone().init_with_default_level(
        "ah-access-pointd",
        false,
        CliLogLevel::Info,
    )?;

    ah_access_pointd::run(args)
}
