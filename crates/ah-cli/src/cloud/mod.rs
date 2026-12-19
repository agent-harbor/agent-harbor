// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud`: the Claude Code for web integration
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md`).
//!
//! * [`registry`]: the session registry (local table first, then the hub);
//! * [`commands`]: `ah cloud list|status|log|send|watch|approve|land`;
//! * [`watch`]: the CLD-M4 watcher (`watch`) and `approve`;
//! * [`policy`]: the repository policy `approve` applies;
//! * [`land`]: what `ah cloud land` runs in a checkout (CLD-AREQ9);
//! * [`launch`]: `ah cloud preflight` and `ah cloud launch` (CLD-M3);
//! * [`acp_agent`]: `ah acp agent claude-web`, cloud sessions as an ACP
//!   agent (CLD-M13);
//! * [`resets`]: `ah cloud resets`, Claude's banked resets read and claimed
//!   (CLD-M10, CLD-M11);
//! * [`aws`]: `ah cloud aws audit|reap`, the AWS account contract's
//!   inspection and clean-up tools (AWC-AREQ7, `specs/CLI/cloud-aws.md`).
//! * [`env`]: `ah cloud env`, environments declared in
//!   `.agents/cloud-environments.toml` and rendered per service
//!   (CENV-AREQ1, `specs/Cloud-Environments.md`).
//! * [`cursor`]: the session commands on Cursor cloud agents and Grok
//!   Build (`--service cursor`, CENV-M5).
//! * [`codex`]: `ah cloud codex env`, Codex Cloud environment configurations
//!   (CODEX-AREQ1, CODEX-AREQ2, `specs/Browser-Automation/Codex.md`).
//! * [`copilot`]: `ah cloud --service copilot launch|status|land`, the
//!   GitHub Copilot cloud agent through `gh` (CENV-M6).
//! * [`antigravity`]: `ah cloud --service antigravity launch|status|land`,
//!   Antigravity remote agents through `agy --remote-agent` (CENV-M8).

pub mod acp_agent;
pub mod antigravity;
pub mod attach;
pub mod aws;
pub mod codex;
pub mod commands;
pub mod copilot;
pub mod cursor;
pub mod env;
pub mod fit;
pub mod land;
pub mod launch;
pub mod policy;
pub mod registry;
pub mod resets;
pub mod watch;
