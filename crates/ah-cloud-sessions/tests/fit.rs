// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Rust fit rule against the cloud-fit monitor's (`fit.mjs`), and the
//! gate's decisions on the gate fixture (`specs/Cloud-Environments.md` §
//! Fit; CENV-M9, CFM-M7).
//!
//! `tests/fixtures/fit/*-fit-mjs-verdicts.json` hold what
//! `js-libs/plugin-host/plugins/cloud-fit-monitor/fit.mjs` computes, through
//! `records.mjs`'s baseline mapping, for each baseline fixture and each of its
//! default tiers. Regenerate them by running that pair over the fixture (the
//! fixtures' README names the script) when the rule changes on either side.

use std::path::{Path, PathBuf};

use ah_cloud_sessions::fit::{self, Assessment, Baseline, Verdict};
use serde_json::Value;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fit")
}

fn panel_baseline() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../js-libs/plugin-host/tests/fixtures/cloud-fit-monitor/baseline-synthetic.json")
}

/// Every (repository, tier) verdict and need equals `fit.mjs`'s.
fn assert_parity(baseline: &Path, expected: &Path) {
    let b = Baseline::load(baseline).unwrap();
    let expected: Vec<Value> =
        serde_json::from_str(&std::fs::read_to_string(expected).unwrap()).unwrap();
    assert_eq!(
        expected.len(),
        b.repos.len() * fit::TIERS.len(),
        "the same repositories are kept and rejected as records.mjs does"
    );
    for e in &expected {
        let repo = b
            .repos
            .iter()
            .find(|r| r.repo == e["repo"] && r.scope == e["scope"])
            .unwrap_or_else(|| panic!("{e} is mapped"));
        let tier = fit::tier(e["tier"].as_str().unwrap()).unwrap();
        let got = fit::fit_for(repo, tier, fit::DEFAULT_HEADROOM_PCT);
        let ctx = format!("{} on {}", e["repo"], tier.id);
        assert_eq!(got.verdict.as_str(), e["verdict"], "{ctx}");
        assert_eq!(got.disk.need, e["diskNeed"].as_u64(), "{ctx}");
        assert_eq!(got.disk.lower_bound, e["diskLowerBound"].as_u64(), "{ctx}");
        assert_eq!(got.memory.need, e["memoryNeed"].as_u64(), "{ctx}");
    }
}

#[test]
fn fit_verdicts_equal_the_panel_on_the_panel_fixture() {
    assert_parity(&panel_baseline(), &fixtures().join("fit-mjs-verdicts.json"));
}

#[test]
fn fit_verdicts_equal_the_panel_on_the_gate_fixture() {
    assert_parity(
        &fixtures().join("gate-baseline.json"),
        &fixtures().join("gate-fit-mjs-verdicts.json"),
    );
}

fn gate_baseline() -> Baseline {
    Baseline::load(&fixtures().join("gate-baseline.json")).unwrap()
}

#[test]
fn fit_refuses_an_oversized_selection() {
    let b = gate_baseline();
    let codex_plus = fit::tier("codex-plus").unwrap();

    // 21 GiB steady disk on an 8 GiB disk: refused, naming disk and both figures.
    let huge = Assessment::new("huge-mono", codex_plus, Some(&b));
    assert_eq!(huge.verdict, Verdict::DoesNotFit);
    assert!(huge.refused());
    let msg = huge.refusal().unwrap();
    assert!(msg.contains("ws:huge-mono: disk needs 24.00 GiB"), "{msg}");
    assert!(msg.contains("the tier has 8.00 GiB"), "{msg}");
    assert!(msg.contains("Codex Plus"), "{msg}");
    assert!(
        !msg.contains("RAM needs"),
        "only the short resource is named: {msg}"
    );

    // The same selection fits a larger tier of the same service.
    let pro = Assessment::new("huge-mono", fit::tier("codex-pro").unwrap(), Some(&b));
    assert_eq!(pro.verdict, Verdict::Fits);
    assert!(!pro.refused() && pro.refusal().is_none() && pro.warning().is_none());

    // RAM: a 12 GiB test peak on 8 GiB is refused naming RAM.
    let hungry = Assessment::new("hungry-app", codex_plus, Some(&b));
    let msg = hungry.refusal().unwrap();
    assert!(
        msg.contains("RAM needs 12.00 GiB") && msg.contains("the tier has 8.00 GiB"),
        "{msg}"
    );

    // Inside the 10% headroom: refused, naming the limit.
    let tight = Assessment::new("tight-lib", codex_plus, Some(&b));
    assert_eq!(tight.verdict, Verdict::FitsWithTuning);
    let msg = tight.refusal().unwrap();
    assert!(
        msg.contains("disk needs 7.50 GiB") && msg.contains("over 7.20 GiB"),
        "{msg}"
    );

    // A fitting selection is allowed with no warning.
    let small = Assessment::new("small-svc", codex_plus, Some(&b));
    assert_eq!(small.verdict, Verdict::Fits);
    assert!(!small.refused() && small.warning().is_none());

    // An unmeasured selection is allowed with a warning.
    let unknown = Assessment::new("never-measured", codex_plus, Some(&b));
    assert_eq!(unknown.verdict, Verdict::Unmeasured);
    assert!(!unknown.refused());
    assert!(unknown.warning().unwrap().contains("unmeasured"));

    // A partly measured one too.
    let partial = Assessment::new("partial-bundle", codex_plus, Some(&b));
    assert_eq!(partial.verdict, Verdict::Incomplete);
    assert!(!partial.refused());
    assert!(partial.warning().unwrap().contains("not measured"));
}

#[test]
fn a_project_selector_takes_the_worst_of_its_repositories() {
    let mut b = gate_baseline();
    assert_eq!(b.matching("monoproj").len(), 1, "matched by project");
    // Put the fitting repository in the oversized one's project.
    b.repos
        .iter_mut()
        .find(|r| r.repo == "small-svc")
        .unwrap()
        .projects
        .push("monoproj".into());
    let a = Assessment::new("monoproj", fit::tier("codex-plus").unwrap(), Some(&b));
    assert_eq!(a.repos.len(), 2);
    assert_eq!(a.verdict, Verdict::DoesNotFit);
    // A repository name wins over a project of the same name.
    assert_eq!(b.matching("small-svc").len(), 1);
}

#[test]
fn the_newest_baseline_in_measurements_is_discovered() {
    let ws = tempfile::tempdir().unwrap();
    let m = ws.path().join("reprobuild-pm/Measurements");
    std::fs::create_dir_all(&m).unwrap();
    assert_eq!(fit::discover_baseline(ws.path()), None);
    for name in [
        "2026-12-15-Workspace-Cloud-Fit-Baseline.json",
        "2026-12-16-Workspace-Cloud-Fit-Baseline.json",
        "2026-12-17-Other.json",
    ] {
        std::fs::write(m.join(name), "{}").unwrap();
    }
    assert_eq!(
        fit::discover_baseline(ws.path()),
        Some(m.join("2026-12-16-Workspace-Cloud-Fit-Baseline.json"))
    );
    // A sibling checkout of reprobuild-pm is found from the workspace root.
    let sibling_root = ws.path().join("agent-harbor");
    std::fs::create_dir_all(&sibling_root).unwrap();
    assert!(fit::discover_baseline(&sibling_root).is_some());
}
