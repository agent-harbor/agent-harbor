// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
// cspell:words luna astra terra hydrogen replacen codestral

//! SAC-M14 Verification tests: the model-tier resolver reads ah-lib's world
//! data, limited to the models the agent version's built-in catalog offers
//! (`specs/Shared-Agent-Configuration/Session-Settings.md` § Model and
//! reasoning effort; `milestones/2026-12-04-Shared-Agent-Configuration.milestones.org`
//! SAC-M14).
//!
//! No mocks: the world data is read through the real ah-lib overlay chain
//! (`ah_lib_loader::AhLib`) from real base and overlay directories in a fresh
//! temporary directory, seeded from the repository's `ah-lib/world-data/`;
//! the agents' built-in catalogs are the capability model's records, checked
//! where possible against the installed agent package itself (its binary is
//! read as a file; no agent is run); the configuration goes through the real
//! resolver and the plans through the real translator. The upkeep test's
//! synthetic releases are catalog records built in the test, because the
//! check is defined for a release the records do not cover yet (the upkeep
//! workflow meets it before a record exists); they go through the same check
//! the recorded catalogs do, and a sibling test sweeps the recorded ones.
//!
//! Each test writes its full output to its own log under
//! `target/test-logs/ah-agents-sac-m14/` and prints only that path on
//! failure.

use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use ah_agents::agent_config::delivery::{AgentHome, DeliveryContext};
use ah_agents::agent_config::model_tiers::{
    ModelTiers, TierOrigin, TierUse, recorded_tier_coverage, tier_coverage,
};
use ah_agents::agent_config::report::{ReportLine, ReportResult};
use ah_agents::agent_config::{
    AgentConfigInputs, AgentConfigPlan, LaunchFacts, TargetAgent, plan_for_launch,
};
use ah_config_types::agent_config::{
    AgentConfigResolution, ConsentQuery, NoConsent, resolve_agent_config,
};
use ah_config_types::policy_floor::{ConfigScopeTier, ScopeRef, SessionPolicy};
use ah_config_types::sandbox_profiles::ConfigLayerView;
use ah_domain_types::AgentSoftware;
use ah_lib_loader::{AhLib, AssetTier};
use ah_scenario_format::agent_question::capabilities::VersionScope;
use ah_scenario_format::agent_question::config_facet::Basis;
use ah_scenario_format::agent_question::config_facet::model_catalog::{
    CatalogModel, CatalogOffer, ModelCatalog, ModelProvider, model_catalog,
};
use ah_world_data::{ModelTier, PROVIDERS_DIR, load_provider_catalog};

// ---------------------------------------------------------------------------
// Logging
// ---------------------------------------------------------------------------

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
            .join("../../target/test-logs/ah-agents-sac-m14")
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

/// Set to `1` to make a check against an installed agent package fail when
/// the package is absent instead of being reported skipped (the convention
/// of the real-agent tests, e.g. `crates/ah-cli/tests/agent_config_sac_m11.rs`).
const REQUIRE_REAL_AGENTS_ENV: &str = "AH_TEST_REQUIRE_REAL_AGENTS";

/// The check `check` of `test` could not read the installed package it
/// compares against (`reason`): an error under [`REQUIRE_REAL_AGENTS_ENV`],
/// else a skip recorded with `ci_skip_tracker` (so the run's skip report
/// names it) and printed, never a silent pass. The test's other checks still
/// run, against the recorded catalog.
#[allow(clippy::disallowed_methods)] // the skip is printed to the test output (repo convention)
fn installed_package_absent(
    log: &mut TestLog,
    test: &str,
    check: &str,
    reason: &str,
) -> Result<(), String> {
    log.line(format!(
        "NOT CHECKED against an installed package: {check}: {reason}"
    ));
    if std::env::var(REQUIRE_REAL_AGENTS_ENV).as_deref() == Ok("1") {
        return Err(format!(
            "{REQUIRE_REAL_AGENTS_ENV}=1 and {check} cannot run: {reason}"
        ));
    }
    ci_skip_tracker::record_skipped_test(&format!("{test}[{check}]"), reason);
    eprintln!("{test}: {check} skipped: {reason}");
    Ok(())
}

// ---------------------------------------------------------------------------
// World data in real overlay directories
// ---------------------------------------------------------------------------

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

/// `text` (a provider catalog) with the `models` of `[tiers.<tier>]`
/// replaced by `models`.
fn with_tier_models(text: &str, tier: &str, models: &[&str]) -> String {
    let header = format!("[tiers.{tier}]\n");
    let at = text.find(&header).expect("the tier is in the catalog") + header.len();
    let end = at + text[at..].find('\n').expect("the models line ends");
    let quoted: Vec<String> = models.iter().map(|model| format!("\"{model}\"")).collect();
    format!(
        "{}models = [{}]{}",
        &text[..at],
        quoted.join(", "),
        &text[end..]
    )
}

/// A temporary base and overlay ah-lib, the base holding the three shipped
/// provider catalogs. A base is given explicitly so the packaged-ah-lib
/// discovery of `AhLib::new_quiet` never applies.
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
        for provider in ["anthropic", "google", "openai"] {
            write_catalog(&base, provider, &shipped_catalog(provider));
        }
        Self {
            _dir: dir,
            base,
            overlay,
        }
    }

    fn ah_lib(&self) -> AhLib {
        AhLib::new_quiet(Some(self.base.clone()), Some(self.overlay.clone()))
    }

    fn launch(&self) -> LaunchFacts {
        LaunchFacts {
            world_data: Some(self.ah_lib()),
            ..LaunchFacts::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Configuration, plans and resolution
// ---------------------------------------------------------------------------

/// Resolve `[agent-config]` from one user-layer document.
fn resolve_user(toml_text: &str) -> AgentConfigResolution {
    let document: serde_json::Value =
        serde_json::to_value(toml::from_str::<toml::Value>(toml_text).expect("valid TOML"))
            .expect("TOML as JSON");
    let layer = ConfigLayerView {
        scope: ScopeRef::new("user", ConfigScopeTier::Configured),
        origin: None,
        document,
    };
    let resolution = resolve_agent_config(
        std::slice::from_ref(&layer),
        SessionPolicy::UNRESTRICTED,
        &NoConsent,
    );
    assert!(resolution.faults.is_empty(), "{:?}", resolution.faults);
    resolution
}

/// Plan a launch of `agent` at `version` into a temporary managed home and
/// git workspace.
fn plan(
    resolution: &AgentConfigResolution,
    agent: AgentSoftware,
    version: &str,
    launch: &LaunchFacts,
) -> (tempfile::TempDir, AgentConfigPlan) {
    let root = tempfile::tempdir().expect("tempdir");
    let workspace = root.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::create_dir_all(root.path().join("home")).expect("home");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&workspace)
        .status()
        .expect("run git init");
    assert!(status.success(), "git init");
    let context = DeliveryContext {
        session_dir: root.path().join("session"),
        home: AgentHome::Managed(root.path().join("home")),
        workspace,
        first_turn: true,
    };
    let consent: HashSet<ConsentQuery> = HashSet::new();
    let inputs = AgentConfigInputs {
        resolution,
        extensions: Vec::new(),
        consent: &consent,
        hook_runtime: Default::default(),
    };
    let target = TargetAgent::new(agent, Some(version.to_string()));
    let planned = plan_for_launch(&inputs, &target, &context, launch);
    (root, planned)
}

/// The tier's model for `agent` at `version`, through the resolver of the
/// launch, or why it has none.
fn resolve(
    resolution: &AgentConfigResolution,
    agent: AgentSoftware,
    version: Option<&str>,
    launch: &LaunchFacts,
    tier: ModelTier,
) -> Result<TierUse, String> {
    let target = TargetAgent::new(agent, version.map(str::to_string));
    ModelTiers::new(resolution, &target, launch).resolve_tier(tier)
}

fn describe(outcome: &Result<TierUse, String>) -> String {
    match outcome {
        Ok(used) => format!("`{}` ({:?})", used.model, used.origin),
        Err(reason) => format!("unresolved: {reason}"),
    }
}

/// The report line of `kind` and `name`.
fn report_line<'a>(plan: &'a AgentConfigPlan, kind: &str, name: &str) -> Option<&'a ReportLine> {
    plan.report.lines.iter().find(|line| line.kind == kind && line.name == name)
}

/// The text of the planned file whose stem is `stem`.
fn planned_file(plan: &AgentConfigPlan, stem: &str) -> Option<String> {
    plan.delivery
        .files
        .iter()
        .find(|file| file.path.file_stem().is_some_and(|name| name == stem))
        .map(|file| String::from_utf8_lossy(&file.contents).into_owned())
}

// ---------------------------------------------------------------------------
// The installed agent packages, read as files
// ---------------------------------------------------------------------------

/// The home directory of the user running the tests: `HOME`, and the
/// password database's entry for `USER` (a test runner may point `HOME` at a
/// private directory).
fn user_homes() -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = std::env::var_os("HOME").map(PathBuf::from).into_iter().collect();
    let user = std::env::var("USER").or_else(|_| std::env::var("LOGNAME"));
    if let (Ok(user), Ok(passwd)) = (user, std::fs::read_to_string("/etc/passwd")) {
        homes.extend(passwd.lines().filter_map(|entry| {
            let fields: Vec<&str> = entry.split(':').collect();
            (fields.len() > 5 && fields[0] == user).then(|| PathBuf::from(fields[5]))
        }));
    }
    homes
}

/// Every installed copy of `program`, canonical and without repeats: on
/// `PATH`, in the user's Nix profile and in the per-user system profile. The
/// copies are only read, never run.
fn installed(program: &str) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for home in user_homes() {
        dirs.push(home.join(".nix-profile/bin"));
    }
    if let Ok(user) = std::env::var("USER") {
        dirs.push(PathBuf::from("/etc/profiles/per-user").join(user).join("bin"));
    }
    let mut found: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let candidate = dir.join(program);
        if let Ok(canonical) = std::fs::canonicalize(&candidate) {
            if canonical.is_file() && !found.contains(&canonical) {
                found.push(canonical);
            }
        }
    }
    found
}

/// The version in the name of the Nix store package holding `path`
/// (`/nix/store/<hash>-<package>-<version>[-<build>]/…`), if any.
fn store_version(path: &Path, package: &str) -> Option<String> {
    let text = path.to_string_lossy();
    let marker = format!("-{package}-");
    let start = text.find(&marker)? + marker.len();
    let rest = &text[start..];
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(rest.len());
    let version = rest[..end].trim_end_matches('.');
    (!version.is_empty()).then(|| version.to_string())
}

/// The file a launcher really is: a Nix `makeWrapper` binary execs the
/// `.<name>-wrapped` beside it.
fn unwrapped(binary: &Path) -> PathBuf {
    let wrapped = binary
        .file_name()
        .map(|name| binary.with_file_name(format!(".{}-wrapped", name.to_string_lossy())));
    wrapped.filter(|path| path.is_file()).unwrap_or_else(|| binary.to_path_buf())
}

/// Scan `path` in chunks (an agent binary is hundreds of megabytes) and
/// return every match of `pattern`'s first group, as text.
fn scan_binary(path: &Path, pattern: &regex::bytes::Regex) -> std::io::Result<BTreeSet<String>> {
    const CHUNK: usize = 8 << 20;
    const OVERLAP: usize = 4096;
    let mut file = std::fs::File::open(path)?;
    let mut found = BTreeSet::new();
    let mut window: Vec<u8> = Vec::with_capacity(CHUNK + OVERLAP);
    let mut buffer = vec![0u8; CHUNK];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        window.extend_from_slice(&buffer[..read]);
        for captures in pattern.captures_iter(&window) {
            if let Some(group) = captures.get(1) {
                found.insert(String::from_utf8_lossy(group.as_bytes()).into_owned());
            }
        }
        let keep = window.len().saturating_sub(OVERLAP);
        window.drain(..keep);
    }
    Ok(found)
}

/// Every installed Codex: its version (`libexec/codex/codex-package.json`,
/// else the store package's name) and the model slugs of the catalog
/// compiled into its binary.
fn installed_codexes(log: &mut TestLog) -> Vec<(String, BTreeSet<String>)> {
    let pattern = regex::bytes::Regex::new(r#""slug":\s*"([A-Za-z0-9._-]+)""#).expect("pattern");
    let mut found = Vec::new();
    for binary in installed("codex") {
        let from_manifest = binary
            .ancestors()
            .map(|dir| dir.join("libexec/codex/codex-package.json"))
            .find(|manifest| manifest.is_file())
            .and_then(|manifest| std::fs::read_to_string(manifest).ok())
            .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
            .and_then(|manifest| manifest["version"].as_str().map(str::to_string));
        let Some(version) = from_manifest.or_else(|| store_version(&binary, "codex")) else {
            log.line(format!(
                "{}: no version found; not compared",
                binary.display()
            ));
            continue;
        };
        let scanned = unwrapped(&binary);
        match scan_binary(&scanned, &pattern) {
            Ok(slugs) if !slugs.is_empty() => {
                log.line(format!(
                    "installed Codex {version}: {} ({} catalog slugs)",
                    scanned.display(),
                    slugs.len()
                ));
                found.push((version, slugs));
            }
            Ok(_) => log.line(format!("{}: no compiled catalog found", scanned.display())),
            Err(error) => log.line(format!("{}: unreadable: {error}", scanned.display())),
        }
    }
    found
}

/// The recorded catalog's model ids.
fn listed_ids(catalog: &ModelCatalog) -> BTreeSet<String> {
    catalog.listed().iter().map(|model| model.id.to_string()).collect()
}

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

/// Codex's tiers resolve to `gpt-6-luna`, `gpt-6.1-sol` and `gpt-6-astra` for
/// Codex 0.167.1, whose catalog offers them, limited to that catalog: the
/// installed 0.167.1's compiled `models.json` when it is installed, else the
/// recorded catalog, with the installed-package check recorded as skipped
/// (an error under `AH_TEST_REQUIRE_REAL_AGENTS=1`). Every installed Codex found (on
/// `PATH`, in the user's Nix profile) is read as a file: the recorded catalog
/// of its version must equal the slugs its binary compiles, and each tier
/// must resolve to one of them or be `partial`. An older Codex (0.150.0, before the gpt-6
/// models) resolves differently: `fast` and `balanced` to the next model of
/// the world data's preference list it offers, and `strongest`, whose list it
/// offers none of, is `partial` with the reason; 0.158.0 takes `gpt-6-sol`
/// for `balanced`.
///
/// Negative control (run by hand on 2026-12-09): with the catalog filter in
/// `ModelTiers::world_data_tier` replaced by "the first name the world data
/// gives" (`names.into_iter().next()`), this test fails: `fast` resolves to
/// `gpt-6-luna` for the installed Codex 0.154.0, which cannot select it (and,
/// without that package, for the recorded 0.150.0).
#[test]
fn sac_m14_codex_tiers() {
    TestLog::new("sac_m14_codex_tiers").run(|log| {
        let chain = Chain::new();
        let launch = chain.launch();
        let none = resolve_user("");

        // Every installed Codex: the recorded catalog of its version is the
        // catalog its binary compiles, and each tier resolves to a model that
        // binary offers, or is `partial` because it offers none.
        let installed = installed_codexes(log);
        for (version, slugs) in &installed {
            let recorded = model_catalog(AgentSoftware::Codex, Some(version.as_str()))
                .ok_or_else(|| format!("no catalog is recorded for the installed Codex {version}"))?;
            let recorded = listed_ids(recorded);
            ensure(recorded == *slugs, || {
                format!(
                    "the recorded catalog of Codex {version} differs from the installed \
                     binary's: recorded {recorded:?}, installed {slugs:?}"
                )
            })?;
            for tier in ModelTier::ALL {
                let outcome = resolve(&none, AgentSoftware::Codex, Some(version.as_str()), &launch, tier);
                log.line(format!("installed Codex {version} {tier}: {}", describe(&outcome)));
                match &outcome {
                    Ok(used) => ensure(slugs.contains(&used.model), || {
                        format!("{tier}: `{}` is not in the installed Codex {version}", used.model)
                    })?,
                    Err(reason) => ensure(reason.contains("offers none of"), || {
                        format!("installed Codex {version} {tier}: {reason}")
                    })?,
                }
            }
        }
        let version = "0.167.1".to_string();
        let offered = match installed.iter().find(|(installed, _)| *installed == version) {
            Some((_, slugs)) => slugs.clone(),
            None => {
                installed_package_absent(
                    log,
                    "sac_m14_codex_tiers",
                    "installed-codex-0.167.1",
                    &format!(
                        "no installed Codex {version} found on PATH or in the user's Nix profile \
                         (installed: {:?}); its tiers are checked against the recorded catalog only",
                        installed.iter().map(|(version, _)| version).collect::<Vec<_>>()
                    ),
                )?;
                listed_ids(
                    model_catalog(AgentSoftware::Codex, Some(version.as_str()))
                        .ok_or("no catalog is recorded for Codex 0.167.1")?,
                )
            }
        };
        log.line(format!("Codex {version} offers {offered:?}"));

        let expected = [
            (ModelTier::Fast, "gpt-6-luna"),
            (ModelTier::Balanced, "gpt-6.1-sol"),
            (ModelTier::Strongest, "gpt-6-astra"),
        ];
        for (tier, model) in expected {
            let outcome = resolve(&none, AgentSoftware::Codex, Some(version.as_str()), &launch, tier);
            log.line(format!("Codex {version} {tier}: {}", describe(&outcome)));
            let used = outcome.map_err(|reason| format!("{tier}: {reason}"))?;
            ensure(used.model == model, || format!("{tier}: `{}`", used.model))?;
            ensure(offered.contains(&used.model), || {
                format!("{tier}: `{}` is not in Codex {version}'s catalog", used.model)
            })?;
            let TierOrigin::WorldData(world) = &used.origin else {
                return Err(format!("{tier}: not from world data: {:?}", used.origin));
            };
            ensure(
                world.provider == "openai" && world.copy.starts_with("base copy"),
                || format!("{tier}: {world:?}"),
            )?;
        }

        // The version as Codex prints it resolves the same way.
        let printed = resolve(
            &none,
            AgentSoftware::Codex,
            Some("codex-cli 0.167.1"),
            &launch,
            ModelTier::Fast,
        );
        ensure(
            printed.as_ref().is_ok_and(|used| used.model == "gpt-6-luna"),
            || describe(&printed),
        )?;

        // An older release whose catalog has no gpt-6 model.
        let older = model_catalog(AgentSoftware::Codex, Some("0.150.0"))
            .ok_or("no catalog is recorded for Codex 0.150.0")?;
        ensure(!older.offers("gpt-6-luna") && older.offers("gpt-5.6-luna"), || {
            format!("0.150.0 offers {:?}", listed_ids(older))
        })?;
        for (version, tier, expected) in [
            ("0.150.0", ModelTier::Fast, Ok("gpt-5.6-luna")),
            ("0.150.0", ModelTier::Balanced, Ok("gpt-5.6-sol")),
            ("0.150.0", ModelTier::Strongest, Err("offers none of the world data's `strongest` models for `openai` (gpt-6-astra")),
            ("0.158.0", ModelTier::Balanced, Ok("gpt-6-sol")),
            ("0.158.0", ModelTier::Fast, Ok("gpt-6-luna")),
        ] {
            let outcome = resolve(&none, AgentSoftware::Codex, Some(version), &launch, tier);
            log.line(format!("Codex {version} {tier}: {}", describe(&outcome)));
            match (&outcome, expected) {
                (Ok(used), Ok(model)) => {
                    ensure(used.model == model, || format!("{version} {tier}: `{}`", used.model))?;
                    let catalog = model_catalog(AgentSoftware::Codex, Some(version))
                        .ok_or("recorded")?;
                    ensure(catalog.offers(&used.model), || {
                        format!("{version} {tier}: `{}` is not offered", used.model)
                    })?;
                }
                (Err(reason), Err(expected)) => {
                    ensure(reason.contains(expected) && reason.contains("codex 0.150.0"), || {
                        format!("{version} {tier}: {reason}")
                    })?;
                }
                _ => return Err(format!("{version} {tier}: {}", describe(&outcome))),
            }
        }

        // A version the launch could not probe has no catalog: `partial`.
        let unknown = resolve(&none, AgentSoftware::Codex, None, &launch, ModelTier::Fast);
        log.line(format!("Codex (version unknown) fast: {}", describe(&unknown)));
        ensure(
            unknown.as_ref().is_err_and(|reason| {
                reason.contains("records no built-in model catalog for codex (version unknown)")
            }),
            || describe(&unknown),
        )?;
        Ok(())
    });
}

/// Antigravity CLI 1.5.18's `fast` tier resolves to exactly
/// `gemini-4-hydrogen-low`, the first of the world data's names for Gemini 4
/// Hydrogen that its catalog offers, and that id (with its display name) is
/// in agy's own catalog: the recorded one, and the installed agy 1.5.18
/// binary when it is installed (each recorded id and display name must be in
/// it; else that check is recorded as skipped, an error under
/// `AH_TEST_REQUIRE_REAL_AGENTS=1`). agy
/// 1.5.5, which has no Hydrogen, does not resolve to it.
#[test]
fn sac_m14_agy_fast_tier_is_hydrogen() {
    TestLog::new("sac_m14_agy_fast_tier_is_hydrogen").run(|log| {
        let chain = Chain::new();
        let launch = chain.launch();
        let none = resolve_user("");

        let outcome = resolve(
            &none,
            AgentSoftware::AntiGravity,
            Some("1.5.18"),
            &launch,
            ModelTier::Fast,
        );
        log.line(format!("agy 1.5.18 fast: {}", describe(&outcome)));
        let used = outcome.map_err(|reason| format!("agy 1.5.18 fast: {reason}"))?;
        ensure(used.model == "gemini-4-hydrogen-low", || {
            format!("`{}`", used.model)
        })?;
        let TierOrigin::WorldData(world) = &used.origin else {
            return Err(format!("not from world data: {:?}", used.origin));
        };
        ensure(
            world.provider == "google" && world.entry == "gemini-4-hydrogen",
            || format!("{world:?}"),
        )?;

        let catalog = model_catalog(AgentSoftware::AntiGravity, Some("1.5.18"))
            .ok_or("no catalog is recorded for agy 1.5.18")?;
        let hydrogen = catalog
            .model("gemini-4-hydrogen-low")
            .ok_or("gemini-4-hydrogen-low is not in agy 1.5.18's recorded catalog")?;
        ensure(
            hydrogen.aliases.contains(&"Gemini 4 Hydrogen (Low)"),
            || format!("{hydrogen:?}"),
        )?;

        // Every installed agy 1.5.5 or 1.5.18 (the releases the records were
        // read from), read as a file: every recorded id and display name of
        // its version is in its binary.
        let mut checked_hydrogen = false;
        for binary in installed("agy") {
            let Some(version) = store_version(&binary, "google-antigravity-cli") else {
                log.line(format!(
                    "{}: no version in its path; not compared",
                    binary.display()
                ));
                continue;
            };
            if version != "1.5.5" && version != "1.5.18" {
                log.line(format!(
                    "installed agy {version} ({}): no record read from it",
                    binary.display()
                ));
                continue;
            }
            let recorded = model_catalog(AgentSoftware::AntiGravity, Some(version.as_str()))
                .ok_or_else(|| format!("no catalog is recorded for agy {version}"))?;
            let needles: Vec<&str> = recorded
                .listed()
                .iter()
                .flat_map(|model| std::iter::once(model.id).chain(model.aliases.iter().copied()))
                .collect();
            let alternation: Vec<String> =
                needles.iter().map(|needle| regex::escape(needle)).collect();
            let pattern = regex::bytes::Regex::new(&format!("({})", alternation.join("|")))
                .map_err(|error| error.to_string())?;
            let scanned = unwrapped(&binary);
            let found = scan_binary(&scanned, &pattern)
                .map_err(|error| format!("{}: {error}", scanned.display()))?;
            log.line(format!(
                "installed agy {version}: {} ({} of {} recorded names found)",
                scanned.display(),
                found.len(),
                needles.len()
            ));
            let missing: Vec<&&str> =
                needles.iter().filter(|needle| !found.contains(**needle)).collect();
            ensure(missing.is_empty(), || {
                format!("recorded names absent from the installed agy {version}: {missing:?}")
            })?;
            checked_hydrogen |= version == "1.5.18" && found.contains("gemini-4-hydrogen-low");
        }
        if !checked_hydrogen {
            installed_package_absent(
                log,
                "sac_m14_agy_fast_tier_is_hydrogen",
                "installed-agy-1.5.18",
                "no installed agy 1.5.18 found on PATH or in the user's Nix profile; \
                 gemini-4-hydrogen-low is checked against the recorded catalog only",
            )?;
        }

        // agy 1.5.5 has no Gemini 4 Hydrogen: its `fast` is never it.
        let older = resolve(
            &none,
            AgentSoftware::AntiGravity,
            Some("1.5.5"),
            &launch,
            ModelTier::Fast,
        );
        log.line(format!("agy 1.5.5 fast: {}", describe(&older)));
        ensure(
            older.as_ref().is_err_and(|reason| {
                reason.contains("antigravity-cli 1.5.5") && reason.contains("gemini-4-hydrogen")
            }),
            || describe(&older),
        )?;
        Ok(())
    });
}

const OPENCODE_SCOUT: &str = r#"
[agent-config.subagents.scout]
description = "Finds things fast"
prompt = "You find things."
model = "fast"
"#;

/// OpenCode with an Anthropic model resolves `fast` through Anthropic's
/// world data, spelled `anthropic/<id>`, and its subagent file carries it;
/// the model may come from the launch or from `agents.opencode.model`. A
/// provider with no world-data catalog is `partial` with the reason.
#[test]
fn sac_m14_opencode_tier_follows_provider() {
    TestLog::new("sac_m14_opencode_tier_follows_provider").run(|log| {
        let chain = Chain::new();
        let resolution = resolve_user(OPENCODE_SCOUT);
        let launch = LaunchFacts {
            model: Some("anthropic/claude-sonnet-5-5".to_string()),
            ..chain.launch()
        };
        let (_dir, planned) = plan(&resolution, AgentSoftware::Opencode, "1.19.5", &launch);
        log.line(format!("anthropic: {:#?}", planned.report));
        let text = planned_file(&planned, "scout").ok_or("the scout file is planned")?;
        ensure(text.contains("model: anthropic/claude-haiku-5-5"), || {
            text.clone()
        })?;
        let world = report_line(&planned, "world-data", "model-tiers.fast.opencode")
            .ok_or("the world-data tier is reported")?;
        ensure(
            world.detail.contains(
                "`anthropic/claude-haiku-5-5` (the world data's `haiku`) for subagent scout",
            ) && world.detail.contains("anthropic's `fast` tier as of 2026-12-08"),
            || format!("{world:?}"),
        )?;

        // The provider from `agents.opencode.model` when the launch names
        // none.
        let configured = resolve_user(&format!(
            "{OPENCODE_SCOUT}\n[agent-config.agents.opencode]\nmodel = \"openai/gpt-6.1-sol\"\n"
        ));
        let outcome = resolve(
            &configured,
            AgentSoftware::Opencode,
            Some("1.19.5"),
            &chain.launch(),
            ModelTier::Fast,
        );
        log.line(format!(
            "agents.opencode.model openai: {}",
            describe(&outcome)
        ));
        ensure(
            outcome.as_ref().is_ok_and(|used| used.model == "openai/gpt-6-luna"),
            || describe(&outcome),
        )?;

        // A provider the world data has no catalog for.
        let unknown = LaunchFacts {
            model: Some("mistral/codestral-latest".to_string()),
            ..chain.launch()
        };
        let (_dir, planned) = plan(&resolution, AgentSoftware::Opencode, "1.19.5", &unknown);
        log.line(format!("mistral: {:#?}", planned.report));
        let scout = report_line(&planned, "subagent", "scout").ok_or("the scout line")?;
        ensure(
            scout.result == ReportResult::Partial
                && scout.detail.contains("the `fast` tier has no model for opencode")
                && scout.detail.contains("no model catalog for the provider `mistral`"),
            || format!("{scout:?}"),
        )?;
        let text = planned_file(&planned, "scout").ok_or("the scout file is planned")?;
        ensure(!text.contains("model:"), || text.clone())?;

        // A model with no provider prefix names no provider.
        let bare = resolve(
            &resolution,
            AgentSoftware::Opencode,
            Some("1.19.5"),
            &LaunchFacts {
                model: Some("claude-sonnet-5-5".to_string()),
                ..chain.launch()
            },
            ModelTier::Fast,
        );
        log.line(format!("bare model: {}", describe(&bare)));
        ensure(
            bare.as_ref().is_err_and(|reason| reason.contains("names no provider")),
            || describe(&bare),
        )?;
        Ok(())
    });
}

const OVERRIDE: &str = r#"
[agent-config.model-tiers.fast]
claude-code = "sonnet"
codex = "gpt-5.4-mini"

[agent-config.subagents.scout]
description = "Finds things fast"
prompt = "You find things."
model = "fast"

[agent-config.subagents.planner]
description = "Plans changes"
prompt = "You plan."
model = "balanced"
"#;

/// The operator's `model-tiers` value beats the world data, even for a model
/// the world data does not name or the agent's catalog does not list, and the
/// launch report names it as the override; a tier the operator leaves alone
/// still comes from the world data.
#[test]
fn sac_m14_operator_override_wins() {
    TestLog::new("sac_m14_operator_override_wins").run(|log| {
        let chain = Chain::new();
        let resolution = resolve_user(OVERRIDE);
        let (_dir, planned) = plan(
            &resolution,
            AgentSoftware::Claude,
            "2.1.322 (Claude Code)",
            &chain.launch(),
        );
        log.line(format!("claude: {:#?}", planned.report));
        let agents = planned
            .launch_args()
            .iter()
            .position(|arg| arg == "--agents")
            .and_then(|at| planned.launch_args().get(at + 1))
            .ok_or("an --agents argument")?;
        let agents: serde_json::Value =
            serde_json::from_str(agents).map_err(|error| error.to_string())?;
        ensure(agents["scout"]["model"] == "sonnet", || agents.to_string())?;
        ensure(agents["planner"]["model"] == "sonnet", || {
            agents.to_string()
        })?;

        // Set under the alias `claude-code`; reported under the canonical
        // configuration name (`Agent-Specific.md` § Agent names).
        let configured = report_line(&planned, "setting", "model-tiers.fast.claude")
            .ok_or("the configured value is reported")?;
        ensure(
            configured.result == ReportResult::Delivered
                && configured
                    .detail
                    .contains("`sonnet` for subagent scout; overrides the world data")
                && configured.layer.starts_with("user layer"),
            || format!("{configured:?}"),
        )?;
        ensure(
            report_line(&planned, "world-data", "model-tiers.fast.claude").is_none(),
            || "the overridden world-data tier is reported as used".to_string(),
        )?;
        let balanced = report_line(&planned, "world-data", "model-tiers.balanced.claude")
            .ok_or("the world-data tier the operator left alone is reported")?;
        ensure(
            balanced.detail.contains("`sonnet` for subagent planner"),
            || format!("{balanced:?}"),
        )?;
        // The value for another agent is reported as such.
        let codex = report_line(&planned, "setting", "model-tiers.fast.codex")
            .ok_or("the other agent's value is reported")?;
        ensure(
            codex.result == ReportResult::Ignored && codex.detail == "for codex only",
            || format!("{codex:?}"),
        )?;

        // For Codex the override is used as written, although the world data
        // names gpt-6-luna and gpt-5.4-mini is not in 0.167.1's catalog.
        let outcome = resolve(
            &resolution,
            AgentSoftware::Codex,
            Some("0.167.1"),
            &chain.launch(),
            ModelTier::Fast,
        );
        log.line(format!("codex 0.167.1 fast: {}", describe(&outcome)));
        let used = outcome.map_err(|reason| format!("codex fast: {reason}"))?;
        ensure(used.model == "gpt-5.4-mini", || format!("`{}`", used.model))?;
        ensure(
            matches!(&used.origin, TierOrigin::Configured { agent, .. } if agent == "codex"),
            || format!("{:?}", used.origin),
        )?;
        Ok(())
    });
}

/// Replacing the provider catalog in an ah-lib overlay changes the loaded and
/// the resolved fast model with no rebuild: one process, one `AhLib`,
/// successive reads. A copy refused for its schema version leaves the copy
/// below it in effect, and the refusal reaches the launch report.
///
/// Moved here from `crates/ah-world-data/tests/sac_m14_world_data.rs` and
/// extended to the resolver, as SAC-M14's fourth deliverable asked.
#[test]
fn sac_m14_world_data_update_without_release() {
    TestLog::new("sac_m14_world_data_update_without_release").run(|log| {
        let chain = Chain::new();
        let ah_lib = chain.ah_lib();
        let launch = LaunchFacts {
            world_data: Some(ah_lib.clone()),
            ..LaunchFacts::default()
        };
        let none = resolve_user("");
        let fast = |log: &mut TestLog, label: &str| {
            let loaded = load_provider_catalog(&ah_lib, "openai").expect("a catalog name");
            let first = loaded
                .data()
                .and_then(|catalog| catalog.tier(ModelTier::Fast))
                .and_then(|tier| tier.models.first().cloned());
            let resolved = resolve(&none, AgentSoftware::Codex, Some("0.167.1"), &launch, ModelTier::Fast);
            log.line(format!(
                "{label}: loaded {:?} (refusals {:?}); resolved {}",
                first,
                loaded.report_lines(),
                describe(&resolved)
            ));
            (loaded.loaded.map(|file| file.tier), first, resolved, loaded.refusals.is_empty())
        };

        let (tier, first, resolved, clean) = fast(log, "before");
        ensure(clean && tier == Some(AssetTier::Base) && first.as_deref() == Some("gpt-6-luna"), || {
            format!("before: {tier:?} {first:?} (no refusal: {clean})")
        })?;
        ensure(resolved.as_ref().is_ok_and(|used| used.model == "gpt-6-luna"), || {
            describe(&resolved)
        })?;

        write_catalog(
            &chain.overlay,
            "openai",
            &with_tier_models(&shipped_catalog("openai"), "fast", &["gpt-6.1-terra"]),
        );
        let (tier, first, resolved, clean) = fast(log, "after the overlay");
        ensure(clean && tier == Some(AssetTier::Overlay) && first.as_deref() == Some("gpt-6.1-terra"), || {
            format!("after: {tier:?} {first:?} (no refusal: {clean})")
        })?;
        ensure(
            resolved.as_ref().is_ok_and(|used| {
                used.model == "gpt-6.1-terra"
                    && matches!(&used.origin, TierOrigin::WorldData(world) if world.copy.starts_with("overlay copy"))
            }),
            || describe(&resolved),
        )?;

        write_catalog(
            &chain.overlay,
            "openai",
            &with_tier_models(&shipped_catalog("openai"), "fast", &["gpt-6-sol"]),
        );
        let (tier, first, resolved, clean) = fast(log, "after replacing the overlay");
        ensure(clean && tier == Some(AssetTier::Overlay) && first.as_deref() == Some("gpt-6-sol"), || {
            format!("replaced: {tier:?} {first:?} (no refusal: {clean})")
        })?;
        ensure(resolved.as_ref().is_ok_and(|used| used.model == "gpt-6-sol"), || {
            describe(&resolved)
        })?;

        // An overlay of a schema version this build does not read: refused,
        // the base copy resolves, and a launch that uses the tier reports
        // the refusal.
        let unread = with_tier_models(&shipped_catalog("anthropic"), "fast", &["opus"])
            .replacen("schema-version = 1", "schema-version = 99", 1);
        write_catalog(&chain.overlay, "anthropic", &unread);
        let scout = resolve_user(OPENCODE_SCOUT);
        let (_dir, planned) = plan(&scout, AgentSoftware::Claude, "2.1.322 (Claude Code)", &launch);
        log.line(format!("refused overlay: {:#?}", planned.report));
        let used = report_line(&planned, "world-data", "model-tiers.fast.claude")
            .ok_or("the world-data tier is reported")?;
        ensure(
            used.detail.contains("`haiku` for subagent scout") && used.layer.contains("base copy"),
            || format!("{used:?}"),
        )?;
        let refusal = report_line(&planned, "world-data", "world-data/providers/anthropic.toml")
            .ok_or("the refusal is reported")?;
        ensure(
            refusal.result == ReportResult::Ignored
                && refusal.detail.contains("schema `provider-models` version 99")
                && refusal.detail.contains("the base copy"),
            || format!("{refusal:?}"),
        )?;
        Ok(())
    });
}

// ---------------------------------------------------------------------------
// The upkeep's tier-coverage check
// ---------------------------------------------------------------------------

/// A synthetic Codex release's catalog with a workhorse and a fast model of
/// the world data's tiers but no `strongest` one (the Codex catalogs before
/// 0.153.1 lack `gpt-6-astra` the same way).
const SYNTHETIC_WITHOUT_STRONGEST: &[CatalogModel] = &[
    CatalogModel {
        id: "gpt-6.1-sol",
        aliases: &[],
        effort_levels: None,
    },
    CatalogModel {
        id: "gpt-6-luna",
        aliases: &[],
        effort_levels: None,
    },
];

/// The same release with `gpt-6-astra` added: every tier is offered.
const SYNTHETIC_WITH_STRONGEST: &[CatalogModel] = &[
    CatalogModel {
        id: "gpt-6.1-sol",
        aliases: &[],
        effort_levels: None,
    },
    CatalogModel {
        id: "gpt-6-luna",
        aliases: &[],
        effort_levels: None,
    },
    CatalogModel {
        id: "gpt-6-astra",
        aliases: &[],
        effort_levels: None,
    },
];

/// A synthetic Antigravity CLI release offering Gemini 4 Hydrogen only under
/// one of the world data's aliases (`gemini-4-hydrogen-medium`), so `fast`
/// is matched by alias, as the resolver matches it.
const SYNTHETIC_AGY: &[CatalogModel] = &[CatalogModel {
    id: "gemini-4-hydrogen-medium",
    aliases: &["Gemini 4 Hydrogen (Medium)"],
    effort_levels: None,
}];

/// A synthetic catalog record of `agent` from `version`.
fn synthetic_catalog(
    agent: AgentSoftware,
    version: &'static str,
    provider: ModelProvider,
    offer: CatalogOffer,
) -> ModelCatalog {
    ModelCatalog {
        agent,
        versions: VersionScope::From(version),
        provider,
        offer,
        basis: Basis::Documented {
            source: "a synthetic release of the SAC-M14 upkeep test",
            date: "2026-12-10",
        },
    }
}

/// The milestone's verification test: a synthetic agent version whose
/// built-in catalog lacks the world data's tier model is reported by the
/// upkeep check, with the facet-diff line of
/// `specs/Agent-Capability-Model.md` § Configuration Facet ("The upkeep
/// check"); the same release with the model added, an alias match, and an
/// OpenCode following its provider produce no line.
#[test]
fn sac_m14_upkeep_flags_missing_tier_model() {
    TestLog::new("sac_m14_upkeep_flags_missing_tier_model").run(|log| {
        let chain = Chain::new();
        let world = chain.ah_lib();
        let lines = |catalog: &ModelCatalog, version: &str, model: Option<&str>| -> Vec<String> {
            tier_coverage(catalog, version, model, &world)
                .iter()
                .map(ToString::to_string)
                .collect()
        };

        let lacking = synthetic_catalog(
            AgentSoftware::Codex,
            "0.999.0",
            ModelProvider::Fixed("openai"),
            CatalogOffer::Listed(SYNTHETIC_WITHOUT_STRONGEST),
        );
        let reported = lines(&lacking, "0.999.0", None);
        log.line(format!("without gpt-6-astra: {reported:#?}"));
        ensure(
            reported
                == [
                    "codex 0.999.0: model tier strongest, world data: gpt-6-astra, not in the \
                     release's catalog",
                ],
            || format!("the missing strongest model is one line: {reported:?}"),
        )?;

        // Negative control: the same release offering gpt-6-astra.
        let offering = synthetic_catalog(
            AgentSoftware::Codex,
            "0.999.1",
            ModelProvider::Fixed("openai"),
            CatalogOffer::Listed(SYNTHETIC_WITH_STRONGEST),
        );
        let reported = lines(&offering, "0.999.1", None);
        log.line(format!("with gpt-6-astra: {reported:#?}"));
        ensure(reported.is_empty(), || {
            format!("every tier is offered: {reported:?}")
        })?;

        // A world-data alias counts, as in the resolver: `fast` is offered
        // under gemini-4-hydrogen-medium; `balanced` and `strongest` name
        // models the release lacks, each listing the world data's models.
        let agy = synthetic_catalog(
            AgentSoftware::AntiGravity,
            "9.0.0",
            ModelProvider::Fixed("google"),
            CatalogOffer::Listed(SYNTHETIC_AGY),
        );
        let reported = lines(&agy, "9.0.0", None);
        log.line(format!("agy by alias: {reported:#?}"));
        ensure(
            reported
                == [
                    "antigravity-cli 9.0.0: model tier balanced, world data: gemini-3.5-flash, \
                     not in the release's catalog",
                    "antigravity-cli 9.0.0: model tier strongest, world data: gemini-2.5-pro, \
                     not in the release's catalog",
                ],
            || format!("fast is offered by alias, the others are not: {reported:?}"),
        )?;

        // The tier's preference list is named whole when none is offered.
        let overlay = with_tier_models(
            &shipped_catalog("openai"),
            "strongest",
            &["gpt-6-astra", "gpt-6.1-terra"],
        );
        write_catalog(&chain.overlay, "openai", &overlay);
        let reported = lines(&lacking, "0.999.0", None);
        log.line(format!(
            "two strongest models in the overlay: {reported:#?}"
        ));
        ensure(
            reported
                == [
                    "codex 0.999.0: model tier strongest, world data: gpt-6-astra, gpt-6.1-terra, \
                     not in the release's catalog",
                ],
            || format!("the overlay's tier models are named: {reported:?}"),
        )?;

        // OpenCode follows its provider: it offers every model of it, so it
        // lacks nothing; with no provider it is not checked, and says so.
        let opencode =
            model_catalog(AgentSoftware::Opencode, Some("1.19.5")).ok_or("OpenCode's record")?;
        let reported = lines(opencode, "1.19.5", Some("anthropic/claude-sonnet-5-5"));
        log.line(format!("opencode with anthropic: {reported:#?}"));
        ensure(reported.is_empty(), || {
            format!("OpenCode offers its provider's models: {reported:?}")
        })?;
        let reported = lines(opencode, "1.19.5", None);
        log.line(format!("opencode with no provider: {reported:#?}"));
        ensure(
            reported.len() == 1
                && reported[0].starts_with("opencode 1.19.5: model tiers not checked: ")
                && reported[0].contains("names no model"),
            || format!("an OpenCode with no provider is unchecked: {reported:?}"),
        )?;
        Ok(())
    });
}

/// The upkeep workflow's sweep: every recorded built-in catalog against the
/// world data embedded in this build. The expected lines are the current
/// findings (each one names a release that falls back to the session's model
/// for a tier); a change to the records or to the world data that adds,
/// removes or rewords one fails here and names it, which is the upkeep
/// signal of ACM-AREQ1.
#[test]
fn sac_m14_upkeep_tier_coverage_of_recorded_catalogs() {
    TestLog::new("sac_m14_upkeep_tier_coverage_of_recorded_catalogs").run(|log| {
        let reported: Vec<String> =
            recorded_tier_coverage(&AhLib::embedded()).iter().map(ToString::to_string).collect();
        log.line(format!("{reported:#?}"));
        let expected = [
            "codex 0.144.0: model tier strongest, world data: gpt-6-astra, not in the release's catalog",
            "codex 0.150.0: model tier strongest, world data: gpt-6-astra, not in the release's catalog",
            "antigravity-cli 1.5.5: model tier fast, world data: gemini-4-hydrogen, gemini-3.1-flash-lite, not in the release's catalog",
            "antigravity-cli 1.5.5: model tier balanced, world data: gemini-3.5-flash, not in the release's catalog",
            "antigravity-cli 1.5.5: model tier strongest, world data: gemini-2.5-pro, not in the release's catalog",
            "antigravity-cli 1.5.18: model tier balanced, world data: gemini-3.5-flash, not in the release's catalog",
            "antigravity-cli 1.5.18: model tier strongest, world data: gemini-2.5-pro, not in the release's catalog",
        ];
        ensure(reported == expected, || {
            format!("the sweep's lines changed:\n  got      {reported:#?}\n  expected {expected:#?}")
        })?;
        Ok(())
    });
}
