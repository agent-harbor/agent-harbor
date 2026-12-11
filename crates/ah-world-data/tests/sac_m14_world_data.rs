// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words replacen

//! SAC-M14: the world-data loader and the provider model catalogs shipped in
//! ah-lib (`specs/ah-lib/ah-lib-overview.md` § 5 "World Data", AHLIB-AREQ1).
//!
//! No mocks: every test reads real files through the real ah-lib overlay
//! chain (`ah_lib_loader::AhLib`). The base and overlay ah-libs are real
//! directories in a fresh temporary directory, seeded from the repository's
//! own `ah-lib/world-data/`; the embedded chain is the copy compiled into this
//! test binary.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/ah-world-data/` and prints that path only on failure.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_lib_loader::{AhLib, AssetTier};
use ah_world_data::{
    FactDate, ModelTier, PROVIDERS_DIR, ProviderCatalog, RefusalReason, WorldDataLoad,
    check_provider_catalog_freshness, load_provider_catalog, provider_catalog_asset,
    provider_catalogs,
};

/// The providers seeded in the repository's ah-lib.
const SEEDED_PROVIDERS: [&str; 3] = ["anthropic", "google", "openai"];

/// A per-test log: every check appends to it, and it is written to disk when
/// the test ends, passing or failing.
struct TestLog {
    name: &'static str,
    text: String,
}

impl TestLog {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            text: String::new(),
        }
    }

    fn line(&mut self, line: impl AsRef<str>) {
        let _ = writeln!(self.text, "{}", line.as_ref());
    }

    fn path(&self) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0);
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-world-data")
            .join(format!("{}-{}-{nanos}.log", self.name, std::process::id()))
    }

    /// Run `body`, write the log, and fail with the log's path when `body`
    /// returned an error.
    fn run(mut self, body: impl FnOnce(&mut TestLog) -> Result<(), String>) {
        let outcome = body(&mut self);
        if let Err(problem) = &outcome {
            self.line(format!("FAILED: {problem}"));
        }
        let path = self.path();
        let written = path
            .parent()
            .map(std::fs::create_dir_all)
            .transpose()
            .and_then(|_| std::fs::write(&path, &self.text));
        if let Err(problem) = outcome {
            let size = std::fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
            panic!(
                "{problem}\ntest log: {} ({size} bytes{})",
                path.display(),
                written.err().map(|error| format!(", not written: {error}")).unwrap_or_default()
            );
        }
    }
}

fn ensure(condition: bool, problem: impl FnOnce() -> String) -> Result<(), String> {
    if condition { Ok(()) } else { Err(problem()) }
}

/// The repository's shipped `ah-lib/`.
fn shipped_ah_lib() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../ah-lib")
}

/// The shipped catalog of `provider`, as text.
fn shipped_catalog(provider: &str) -> String {
    let path = shipped_ah_lib().join(PROVIDERS_DIR).join(format!("{provider}.toml"));
    std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Write `text` as `provider`'s catalog under the ah-lib root `root`.
fn write_catalog(root: &Path, provider: &str, text: &str) {
    let dir = root.join(PROVIDERS_DIR);
    std::fs::create_dir_all(&dir).expect("catalog directory");
    std::fs::write(dir.join(format!("{provider}.toml")), text).expect("catalog file");
}

/// The first model of `tier`, as the catalog in effect names it.
fn first_tier_model(load: &WorldDataLoad<ProviderCatalog>, tier: ModelTier) -> Option<String> {
    load.data()?.tier(tier)?.models.first().cloned()
}

fn describe(load: &WorldDataLoad<ProviderCatalog>) -> String {
    let loaded = load.loaded.as_ref().map_or_else(
        || "nothing loaded".to_string(),
        |file| {
            format!(
                "loaded {} copy {} (version {})",
                file.tier.label(),
                file.location,
                file.schema_version
            )
        },
    );
    format!(
        "{}: {loaded}; report lines: {:#?}",
        load.asset,
        load.report_lines()
    )
}

/// A temporary base and overlay ah-lib, the base holding the shipped OpenAI
/// catalog. A base is given explicitly so the packaged-ah-lib discovery of
/// `AhLib::new_quiet` never applies.
struct Chain {
    _dir: tempfile::TempDir,
    base: PathBuf,
    overlay: PathBuf,
}

impl Chain {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("temporary directory");
        let base = dir.path().join("base-ah-lib");
        let overlay = dir.path().join("overlay-ah-lib");
        std::fs::create_dir_all(&overlay).expect("overlay directory");
        write_catalog(&base, "openai", &shipped_catalog("openai"));
        Self {
            _dir: dir,
            base,
            overlay,
        }
    }

    fn ah_lib(&self) -> AhLib {
        AhLib::new_quiet(Some(self.base.clone()), Some(self.overlay.clone()))
    }
}

/// The shipped OpenAI catalog with its fast tier set to `fast` and its schema
/// version to `version`.
fn openai_variant(version: &str, fast: &str) -> String {
    shipped_catalog("openai")
        .replacen(
            "schema-version = 1",
            &format!("schema-version = {version}"),
            1,
        )
        .replace(
            "[tiers.fast]\nmodels = [\"gpt-6-luna\", \"gpt-5.6-luna\"]",
            &format!("[tiers.fast]\nmodels = [\"{fast}\"]"),
        )
}

/// An overlay catalog with a schema version this build does not read is
/// refused with a report line naming the file, the schema, its version and
/// the versions read, and the base's catalog stays in effect.
///
/// Negative control (run by hand on 2026-12-08): with the supported-version
/// filter in `accept` removed, this test fails. The file is then still
/// refused, by the kind's own reader ("schema version 99 has no reader"), but
/// as `Invalid` rather than `UnknownVersion`, which the assertion on the
/// reason catches.
#[test]
fn sac_m14_world_data_schema_version_refused() {
    TestLog::new("sac_m14_world_data_schema_version_refused").run(|log| {
        let chain = Chain::new();
        let overlay_text = openai_variant("99", "gpt-6.1-terra");
        ensure(overlay_text.contains("schema-version = 99"), || {
            "variant not applied".into()
        })?;
        ensure(
            overlay_text.contains("models = [\"gpt-6.1-terra\"]"),
            || "variant not applied".into(),
        )?;
        write_catalog(&chain.overlay, "openai", &overlay_text);

        let load =
            load_provider_catalog(&chain.ah_lib(), "openai").ok_or("openai is a catalog name")?;
        log.line(describe(&load));

        let loaded = load.loaded.as_ref().ok_or("the base catalog must stay in effect")?;
        ensure(loaded.tier == AssetTier::Base, || {
            format!("in effect: {:?}", loaded.tier)
        })?;
        let fast = first_tier_model(&load, ModelTier::Fast);
        ensure(fast.as_deref() == Some("gpt-6-luna"), || {
            format!("fast: {fast:?}")
        })?;

        ensure(load.refusals.len() == 1, || {
            format!("refusals: {:?}", load.refusals)
        })?;
        let refusal = &load.refusals[0];
        ensure(refusal.tier == AssetTier::Overlay, || {
            format!("refused tier {:?}", refusal.tier)
        })?;
        ensure(refusal.reason == RefusalReason::UnknownVersion, || {
            format!("{:?}", refusal.reason)
        })?;
        ensure(refusal.schema.as_deref() == Some("provider-models"), || {
            format!("{:?}", refusal.schema)
        })?;
        ensure(refusal.schema_version == Some(99), || {
            format!("{:?}", refusal.schema_version)
        })?;

        let lines = load.report_lines();
        ensure(lines.len() == 1, || format!("{lines:?}"))?;
        let overlay_file = chain.overlay.join(PROVIDERS_DIR).join("openai.toml");
        for expected in [
            "ah-lib://world-data/providers/openai.toml".to_string(),
            overlay_file.display().to_string(),
            "schema `provider-models` version 99".to_string(),
            "reads `provider-models` version 1".to_string(),
            "the base copy".to_string(),
        ] {
            ensure(lines[0].contains(&expected), || {
                format!("report line lacks `{expected}`: {}", lines[0])
            })?;
        }

        // The selected base ah-lib updated to the unread version too (an
        // ah-lib newer than this build): the copy embedded in the release is
        // the bottom of the chain and stays in effect, although a configured
        // base replaces the embedded copy of every other ah-lib asset.
        write_catalog(&chain.base, "openai", &overlay_text);
        let load =
            load_provider_catalog(&chain.ah_lib(), "openai").ok_or("openai is a catalog name")?;
        log.line(format!("base also refused: {}", describe(&load)));
        let loaded = load.loaded.as_ref().ok_or("the embedded catalog must stay in effect")?;
        ensure(loaded.tier == AssetTier::Embedded, || {
            format!("in effect: {:?}", loaded.tier)
        })?;
        let fast = first_tier_model(&load, ModelTier::Fast);
        ensure(fast.as_deref() == Some("gpt-6-luna"), || {
            format!("fast: {fast:?}")
        })?;
        let refused: Vec<AssetTier> = load.refusals.iter().map(|refusal| refusal.tier).collect();
        ensure(refused == [AssetTier::Overlay, AssetTier::Base], || {
            format!("refused tiers: {refused:?}")
        })?;
        ensure(
            load.report_lines()
                .iter()
                .all(|line| line.contains("the embedded copy (embedded ah-lib) is used instead")),
            || describe(&load),
        )?;
        Ok(())
    });
}

/// Whether a refusal's reason is the one a case expects.
type ReasonCheck = fn(&RefusalReason) -> bool;

/// A copy that is not TOML, names no or another schema, has no version, or
/// breaks its version's rules is refused the same way, each with its reason,
/// and the base's catalog stays in effect.
#[test]
fn sac_m14_world_data_unparsable_or_invalid_file_refused() {
    TestLog::new("sac_m14_world_data_unparsable_or_invalid_file_refused").run(|log| {
        let shipped = shipped_catalog("openai");
        let cases: Vec<(&str, String, ReasonCheck)> = vec![
            ("not TOML", "schema = \"provider-models\"\nmodels = [".to_string(), |reason| {
                matches!(reason, RefusalReason::NotToml(_))
            }),
            (
                "no schema",
                shipped.replacen("schema = \"provider-models\"\n", "", 1),
                |reason| *reason == RefusalReason::MissingSchema,
            ),
            (
                "another schema",
                shipped.replacen("schema = \"provider-models\"", "schema = \"browser-scripts\"", 1),
                |reason| *reason == RefusalReason::WrongSchema,
            ),
            (
                "no version",
                shipped.replacen("schema-version = 1\n", "", 1),
                |reason| *reason == RefusalReason::MissingVersion,
            ),
            (
                "a string version",
                shipped.replacen("schema-version = 1", "schema-version = \"1\"", 1),
                |reason| *reason == RefusalReason::MissingVersion,
            ),
            (
                "version 0",
                shipped.replacen("schema-version = 1", "schema-version = 0", 1),
                |reason| *reason == RefusalReason::UnknownVersion,
            ),
            ("a tier naming a model the catalog lacks", openai_variant("1", "gpt-9-nova"), |reason| {
                matches!(reason, RefusalReason::Invalid(problem) if problem.contains("gpt-9-nova"))
            }),
            (
                "a provider other than the file name",
                shipped.replacen("provider = \"openai\"", "provider = \"anthropic\"", 1),
                |reason| matches!(reason, RefusalReason::Invalid(problem) if problem.contains("provider")),
            ),
            (
                "an as-of that is not a date",
                shipped.replacen("as-of = 2026-12-08", "as-of = 2026-12-08T10:00:00Z", 1),
                |reason| matches!(reason, RefusalReason::Invalid(problem) if problem.contains("as-of")),
            ),
            (
                "a negative price",
                shipped.replacen("input = 0.10", "input = -0.10", 1),
                |reason| matches!(reason, RefusalReason::Invalid(problem) if problem.contains("input")),
            ),
        ];
        for (case, text, expected) in cases {
            ensure(text != shipped, || format!("{case}: the variant changed nothing"))?;
            let chain = Chain::new();
            write_catalog(&chain.overlay, "openai", &text);
            let load = load_provider_catalog(&chain.ah_lib(), "openai").ok_or("catalog name")?;
            log.line(format!("{case}: {}", describe(&load)));
            ensure(
                load.loaded.as_ref().is_some_and(|file| file.tier == AssetTier::Base),
                || format!("{case}: the base catalog is not in effect"),
            )?;
            ensure(load.refusals.len() == 1, || format!("{case}: {:?}", load.refusals))?;
            ensure(expected(&load.refusals[0].reason), || {
                format!("{case}: reason {:?}", load.refusals[0].reason)
            })?;
        }

        // A refused copy with nothing below it (a provider the release does
        // not embed) leaves nothing in effect, and that differs from a
        // catalog no tier has.
        let chain = Chain::new();
        write_catalog(&chain.overlay, "acme", "not toml [");
        let refused = load_provider_catalog(&chain.ah_lib(), "acme").ok_or("catalog name")?;
        log.line(describe(&refused));
        ensure(refused.loaded.is_none() && !refused.is_missing(), || describe(&refused))?;
        ensure(refused.report_lines()[0].contains("no copy of it is used"), || describe(&refused))?;
        let missing = load_provider_catalog(&chain.ah_lib(), "mistral").ok_or("catalog name")?;
        ensure(missing.is_missing(), || describe(&missing))?;

        // A provider name cannot leave the catalog directory.
        for bad in ["../openai", "OpenAI", "", "-x", "a/b"] {
            ensure(provider_catalog_asset(bad).is_none(), || format!("`{bad}` accepted"))?;
        }
        Ok(())
    });
}

// `sac_m14_world_data_update_without_release` (replacing the overlay catalog
// changes the loaded and the resolved fast model in one process) is in
// `crates/ah-agents/tests/agent_config_sac_m14.rs`, beside the tier resolver
// it exercises.

/// The seeded catalogs parse, both from the repository's `ah-lib/` and from
/// the copy embedded in the binary (the bottom of the chain); every tier model
/// of each is a model of that catalog; every tier is assigned; and the seeds
/// the milestone names are the ones in effect.
#[test]
fn sac_m14_shipped_provider_catalogs_are_valid() {
    TestLog::new("sac_m14_shipped_provider_catalogs_are_valid").run(|log| {
        let checkout = AhLib::new_quiet(Some(shipped_ah_lib()), None);
        let embedded = AhLib::embedded();
        for (label, ah_lib, tier) in [
            ("checkout", &checkout, AssetTier::Base),
            ("embedded", &embedded, AssetTier::Embedded),
        ] {
            let providers = provider_catalogs(ah_lib);
            log.line(format!("{label}: providers {providers:?}"));
            ensure(providers == SEEDED_PROVIDERS, || {
                format!("{label}: {providers:?}")
            })?;
            for provider in &providers {
                let load = load_provider_catalog(ah_lib, provider).ok_or("catalog name")?;
                log.line(format!("{label}: {}", describe(&load)));
                ensure(load.refusals.is_empty(), || describe(&load))?;
                let file = load.loaded.as_ref().ok_or_else(|| describe(&load))?;
                ensure(file.tier == tier, || {
                    format!("{label} {provider}: {:?}", file.tier)
                })?;
                let catalog = &file.data;
                ensure(catalog.provider == *provider, || catalog.provider.clone())?;
                for tier in ModelTier::ALL {
                    let models = catalog
                        .tier(tier)
                        .ok_or_else(|| format!("{provider}: tier {tier} is not assigned"))?;
                    for model in &models.models {
                        ensure(catalog.model(model).is_some(), || {
                            format!("{provider}: tier {tier} names `{model}`, not in its models")
                        })?;
                    }
                }
                for (fact, detail) in catalog.facts() {
                    log.line(format!(
                        "  {fact}: as of {}, {}",
                        detail.as_of, detail.source
                    ));
                }
            }
        }

        let expected = [
            ("openai", ModelTier::Fast, "gpt-6-luna"),
            ("openai", ModelTier::Balanced, "gpt-6.1-sol"),
            ("openai", ModelTier::Strongest, "gpt-6-astra"),
            ("anthropic", ModelTier::Fast, "haiku"),
            ("anthropic", ModelTier::Balanced, "sonnet"),
            ("anthropic", ModelTier::Strongest, "opus"),
            ("google", ModelTier::Fast, "gemini-4-hydrogen"),
            ("google", ModelTier::Balanced, "gemini-3.5-flash"),
            ("google", ModelTier::Strongest, "gemini-2.5-pro"),
        ];
        for (provider, tier, model) in expected {
            let load = load_provider_catalog(&embedded, provider).ok_or("catalog name")?;
            let first = first_tier_model(&load, tier);
            ensure(first.as_deref() == Some(model), || {
                format!("{provider} {tier}: {first:?}")
            })?;
        }
        let google = load_provider_catalog(&embedded, "google").ok_or("catalog name")?;
        let fast = google
            .data()
            .and_then(|catalog| catalog.tier(ModelTier::Fast))
            .map(|tier| tier.models.clone());
        ensure(
            fast == Some(vec![
                "gemini-4-hydrogen".to_string(),
                "gemini-3.1-flash-lite".to_string(),
            ]),
            || format!("google fast: {fast:?}"),
        )?;
        // agy 1.5.18 selects Gemini 4 Hydrogen by a per-thinking-level id
        // (`gemini-4-hydrogen-low` for its fast model); the catalog knows
        // that name as the same model.
        let hydrogen = google
            .data()
            .and_then(|catalog| catalog.model("gemini-4-hydrogen-low"))
            .map(|model| model.id.clone());
        ensure(hydrogen.as_deref() == Some("gemini-4-hydrogen"), || {
            format!("gemini-4-hydrogen-low names {hydrogen:?}")
        })?;
        Ok(())
    });
}

/// The freshness check (`specs/ah-lib/ah-lib-overview.md` § 5, "Each catalog
/// states its refresh interval"): a catalog holding a fact older than its
/// `refresh-interval-days` on the given day is reported with each stale
/// fact; a fresh one is not; and the stale catalog stays the one the loader
/// returns. The day is passed in, so the result does not depend on the
/// clock.
#[test]
fn sac_m14_world_data_freshness_reports_stale_catalog() {
    TestLog::new("sac_m14_world_data_freshness_reports_stale_catalog").run(|log| {
        let date = |text: &str| FactDate::parse(text).ok_or_else(|| format!("{text} is a date"));
        let chain = Chain::new();
        let ah_lib = chain.ah_lib();

        // The shipped catalogs are dated 2026-12-08 and 2026-12-09 with a
        // 30-day interval: 30 days on is not older than the interval.
        let fresh = check_provider_catalog_freshness(&ah_lib, date("2027-01-07")?);
        log.line(format!("2027-01-07: {fresh:#?}"));
        ensure(fresh.is_empty(), || {
            format!("nothing is stale yet: {fresh:?}")
        })?;

        // A day later the facts of 2026-12-08 are 31 days old; those of
        // 2026-12-09 are not.
        let stale = check_provider_catalog_freshness(&ah_lib, date("2027-01-08")?);
        let lines: Vec<String> = stale.iter().map(ToString::to_string).collect();
        log.line(format!("2027-01-08: {lines:#?}"));
        let assets: Vec<&str> = stale.iter().map(|catalog| catalog.asset.as_str()).collect();
        ensure(
            assets
                == [
                    "world-data/providers/anthropic.toml",
                    "world-data/providers/google.toml",
                    "world-data/providers/openai.toml",
                ],
            || format!("every shipped catalog has a 2026-12-08 fact: {assets:?}"),
        )?;
        let openai = &stale[2];
        let labels: Vec<&str> = openai.stale.iter().map(|fact| fact.label.as_str()).collect();
        ensure(
            openai.copy.starts_with("base copy, ")
                && openai.stale.iter().all(|fact| fact.age_days == 31)
                && labels.contains(&"model gpt-6-luna")
                && labels.contains(&"tier strongest")
                && !labels.contains(&"model gpt-5.6-luna")
                && !labels.contains(&"tier fast")
                && !labels.contains(&"tier balanced"),
            || format!("openai's stale facts are those of 2026-12-08: {openai:?}"),
        )?;

        // An overlay catalog whose facts were last checked on 2026-10-01 is
        // stale on 2026-12-10; the base's and the embedded catalogs are not.
        write_catalog(
            &chain.overlay,
            "anthropic",
            &shipped_catalog("anthropic").replace("as-of = 2026-12-08", "as-of = 2026-10-01"),
        );
        let stale = check_provider_catalog_freshness(&ah_lib, date("2026-12-10")?);
        let lines: Vec<String> = stale.iter().map(ToString::to_string).collect();
        log.line(format!("2026-12-10 with a stale overlay: {lines:#?}"));
        let load = load_provider_catalog(&ah_lib, "anthropic").ok_or("a catalog name")?;
        log.line(describe(&load));
        let location = load.loaded.as_ref().map(|file| file.location.clone()).unwrap_or_default();
        let prefix = format!(
            "ah-lib://world-data/providers/anthropic.toml (overlay copy, {location}): 11 facts \
             older than its refresh interval of 30 days on 2026-12-10: model claude-haiku-5-5 as \
             of 2026-10-01 (70 days), "
        );
        ensure(
            lines.len() == 1
                && lines[0].starts_with(&prefix)
                && lines[0]
                    .ends_with("tier strongest as of 2026-10-01 (70 days); the data stays in use"),
            || format!("one line for the stale overlay, starting {prefix:?}: {lines:?}"),
        )?;

        // Reported, not refused: the loader still returns the stale copy.
        let in_effect = load.loaded.as_ref().ok_or("the stale copy is loaded")?;
        ensure(
            in_effect.tier == AssetTier::Overlay
                && load.refusals.is_empty()
                && first_tier_model(&load, ModelTier::Fast).as_deref() == Some("haiku")
                && in_effect
                    .data
                    .tier(ModelTier::Fast)
                    .map(|tier| tier.fact.as_of.to_string())
                    .as_deref()
                    == Some("2026-10-01"),
            || format!("the stale overlay stays in use: {}", describe(&load)),
        )?;
        Ok(())
    });
}
