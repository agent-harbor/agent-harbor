// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_tier1::Tier1Config;

fn main() -> anyhow::Result<()> {
    let config = Tier1Config::from_args_and_env(std::env::args_os())?;
    ah_tier1::run(config)
}
