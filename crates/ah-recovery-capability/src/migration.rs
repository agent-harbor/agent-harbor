// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Explicit compatible migrations between capability revisions
//! (`specs/Agent-Session-Supervision.md` §6, SS-8).
//!
//! A session obligation stores the revision id
//! ([`crate::RecoveryCapability::revision_id`]) of the entry its launch
//! selected. Any change to that entry changes the id. Recovery uses the
//! recorded revision unless a compatible migration is explicitly proven, so a
//! recipe change refuses the recovery of every session recorded under the old
//! revision until a pair here says the old revision recovers exactly as the
//! new one does.
//!
//! Each pair names two full revision ids, digests included, and is not
//! chained: `a → b` and `b → c` do not admit `a → c`. A pair whose `to` is no
//! longer any entry's current revision admits nothing; the registry coverage
//! test rejects such a pair so the table holds only live statements.

use serde::Serialize;

use crate::registry::Selection;

/// One explicitly proven compatible migration: a session recorded under
/// `from` recovers under `to` with the same identity, materialization,
/// resume recipe, wake behavior and completion proof.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CompatibleMigration<'a> {
    /// The recorded revision id.
    pub from: &'a str,
    /// The current revision id it migrates to.
    pub to: &'a str,
    /// Why the pair is compatible: what changed between the two revisions
    /// and why recovery does not read it.
    pub justification: &'a str,
}

/// What P3 (commit b7de599dbb, M2 P3 of
/// `milestones/Agent-Session-Supervision.milestones.org`) changed in each
/// entry it bumped, and why that leaves recovery unchanged.
const AHR_IMPORT_ONLY: &str = "M2 P3 replaced the entry's `ahr_import` mode with an \
     AhrImportDeclaration (the same mode, an undeclared context limit and the target's \
     compaction) and changed nothing else. `ahr_import` is read only by a continuation import \
     into a new agent-native session (§7.3); recovery of the recorded session reads the \
     identity, materialization, resume recipe, wake behavior and completion predicate, which \
     are identical in both revisions, so the session recovers exactly as it would have.";

/// What NI-M5 (62a30b2450, Claude Code r1 → r2) and P3 (b7de599dbb, r2 →
/// r3) changed together in the Claude Code entry, and why that leaves
/// recovery unchanged.
const CLAUDE_R1_DECLARATIONS_ONLY: &str = "Between r1 and r3 the Claude Code entry changed in \
     two declarations only. NI-M5 rewrote the live-upgrade declaration's sub-agent report (the \
     task ledger instead of the PreToolUse/SubagentStop hooks); no production code reads the \
     registry entry's live_upgrade field, and the sub-agent report readers in \
     ah-agent-activity use their own declaration. M2 P3 replaced the `ahr_import` mode with an \
     AhrImportDeclaration of the same native mode, read only by a continuation import into a \
     new agent-native session (§7.3). The tested range, identity and its discovery, state \
     authority, materialization, resume recipe (argv, env, cwd, preserved settings), wake \
     behavior, completion predicate and dangling-tool-call handling recovery reads are \
     identical, so a session recorded under r1 recovers exactly as under r3.";

/// The compatible migrations in force.
///
/// Production launches have recorded a revision since commit c8c607caf6.
/// Claude Code r2 and the r1 of the six other entries P3 bumped were
/// recorded by builds from there up to b7de599dbb.
///
/// Claude Code r1 was recorded by builds of c8c607caf6 without 62a30b2450
/// (NI-M5, Claude Code r1 → r2): on 2026-11-13 the `agents` tip was
/// 054f882175 until merge 44194fa8b1 brought NI-M5 in. Its pair to r3 is
/// stated directly, not chained through r2.
pub const COMPATIBLE_MIGRATIONS: &[CompatibleMigration<'static>] = &[
    CompatibleMigration {
        from: "claude/native_cli@2.1.312..=2.1.312#r1+sha256:f78a429162cf29a18c9ab24c2125dc8f810df2e4adceed5a913ee262cb15c581",
        to: "claude/native_cli@2.1.312..=2.1.312#r3+sha256:370d112fb4c9a41f497ce511e1e6b811df8232c8acafbf55ad84228fbf721e78",
        justification: CLAUDE_R1_DECLARATIONS_ONLY,
    },
    CompatibleMigration {
        from: "claude/native_cli@2.1.312..=2.1.312#r2+sha256:2ade28b597f93a046314d9a558c780d1baad1684f93557f0c18efbe1bf8d301d",
        to: "claude/native_cli@2.1.312..=2.1.312#r3+sha256:370d112fb4c9a41f497ce511e1e6b811df8232c8acafbf55ad84228fbf721e78",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "codex/native_cli@0.165.0..=0.165.0#r1+sha256:3227b552abfb9e6107f62e05a96ac66e799ff4ce727aea8c29c53748024e4177",
        to: "codex/native_cli@0.165.0..=0.165.0#r2+sha256:f34bc8f94a17d7c2610a44afe90c0a05f83bb3b4856c959688a7edb92a777a27",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "gemini/native_cli@undeclared#r1+sha256:a04de5f58393bfe7717b3744a2a4460e43b25adf195fcde7cd69d73c3e756b5e",
        to: "gemini/native_cli@undeclared#r2+sha256:5a7e7c36ec786378b0d9e702500cf6fa023aeafbafa97802943fe1978e53afb0",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "goose/native_cli@undeclared#r1+sha256:80b13175d49be077c0738bca89c39c8fa5af5c34651128177ddf2c2501e6c57c",
        to: "goose/native_cli@undeclared#r2+sha256:60de404950840516064e90b242c716ac015470737129f8a7e52ae5c658914de2",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "grok/native_cli@1.0.70..=1.0.70#r1+sha256:f8644b3dd679a32dc5a4ca09357a3ed672db19a06687fafb6a19f86723110e03",
        to: "grok/native_cli@1.0.70..=1.0.70#r2+sha256:2bf64c67f69968c76a7b86106c7e544065301b9ca2de4abc2eff7ed84d05f50d",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "opencode/native_cli@1.19.4..=1.19.4#r1+sha256:cdf340094be136455169b03973d93d10da65e7cc4c9a297234935da651152894",
        to: "opencode/native_cli@1.19.4..=1.19.4#r2+sha256:d87cbda5a7c87646fc9cb6d504f0c277c3003293eafb2a12f84a75d250006bd9",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "qwen/native_cli@undeclared#r1+sha256:c1a34a9efc7d7d082f2e8dc34bfd1be8f7dcf0fb8be665a16d94c294231252f1",
        to: "qwen/native_cli@undeclared#r2+sha256:1cd258aecfd421a7e34bc261a684dbbbf04eceb4551715af6d7f3a9d8ac58760",
        justification: AHR_IMPORT_ONLY,
    },
];

/// A recorded capability re-resolved at recovery: the fresh selection of the
/// current entry, and whether a compatible migration admitted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RecoverySelection<'a> {
    /// The current entry, selected by the recovery probe.
    pub selection: Selection<'a>,
    /// The revision the obligation recorded.
    pub recorded_revision: String,
    /// `true` when `recorded_revision` differs from the selection's and a
    /// [`CompatibleMigration`] admitted the pair.
    pub migrated: bool,
}
