// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ZCode session store support: [`ZcodeSessionWriter`] synthesizes or trims a
//! resumable ZCode store (`.zcode/cli/db/db.sqlite`) so a fork resumes with
//! `zcode --resume <sess_…>`.
//!
//! ZCode (Z.ai, [github.com/zai-org/ZCode](https://github.com/zai-org/ZCode))
//! keeps every session of a home in one SQLite database whose conversation
//! tables follow OpenCode's `session` / `message` / `part` layout with ZCode's
//! own additions (a `sequence` column per row, `semantics` on every message,
//! purge guards). The format is measured in
//! [`docs/research/ZCode-Session-File-Format.md`](../../../../docs/research/ZCode-Session-File-Format.md)
//! (CLI 0.18.0, tag `v4.0.0`); the read side is
//! [`crate::session_watchers::zcode`].
//!
//! A store a given ZCode build can open carries that build's migrations (26 at
//! 0.18.0) and auxiliary tables, so, as for OpenCode, a resumable store is made
//! from a **schema template** produced by the binary itself
//! ([`schema_template_from_binary`]). Without one the writer builds a minimal
//! `session` / `message` / `part` schema that Agent Harbor's own watcher reads
//! but ZCode would not open.

mod schema_template;
mod session_writer;

/// The session store, relative to the launch HOME; the ZCode adapter pins
/// `ZCODE_SESSION_DB_PATH` to it.
pub(crate) use schema_template::STORE_RELATIVE;
pub use schema_template::{SCHEMA_TEMPLATE_TIMEOUT, schema_template_from_binary};
pub use session_writer::{INTERRUPTED_TOOL_RESULT, ZcodeSessionWriter, map_tool_name_to_zcode};
