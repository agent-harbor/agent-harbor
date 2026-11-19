// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Manager Journal entries, validated by the oq Org engine.
//!
//! `specs/Manager-Agent.md` § "Three-Part Manager Context" (Group 3) and
//! `FM-AREQ26` define the entry format: one `.org` file per entry at
//! `<manager-journal-dir>/<YYYY>/<MM>/<YYYY-MM-DDTHH-MM-SSZ>-<slug>.org`, a
//! single top-level heading with a `:PROPERTIES:` drawer (`:SCOPE:`,
//! `:CAMPAIGN:`, `:REPOS:`, `:REFS:`) and a 2–6 line pointer-rich body. The
//! structural rules are not Rust code: they are declared in
//! `ah-lib/specs/manager-journal.schema.toml` and evaluated by
//! [`oq_core`](https://github.com/agent-harbor/oq) (contract:
//! `docs/contract.md` § "Declarative schemas"). Callers resolve that asset
//! through `ah-lib-loader` (so `--ah-lib-overlay` can replace it without a
//! rebuild), compile it once with [`load_schema`], and validate each entry
//! with [`validate_journal_entry`].

use std::collections::BTreeMap;
use std::path::{Component, Path};

/// The ah-lib asset that declares the entry schema.
pub const SCHEMA_ASSET: &str = "specs/manager-journal.schema.toml";

/// The journal header file at the root of the journal directory. It is a
/// summary of standing state, not an entry, so it is not held to the entry
/// schema (`specs/Manager-Agent.md` § "Three-Part Manager Context").
pub const STANDING_STATE_FILE: &str = "standing-state.org";

/// A Manager Journal entry the schema accepted, in domain terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagerJournalEntry {
    /// The entry heading, as written.
    pub title: String,
    /// One-based line of the entry heading.
    pub line: usize,
    /// `:SCOPE:` (`fleet`, `campaign` or `repo` under the shipped schema).
    pub scope: String,
    /// `:CAMPAIGN:`, the plan slug of a campaign-scoped entry.
    pub campaign: Option<String>,
    /// `:REPOS:`, split on commas and whitespace.
    pub repos: Vec<String>,
    /// `:REFS:`, split on commas; a coordinate may itself contain spaces.
    pub refs: Vec<String>,
    /// Every drawer property, keys lowercased by oq.
    pub properties: BTreeMap<String, String>,
    /// The non-blank body lines, in order.
    pub body: Vec<String>,
}

/// The schema's verdict on one entry file.
#[derive(Clone, Debug)]
pub struct JournalValidation {
    /// Ordered, source-located diagnostics from the schema.
    pub validation: oq_core::Validation,
    /// The parsed entry; present exactly when no diagnostic is an error.
    pub entry: Option<ManagerJournalEntry>,
}

/// Compile the entry schema (the text of [`SCHEMA_ASSET`] as resolved by the
/// caller). Every jq program is checked here, so a malformed overlay fails
/// once, before any entry is read.
pub fn load_schema(schema_toml: &str) -> Result<oq_core::Schema, oq_core::Error> {
    oq_core::Schema::from_toml(schema_toml)
}

/// Validate one entry file's source against the compiled schema.
///
/// Document problems are diagnostics in the returned report. `Err` means the
/// schema itself could not be evaluated (for example, a rule's assertion did
/// not produce exactly one boolean) — a configuration fault, which callers
/// must surface rather than treat as an accepted or rejected entry.
pub fn validate_journal_entry(
    source: &str,
    schema: &oq_core::Schema,
) -> Result<JournalValidation, oq_core::Error> {
    let validation = schema.validate(source)?;
    let entry = if validation.is_valid() {
        parse_entry(source)?
    } else {
        None
    };
    Ok(JournalValidation { validation, entry })
}

/// Whether a path, relative to the journal directory, names an entry file:
/// any `.org` file other than the root [`STANDING_STATE_FILE`]. Entries are
/// normally filed under `<YYYY>/<MM>/`, but a misfiled entry is still an entry
/// and must still be linted rather than silently skipped.
pub fn is_entry_path(relative: &Path) -> bool {
    let is_org = relative.extension().is_some_and(|ext| ext == "org");
    let is_normal = relative.components().all(|c| matches!(c, Component::Normal(_)));
    is_org && is_normal && relative != Path::new(STANDING_STATE_FILE)
}

/// Project the schema-accepted document onto the domain type.
fn parse_entry(source: &str) -> Result<Option<ManagerJournalEntry>, oq_core::Error> {
    let document = oq_core::parse(source)?.value;
    let Some(heading) = document["children"].as_array().and_then(|children| children.first())
    else {
        return Ok(None);
    };
    let properties: BTreeMap<String, String> = heading["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| value.as_str().map(|value| (key.clone(), value.to_owned())))
        .collect();
    let list = |key: &str, separator: fn(char) -> bool| -> Vec<String> {
        properties
            .get(key)
            .into_iter()
            .flat_map(|value| value.split(separator))
            .map(str::trim)
            .filter(|item| !item.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let entry = ManagerJournalEntry {
        title: heading["title"].as_str().unwrap_or_default().to_owned(),
        line: heading["line"]
            .as_u64()
            .and_then(|line| usize::try_from(line).ok())
            .unwrap_or(1),
        scope: properties.get("scope").cloned().unwrap_or_default(),
        campaign: properties.get("campaign").cloned(),
        repos: list("repos", |c| c == ',' || c.is_whitespace()),
        refs: list("refs", |c| c == ','),
        body: heading["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|line| line["text"].as_str())
            .filter(|text| !text.trim().is_empty())
            .map(|text| text.trim().to_owned())
            .collect(),
        properties,
    };
    Ok(Some(entry))
}

#[cfg(test)]
mod tests {
    //! No mocks: every test runs the git-pinned oq engine over the real
    //! `ah-lib` schema assets, resolved through the real `ah-lib-loader`
    //! (including a real overlay directory on disk), and over fixture files
    //! checked into the repository.

    use super::*;
    use ah_lib_loader::AhLib;
    use oq_core::{Diagnostic, Severity};
    use std::path::PathBuf;

    const MILESTONES_SCHEMA_ASSET: &str = "specs/milestones-file.schema.toml";

    fn workspace_path(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(relative)
    }

    fn read(relative: &str) -> String {
        let path = workspace_path(relative);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read fixture {}: {e}", path.display()))
    }

    /// The shipped schema text, through the same loader `ah lint` uses.
    fn shipped(asset: &str) -> String {
        AhLib::embedded().load_path(asset).expect("the shipped schema asset resolves")
    }

    const ENTRY_FIXTURE: &str = "crates/ah-domain-types/tests/fixtures/manager-journal/2026/11/2026-11-13T09-30-00Z-fm1-oq-integration.org";

    fn diagnostic(rule_id: &str, line: Option<usize>, message: &str) -> Diagnostic {
        Diagnostic {
            rule_id: rule_id.into(),
            severity: Severity::Error,
            line,
            message: message.into(),
        }
    }

    /// One legacy diagnostic from the frozen `ah lint` baseline.
    #[derive(Debug, PartialEq, Eq)]
    struct Expected {
        rule_id: String,
        line: Option<usize>,
        message: String,
    }

    fn expected_list(value: &serde_json::Value) -> Vec<Expected> {
        value
            .as_array()
            .expect("a diagnostic list")
            .iter()
            // Diagnostics with a null rule id came from checks that remain
            // Agent Harbor policy (`#+PROPERTY:`, Verification uniqueness);
            // the schema is answerable for the rest.
            .filter_map(|d| {
                Some(Expected {
                    rule_id: d["rule_id"].as_str()?.to_owned(),
                    line: d["line"].as_u64().map(|l| l as usize),
                    message: d["message"].as_str().expect("a message").to_owned(),
                })
            })
            .collect()
    }

    fn actual_list(validation: &oq_core::Validation, severity: Severity) -> Vec<Expected> {
        validation
            .diagnostics
            .iter()
            .filter(|d| d.severity == severity)
            .map(|d| Expected {
                rule_id: d.rule_id.clone(),
                line: d.line,
                message: d.message.clone(),
            })
            .collect()
    }

    /// FM1 (Fleet-and-Campaign-Manager plan): the declarative schemas
    /// reproduce the pre-oq lint suite and stay data.
    ///
    /// 1. Parity: `legacy-diagnostics.json` was captured from the hand-written
    ///    rule functions before they were deleted, over inline, wiki-root,
    ///    split-page and refinement-ledger fixtures (each also in a CRLF
    ///    variant). The schema must reproduce every schema-owned diagnostic —
    ///    rule ID, severity, line and message — in the same order.
    /// 2. Query and lossless mutation through `oq_core` on a milestones fixture
    ///    and a journal entry fixture, with exact parsed properties and lines.
    /// 3. An `--ah-lib-overlay` copy of each schema adds a rule and a
    ///    subsection prefix; the overlay is resolved by `ah-lib-loader` at run
    ///    time, so no Rust is recompiled for the new behaviour.
    ///
    /// @tag manager-journal
    /// @tag milestones-lint
    /// @tag unit
    #[test]
    fn test_oq_declarative_milestones_and_journal_schema_parity_and_overlay() {
        // --- 1. Parity with the frozen legacy baseline -----------------------
        let milestones =
            oq_core::Schema::from_toml(&shipped(MILESTONES_SCHEMA_ASSET)).expect("schema compiles");
        let fixture_dir = "crates/ah-cli/tests/fixtures/milestone-lint-parity";
        let baseline: serde_json::Value =
            serde_json::from_str(&read(&format!("{fixture_dir}/legacy-diagnostics.json")))
                .expect("the baseline is JSON");
        let baseline = baseline.as_object().expect("a map of fixtures");
        let modes = [
            ("fleet-plan-snapshot", "inline"),
            ("inline-valid", "inline"),
            ("inline-violations", "wiki-root"),
            ("missing-everything", "inline"),
            ("refinement-ledger", "refinement-ledger"),
            ("refinement-ledger-converged", "refinement-ledger"),
            ("split-detail", "split-detail"),
            ("split-document-metadata", "split-detail"),
            ("split-missing-metadata", "split-detail"),
            ("title-only-intro", "wiki-root"),
            ("wiki-index", "wiki-root"),
            ("wiki-root", "wiki-root"),
        ];
        // Vacuity guard: every fixture is covered in both line-ending forms,
        // and the corpus as a whole exercises every schema rule.
        assert_eq!(
            baseline.len(),
            modes.len() * 2,
            "baseline keys: {:?}",
            baseline.keys()
        );
        let mut rules_seen = std::collections::BTreeSet::new();
        let mut spec_change_records = 0;
        for (stem, mode) in modes {
            let name = format!("{stem}.parity.org");
            let lf = read(&format!("{fixture_dir}/{name}"));
            for (key, source) in [
                (name.clone(), lf.clone()),
                (format!("{name}#crlf"), lf.replace('\n', "\r\n")),
            ] {
                let legacy = &baseline[&key];
                let report = milestones.validate(&source).expect("schema evaluates");
                assert_eq!(report.mode.as_deref(), Some(mode), "{key}");
                assert_eq!(
                    actual_list(&report, Severity::Error),
                    expected_list(&legacy["errors"]),
                    "{key}: errors differ from the legacy lint suite"
                );
                // `spec-changes.record` was added after the baseline was
                // frozen; its warnings are counted, not compared.
                let (records, warnings): (Vec<_>, Vec<_>) = actual_list(&report, Severity::Warning)
                    .into_iter()
                    .partition(|d| d.rule_id == "spec-changes.record");
                spec_change_records += records.len();
                assert_eq!(
                    warnings,
                    expected_list(&legacy["warnings"]),
                    "{key}: warnings differ from the legacy lint suite"
                );
                rules_seen.extend(report.diagnostics.iter().map(|d| d.rule_id.clone()));
            }
        }
        let all_rules = [
            "document.current-milestone",
            "document.last-updated",
            "document.properties",
            "introduction.properties",
            "milestone.recommended",
            "milestone.required",
            "sections.execution",
            "sections.prohibited",
            "sections.required",
            "sections.split-metadata",
            "spec-changes.record",
            "title.missing",
            "title.suffix",
            "verification.entry",
        ];
        assert_eq!(rules_seen.into_iter().collect::<Vec<_>>(), all_rules);
        // The fleet plan snapshot's 40 records, in both line-ending forms.
        assert_eq!(spec_change_records, 80);

        // --- 2. Query and lossless mutation ----------------------------------
        let plan = read(&format!("{fixture_dir}/inline-valid.parity.org"));
        assert_eq!(
            oq_core::query(
                &plan,
                r#".sections.Milestones.children[] | [.title, .properties.status, .property_lines.status]"#
            )
            .expect("query runs"),
            [
                serde_json::json!(["IP-M1: First milestone", "in_progress", 23]),
                serde_json::json!(["F.13: Second milestone", "superseded", 58]),
            ]
        );
        let advanced = oq_core::set(
            &plan,
            r#".sections.Milestones.children[0].properties.status = "completed""#,
        )
        .expect("lossless edit");
        assert_eq!(
            advanced,
            plan.replacen(":status: in_progress", ":status: completed", 1),
            "only the targeted scalar changes"
        );
        assert!(milestones.validate(&advanced).expect("evaluates").diagnostics.is_empty());

        let journal_schema = load_schema(&shipped(SCHEMA_ASSET)).expect("schema compiles");
        let entry_source = read(ENTRY_FIXTURE);
        let accepted = validate_journal_entry(&entry_source, &journal_schema).expect("evaluates");
        assert_eq!(accepted.validation.diagnostics, []);
        let entry = accepted.entry.expect("an accepted entry");
        assert_eq!(entry.title, "FM1 oq integration landed for review");
        assert_eq!(entry.line, 1);
        assert_eq!(entry.scope, "campaign");
        assert_eq!(
            entry.campaign.as_deref(),
            Some("fleet-and-campaign-manager")
        );
        assert_eq!(entry.repos, ["agent-harbor", "oq"]);
        assert_eq!(
            entry.refs,
            [
                "milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1)",
                "specs/Manager-Agent.md#fm-areq26",
                "oq@fb039741",
            ]
        );
        assert_eq!(entry.body.len(), 3);
        assert_eq!(
            oq_core::query(&entry_source, ".children[0].property_lines").expect("query runs"),
            [serde_json::json!({"scope": 3, "campaign": 4, "repos": 5, "refs": 6})]
        );
        let retargeted = oq_core::set(
            &entry_source,
            r#".children[0].properties.refs = "oq@fb039741""#,
        )
        .expect("lossless edit");
        assert_eq!(
            retargeted,
            entry_source.replace(
                "milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1), specs/Manager-Agent.md#fm-areq26, oq@fb039741",
                "oq@fb039741"
            )
        );
        let retargeted = validate_journal_entry(&retargeted, &journal_schema).expect("evaluates");
        assert_eq!(
            retargeted.entry.expect("still accepted").refs,
            ["oq@fb039741"]
        );

        // --- 3. Runtime overlay, no recompilation ----------------------------
        let overlay = tempfile::tempdir().expect("overlay directory");
        std::fs::create_dir(overlay.path().join("specs")).expect("overlay specs dir");
        let journal_overlay = format!(
            "{}\n[[rules]]\nid = \"overlay.refs-name-a-commit\"\nselect = \".children[]\"\n\
             assert = '.properties.refs | test(\"@[0-9a-f]{{7,40}}\")'\n\
             message = \"Overlay: :REFS: must name at least one <repo>@<sha> coordinate\"\n\
             line = \".property_lines.refs\"\n",
            shipped(SCHEMA_ASSET)
        );
        std::fs::write(overlay.path().join(SCHEMA_ASSET), &journal_overlay).expect("write overlay");
        let milestones_overlay = shipped(MILESTONES_SCHEMA_ASSET).replace(
            r#""Supplementary verification"]"#,
            r#""Supplementary verification", "Risk Register"]"#,
        );
        assert_ne!(
            milestones_overlay,
            shipped(MILESTONES_SCHEMA_ASSET),
            "the overlay edit applied"
        );
        std::fs::write(
            overlay.path().join(MILESTONES_SCHEMA_ASSET),
            &milestones_overlay,
        )
        .expect("write overlay");

        let loader = AhLib::new(None, Some(overlay.path().to_path_buf()));
        let journal_with_overlay =
            load_schema(&loader.load_path(SCHEMA_ASSET).expect("overlay resolves"))
                .expect("compiles");
        // The shipped entry still passes (it names oq@fb039741); the commit-free
        // twin is rejected only by the overlay rule.
        assert_eq!(
            validate_journal_entry(&entry_source, &journal_with_overlay)
                .expect("evaluates")
                .validation
                .diagnostics,
            []
        );
        let commit_free = entry_source.replace(", oq@fb039741", "");
        assert_eq!(
            validate_journal_entry(&commit_free, &journal_schema)
                .expect("evaluates")
                .validation
                .diagnostics,
            [],
            "the shipped schema does not require a commit coordinate"
        );
        assert_eq!(
            validate_journal_entry(&commit_free, &journal_with_overlay)
                .expect("evaluates")
                .validation
                .diagnostics,
            [diagnostic(
                "overlay.refs-name-a-commit",
                Some(6),
                "Overlay: :REFS: must name at least one <repo>@<sha> coordinate"
            )]
        );

        let custom_subsection = plan.replacen(
            "*** Outstanding Tasks",
            "*** Risk Register\n    - None yet.\n\n*** Outstanding Tasks",
            1,
        );
        let unexpected = Diagnostic {
            rule_id: "milestone.recommended".into(),
            severity: Severity::Warning,
            line: Some(53),
            message: "Unexpected subsection 'Risk Register' in milestone 'IP-M1: First milestone'"
                .into(),
        };
        assert_eq!(
            milestones.validate(&custom_subsection).expect("evaluates").diagnostics,
            [unexpected]
        );
        let milestones_with_overlay = oq_core::Schema::from_toml(
            &loader.load_path(MILESTONES_SCHEMA_ASSET).expect("overlay resolves"),
        )
        .expect("compiles");
        assert_eq!(
            milestones_with_overlay
                .validate(&custom_subsection)
                .expect("evaluates")
                .diagnostics,
            []
        );
    }

    /// FM-AREQ26 rejection twins: the accepted entry fixture with exactly one
    /// property or the body mutated per case. Each case must fail with its own
    /// rule's diagnostic and nothing else, and no entry is produced.
    ///
    /// @tag manager-journal
    /// @tag unit
    #[test]
    fn test_manager_journal_org_validator_rejects_missing_refs_and_bloated_body() {
        let schema = load_schema(&shipped(SCHEMA_ASSET)).expect("schema compiles");
        let accepted = read(ENTRY_FIXTURE);
        // Control arm: the unmutated fixture is accepted.
        let control = validate_journal_entry(&accepted, &schema).expect("evaluates");
        assert_eq!(control.validation.diagnostics, []);
        assert!(control.entry.is_some());

        let refs_line = ":REFS: milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1), specs/Manager-Agent.md#fm-areq26, oq@fb039741\n";
        let body = "The FM1 Rust lint now evaluates ah-lib/specs/milestones-file.schema.toml\n\
                    through oq-core; see milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org (FM1).\n\
                    Review is pending at agent-harbor@fm-campaign.\n";
        assert!(
            accepted.contains(refs_line) && accepted.contains(body),
            "fixture shape"
        );
        let refs_message = "Manager Journal :REFS: must be a non-empty, comma-separated list of artifact coordinates";
        let body_rule = "manager-journal-entry.body";
        let twenty: String = (1..=20).map(|n| format!("Raw transcript line {n}.\n")).collect();
        let cases: Vec<(&str, String, Diagnostic)> = vec![
            (
                "missing :REFS:",
                accepted.replace(refs_line, ""),
                diagnostic("manager-journal-entry.refs", Some(1), refs_message),
            ),
            (
                "empty coordinate in :REFS:",
                accepted.replace("(FM1), specs/", "(FM1), , specs/"),
                diagnostic("manager-journal-entry.refs", Some(6), refs_message),
            ),
            (
                ":SCOPE: campaign without :CAMPAIGN:",
                accepted.replace(":CAMPAIGN: fleet-and-campaign-manager\n", ""),
                diagnostic(
                    "manager-journal-entry.campaign",
                    Some(1),
                    ":SCOPE: campaign requires a :CAMPAIGN: plan slug",
                ),
            ),
            (
                ":SCOPE: repo without :REPOS:",
                accepted
                    .replace(":SCOPE: campaign", ":SCOPE: repo")
                    .replace(":REPOS: agent-harbor, oq\n", ""),
                diagnostic(
                    "manager-journal-entry.repos",
                    Some(1),
                    ":SCOPE: repo requires a non-empty :REPOS: list",
                ),
            ),
            (
                "unknown :SCOPE:",
                accepted.replace(":SCOPE: campaign", ":SCOPE: workspace"),
                diagnostic(
                    "manager-journal-entry.scope",
                    Some(3),
                    "Manager Journal :SCOPE: must be fleet, campaign, or repo",
                ),
            ),
            (
                "20-line raw transcript body",
                accepted.replace(body, &twenty),
                diagnostic(
                    body_rule,
                    Some(1),
                    "Manager Journal entry body must be 2-6 lines of text (found 20)",
                ),
            ),
            (
                "seven-line body",
                accepted.replace(body, &"Line.\n".repeat(7)),
                diagnostic(
                    body_rule,
                    Some(1),
                    "Manager Journal entry body must be 2-6 lines of text (found 7)",
                ),
            ),
            (
                "one-line body",
                accepted.replace(body, "Only one line.\n"),
                diagnostic(
                    body_rule,
                    Some(1),
                    "Manager Journal entry body must be 2-6 lines of text (found 1)",
                ),
            ),
        ];
        for (case, source, expected) in cases {
            assert_ne!(source, accepted, "{case}: the mutation applied");
            let result = validate_journal_entry(&source, &schema).expect("evaluates");
            assert_eq!(result.validation.diagnostics, [expected], "{case}");
            assert_eq!(
                result.entry, None,
                "{case}: a rejected entry yields no entry"
            );
        }

        // Boundary controls: exactly two and exactly six body lines pass.
        for lines in [2, 6] {
            let source = accepted.replace(body, &"Pointer line at oq@fb039741.\n".repeat(lines));
            let result = validate_journal_entry(&source, &schema).expect("evaluates");
            assert_eq!(result.validation.diagnostics, [], "{lines} body lines");
            assert_eq!(result.entry.expect("accepted").body.len(), lines);
        }

        // A schema that cannot be evaluated is an error, never a verdict.
        let broken = load_schema(
            "version = 1\n[[rules]]\nid = \"broken\"\nassert = \"empty\"\nmessage = \"x\"\n",
        )
        .expect("compiles: the fault is only visible at evaluation");
        assert!(matches!(
            validate_journal_entry(&accepted, &broken),
            Err(oq_core::Error::Schema(_))
        ));
        assert!(matches!(
            load_schema("version = ["),
            Err(oq_core::Error::Schema(_))
        ));
    }

    /// Entry discovery inside a journal directory: every `.org` file except the
    /// root standing-state header, and nothing that escapes the directory.
    ///
    /// @tag manager-journal
    /// @tag unit
    #[test]
    fn test_manager_journal_entry_paths() {
        assert!(is_entry_path(Path::new(
            "2026/11/2026-11-13T09-30-00Z-x.org"
        )));
        assert!(is_entry_path(Path::new("misfiled.org")));
        assert!(is_entry_path(Path::new("2026/standing-state.org")));
        assert!(!is_entry_path(Path::new(STANDING_STATE_FILE)));
        assert!(!is_entry_path(Path::new("2026/11/notes.md")));
        assert!(!is_entry_path(Path::new("../outside.org")));
    }
}
