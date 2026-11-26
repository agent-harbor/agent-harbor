// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud`: the Claude Code for web integration
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md`).
//!
//! * [`registry`]: the session registry (local table first, then the hub);
//! * [`commands`]: `ah cloud list|status|log|send|watch|approve`;
//! * [`watch`]: the CLD-M4 watcher (`watch`) and `approve`;
//! * [`policy`]: the repository policy `approve` applies.

pub mod commands;
pub mod policy;
pub mod registry;
pub mod watch;
