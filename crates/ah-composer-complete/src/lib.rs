// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The prompt composers' completion, shared so every client completes alike
//! (specs/REST-Service/API.md § Composer Autocomplete; the operator,
//! 2026-11-24: "Most of its logic shuold exists in the server"):
//!
//! - [`token`]: where a completion token starts and which trigger it is;
//! - [`file_index`]: the trigram-prefiltered Nucleo file index behind `@`,
//!   with the TUI dashboard's basename bonus and tie-breaking;
//! - [`rank`]: the ranking of names (`/`), commands (`` ` ``) and terms;
//! - [`agent_commands`], [`shell`]: the agents' slash commands and the
//!   shell builtins the menus offer;
//! - [`ghost`]: the two-part ghost text (what every item shares, then the
//!   rest of the shortest item).
//!
//! The TUI dashboard (`ah-tui` `view_model::autocomplete`) and the REST
//! server (`GET /api/v1/autocomplete`) both call these functions.

pub mod agent_commands;
pub mod file_index;
pub mod ghost;
pub mod rank;
pub mod shell;
pub mod token;
pub mod workflows;

pub use file_index::{FileIndex, PathMatch};
pub use ghost::{Ghost, ghost_text};
pub use nucleo_matcher;
pub use token::{ComposerToken, ComposerTrigger, token_at};
