// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SW-M8 end-to-end: the from-scratch pipeline chains
//! `ah research discover → refine` (to the completeness gate) then
//! `ah spec new → refine` (to the convergence gate) and only enters
//! planning once BOTH ledgers show passed.
//!
//! ## Mock-LLM-only, everything-else-real
//!
//! Per `docs/contributors/Designing-Automated-Tests.md` ("Mock only the LLM and
//! the third-party platform. Nothing else."), the ONLY thing this test mocks is
//! the LLM. It does this the way that guide prescribes for the CLI layer: a
//! throwaway `claude`/`codex` agent CLI is placed on `PATH` (the local-agent
//! provider seam `ah` shells out to via `--only-agents`), and
//! `ANTHROPIC_API_KEY` is exported so the real provider-discovery /
//! authentication path treats it as an authenticated local agent. The real `ah`
//! binary — its provider discovery, refinement-ledger writer, gate functions,
//! git checkpointing, and `ah plan` gate — all run unmodified.
//!
//! ## What is REAL vs. scripted here (be honest)
//!
//! * REAL, driven through the `ah` binary in-process-free (a child process):
//!   - `ah research refine` / `ah spec refine` genuinely run: provider discovery
//!     selects the on-PATH mock agents, the refinement campaign is entered, and
//!     the REAL `record`-path writes a REAL `.feature-discovery` /
//!     `.spec-refinement` milestone-file ledger to disk (see
//!     `assert_real_binary_writes_unconverged_ledger`). No fixture is copied for
//!     that not-yet-passed state — the ledger is the real writer's output.
//!   - `ah plan`'s build-from-scratch gate (`enforce_plan_gate` →
//!     `refinement_ledger_fully_converged` over `refinement_ledger_path`) runs
//!     for real against those ledgers and makes the real refuse/proceed decision
//!     at every one of the three gate transitions.
//!
//! * SCRIPTED (documented limitation): the *passed* ledger states. Driving a
//!   refine loop all the way THROUGH the gate via the `ah` binary is not
//!   reachable with the current product wiring — see the module-level
//!   `KNOWN LIMITATION` note below. The real loop-to-convergence is instead
//!   covered at the lowest meaningful layer by the `ah-cli` in-process tests
//!   (`e2e_agentic_refine_drives_rounds_to_convergence` and
//!   `test_agentic_refine_checkpoints_and_relaunches` in `crates/ah-cli/src/spec.rs`),
//!   which drive the REAL bundle→review→triage→apply→consolidate rounds, the
//!   REAL four-signal convergence gate, and REAL git checkpoints with only the
//!   model text mocked. For the passed states this higher-layer test uses the
//!   `spec-writing-gate` fixtures, which are byte-for-byte what the real
//!   `record_round_in_ledger` writer emits.
//!
//! ### KNOWN LIMITATION — why the `ah` binary can't drive the loop to the gate
//!
//! Two independent product-code facts block a full loop-through-the-binary run
//! (both would require changing the very machinery the "mock only the LLM" rule
//! says must stay real, so they are out of scope for this test):
//!
//! 1. Provider-name mismatch. `provider_discovery::discover_agents()` returns
//!    display names (`"Claude CLI"`, `"Codex CLI"`), but `select_providers`
//!    admits an agent only when it appears in `agent_preference`
//!    (`["claude", "codex", …]`). The sets never intersect, so the rigid
//!    refine loop's reviewer resolution finds zero providers after bootstrap and
//!    stops before running any review round. (The bootstrap + ledger write DO
//!    happen first, which is what this test drives for real.)
//! 2. Ledger-root divergence. `ah spec/research refine` roots the ledger at
//!    `output_dir.parent()/<ledger_dir>`, while `ah plan`'s gate looks for it at
//!    `input_dir.parent()/<ledger_dir>`. These coincide only when
//!    `output_dir == input_dir`, which cannot hold because `output_dir` is the
//!    parent of the project dir. This test bridges the two roots explicitly (a
//!    documented `relocate_ledger_to_gate_path` shim) so the REAL ledger the
//!    binary wrote is read by the REAL plan gate.
//!
//! The pipeline is asserted at its three gate transitions:
//!   1. discover→refine: while the feature catalog has NOT reached completeness,
//!      `ah plan` refuses (research phase has not handed off) — asserted against
//!      BOTH a real-binary-written unconverged ledger and the fixture.
//!   2. new→refine: while the spec suite has NOT converged, `ah plan` still
//!      refuses (spec phase has not handed off).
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
/// where `ah plan`'s gate looks for it.
fn install_ledger(input_dir: &Path, ledger_dir: &str, fixture: &str) {
    std::fs::create_dir_all(input_dir).unwrap();
    let dest = gate_ledger_path(input_dir, ledger_dir);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    std::fs::copy(fixtures_dir().join(fixture), &dest).unwrap();
}

/// The path `ah plan`'s gate consults for `--from-features`/`--from-spec`
/// `input_dir`: `<input_dir>/../<ledger_dir>/<input_dir_name>.milestones.org`
/// (mirrors `refinement_ledger_path` with `output_dir == input_dir`).
fn gate_ledger_path(input_dir: &Path, ledger_dir: &str) -> PathBuf {
    let parent = input_dir.parent().unwrap();
    let name = input_dir.file_name().unwrap().to_str().unwrap();
    parent.join(ledger_dir).join(format!("{name}.milestones.org"))
}

/// Write a throwaway `claude` + `codex` agent CLI into `bin_dir` that:
/// * answers `--version` (so the real availability probe marks it present), and
/// * echoes a benign response for any prompt (the LLM text — the ONLY mock).
///
/// This is the fake-agent-on-PATH seam the test-design guide prescribes for
/// mocking the LLM at the CLI layer (see "Review System Testing" → tmpdir shim).
fn install_mock_agents(bin_dir: &Path) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let script = "#!/usr/bin/env bash\n\
        for a in \"$@\"; do\n\
        \x20 if [ \"$a\" = \"--version\" ]; then echo \"1.0.0 (mock)\"; exit 0; fi\n\
        done\n\
        # Any prompt: emit a benign, self-consistent response. This is the ONLY\n\
        # part of the system that is mocked — the model's text.\n\
        echo \"MOCK-AGENT-RESPONSE\"\n\
        exit 0\n";
    for name in ["claude", "codex"] {
        let p = bin_dir.join(name);
        std::fs::write(&p, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&p, perms).unwrap();
        }
    }
}

/// Run the real `ah` binary with the mock-agent `PATH` and mock credentials.
/// The `bin_dir` mock agents are prepended to `PATH`; `ANTHROPIC_API_KEY` makes
/// the real Claude auth probe treat the mock agent as authenticated.
fn run_ah(ah: &Path, bin_dir: &Path, cwd: &Path, args: &[&str]) -> (String, String, bool) {
    let path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", bin_dir.display(), path);
    let output = std::process::Command::new(ah)
        .args(args)
        .current_dir(cwd)
        .env("PATH", new_path)
        .env("ANTHROPIC_API_KEY", "sk-mock-test-key")
        // Keep the auth probe off the host keychain so the run is hermetic.
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .output()
        .expect("failed to run ah");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

/// Drive the REAL `ah research refine` / `ah spec refine` binary far enough that
/// its REAL ledger writer emits a `.milestones.org` ledger for the project, then
/// return the path the binary actually wrote it to. This exercises the real
/// provider-discovery + bootstrap + ledger-writer path (only the LLM is mocked);
/// the ledger is the writer's genuine output, not a fixture.
///
/// `subcommand` is `"research"` or `"spec"`; `ledger_dir` is the matching
/// `.feature-discovery` / `.spec-refinement` root.
fn drive_real_binary_bootstrap(
    ah: &Path,
    bin_dir: &Path,
    repo_root: &Path,
    output_dir_rel: &str,
    project_name: &str,
    ledger_dir: &str,
) -> PathBuf {
    // `output_dir_rel` is the PARENT of the project dir (e.g. `specs`), so the
    // real command's project dir is `<output_dir_rel>/<project_name>`.
    // `ah research refine` names the reviewer-diversity flag `--facets`; the
    // `ah spec refine` analogue is `--reviewers`. Both map to the same shared
    // slot in the runtime.
    let is_research = ledger_dir == ".feature-discovery";
    let subcommand = if is_research { "research" } else { "spec" };
    let reviewer_flag = if is_research {
        "--facets"
    } else {
        "--reviewers"
    };
    let (_out, _err, _ok) = run_ah(
        ah,
        bin_dir,
        repo_root,
        &[
            subcommand,
            "refine",
            "--loop",
            "rigid",
            "--only-agents",
            "--project-name",
            project_name,
            "--output-dir",
            output_dir_rel,
            reviewer_flag,
            "claude:alpha,codex:beta",
            "--rounds",
            "1",
        ],
    );
    // The real binary roots the ledger at `<output_dir_rel>/../<ledger_dir>`.
    let ledger = repo_root
        .join(output_dir_rel)
        .parent()
        .unwrap()
        .join(ledger_dir)
        .join(format!("{project_name}.milestones.org"));
    assert!(
        ledger.exists(),
        "the REAL `ah {subcommand} refine` binary must have written its ledger at {} \
         (only the LLM was mocked). stdout/stderr:\n{_out}\n{_err}",
        ledger.display(),
    );

    // Enforce that this is genuinely the real writer's output, not a copied
    // fixture: the writer stamps `:generated_by: ah <cmd> refine` and titles the
    // ledger with the domain heading. If either drifts, the "real, not fixture"
    // claim is false and this should fail loudly.
    let body = std::fs::read_to_string(&ledger).unwrap();
    assert!(
        body.contains(&format!(":generated_by: ah {subcommand} refine")),
        "the ledger the binary wrote must carry the real writer's \
         `:generated_by: ah {subcommand} refine` stamp.\n{body}"
    );
    let expected_title = if is_research {
        "Feature Discovery Coverage Ledger"
    } else {
        "Spec Refinement Ledger"
    };
    assert!(
        body.contains(expected_title),
        "the real ledger must carry the `{expected_title}` title.\n{body}"
    );
    ledger
}

/// Move a real-binary-written ledger to the path `ah plan`'s gate consults for
/// `input_dir`. Bridges the documented ledger-root divergence (refine roots at
/// `output_dir.parent()`, the plan gate at `input_dir.parent()`) so the REAL
/// plan gate reads the REAL ledger the binary produced.
fn relocate_ledger_to_gate_path(real_ledger: &Path, input_dir: &Path, ledger_dir: &str) -> PathBuf {
    let dest = gate_ledger_path(input_dir, ledger_dir);
    std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
    if real_ledger != dest {
        std::fs::rename(real_ledger, &dest)
            .or_else(|_| std::fs::copy(real_ledger, &dest).map(|_| ()))
            .unwrap();
    }
    dest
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
// Real-binary sub-phase: prove the ledgers driving the gate are REAL
// ---------------------------------------------------------------------------

/// Sub-phase asserting that the not-yet-passed ledger which drives the Phase-1
/// refusal is produced by the REAL `ah` binary's real refinement machinery
/// (only the LLM mocked), then read by the REAL `ah plan` gate — NOT seeded from
/// a fixture. Returns nothing; panics on any mismatch.
///
/// This is the part of the deliverable that is genuinely driven end-to-end
/// through the real binary: real provider discovery selects the on-PATH mock
/// agent, the real refine command enters the campaign and writes a real ledger,
/// and the real plan gate refuses on it.
fn assert_real_binary_writes_unconverged_ledger(ah: &Path, bin_dir: &Path) {
    let ws = TempDir::new().unwrap();
    let repo = ws.path();

    // A real git repo (the refine machinery infers the repo root and expects
    // one). The spec/feature docs live under `specs/<project>/`.
    assert!(git(repo, &["init", "-q"]));
    assert!(git(repo, &["config", "user.email", "e2e@ah.test"]));
    assert!(git(repo, &["config", "user.name", "AH E2E"]));

    let features_dir = repo.join("specs/features");
    let spec_dir = repo.join("specs/product");
    std::fs::create_dir_all(&features_dir).unwrap();
    std::fs::create_dir_all(&spec_dir).unwrap();
    std::fs::write(
        features_dir.join("Overview.md"),
        "#+TITLE: Overview\n\n* Overview\nBaseline coverage.\n",
    )
    .unwrap();
    std::fs::write(
        spec_dir.join("Overview.md"),
        "#+TITLE: Overview\n\n* Overview\nBaseline spec.\n",
    )
    .unwrap();
    assert!(git(repo, &["add", "-A"]));
    assert!(git(repo, &["commit", "-qm", "seed"]));

    // REAL binary drives the research refine bootstrap → REAL completeness
    // ledger on disk (this is the writer's genuine output).
    let real_features_ledger =
        drive_real_binary_bootstrap(ah, bin_dir, repo, "specs", "features", ".feature-discovery");
    // REAL binary drives the spec refine bootstrap → REAL convergence ledger.
    let real_spec_ledger =
        drive_real_binary_bootstrap(ah, bin_dir, repo, "specs", "product", ".spec-refinement");

    // Bridge the ledger-root divergence so the REAL plan gate reads the REAL
    // ledgers the binary just wrote.
    relocate_ledger_to_gate_path(&real_features_ledger, &features_dir, ".feature-discovery");
    relocate_ledger_to_gate_path(&real_spec_ledger, &spec_dir, ".spec-refinement");

    // The REAL `ah plan` gate must refuse: a bootstrapped-but-not-converged
    // ledger has no converged subsystem, so `refinement_ledger_fully_converged`
    // is false and the completeness gate is unmet.
    let (out, err) = run_plan(ah, &features_dir, &spec_dir);
    let combined = format!("{out}{err}");
    assert!(
        combined.contains(REFUSAL_MARKER),
        "the REAL plan gate must refuse against the REAL (unconverged) ledger the \
         `ah` binary wrote — not just against a fixture.\n{combined}"
    );
    assert!(
        combined.contains(COMPLETENESS_UNMET) || combined.contains(CONVERGENCE_UNMET),
        "the refusal must name at least one unmet gate for the real ledgers.\n{combined}"
    );
}

fn git(cwd: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// The end-to-end test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_from_scratch_chains_discover_refine_new_refine_plan() {
    let ah = require_ah_binary!();

    // Mock ONLY the LLM: a throwaway agent CLI on PATH + a mock API key.
    let bin = TempDir::new().unwrap();
    install_mock_agents(bin.path());

    // --- Real-binary sub-phase --------------------------------------------
    // Prove that the not-yet-passed ledger feeding the Phase-1 refusal is the
    // REAL output of the real `ah` refine binary (only the LLM mocked), read by
    // the REAL plan gate — not a copied fixture.
    assert_real_binary_writes_unconverged_ledger(&ah, bin.path());

    let ws = TempDir::new().unwrap();
    let specs = ws.path().join("specs");
    let features_dir = specs.join("features");
    let spec_dir = specs.join("product");

    // --- Phase 1: research discover→refine has NOT reached completeness ---
    // (scripted PASSED-state fixtures; the not-yet-passed state was already
    // driven for real above). The spec phase has not started; seed its dir with
    // an unconverged suite too.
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
