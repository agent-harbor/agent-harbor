// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CLI surface for managing Extras — named bundles of skill files + MCP
//! servers + plugins + the credentials they require (milestone EX5).
//!
//! The subcommands (`list | info | add | remove | install | publish`) match the
//! documented surface in `specs/CLI.md` §"ah extensions". The shared logic
//! lives in [`ah_extras::manage`] (used by the REST server too); this module is
//! the thin argv + rendering layer.

pub mod commands;
pub mod connector_call;
pub mod enablement;
pub mod gateway;
pub mod gateway_policy;
pub mod grants;
pub mod options;
pub mod site_pack;

pub use commands::{ExtrasArgs, ExtrasCommands};
pub use options::{OptionsArgs, OptionsScopeArg};

// The Extra store roots and the management service live in `ah-extras` so the
// CLI, the launch path, and the REST server share one definition. Re-exported
// here for the historical `crate::extras::…` call sites (e.g. the launch path's
// `AgentStartArgs::extras_store_roots`).
pub use ah_extras::manage as service;
pub use ah_extras::store::{extras_store_root, extras_store_roots};
