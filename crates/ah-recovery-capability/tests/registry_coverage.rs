// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M2: the recovery capability registry classifies
//! every `AgentSoftware` exactly once per backend and fails closed on
//! everything it cannot classify (`specs/Agent-Session-Supervision.md` §6).
//!
//! No mocks: the registry is pure data, read here as production code reads
//! it. The probe outcomes below are values a probe would return, not a fake
//! probe process: the real probe (`ah_agents::recovery_probe`) has its own
//! tests against real binaries, and this crate cannot depend on it.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use ah_domain_types::{AgentSoftware, AgentSoftwareAliasMatch, AhrImportMode, WakeBehavior};
use ah_recovery_capability::{
    Backend, COMPATIBLE_MIGRATIONS, CompatibleMigration, CompletionProofKind, Declared,
    LiveUpgradeDeclaration, Operation, ProbeOutcome, ProbeSpec, RecoveryCapability, Refusal,
    Registry, TestDisposition, VersionRange, registry,
};
use common::{TestLog, repository_root};

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The spec under `specs/3rd-Party-Agents/` of each native CLI, if any.
fn agent_spec(software: AgentSoftware) -> Option<&'static str> {
    Some(match software {
        AgentSoftware::Claude => "Claude-Code.md",
        AgentSoftware::Codex => "Codex.md",
        AgentSoftware::Opencode => "OpenCode.md",
        AgentSoftware::Grok => "Grok-Build.md",
        AgentSoftware::AntiGravity => "AntiGravity.md",
        AgentSoftware::Amp => "Amp.md",
        AgentSoftware::Copilot => "GitHub-Copilot-CLI.md",
        AgentSoftware::Gemini => "Gemini-CLI.md",
        AgentSoftware::CursorCli => "Cursor-CLI.md",
        AgentSoftware::Goose => "Goose.md",
        AgentSoftware::Muse => "Muse.md",
        _ => return None,
    })
}

fn all_fields(declaration: &LiveUpgradeDeclaration) -> [(&'static str, &Declared<String>); 13] {
    [
        ("source", &declaration.source),
        ("resume", &declaration.resume),
        ("quit", &declaration.quit),
        ("idle_prompt", &declaration.idle_prompt),
        ("turn_end_report", &declaration.turn_end_report),
        ("sub_agent_report", &declaration.sub_agent_report),
        ("background_store", &declaration.background_store),
        ("watcher_classes", &declaration.watcher_classes),
        ("rearm", &declaration.rearm),
        ("resume_behavior", &declaration.resume_behavior),
        ("draft", &declaration.draft),
        ("quirks", &declaration.quirks),
        ("tested_versions", &declaration.tested_versions),
    ]
}

/// Every Rust test function name in the repository, for checking that a
/// `Supported` entry names a test that exists.
fn repository_test_names() -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut stack = vec![
        repository_root().join("crates"),
        repository_root().join("tests"),
    ];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|name| name == "target") {
                    continue;
                }
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                if let Ok(text) = fs::read_to_string(&path) {
                    for line in text.lines() {
                        if let Some(rest) = line
                            .trim_start()
                            .strip_prefix("fn test_")
                            .or_else(|| line.trim_start().strip_prefix("async fn test_"))
                        {
                            let name: String = rest
                                .chars()
                                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                                .collect();
                            names.insert(format!("test_{name}"));
                        }
                    }
                }
            }
        }
    }
    names
}

/// The wire tag of a refusal (`version_outside_range`).
fn refusal_tag(refusal: &Refusal) -> String {
    serde_json::to_value(refusal).expect("refusal json")["refusal"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// The probe output a binary of `version` prints.
fn probe(version: &str) -> ProbeOutcome {
    ProbeOutcome::Succeeded {
        version_output: format!("agent {version}"),
        executable_digest: DIGEST.to_string(),
    }
}

#[test]
fn test_session_supervision_registry_covers_agent_software() {
    let log = TestLog::new("test_session_supervision_registry_covers_agent_software");
    let registry = registry();
    let mut failures = Vec::new();
    let mut fail = |message: String| failures.push(message);

    // ---- exactly one classification per software × backend -----------------
    let mut seen: BTreeMap<(String, Backend), usize> = BTreeMap::new();
    for entry in registry.entries() {
        *seen
            .entry((entry.key.software.cli_arg().to_string(), entry.key.backend))
            .or_default() += 1;
    }
    for ((software, backend), count) in &seen {
        if *count != 1 {
            fail(format!("{software}/{backend} has {count} entries"));
        }
    }
    for software in AgentSoftware::all() {
        let backends = registry.backends_of(*software);
        if backends.is_empty() {
            fail(format!("{software} has no classification"));
        }
        for backend in Backend::ALL {
            let result = registry.classification(*software, backend);
            match (backends.contains(&backend), result) {
                (true, Ok(entry)) if entry.key.software == *software => {}
                (true, other) => fail(format!("{software}/{backend} lookup: {other:?}")),
                (false, Err(Refusal::UnsupportedBackend { .. })) => {}
                (false, other) => fail(format!(
                    "{software}/{backend} unclassified but answered {other:?}"
                )),
            }
        }
        log.line(format!("{software}: {backends:?}"));
    }
    if seen.len() != registry.entries().len() {
        fail("duplicate keys".to_string());
    }

    // ---- per-entry invariants ----------------------------------------------
    let test_names = repository_test_names();
    let mut revisions = BTreeSet::new();
    let mut supported = 0;
    for entry in registry.entries() {
        let key = entry.key.to_string();
        log.line(format!(
            "{} {:?} {:?}",
            entry.revision_id(),
            entry.wake,
            entry.disposition
        ));
        if !WakeBehavior::ALL.contains(&entry.wake) {
            fail(format!("{key}: wake behavior outside the §6 set"));
        }
        let proofs = &entry.completion.accepted_proofs;
        if proofs.is_empty()
            || !proofs.contains(&CompletionProofKind::AuthorizedTerminalDecision)
            || proofs.iter().collect::<BTreeSet<_>>().len() != proofs.len()
        {
            fail(format!("{key}: completion predicate {proofs:?}"));
        }
        match &entry.disposition {
            TestDisposition::Supported { evidence_test } => {
                supported += 1;
                if !evidence_test.starts_with("test_") || !test_names.contains(evidence_test) {
                    fail(format!(
                        "{key}: Supported without an existing evidence test ({evidence_test:?})"
                    ));
                }
                if matches!(entry.key.versions, VersionRange::Undeclared) {
                    fail(format!("{key}: Supported without a tested version range"));
                }
            }
            TestDisposition::Unproven { reason } | TestDisposition::Blocked { reason } => {
                if reason.trim().is_empty() {
                    fail(format!("{key}: disposition without a reason"));
                }
            }
        }
        if entry.sources.is_empty() {
            fail(format!("{key}: no sources"));
        }
        if !revisions.insert(entry.revision_id()) {
            fail(format!("{key}: revision id collides"));
        }
        // The digest is a function of the entry's content alone: an entry
        // that survives a JSON round trip carries the same revision id.
        let round_trip: RecoveryCapability =
            serde_json::from_value(serde_json::to_value(entry).expect("serialize registry entry"))
                .expect("deserialize registry entry");
        if round_trip.revision_id() != entry.revision_id()
            || !entry.revision_id().starts_with(&format!("{key}#r{}+sha256:", entry.revision))
        {
            fail(format!(
                "{key}: revision id is not `<key>#r<n>+sha256:<hex>`"
            ));
        }

        // The dangling-tool-call knowledge moved here must keep agreeing with
        // the domain function it came from.
        let expected = entry.key.software.interrupted_subagent_resume_behavior();
        let actual: ah_domain_types::agent::InterruptedSubAgentResumeBehavior =
            entry.dangling_tool_calls.behavior.into();
        if actual != expected {
            fail(format!(
                "{key}: dangling tool calls {actual:?}, domain says {expected:?}"
            ));
        }

        // A launch recipe's program is what the probe resolves, its argv
        // places the id at most once, and its env names are unique.
        if let Some(recipe) = entry.resume_recipe() {
            if let ProbeSpec::VersionCommand { program, .. } = &entry.probe {
                if program != &recipe.program {
                    fail(format!(
                        "{key}: probe {program} but recipe runs {}",
                        recipe.program
                    ));
                }
            } else {
                fail(format!("{key}: a launch recipe without a version probe"));
            }
            let ids = recipe
                .argv
                .iter()
                .filter(|part| matches!(part, ah_recovery_capability::ArgPart::NativeId { .. }))
                .count();
            if ids != 1 {
                fail(format!("{key}: recipe places the native id {ids} times"));
            }
            let names: BTreeSet<_> = recipe.env.iter().map(|binding| &binding.name).collect();
            if names.len() != recipe.env.len() {
                fail(format!("{key}: duplicate environment names"));
            }
        }

        check_live_upgrade(entry, &mut fail);
    }
    if supported != 0 {
        // Phase P1 promotes nothing: real proof arrives with the native resume
        // history matrix. A later phase that promotes an entry updates this.
        fail(format!("{supported} entries are Supported in phase P1"));
    }

    // ---- §7.3 AHR import table ---------------------------------------------
    for software in AgentSoftware::all() {
        let expected = match software {
            AgentSoftware::Claude | AgentSoftware::Codex => Some(AhrImportMode::Native),
            AgentSoftware::Goose
            | AgentSoftware::Opencode
            | AgentSoftware::Gemini
            | AgentSoftware::Qwen
            | AgentSoftware::Grok => Some(AhrImportMode::StructuredContext),
            _ => None,
        };
        if let Ok(entry) = registry.classification(*software, Backend::NativeCli) {
            let mode = entry.ahr_import.as_ref().map(|import| import.mode);
            if mode != expected {
                fail(format!(
                    "{software}: ahr_import {mode:?}, §7.3 says {expected:?}"
                ));
            }
            // No source states a target's context window: a declared one
            // would be a guess, which the registry never records.
            if let Some(import) = &entry.ahr_import {
                if import.context_limit_tokens.value().is_some() {
                    fail(format!(
                        "{software}: a context limit is declared without a source"
                    ));
                }
            }
        }
    }
    // Only native CLI entries import an AHR: the other backends resume
    // through a protocol or a provider, where no writer places history.
    for entry in registry.entries() {
        if entry.key.backend != Backend::NativeCli && entry.ahr_import.is_some() {
            fail(format!(
                "{}: a non-native entry declares an AHR import",
                entry.key
            ));
        }
    }

    // ---- aliases select the same entry ------------------------------------
    for alias in AgentSoftware::canonical_aliases() {
        let mut spellings = vec![alias.alias.to_string(), alias.alias.to_uppercase()];
        if alias.match_rule == AgentSoftwareAliasMatch::Normalized && alias.alias.len() > 2 {
            let (head, tail) = alias.alias.split_at(alias.alias.len() / 2);
            spellings.push(format!("{head}-{tail}"));
            spellings.push(format!("{head}_{}", tail.to_uppercase()));
        }
        for spelling in spellings {
            for backend in registry.backends_of(alias.software) {
                let by_name = registry.classify_name(&spelling, backend);
                let by_software = registry.classification(alias.software, backend);
                match (by_name, by_software) {
                    (Ok(a), Ok(b)) if std::ptr::eq(a, b) => {}
                    (a, b) => fail(format!(
                        "alias {spelling:?} ({:?}) through {backend}: {a:?} vs {b:?}",
                        alias.software
                    )),
                }
            }
        }
    }

    // ---- every canonical command-line name selects its own software -------
    // The refusal of the two ambiguous wire spellings below must leave each
    // software reachable by its canonical name.
    for software in AgentSoftware::all() {
        match ah_recovery_capability::canonical_software(software.cli_arg()) {
            Ok(resolved) if resolved == *software => {}
            other => fail(format!("canonical name {}: {other:?}", software.cli_arg())),
        }
    }

    // ---- the REST wire names: same entry, or refused as ambiguous ---------
    for software in AgentSoftware::all() {
        let wire = serde_json::to_value(software)
            .expect("serialize software")
            .as_str()
            .expect("unit variant")
            .to_string();
        let backend = registry.backends_of(*software)[0];
        match registry.classify_name(&wire, backend) {
            Ok(entry) if entry.key.software == *software => {}
            Err(Refusal::AmbiguousSoftwareName { .. })
                if matches!(software, AgentSoftware::Cursor | AgentSoftware::AntiGravity) => {}
            other => fail(format!("wire name {wire}: {other:?}")),
        }
    }
    for (spelling, expected) in [
        ("OpenCode", AgentSoftware::Opencode),
        ("Opencode", AgentSoftware::Opencode),
        ("CursorCli", AgentSoftware::CursorCli),
        ("cursor-agent", AgentSoftware::CursorCli),
        ("Antigravity", AgentSoftware::Antigravity),
        ("anti-gravity", AgentSoftware::AntiGravity),
        ("agy", AgentSoftware::AntiGravity),
    ] {
        match ah_recovery_capability::canonical_software(spelling) {
            Ok(software) if software == expected => {}
            other => fail(format!("{spelling}: {other:?}, expected {expected:?}")),
        }
    }
    for ambiguous in ["Cursor", "AntiGravity"] {
        if !matches!(
            ah_recovery_capability::canonical_software(ambiguous),
            Err(Refusal::AmbiguousSoftwareName { .. })
        ) {
            fail(format!("{ambiguous} must be refused as ambiguous"));
        }
    }

    // ---- unknown names fail closed ----------------------------------------
    for unknown in [
        "",
        " ",
        "claude2",
        "gpt",
        "mock-agent",
        "cursor agent",
        "claude\0",
        "codex-cli",
    ] {
        for backend in Backend::ALL {
            match registry.classify_name(unknown, backend) {
                Err(Refusal::UnknownSoftware { .. }) => {}
                other => fail(format!("unknown {unknown:?}/{backend}: {other:?}")),
            }
        }
    }

    // ---- probe failures and versions fail closed --------------------------
    let claude = "claude";
    let checks: Vec<(&str, Backend, ProbeOutcome, &str)> = vec![
        (
            claude,
            Backend::NativeCli,
            ProbeOutcome::Failed {
                reason: "exit 127".into(),
            },
            "probe_failed",
        ),
        (
            claude,
            Backend::NativeCli,
            ProbeOutcome::Succeeded {
                version_output: "2.1.312 (Claude Code)".into(),
                executable_digest: "sha256:XYZ".into(),
            },
            "probe_digest_invalid",
        ),
        (
            claude,
            Backend::NativeCli,
            ProbeOutcome::Succeeded {
                version_output: "unknown".into(),
                executable_digest: DIGEST.into(),
            },
            "version_unreadable",
        ),
        (
            claude,
            Backend::NativeCli,
            probe("2.1.311"),
            "version_outside_range",
        ),
        (
            claude,
            Backend::NativeCli,
            probe("2.1.313"),
            "version_outside_range",
        ),
        (
            "gemini",
            Backend::NativeCli,
            probe("0.10.0"),
            "no_tested_version_range",
        ),
        (
            "claude-code-acp",
            Backend::AcpAdapter,
            probe("1.0.0"),
            "no_tested_version_range",
        ),
        (
            "cloud-jules",
            Backend::Cloud,
            probe("1.0.0"),
            "probe_undeclared",
        ),
        (
            "nonesuch",
            Backend::NativeCli,
            probe("1.0.0"),
            "unknown_software",
        ),
    ];
    for (name, backend, outcome, expected) in checks {
        let result = registry.select(name, backend, &outcome);
        let tag = match &result {
            Ok(_) => "selected".to_string(),
            Err(refusal) => refusal_tag(refusal),
        };
        if tag != expected {
            fail(format!(
                "select {name}/{backend} {outcome:?}: {tag}, expected {expected}"
            ));
        }
    }
    // In range: selected, carrying the entry's revision, and still refused
    // for supervision because nothing is proven.
    match registry.select("claude-code", Backend::NativeCli, &probe("2.1.312")) {
        Ok(selection) => {
            if selection.revision_id != selection.capability.revision_id() {
                fail("selection revision differs from the entry's".to_string());
            }
            match registry.admit_supervised(&selection) {
                Err(Refusal::NotSupported { .. }) => {}
                other => fail(format!("unproven entry admitted: {other:?}")),
            }
        }
        Err(refusal) => fail(format!("in-range claude refused: {refusal:?}")),
    }

    // ---- what is probed: nothing for an entry that can never be selected --
    for entry in registry.entries() {
        let key = entry.key.to_string();
        let plan = registry.probe_plan(entry.key.software, entry.key.backend);
        let expected = match (&entry.probe, &entry.key.versions) {
            (ProbeSpec::Undeclared { .. }, _) => "probe_undeclared",
            (_, VersionRange::Undeclared) => "no_tested_version_range",
            _ => "planned",
        };
        let tag = match &plan {
            Ok(spec) if *spec == &entry.probe => "planned".to_string(),
            Ok(spec) => format!("another probe {spec:?}"),
            Err(refusal) => refusal_tag(refusal),
        };
        if tag != expected {
            fail(format!("{key}: probe plan {tag}, expected {expected}"));
        }
        // An entry that is planned is selectable by a probe inside its range,
        // and one that is not planned refuses every probe the same way.
        if let VersionRange::Tested { min, .. } = &entry.key.versions {
            let selected = registry.select_software(
                entry.key.software,
                entry.key.backend,
                &probe(&min.to_string()),
            );
            if selected.is_ok() != plan.is_ok() {
                fail(format!(
                    "{key}: plan {tag} but selection at min {selected:?}"
                ));
            }
        }
        // Only a Supported entry with an evidence test promises supervision.
        let promised = matches!(&entry.disposition,
            TestDisposition::Supported { evidence_test } if !evidence_test.trim().is_empty());
        if entry.supervision_promised() != promised {
            fail(format!(
                "{key}: supervision_promised disagrees with its disposition"
            ));
        }
    }
    let mut unnamed = registry
        .classification(AgentSoftware::Claude, Backend::NativeCli)
        .expect("claude entry")
        .clone();
    unnamed.disposition = TestDisposition::Supported {
        evidence_test: " ".to_string(),
    };
    if unnamed.supervision_promised() {
        fail("a Supported entry without an evidence test promises supervision".to_string());
    }

    // ---- any recipe change changes the digest -----------------------------
    let original: &RecoveryCapability = registry
        .classification(AgentSoftware::Codex, Backend::NativeCli)
        .expect("codex entry");
    let mut changed = original.clone();
    if let Operation::Launch { recipe } = &mut changed.operations.resume {
        recipe.argv.swap(3, 4);
    }
    if changed.digest() == original.digest() || changed.revision_id() == original.revision_id() {
        fail("reordering the codex recipe did not change its digest".to_string());
    }
    let mut env_changed = original.clone();
    if let Operation::Launch { recipe } = &mut env_changed.operations.resume {
        recipe.env[0].required = false;
    }
    if env_changed.digest() == original.digest() {
        fail("changing a codex env binding did not change its digest".to_string());
    }

    log.finish(&failures);
}

/// An entry's Live-upgrade declaration follows its agent spec: an agent whose
/// spec carries the `## Live-upgrade declaration` block has its source, and
/// the declared `resume` begins with the recipe's own words; every other
/// entry is wholly undeclared.
fn check_live_upgrade(entry: &RecoveryCapability, fail: &mut impl FnMut(String)) {
    let key = entry.key.to_string();
    let spec = (entry.key.backend == Backend::NativeCli)
        .then(|| agent_spec(entry.key.software))
        .flatten()
        .map(|file| {
            let path = repository_root().join("specs/3rd-Party-Agents").join(file);
            let text = fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
            (file, text)
        })
        .filter(|(_, text)| text.contains("\n## Live-upgrade declaration\n"));
    let fields = all_fields(&entry.live_upgrade);
    let Some((file, text)) = spec else {
        for (name, field) in fields {
            if field.value().is_some() {
                fail(format!(
                    "{key}: {name} declared, but the spec has no declaration block"
                ));
            }
        }
        return;
    };
    match entry.live_upgrade.source.value() {
        Some(source)
            if source == &format!("specs/3rd-Party-Agents/{file}#live-upgrade-declaration") => {}
        other => fail(format!("{key}: declaration source {other:?}")),
    }
    let (Some(resume), Some(recipe)) = (entry.live_upgrade.resume.value(), entry.resume_recipe())
    else {
        fail(format!(
            "{key}: a declared agent without a declared resume and recipe"
        ));
        return;
    };
    // The recipe's words before the id, without the optional settings.
    let mut prefix = recipe.program.clone();
    for part in &recipe.argv {
        match part {
            ah_recovery_capability::ArgPart::Lit { value }
            | ah_recovery_capability::ArgPart::LauncherMode { value } => {
                prefix.push(' ');
                prefix.push_str(value);
            }
            ah_recovery_capability::ArgPart::NativeId { slot } => {
                match slot {
                    ah_recovery_capability::ValueSlot::Positional => prefix.push(' '),
                    ah_recovery_capability::ValueSlot::Option { flag } => {
                        prefix.push(' ');
                        prefix.push_str(flag);
                        prefix.push(' ');
                    }
                    ah_recovery_capability::ValueSlot::Joined { flag } => {
                        prefix.push(' ');
                        prefix.push_str(flag);
                        prefix.push('=');
                    }
                }
                break;
            }
            _ => {}
        }
    }
    if !resume.starts_with(&prefix) {
        fail(format!(
            "{key}: declared resume {resume:?} does not begin with the recipe's {prefix:?}"
        ));
    }
    if !text.contains(&format!("`{prefix}")) {
        fail(format!(
            "{key}: {file} does not state the recipe's {prefix:?}"
        ));
    }
}

/// §6 and SS-8: recovery re-resolves a recorded capability revision. The
/// current revision recovers; a changed one recovers only through a pair the
/// explicit migration table lists, and pairs are not chained. The table holds
/// only live statements: every pair migrates to an entry's current revision,
/// from an older revision of the same key, with a justification.
#[test]
fn test_session_supervision_capability_migration_is_explicit() {
    let log = TestLog::new("test_session_supervision_capability_migration_is_explicit");
    let registry = registry();
    let mut failures = Vec::new();
    let mut fail = |message: String| failures.push(message);

    // ---- the table ---------------------------------------------------------
    let current: BTreeMap<String, &RecoveryCapability> =
        registry.entries().iter().map(|entry| (entry.revision_id(), entry)).collect();
    let mut pairs = BTreeSet::new();
    for migration in COMPATIBLE_MIGRATIONS {
        log.line(format!("{} -> {}", migration.from, migration.to));
        if !pairs.insert((migration.from, migration.to)) {
            fail(format!("duplicate migration {migration:?}"));
        }
        let Some(entry) = current.get(migration.to) else {
            fail(format!(
                "migration to {} names no current revision; a recipe change must restate the \
                 pairs it keeps compatible",
                migration.to
            ));
            continue;
        };
        let prefix = format!("{}#r", entry.key);
        let older = migration
            .from
            .strip_prefix(&prefix)
            .and_then(|rest| rest.split_once("+sha256:"))
            .and_then(|(revision, hex)| Some((revision.parse::<u32>().ok()?, hex)));
        match older {
            Some((revision, hex))
                if revision < entry.revision
                    && hex.len() == 64
                    && hex.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) => {}
            _ => fail(format!(
                "migration from {} is not an older revision of {}",
                migration.from, entry.key
            )),
        }
        if migration.from == migration.to || migration.justification.trim().len() < 40 {
            fail(format!("migration {migration:?} is not a justified change"));
        }
        // A listed pair is admitted, with a probe inside the range.
        if let VersionRange::Tested { min, .. } = &entry.key.versions {
            match registry.select_for_recovery(
                entry.key.software,
                entry.key.backend,
                migration.from,
                &probe(&min.to_string()),
                COMPATIBLE_MIGRATIONS,
            ) {
                Ok(selected)
                    if selected.migrated && selected.selection.revision_id == migration.to => {}
                other => fail(format!("listed migration {migration:?} answered {other:?}")),
            }
        }
    }

    // ---- recovery decisions for one entry ------------------------------------
    let claude = registry
        .classification(AgentSoftware::Claude, Backend::NativeCli)
        .expect("claude entry");
    let current_id = claude.revision_id();
    let in_range = probe("2.1.312");
    let decide = |registry: &Registry,
                  recorded: &str,
                  outcome: &ProbeOutcome,
                  migrations: &[CompatibleMigration<'_>]| {
        match registry.select_for_recovery(
            AgentSoftware::Claude,
            Backend::NativeCli,
            recorded,
            outcome,
            migrations,
        ) {
            Ok(selected) if selected.migrated => "migrated".to_string(),
            Ok(_) => "unchanged".to_string(),
            Err(refusal) => refusal_tag(&refusal),
        }
    };
    for (label, recorded, outcome, expected) in [
        (
            "same revision",
            current_id.clone(),
            in_range.clone(),
            "unchanged",
        ),
        (
            "same revision, version outside",
            current_id.clone(),
            probe("2.1.313"),
            "version_outside_range",
        ),
        (
            "same revision, probe failed",
            current_id.clone(),
            ProbeOutcome::Failed {
                reason: "exit 127".into(),
            },
            "probe_failed",
        ),
        (
            "unknown revision",
            "claude/native_cli@2.1.312..=2.1.312#r1+sha256:0000".to_string(),
            in_range.clone(),
            "revision_not_migrated",
        ),
        (
            "fixture string",
            "recovery-r1".to_string(),
            in_range.clone(),
            "revision_not_migrated",
        ),
        (
            "empty",
            String::new(),
            in_range.clone(),
            "revision_not_migrated",
        ),
    ] {
        let tag = decide(registry, &recorded, &outcome, COMPATIBLE_MIGRATIONS);
        if tag != expected {
            fail(format!("{label}: {tag}, expected {expected}"));
        }
    }
    // A revision is refused, never migrated, for a backend it is not of.
    match registry.select_for_recovery(
        AgentSoftware::Claude,
        Backend::Cloud,
        &current_id,
        &in_range,
        COMPATIBLE_MIGRATIONS,
    ) {
        Err(Refusal::UnsupportedBackend { .. }) => {}
        other => fail(format!("claude through cloud: {other:?}")),
    }

    // ---- a recipe bump: refused without a pair, admitted with one ----------
    let mut bumped_entry = claude.clone();
    if let Operation::Launch { recipe } = &mut bumped_entry.operations.resume {
        recipe.argv.reverse();
    }
    bumped_entry.revision += 1;
    let bumped_id = bumped_entry.revision_id();
    let bumped = Registry::from_entries(
        registry
            .entries()
            .iter()
            .map(|entry| {
                if std::ptr::eq(entry, claude) {
                    bumped_entry.clone()
                } else {
                    entry.clone()
                }
            })
            .collect(),
    );
    let pair = [CompatibleMigration {
        from: &current_id,
        to: &bumped_id,
        justification: "test: the reversed recipe is declared compatible for this check only",
    }];
    for (label, migrations, expected) in [
        ("no table", &[][..], "revision_not_migrated"),
        (
            "production table",
            COMPATIBLE_MIGRATIONS,
            "revision_not_migrated",
        ),
        ("listed pair", &pair[..], "migrated"),
    ] {
        let tag = decide(&bumped, &current_id, &in_range, migrations);
        if tag != expected {
            fail(format!(
                "bumped recipe, {label}: {tag}, expected {expected}"
            ));
        }
    }
    // Not chained: r -> r+1 and r+1 -> r+2 do not admit r -> r+2.
    let mut twice = bumped_entry.clone();
    twice.revision += 1;
    let twice_id = twice.revision_id();
    let twice_registry = Registry::from_entries(vec![twice]);
    let chain = [
        pair[0],
        CompatibleMigration {
            from: &bumped_id,
            to: &twice_id,
            justification: "test: a second step, to prove pairs are not chained",
        },
    ];
    let tag = decide(&twice_registry, &current_id, &in_range, &chain);
    if tag != "revision_not_migrated" {
        fail(format!("chained migration admitted: {tag}"));
    }
    if decide(&twice_registry, &bumped_id, &in_range, &chain) != "migrated" {
        fail("the listed second step is not admitted".to_string());
    }
    log.line(format!("pairs={}", COMPATIBLE_MIGRATIONS.len()));
    if COMPATIBLE_MIGRATIONS.is_empty() {
        fail("the migration table is empty".to_string());
    }
    log.finish(&failures);
}

/// The Claude Code revision builds of c8c607caf6 recorded before NI-M5
/// (62a30b2450), from the golden file of those commits.
const CLAUDE_R1: &str = "claude/native_cli@2.1.312..=2.1.312#r1+sha256:f78a429162cf29a18c9ab24c2125dc8f810df2e4adceed5a913ee262cb15c581";

/// The live-upgrade sub-agent report Claude Code r1 declared (62a30b2450^).
const CLAUDE_R1_SUB_AGENT_REPORT: &str = "Agent tool: PreToolUse (matcher Agent) at the call, SubagentStop at the end (verified, 2.1.312)";

/// SS-8: a session recorded under Claude Code r1 recovers under r3 through
/// the explicit pair, because r1 and r3 differ only in two declarations
/// recovery does not read. The test proves the "only" itself: putting those
/// two declarations back as r1 had them (the sub-agent report text, and
/// `ahr_import` as the bare mode r1 serialized) and the revision number 1
/// reproduces r1's recorded digest from the current entry, so every
/// resume-relevant field is byte-for-byte the one r1 recorded. A
/// resume-relevant change (the identity format, the resume recipe) is still
/// refused for both revisions, and pairs do not chain.
#[test]
fn test_session_supervision_claude_r1_migrates_to_r3() {
    let log = TestLog::new("test_session_supervision_claude_r1_migrates_to_r3");
    let registry = registry();
    let mut failures = Vec::new();
    let mut fail = |message: String| failures.push(message);
    let claude = registry
        .classification(AgentSoftware::Claude, Backend::NativeCli)
        .expect("claude entry");
    let r3 = claude.revision_id();
    log.line(format!("r1={CLAUDE_R1}\nr3={r3}"));

    // ---- r1 is r3 with two declarations reverted ----------------------------
    let mut value = serde_json::to_value(claude).expect("serialize the claude entry");
    value["revision"] = serde_json::json!(1);
    value["live_upgrade"]["sub_agent_report"] =
        serde_json::to_value(Declared::of(CLAUDE_R1_SUB_AGENT_REPORT.to_string()))
            .expect("serialize a declaration");
    value["ahr_import"] = serde_json::to_value(AhrImportMode::Native).expect("serialize the mode");
    let digest = ah_domain_types::canonical_json::sha256_digest(&value).expect("digest");
    let reconstructed = format!("{}#r1+{digest}", claude.key);
    log.line(format!("reconstructed r1={reconstructed}"));
    if reconstructed != CLAUDE_R1 {
        fail(format!(
            "r3 with the NI-M5 and P3 declarations reverted is {reconstructed}, not the recorded \
             {CLAUDE_R1}: another field changed, so the pair is not justified"
        ));
    }

    // ---- (a) a record of r1 recovers under r3 -------------------------------
    let in_range = probe("2.1.312");
    let decide = |registry: &Registry, recorded: &str, migrations: &[CompatibleMigration<'_>]| {
        match registry.select_for_recovery(
            AgentSoftware::Claude,
            Backend::NativeCli,
            recorded,
            &in_range,
            migrations,
        ) {
            Ok(selected) if selected.migrated => {
                format!("migrated:{}", selected.selection.revision_id)
            }
            Ok(_) => "unchanged".to_string(),
            Err(refusal) => refusal_tag(&refusal),
        }
    };
    let tag = decide(registry, CLAUDE_R1, COMPATIBLE_MIGRATIONS);
    log.line(format!("r1 under the production table: {tag}"));
    if tag != format!("migrated:{r3}") {
        fail(format!(
            "a record of r1 answered {tag}, expected migrated to r3"
        ));
    }
    let pair = COMPATIBLE_MIGRATIONS
        .iter()
        .find(|migration| migration.from == CLAUDE_R1)
        .copied();
    match pair {
        Some(pair) if pair.to == r3 => {}
        other => fail(format!("the r1 pair is {other:?}, expected r1 -> {r3}")),
    }
    if !COMPATIBLE_MIGRATIONS.iter().any(|migration| {
        migration.to == r3 && migration.from.starts_with("claude/native_cli@2.1.312..=2.1.312#r2+")
    }) {
        fail("the r2 -> r3 pair is gone".to_string());
    }

    // ---- (b) a resume-relevant change is still refused ----------------------
    for (label, change) in [
        (
            "resume recipe",
            (|entry: &mut RecoveryCapability| {
                if let Operation::Launch { recipe } = &mut entry.operations.resume {
                    recipe.argv.reverse();
                }
            }) as fn(&mut RecoveryCapability),
        ),
        ("identity format", |entry: &mut RecoveryCapability| {
            entry.identity.format = ah_recovery_capability::IdFormat::opaque();
        }),
    ] {
        let mut changed = claude.clone();
        change(&mut changed);
        changed.revision += 1;
        let changed_id = changed.revision_id();
        let changed_registry = Registry::from_entries(vec![changed]);
        for (recorded, name) in [(CLAUDE_R1, "r1"), (r3.as_str(), "r3")] {
            let tag = decide(&changed_registry, recorded, COMPATIBLE_MIGRATIONS);
            log.line(format!(
                "{label} changed ({changed_id}), record of {name}: {tag}"
            ));
            if tag != "revision_not_migrated" {
                fail(format!(
                    "a {label} change admitted a record of {name}: {tag}, expected \
                     revision_not_migrated"
                ));
            }
        }
    }

    // ---- (c) not chained ------------------------------------------------------
    // r1 -> r3 and r3 -> r4 do not admit r1 -> r4.
    let mut r4_entry = claude.clone();
    r4_entry.revision += 1;
    let r4 = r4_entry.revision_id();
    let r4_registry = Registry::from_entries(vec![r4_entry]);
    let step = CompatibleMigration {
        from: &r3,
        to: &r4,
        justification: "test: a further step, to prove pairs are not chained",
    };
    let mut chain: Vec<CompatibleMigration<'_>> = COMPATIBLE_MIGRATIONS.to_vec();
    chain.push(step);
    let tag = decide(&r4_registry, CLAUDE_R1, &chain);
    if tag != "revision_not_migrated" {
        fail(format!("r1 -> r3 -> r4 was chained: {tag}"));
    }
    if decide(&r4_registry, &r3, &chain) != format!("migrated:{r4}") {
        fail("the listed r3 -> r4 step is not admitted".to_string());
    }
    log.finish(&failures);
}
