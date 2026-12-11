// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the surface catalog loader and matcher. Nothing is mocked:
//! they read the shipped catalog, the spec's lifetime table and the evidence
//! dossiers from the repository.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::*;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

const LIFETIME_TABLE_SPEC: &str = "specs/3rd-Party-Agents/Prompt-Caching.md";

/// One row of the spec's lifetime table: (Surface, Lifetime, Cold / warm, Class).
struct TableRow {
    surface: String,
    cold_warm: String,
    class: String,
}

/// The rows of § "Cache Lifetime by Surface", read from the spec file.
fn lifetime_table_rows() -> Vec<TableRow> {
    let path = repo_root().join(LIFETIME_TABLE_SPEC);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    let section = text
        .split("\n## Cache Lifetime by Surface\n")
        .nth(1)
        .expect("the spec has a `Cache Lifetime by Surface` section");
    let section = section.split("\n## ").next().unwrap_or(section);
    let mut lines = section.lines().skip_while(|line| !line.starts_with("| Surface"));
    let header = lines.next().expect("the section has the lifetime table");
    assert!(
        header.contains("| Class"),
        "unexpected table header: {header}"
    );
    let separator = lines.next().expect("table separator");
    assert!(
        separator.starts_with("| ---"),
        "unexpected separator: {separator}"
    );
    lines
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let cells: Vec<String> = line
                .trim()
                .trim_matches('|')
                .split('|')
                .map(|cell| cell.trim().to_string())
                .collect();
            assert_eq!(
                cells.len(),
                4,
                "a lifetime-table row has four cells: {line}"
            );
            TableRow {
                surface: cells[0].clone(),
                cold_warm: cells[2].clone(),
                class: cells[3].clone(),
            }
        })
        .collect()
}

/// GitHub's heading anchor: lower-case, punctuation other than `-` and `_`
/// dropped, spaces to `-`.
fn heading_anchor(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

fn timer_class_word(class: TimerClass) -> &'static str {
    match class {
        TimerClass::Exact => "exact",
        TimerClass::Estimated => "estimated",
        TimerClass::Learned => "learned",
        TimerClass::Capacity => "capacity",
        TimerClass::Neutral => "neutral",
    }
}

/// The shipped catalog loads, every row has evidence that exists in the
/// repository (file and heading), and its rows correspond one-to-one with the
/// rows of the lifetime table in the spec, with the table's class, and with
/// the table's cost column (neutral rows have none, local rows latency only).
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#surface-identification
/// @spec specs/3rd-Party-Agents/Prompt-Caching.md#cache-lifetime-by-surface
#[test]
fn test_cache_surface_catalog_mirrors_lifetime_table() {
    let catalog = SurfaceCatalog::builtin().expect("the shipped catalog loads");
    let table = lifetime_table_rows();
    assert!(
        table.len() >= 30,
        "the lifetime table parsed to only {} rows",
        table.len()
    );

    // Evidence: every row has some, and each item resolves to a heading of a
    // file in the repository.
    for row in catalog.rows() {
        assert!(!row.evidence.is_empty(), "{} has no evidence", row.id);
        for item in &row.evidence {
            let (path, anchor) = item
                .split_once('#')
                .unwrap_or_else(|| panic!("{}: evidence `{item}` has no #heading", row.id));
            let file = repo_root().join(path);
            let text = std::fs::read_to_string(&file)
                .unwrap_or_else(|error| panic!("{}: evidence {path}: {error}", row.id));
            let anchors: Vec<String> = text
                .lines()
                .filter_map(|line| line.strip_prefix('#'))
                .map(|line| heading_anchor(line.trim_start_matches('#')))
                .collect();
            assert!(
                anchors.iter().any(|candidate| candidate == anchor),
                "{}: {path} has no heading #{anchor}",
                row.id
            );
        }
    }

    // One-to-one with the table.
    let by_surface: BTreeMap<&str, &SurfaceRow> =
        catalog.rows().iter().map(|row| (row.surface.as_str(), row)).collect();
    assert_eq!(
        by_surface.len(),
        catalog.rows().len(),
        "two rows share a surface"
    );
    let mut table_surfaces = std::collections::BTreeSet::new();
    for table_row in &table {
        assert!(
            table_surfaces.insert(table_row.surface.as_str()),
            "the lifetime table lists `{}` twice",
            table_row.surface
        );
        let row = by_surface.get(table_row.surface.as_str()).unwrap_or_else(|| {
            panic!(
                "the lifetime table row `{}` has no catalog row",
                table_row.surface
            )
        });
        let class_word: String =
            table_row.class.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        assert_eq!(
            class_word,
            timer_class_word(row.timer_class),
            "{}: the table's class is `{}`",
            row.id,
            table_row.class
        );
        let expected_cost = if table_row.cold_warm == "—" {
            SurfaceCost::None
        } else if table_row.cold_warm.starts_with("latency only") {
            SurfaceCost::Latency
        } else {
            SurfaceCost::Tokens
        };
        assert_eq!(
            row.cost, expected_cost,
            "{}: the table's cold / warm cell is `{}`",
            row.id, table_row.cold_warm
        );
    }
    for row in catalog.rows() {
        assert!(
            table_surfaces.contains(row.surface.as_str()),
            "catalog row {} (`{}`) is not in the lifetime table",
            row.id,
            row.surface
        );
    }
    assert_eq!(table.len(), catalog.rows().len());
}

/// The shipped catalog as a TOML value, for the rejection cases to change
/// one field of.
fn builtin_value() -> toml::Value {
    toml::from_str(BUILTIN_SURFACE_CATALOG).expect("the shipped catalog parses")
}

fn load(value: &toml::Value) -> Result<SurfaceCatalog, SurfaceCatalogError> {
    SurfaceCatalog::from_toml_str(&toml::to_string(value).expect("serialise the catalog"))
}

/// The `[[surface]]` table with this id.
fn row_mut<'a>(value: &'a mut toml::Value, id: &str) -> &'a mut toml::value::Table {
    value
        .get_mut("surface")
        .and_then(toml::Value::as_array_mut)
        .expect("surface array")
        .iter_mut()
        .filter_map(toml::Value::as_table_mut)
        .find(|row| row.get("id").and_then(toml::Value::as_str) == Some(id))
        .unwrap_or_else(|| panic!("no row {id}"))
}

/// The shipped catalog with one field changed per case: an unknown timer
/// class, a row whose rule overlaps another row's, and a row without
/// evidence are each refused with a message naming the row (both rows for an
/// overlap). The unchanged catalog, through the same serialisation, loads.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[test]
fn test_cache_surface_catalog_rejects_invalid_rows() {
    // Acceptance twin through the same TOML round trip.
    let accepted = load(&builtin_value()).expect("the unchanged catalog loads");
    assert_eq!(
        accepted.rows().len(),
        SurfaceCatalog::builtin().expect("builtin").rows().len()
    );

    // Unknown timer class.
    let mut value = builtin_value();
    row_mut(&mut value, "xai").insert("timer_class".into(), "guessed".into());
    let error = load(&value).expect_err("an unknown timer class is refused").to_string();
    assert!(error.contains("`xai`"), "{error}");
    assert!(error.contains("unknown timer class `guessed`"), "{error}");

    // Overlapping match rules: Mistral's rule claims xAI's host.
    let mut value = builtin_value();
    let mistral = row_mut(&mut value, "mistral");
    let rule = mistral
        .get_mut("match")
        .and_then(toml::Value::as_array_mut)
        .and_then(|rules| rules.first_mut())
        .and_then(toml::Value::as_table_mut)
        .expect("mistral's rule");
    rule.insert("hosts".into(), toml::Value::Array(vec!["api.x.ai".into()]));
    let error = load(&value).expect_err("overlapping rules are refused").to_string();
    assert!(
        error.contains("`xai`") && error.contains("`mistral`"),
        "{error}"
    );
    assert!(error.contains("overlap"), "{error}");

    // Missing evidence.
    let mut value = builtin_value();
    row_mut(&mut value, "groq").insert("evidence".into(), toml::Value::Array(Vec::new()));
    let error = load(&value).expect_err("a row without evidence is refused").to_string();
    assert!(error.contains("`groq`"), "{error}");
    assert!(error.contains("no evidence"), "{error}");
    // ... and an absent `evidence` key is the same as an empty one.
    let mut value = builtin_value();
    row_mut(&mut value, "groq").remove("evidence");
    let error = load(&value).expect_err("a row without evidence is refused").to_string();
    assert!(
        error.contains("`groq`") && error.contains("no evidence"),
        "{error}"
    );
}

/// Rules over different dimensions are told apart where they must be, and
/// overlap where a string matches both.
#[test]
fn globs_intersect_exactly_when_a_string_matches_both() {
    let overlap = |a: &str, b: &str| Glob::new(a).overlaps(&Glob::new(b));
    assert!(overlap("api.anthropic.com", "api.anthropic.com"));
    assert!(overlap("claude-*", "*-opus-*"));
    assert!(overlap("*", "anything"));
    assert!(overlap(
        "bedrock-runtime.*.amazonaws.com",
        "*.amazonaws.com"
    ));
    assert!(!overlap("claude-*", "amazon.nova-*"));
    assert!(!overlap("us.anthropic.claude-*", "us.amazon.nova-*"));
    assert!(!overlap(
        "*aiplatform.googleapis.com",
        "*cloudcode-pa.googleapis.com"
    ));
    assert!(!overlap("gpt-5-*", "gpt-5.6*"));
    assert!(!overlap("gpt-5", "gpt-5.5*"));
    assert!(
        Glob::new("bedrock-runtime.*.amazonaws.com")
            .matches("bedrock-runtime.us-east-1.amazonaws.com")
    );
    assert!(!Glob::new("gpt-5").matches("gpt-5.1"));
    assert!(Glob::new("a*b*c").matches("aXbYbc"));
}

/// A Claude Code session is told apart by auth mode and plan state; another
/// agent on the same API is the Claude API row; an unknown host is no row.
#[test]
fn claude_sessions_are_identified_by_agent_auth_and_plan_state() {
    let catalog = SurfaceCatalog::builtin().expect("catalog");
    let key =
        |agent: Option<AgentSoftware>, auth: Option<AuthMode>, plan_state: PlanState| SurfaceKey {
            host: "api.anthropic.com".into(),
            model: "claude-opus-5-5".into(),
            agent,
            auth,
            plan_state,
            ..SurfaceKey::default()
        };
    let id = |key: &SurfaceKey| catalog.identify(key).map(|found| found.row.id.0.clone());
    let claude = Some(AgentSoftware::Claude);
    assert_eq!(
        id(&key(
            claude,
            Some(AuthMode::Subscription),
            PlanState::WithinPlan
        ))
        .as_deref(),
        Some("claude-code-subscription")
    );
    assert_eq!(
        id(&key(
            claude,
            Some(AuthMode::Subscription),
            PlanState::Unknown
        ))
        .as_deref(),
        Some("claude-code-subscription")
    );
    assert_eq!(
        id(&key(
            claude,
            Some(AuthMode::Subscription),
            PlanState::UsageCredits
        ))
        .as_deref(),
        Some("claude-code-short")
    );
    assert_eq!(
        id(&key(claude, Some(AuthMode::ApiKey), PlanState::Unknown)).as_deref(),
        Some("claude-code-short")
    );
    assert_eq!(
        id(&key(
            Some(AgentSoftware::Goose),
            Some(AuthMode::ApiKey),
            PlanState::Unknown
        ))
        .as_deref(),
        Some("claude-api")
    );
    let mut elsewhere = key(claude, Some(AuthMode::ApiKey), PlanState::Unknown);
    elsewhere.host = "llm.example.com".into();
    assert_eq!(id(&elsewhere), None);
}

/// Version bounds are a match dimension: disjoint ranges of one agent load,
/// touching ones overlap.
#[test]
fn agent_version_ranges_overlap_only_when_they_share_a_version() {
    let catalog = |first_below: &str, second_min: &str| {
        format!(
            r#"schema_version = 1
version = "t"
[[surface]]
id = "old"
surface = "Old"
mechanism = "explicit-breakpoints"
default_lifetime_secs = 300
expiry = "sliding"
timer_class = "exact"
cost = "tokens"
fork_keep_warm = "unknown"
evidence = ["x#y"]
[[surface.match]]
agents = ["claude"]
below_agent_version = "{first_below}"
[[surface]]
id = "new"
surface = "New"
mechanism = "explicit-breakpoints"
default_lifetime_secs = 3600
expiry = "sliding"
timer_class = "exact"
cost = "tokens"
fork_keep_warm = "unknown"
evidence = ["x#y"]
[[surface.match]]
agents = ["claude"]
min_agent_version = "{second_min}"
"#
        )
    };
    let loaded = SurfaceCatalog::from_toml_str(&catalog("2.1.286", "2.1.286")).expect("disjoint");
    let key = |version: &str| SurfaceKey {
        agent: Some(AgentSoftware::Claude),
        agent_version: Some(version.into()),
        ..SurfaceKey::default()
    };
    let id = |version: &str| loaded.identify(&key(version)).map(|found| found.row.id.0.clone());
    assert_eq!(id("2.1.285").as_deref(), Some("old"));
    assert_eq!(id("2.1.286").as_deref(), Some("new"));
    assert_eq!(id("v2.2 (Claude Code)").as_deref(), Some("new"));
    let error = SurfaceCatalog::from_toml_str(&catalog("2.1.287", "2.1.286"))
        .expect_err("overlapping versions are refused")
        .to_string();
    assert!(
        error.contains("`old`") && error.contains("`new`"),
        "{error}"
    );
}

/// A model is compared without the decorations that name no other model: a
/// date snapshot, a routing prefix, a Bedrock cross-region profile's region,
/// and a reasoning-effort suffix (an effort change is not a model switch, and
/// `gpt-5.2-codex/high` must not become the model `high`).
#[test]
fn test_surface_model_id_drops_what_names_no_other_model() {
    for (spelling, model) in [
        ("claude-opus-4-5", "claude-opus-4-5"),
        ("claude-opus-4-5-20251101", "claude-opus-4-5"),
        ("anthropic.claude-opus-4-5-20251101-v1:0", "claude-opus-4-5"),
        (
            "us.anthropic.claude-opus-4-5-20251101-v1:0",
            "claude-opus-4-5",
        ),
        ("global.anthropic.claude-sonnet-4-5", "claude-sonnet-4-5"),
        ("gpt-5.2-codex/high", "gpt-5.2-codex"),
        ("openai/gpt-5.2-codex/XHigh", "gpt-5.2-codex"),
        ("openai/gpt-5.2-codex", "gpt-5.2-codex"),
        ("models/gemini-2.5-pro", "gemini-2.5-pro"),
    ] {
        assert_eq!(surface_model_id(spelling), model, "{spelling}");
    }
    assert_ne!(
        surface_model_id("gpt-5.2-codex/high"),
        surface_model_id("gpt-5.1-codex-max/high"),
        "two models at one effort are two models"
    );
}

/// A dimension one rule leaves unset matches anything, so it overlaps the same
/// dimension of a rule that sets it, in either order: a row for one xAI model
/// family beside a row for every model on the xAI host, or a Grok Build row
/// for every host beside that row, would put one session on two surfaces, and
/// the loader refuses the catalog, naming both rows
/// (`specs/Inbox-Prioritization.md` § "Surface identification": "a session is
/// on at most one surface"). Rows whose model globs share no model load, and
/// each identifies its own sessions.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[test]
fn a_dimension_one_rule_leaves_unset_overlaps_the_rule_that_sets_it() {
    let catalog = |first_rule: &str, second_rule: &str| {
        format!(
            r#"schema_version = 1
version = "t"
[[surface]]
id = "first"
surface = "First"
mechanism = "implicit-prefix"
default_lifetime_secs = 300
expiry = "sliding"
timer_class = "learned"
cost = "tokens"
fork_keep_warm = "unknown"
evidence = ["x#y"]
[[surface.match]]
{first_rule}
[[surface]]
id = "second"
surface = "Second"
mechanism = "implicit-prefix"
default_lifetime_secs = 300
expiry = "sliding"
timer_class = "learned"
cost = "tokens"
fork_keep_warm = "unknown"
evidence = ["x#y"]
[[surface.match]]
{second_rule}
"#
        )
    };
    let every_xai_model = r#"hosts = ["api.x.ai"]"#;
    let grok_code = "hosts = [\"api.x.ai\"]\nmodels = [\"grok-code-*\"]";
    let grok_4 = "hosts = [\"api.x.ai\"]\nmodels = [\"grok-4*\"]";
    let grok_build_on_every_host = r#"agents = ["grok"]"#;
    for (first_rule, second_rule, unset) in [
        (every_xai_model, grok_code, "models"),
        (grok_code, every_xai_model, "models"),
        (grok_build_on_every_host, every_xai_model, "hosts"),
        (every_xai_model, grok_build_on_every_host, "hosts"),
    ] {
        let loaded = SurfaceCatalog::from_toml_str(&catalog(first_rule, second_rule));
        assert!(
            matches!(
                &loaded,
                Err(SurfaceCatalogError::Overlap { first, second, .. })
                    if first.as_str() == "first" && second.as_str() == "second"
            ),
            "one rule leaves {unset} unset and the other sets them: {loaded:?}"
        );
    }

    // Acceptance twin: two model families no model belongs to both of.
    let loaded = SurfaceCatalog::from_toml_str(&catalog(grok_code, grok_4))
        .expect("disjoint model families load");
    let id = |model: &str| {
        let key = SurfaceKey {
            host: "api.x.ai".into(),
            model: model.into(),
            agent: Some(AgentSoftware::Grok),
            ..SurfaceKey::default()
        };
        loaded.identify(&key).map(|found| found.row.id.0.clone())
    };
    assert_eq!(id("grok-code-fast-1").as_deref(), Some("first"));
    assert_eq!(id("grok-4-fast").as_deref(), Some("second"));
    assert_eq!(id("grok-3-mini"), None);
}

/// The `index`th `[[surface.match]]` rule of the row with this id.
fn rule_mut<'a>(value: &'a mut toml::Value, id: &str, index: usize) -> &'a mut toml::value::Table {
    row_mut(value, id)
        .get_mut("match")
        .and_then(toml::Value::as_array_mut)
        .and_then(|rules| rules.get_mut(index))
        .and_then(toml::Value::as_table_mut)
        .unwrap_or_else(|| panic!("no rule {index} in row {id}"))
}

/// A list dimension (auth mode, plan state, request caching, retention)
/// overlaps when the two rules share a value, or when one leaves the list
/// unset. Only plan state tells the Claude Code subscription row apart from the
/// short row's usage-credits rule, and only auth mode tells it apart from the
/// API-key rule. Three edits would each put a subscription session on both
/// rows: the short row also taking an `unknown` plan state, the short row
/// dropping its plan-state list, or the API-key rule also taking
/// subscriptions. The loader refuses each one and names both rows
/// (`specs/Inbox-Prioritization.md` § "Surface identification").
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[test]
fn list_dimensions_overlap_on_a_shared_value_or_an_unset_list() {
    let overlap = |value: &toml::Value| match load(value) {
        Err(SurfaceCatalogError::Overlap { first, second, .. }) => (first, second),
        other => panic!("the two Claude Code rows must overlap: {other:?}"),
    };
    let claude_code_rows = (
        "claude-code-subscription".to_string(),
        "claude-code-short".to_string(),
    );

    let mut value = builtin_value();
    let credits = rule_mut(&mut value, "claude-code-short", 1);
    credits.insert(
        "plan_states".into(),
        toml::Value::Array(vec!["usage-credits".into(), "unknown".into()]),
    );
    assert_eq!(overlap(&value), claude_code_rows, "a shared plan state");

    let mut value = builtin_value();
    rule_mut(&mut value, "claude-code-short", 1).remove("plan_states");
    assert_eq!(overlap(&value), claude_code_rows, "no plan-state list");

    let mut value = builtin_value();
    let api_key = rule_mut(&mut value, "claude-code-short", 0);
    api_key.insert(
        "auth".into(),
        toml::Value::Array(vec!["api-key".into(), "subscription".into()]),
    );
    assert_eq!(overlap(&value), claude_code_rows, "a shared auth mode");
}

/// A rule with both version bounds matches the versions from its
/// `min_agent_version` (inclusive) up to its `below_agent_version`
/// (exclusive), as the catalog's header documents. It does not match a key
/// with no version at all. A rule whose range is empty or inverted can match
/// nothing, and the loader refuses it, naming its row.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#surface-identification
#[test]
fn a_rule_with_both_version_bounds_matches_the_versions_between_them() {
    let bounded = |min: &str, below: &str| {
        let mut value = builtin_value();
        let rule = rule_mut(&mut value, "claude-code-subscription", 0);
        rule.insert("min_agent_version".into(), min.into());
        rule.insert("below_agent_version".into(), below.into());
        load(&value)
    };
    let catalog = bounded("2.1.286", "2.2").expect("a range with versions in it loads");
    let id = |version: Option<&str>| {
        let key = SurfaceKey {
            host: "api.anthropic.com".into(),
            model: "claude-opus-5-5".into(),
            agent: Some(AgentSoftware::Claude),
            agent_version: version.map(str::to_string),
            auth: Some(AuthMode::Subscription),
            plan_state: PlanState::WithinPlan,
            ..SurfaceKey::default()
        };
        catalog.identify(&key).map(|found| found.row.id.0.clone())
    };
    let subscription = Some("claude-code-subscription".to_string());
    assert_eq!(id(Some("2.1.286")), subscription);
    assert_eq!(id(Some("2.1.300")), subscription);
    assert_eq!(id(Some("2.1.285")), None);
    assert_eq!(id(Some("2.2.0")), None);
    assert_eq!(id(None), None);

    for (min, below) in [("2.1.286", "2.1.286"), ("2.1.286", "2.1.200")] {
        let error = bounded(min, below).expect_err("an empty range is refused");
        assert!(
            matches!(
                &error,
                SurfaceCatalogError::InvalidRow { row, .. }
                    if row.as_str() == "claude-code-subscription"
            ),
            "[{min}, {below}): {error}"
        );
    }
}

/// An idle compaction happens after some idle time and by the end of the
/// lifetime, so the loader takes a `fraction` in (0, 1] and nothing else. It
/// refuses 0, which would compact at the anchor itself, and anything above 1,
/// naming the row; 1 loads.
#[test]
fn an_idle_compaction_fraction_must_be_above_zero_and_at_most_one() {
    let with_fraction = |fraction: f64| {
        let mut value = builtin_value();
        row_mut(&mut value, "claude-code-subscription")
            .get_mut("idle_compaction")
            .and_then(toml::Value::as_table_mut)
            .expect("the subscription row's idle compaction")
            .insert("fraction".into(), toml::Value::Float(fraction));
        load(&value)
    };
    with_fraction(1.0).expect("a compaction at the end of the lifetime loads");
    for fraction in [0.0, 1.5] {
        let error = with_fraction(fraction).expect_err("outside (0, 1]");
        assert!(
            matches!(
                &error,
                SurfaceCatalogError::InvalidRow { row, .. }
                    if row.as_str() == "claude-code-subscription"
            ),
            "{fraction}: {error}"
        );
    }
}
