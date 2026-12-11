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

/// What M2 P5 changed in the Claude Code entry (r3 → r4) and the Qwen Code
/// entry (r2 → r3): declarations only. Shared by the pairs below that cross
/// that change.
const P5_DECLARATIONS: &str = "M2 P5 changed only declarations: the disposition (Claude \
     Code: Unproven to Supported by the native resume history matrix; Qwen Code: Blocked on \
     its resume spelling to Unproven, the spelling now a sourced fact), the sources, and \
     text recovery does not read (Claude Code's live-upgrade tested_versions, Qwen Code's \
     undeclared-compaction reason). The disposition decides what admission promises (SS-7), \
     not how a recorded session resumes.";

/// Claude Code r1 → r4: NI-M5, M2 P3 and M2 P5 together.
const CLAUDE_R1_TO_R4: &str = "Between r1 and r4 the Claude Code entry changed in \
     declarations only. NI-M5 (62a30b2450) rewrote the live-upgrade declaration's sub-agent \
     report (the task ledger instead of the PreToolUse/SubagentStop hooks), which no recovery \
     code reads; M2 P3 (b7de599dbb) replaced the `ahr_import` mode with an \
     AhrImportDeclaration of the same native mode, read only by a continuation import into a \
     new session (§7.3); and M2 P5 promoted the entry to Supported, adding the matrix as a \
     source and to the tested_versions text. The tested range, identity and its discovery, \
     state authority, materialization, resume recipe (argv, env, cwd, preserved settings), \
     wake behavior, completion predicate and dangling-tool-call handling are identical, so a \
     session recorded under r1 recovers exactly as under r4.";

/// Claude Code r2 → r4: M2 P3 and M2 P5.
const CLAUDE_R2_TO_R4: &str = "Between r2 and r4 the Claude Code entry changed in \
     declarations only. M2 P3 (b7de599dbb) replaced the `ahr_import` mode with an \
     AhrImportDeclaration of the same native mode, read only by a continuation import into a \
     new session (§7.3); M2 P5 promoted the entry to Supported, adding the matrix as a source \
     and to the tested_versions text. Every field recovery reads (range, identity, state \
     authority, materialization, resume recipe, wake behavior, completion predicate, \
     dangling-tool-call handling) is identical, so a session recorded under r2 recovers \
     exactly as under r4.";

/// Qwen Code r1 → r3: M2 P3 and M2 P5.
const QWEN_R1_TO_R3: &str = "Between r1 and r3 the Qwen Code entry changed in declarations \
     only. M2 P3 (b7de599dbb) replaced the `ahr_import` mode with an AhrImportDeclaration of \
     the same structured_context mode, read only by a continuation import (§7.3); M2 P5 lifted \
     the Blocked disposition once qwen 0.23.4 --help showed `-r` and `--resume` are one \
     option (specs/3rd-Party-Agents/Qwen-Code.md), and replaced the stale resume_launch.rs \
     source with that spec. The undeclared range, identity, materialization and the `-r <id>` \
     resume recipe are identical, so a record of r1 is decided exactly as under r3 (no probe \
     selects an undeclared range).";

/// What M2 P7 changed in the Grok Build entry (r2 → r3): the AHR import
/// mode only.
const GROK_IMPORT_INSTALLED: &str = "M2 P7 changed only the mode of the Grok Build \
     entry's AhrImportDeclaration, structured_context to native: the import now installs the \
     session in $GROK_HOME (the operator's provisional decision of 2026-11-15, §7.3). \
     `ahr_import` is read only by a continuation import into a new agent-native session; \
     recovery of the recorded session reads the identity, materialization, resume recipe, wake \
     behavior and completion predicate, which are identical in both revisions, so the session \
     recovers exactly as it would have.";

/// Grok Build r1 → r3: M2 P3 and M2 P7.
const GROK_R1_TO_R3: &str = "Between r1 and r3 the Grok Build entry changed in its AHR \
     import only. M2 P3 (b7de599dbb) replaced the bare `ahr_import` mode with an \
     AhrImportDeclaration (an undeclared context limit and the target's compaction), and M2 P7 \
     made its mode native, the import now installed in $GROK_HOME (§7.3). Both are read only by \
     a continuation import into a new session; the tested range, identity, state authority, \
     materialization, `--resume <id>` recipe, wake behavior and completion predicate are \
     identical, so a session recorded under r1 recovers exactly as under r3.";

/// Cursor CLI 2026.9.28 r1 → r3: M2 P7 and the removal of the stale
/// `resume_launch.rs` source (2026-12-11).
const CURSOR_R1_TO_R3: &str = "Between r1 and r3 the Cursor CLI 2026.9.28 entry changed in \
     declarations only. M2 P7 changed its disposition, Unproven to Supported by the native-id \
     cell of the native resume history matrix (the mocked Cursor endpoint now serves the \
     conversation state Cursor's protocol carries), which decides what admission promises \
     (SS-7), not how a recorded session resumes; and on 2026-12-11 its sources dropped \"ah-cli \
     resume_launch.rs RESUME_OPTION (`--resume <id>`)\", a constant gone since M2 P2, which \
     recovery does not read. The identity, the `--resume <id>` recipe and every other field \
     recovery reads are identical. M2 P6 builds recorded r1 for a launch that probed 2026.9.28, \
     because admission records the selected entry whatever its disposition.";

/// What the removal of the stale `resume_launch.rs` source (2026-12-11)
/// changed in each entry it bumped: the sources only.
const RESUME_OPTION_SOURCE_REMOVED: &str = "The entry no longer lists \"ah-cli \
     resume_launch.rs RESUME_OPTION (`--resume <id>`)\" among its sources: resume_launch.rs has \
     had no such constant since M2 P2, when its agent_resume_args began rendering the registry's \
     own recipe (Registry::native_resume). Sources name what the entry was read from, and \
     recovery reads none of them; the tested range, identity and its discovery, state \
     authority, materialization, resume recipe, wake behavior and completion predicate are \
     identical in both revisions, so a session recorded under the old one recovers exactly as \
     under the new one.";

/// The compatible migrations in force.
///
/// Production launches have recorded a revision since commit c8c607caf6.
/// The r1 of the Codex, Gemini, goose, Grok and OpenCode entries below was
/// recorded by builds from there up to b7de599dbb (M2 P3), which bumped each
/// to r2. Grok Build r2 was recorded up to M2 P7, which made it r3, and the
/// Cursor CLI 2026.9.28 entry's r1 from M2 P6 (1c320ce1b7) up to M2 P7, which
/// made it r2.
///
/// Claude Code r1 was recorded by builds of c8c607caf6 without 62a30b2450
/// (NI-M5, r1 → r2): on 2026-11-13 the `agents` tip was 054f882175 until
/// merge 44194fa8b1 brought NI-M5 in. r2 was recorded up to b7de599dbb (M2
/// P3, r2 → r3), and r3 up to M2 P5, which promoted the entry to `Supported`
/// (r4). Qwen Code r1 was recorded up to b7de599dbb and r2 up to M2 P5, which
/// made it r3. Each recorded revision has its own pair to the current one,
/// stated directly rather than chained.
///
/// The removal of the stale `resume_launch.rs` source (2026-12-11) bumped
/// each entry that cited it. Up to that removal, builds recorded the
/// Copilot CLI 1.0.40 entry's r1 from M2 P6 (1c320ce1b7); the Cursor CLI
/// 2026.9.28 entry's r2, the Muse Code 1.4.14 entry's r1 and the
/// AntiGravity CLI 1.2.3 entry's r1 from M2 P7; and the AntiGravity CLI
/// 1.3.5 entry's r1, unchanged since M2 P1, from c8c607caf6. The removal
/// made the Cursor CLI entry r3 and each of the others r2. An entry it
/// bumped that declares no tested range needs no pair: no probe ever
/// selected one, and none can at recovery, whose fresh probe must select
/// the current entry by SS-7's rules (SS-8), which refuse an entry without
/// a tested range. Every record of one is refused with or without a pair;
/// a pair would change only the refusal, from `revision_not_migrated` to
/// `no_tested_version_range`.
///
/// A pair is listed only when the two revisions agree on every field a
/// resume reads (the resume argv, identity discovery, state authority,
/// completion evidence) and differ in declarations only (AHR import, coverage,
/// metadata, disposition, sources); `registry_coverage.rs` proves that for
/// each pair by rebuilding the old revision's digest from the current entry
/// with only those declarations reverted.
pub const COMPATIBLE_MIGRATIONS: &[CompatibleMigration<'static>] = &[
    CompatibleMigration {
        from: "claude/native_cli@2.1.312..=2.1.312#r1+sha256:f78a429162cf29a18c9ab24c2125dc8f810df2e4adceed5a913ee262cb15c581",
        to: "claude/native_cli@2.1.312..=2.1.312#r4+sha256:58f2baae9583e3ac2970b6448d18e99c59076cb1d490b700281894779d28e103",
        justification: CLAUDE_R1_TO_R4,
    },
    CompatibleMigration {
        from: "claude/native_cli@2.1.312..=2.1.312#r2+sha256:2ade28b597f93a046314d9a558c780d1baad1684f93557f0c18efbe1bf8d301d",
        to: "claude/native_cli@2.1.312..=2.1.312#r4+sha256:58f2baae9583e3ac2970b6448d18e99c59076cb1d490b700281894779d28e103",
        justification: CLAUDE_R2_TO_R4,
    },
    CompatibleMigration {
        from: "claude/native_cli@2.1.312..=2.1.312#r3+sha256:370d112fb4c9a41f497ce511e1e6b811df8232c8acafbf55ad84228fbf721e78",
        to: "claude/native_cli@2.1.312..=2.1.312#r4+sha256:58f2baae9583e3ac2970b6448d18e99c59076cb1d490b700281894779d28e103",
        justification: P5_DECLARATIONS,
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
        to: "grok/native_cli@1.0.70..=1.0.70#r3+sha256:89c8f573fc3a89dec4df45846a09dbd9ab518e3670bb57154e8dfa55dfe64c8b",
        justification: GROK_R1_TO_R3,
    },
    CompatibleMigration {
        from: "grok/native_cli@1.0.70..=1.0.70#r2+sha256:2bf64c67f69968c76a7b86106c7e544065301b9ca2de4abc2eff7ed84d05f50d",
        to: "grok/native_cli@1.0.70..=1.0.70#r3+sha256:89c8f573fc3a89dec4df45846a09dbd9ab518e3670bb57154e8dfa55dfe64c8b",
        justification: GROK_IMPORT_INSTALLED,
    },
    CompatibleMigration {
        from: "cursor-cli/native_cli@2026.9.28..=2026.9.28#r1+sha256:640160d8b62108b295030dc669770e82a6246e1d7dca27d40974cec2319e1b20",
        to: "cursor-cli/native_cli@2026.9.28..=2026.9.28#r3+sha256:e9e5f3a5f1fec14a23340bc38737a8b8b21a792221235f5f67f008e5fc3996e1",
        justification: CURSOR_R1_TO_R3,
    },
    CompatibleMigration {
        from: "cursor-cli/native_cli@2026.9.28..=2026.9.28#r2+sha256:d7346645a700e806232f6e344a9323819d8f4c2b730fec354b7612b2ac505b31",
        to: "cursor-cli/native_cli@2026.9.28..=2026.9.28#r3+sha256:e9e5f3a5f1fec14a23340bc38737a8b8b21a792221235f5f67f008e5fc3996e1",
        justification: RESUME_OPTION_SOURCE_REMOVED,
    },
    CompatibleMigration {
        from: "opencode/native_cli@1.19.4..=1.19.4#r1+sha256:cdf340094be136455169b03973d93d10da65e7cc4c9a297234935da651152894",
        to: "opencode/native_cli@1.19.4..=1.19.4#r2+sha256:d87cbda5a7c87646fc9cb6d504f0c277c3003293eafb2a12f84a75d250006bd9",
        justification: AHR_IMPORT_ONLY,
    },
    CompatibleMigration {
        from: "qwen/native_cli@undeclared#r1+sha256:c1a34a9efc7d7d082f2e8dc34bfd1be8f7dcf0fb8be665a16d94c294231252f1",
        to: "qwen/native_cli@undeclared#r3+sha256:14647c492187025abf87f2750c94081bea341c2a406646628829d8f119006d74",
        justification: QWEN_R1_TO_R3,
    },
    CompatibleMigration {
        from: "qwen/native_cli@undeclared#r2+sha256:1cd258aecfd421a7e34bc261a684dbbbf04eceb4551715af6d7f3a9d8ac58760",
        to: "qwen/native_cli@undeclared#r3+sha256:14647c492187025abf87f2750c94081bea341c2a406646628829d8f119006d74",
        justification: P5_DECLARATIONS,
    },
    CompatibleMigration {
        from: "copilot/native_cli@1.0.40..=1.0.40#r1+sha256:2040db64e694a365266d7ac10fbd81d088aa9f7990d2d8d562207bae6d753508",
        to: "copilot/native_cli@1.0.40..=1.0.40#r2+sha256:2a5a8d6c36adf4df69131bcdcc9bb9912c0cc4c477349b4111e25e5ec9f16f1f",
        justification: RESUME_OPTION_SOURCE_REMOVED,
    },
    CompatibleMigration {
        from: "muse/native_cli@1.4.14..=1.4.14#r1+sha256:01e2a8c7d4b606808f83bbad850e05df88df00b07c052e48188fef118dbd0819",
        to: "muse/native_cli@1.4.14..=1.4.14#r2+sha256:e3672481261c9c9da58931053b91bb38a4cdc590040009cbcf143939d84b922a",
        justification: RESUME_OPTION_SOURCE_REMOVED,
    },
    CompatibleMigration {
        from: "agy/native_cli@1.3.5..=1.3.5#r1+sha256:fa2bccaf64f91d1da19512c492e91edc1730976f278378b4ddfea574beee23e1",
        to: "agy/native_cli@1.3.5..=1.3.5#r2+sha256:d68798bef78a9bbc8028741e880412f63b84dfe6a90053f243aa7338353348d8",
        justification: RESUME_OPTION_SOURCE_REMOVED,
    },
    CompatibleMigration {
        from: "agy/native_cli@1.2.3..=1.2.3#r1+sha256:518d7fce32efe5293bcb571b67f31b76f1234d04e3ebcc973e89add8a9eff832",
        to: "agy/native_cli@1.2.3..=1.2.3#r2+sha256:e9ca5b6548c2e341f3934a5ac97049eedf2d02ac17b2a7a2371d767c2f2e2726",
        justification: RESUME_OPTION_SOURCE_REMOVED,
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
