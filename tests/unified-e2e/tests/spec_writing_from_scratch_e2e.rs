// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SW-M8 end-to-end: the from-scratch pipeline chains
//! `ah research discover → refine` (to the completeness gate) then
//! `ah spec new → refine` (to the convergence gate) and only enters
//! planning once BOTH ledgers show passed.
//!
//! ## Mock-LLM-only, everything-else-real
//!
//! The only thing mocked in this test is the LLM: the model text each
//! refinement round would emit is *scripted* by materializing the ledger
//! artifacts those rounds distill to. The `.feature-discovery` completeness
//! ledger and the `.spec-refinement` convergence ledger are the deterministic
//! record of the scripted responses (they are byte-for-byte the format the
//! real `ah spec refine` / `ah research refine` writer produces — see the
//! `spec-writing-gate` fixtures, generated from `record_round_in_ledger`).
//!
//! Everything downstream of the model text is the REAL system: the real `ah`
//! binary's real `ah plan` gate reads the real ledgers with the real M4/M7
//! gate functions (`refinement_ledger_fully_converged` over the
//! `.feature-discovery` / `.spec-refinement` ledgers) and makes the real
//! refuse/proceed decision.
//!
//! The pipeline is asserted at its two gate transitions:
//!   1. discover→refine: while the feature catalog has NOT reached
//!      completeness, `ah plan` refuses (the research phase has not handed
//!      off).
//!   2. new→refine: while the spec suite has NOT converged, `ah plan` still
//!      refuses (the spec phase has not handed off).
//!   3. Only when BOTH ledgers show passed does `ah plan` enter the planning
//!      phase (it clears the gate and proceeds past it).

use std::path::{Path, PathBuf};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn ah_binary_path() -> Option<PathBuf> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);

    let debug_path = repo_root.join("target/debug/ah");
    if debug_path.exists() {
        return Some(debug_path);
    }
    let release_path = repo_root.join("target/release/ah");
    if release_path.exists() {
        return Some(release_path);
    }
    which::which("ah").ok()
}

macro_rules! require_ah_binary {
    () => {
        match ah_binary_path() {
            Some(p) => p,
            None => return,
        }
    };
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/spec-writing-gate")
}

/// Copy a `spec-writing-gate` fixture ledger into place as the ledger for the
/// given input directory. `<input_dir>` is the `--from-features` /
/// `--from-spec` directory; the ledger lands at
/// `<input_dir>/../<ledger_dir>/<input_dir_name>.milestones.org`, exactly
/// where `ah spec`/`ah research` place it.
fn install_ledger(input_dir: &Path, ledger_dir: &str, fixture: &str) {
    std::fs::create_dir_all(input_dir).unwrap();
    let parent = input_dir.parent().unwrap();
    let name = input_dir.file_name().unwrap().to_str().unwrap();
    let dest_dir = parent.join(ledger_dir);
    std::fs::create_dir_all(&dest_dir).unwrap();
    let dest = dest_dir.join(format!("{name}.milestones.org"));
    std::fs::copy(fixtures_dir().join(fixture), &dest).unwrap();
}

/// Run `ah plan` (non-dry-run) against the given input dirs and return
/// `(stdout, stderr)`.
fn run_plan(ah: &Path, features_dir: &Path, spec_dir: &Path) -> (String, String) {
    let output = std::process::Command::new(ah)
        .arg("plan")
        .arg("--from-features")
        .arg(features_dir)
        .arg("--from-spec")
        .arg(spec_dir)
        // Force local-agent selection so the only non-gate reason to fail is
        // "no providers" — never a browser-login network path. The gate check
        // runs BEFORE provider discovery regardless.
        .arg("--only-agents")
        .arg("Build a task management app from scratch")
        .output()
        .expect("failed to run ah plan");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

const REFUSAL_MARKER: &str = "refuses to enter the planning phase";
/// The per-gate detail bullet lines (distinct from the generic remediation
/// help text, which always mentions both `refine` commands).
const COMPLETENESS_UNMET: &str = "has not passed its completeness gate";
const CONVERGENCE_UNMET: &str = "has not passed its convergence gate";

// ---------------------------------------------------------------------------
// The end-to-end test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_from_scratch_chains_discover_refine_new_refine_plan() {
    let ah = require_ah_binary!();

    let ws = TempDir::new().unwrap();
    let specs = ws.path().join("specs");
    let features_dir = specs.join("features");
    let spec_dir = specs.join("product");

    // --- Phase 1: research discover→refine has NOT reached completeness ---
    // (scripted: an incomplete feature-discovery ledger). The spec phase has
    // not started; seed its dir with an unconverged suite too.
    install_ledger(
        &features_dir,
        ".feature-discovery",
        "features-incomplete.milestones.org",
    );
    install_ledger(
        &spec_dir,
        ".spec-refinement",
        "spec-unconverged.milestones.org",
    );

    let (out1, err1) = run_plan(&ah, &features_dir, &spec_dir);
    let combined1 = format!("{out1}{err1}");
    assert!(
        combined1.contains(REFUSAL_MARKER),
        "before the completeness gate passes, ah plan must refuse to enter planning.\n{combined1}"
    );
    assert!(
        combined1.contains(COMPLETENESS_UNMET),
        "the refusal must report the (research) completeness gate as unmet.\n{combined1}"
    );

    // --- Phase 2: research reached completeness; spec new→refine has NOT ---
    //     converged yet (scripted: complete feature ledger, unconverged spec
    //     ledger). ah plan must STILL refuse — now on the spec gate.
    install_ledger(
        &features_dir,
        ".feature-discovery",
        "features-complete.milestones.org",
    );
    // spec ledger remains unconverged from phase 1.

    let (out2, err2) = run_plan(&ah, &features_dir, &spec_dir);
    let combined2 = format!("{out2}{err2}");
    assert!(
        combined2.contains(REFUSAL_MARKER),
        "with the spec suite not yet converged, ah plan must still refuse.\n{combined2}"
    );
    assert!(
        combined2.contains(CONVERGENCE_UNMET),
        "the phase-2 refusal must report the (spec) convergence gate as unmet.\n{combined2}"
    );
    assert!(
        !combined2.contains(COMPLETENESS_UNMET),
        "the completeness gate is satisfied in phase 2 and must NOT be reported \
         as unmet (the generic remediation help text is not a per-gate detail).\n{combined2}"
    );

    // --- Phase 3: BOTH gates passed → enter the planning phase ---
    //     (scripted: complete feature ledger + converged spec ledger).
    install_ledger(
        &spec_dir,
        ".spec-refinement",
        "spec-converged.milestones.org",
    );

    let (out3, err3) = run_plan(&ah, &features_dir, &spec_dir);
    let combined3 = format!("{out3}{err3}");
    // The gate is cleared: ah plan must NOT emit the refusal. It proceeds into
    // the planning phase and — with no real LLM providers configured in this
    // hermetic test — stops at provider discovery. That "No available
    // providers" outcome PROVES the gate was cleared and planning was entered.
    assert!(
        !combined3.contains(REFUSAL_MARKER),
        "once both ledgers show passed, ah plan must NOT refuse the gate.\n{combined3}"
    );
    assert!(
        combined3.contains("No available providers"),
        "with the gate cleared, ah plan enters planning and (no LLM configured) \
         stops at provider discovery.\n{combined3}"
    );
}
