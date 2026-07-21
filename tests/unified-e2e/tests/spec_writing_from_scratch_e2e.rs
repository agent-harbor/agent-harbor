// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SW-M8 end-to-end: the from-scratch pipeline chains
//! `ah research discover → refine` (to the completeness gate) then
//! `ah spec new → refine` (to the convergence gate) and only enters
//! planning once BOTH ledgers show passed. This test drives the two refine
//! loops ALL THE WAY to their gates through the real `ah` binary.
//!
//! ## Mock-LLM-only, everything-else-real
//!
//! Per `docs/contributors/Designing-Automated-Tests.md` ("Mock only the LLM and
//! the third-party platform. Nothing else." — and its explicit endorsement of "a
//! tmpdir `claude` shim that reads a scripted scenario" for mocking the LLM at
//! the CLI layer), the ONLY thing this test mocks is the LLM. A SCRIPTED `claude`
//! agent CLI is placed on `PATH` (the local-agent provider seam `ah` shells out
//! to via `--only-agents`), and `ANTHROPIC_API_KEY` is exported so the real
//! provider-discovery / authentication path treats it as an authenticated local
//! agent. The shim is not a dumb echo: it returns DIFFERENT content per
//! invocation so the real loop actually converges (see `SCRIPTED_CLAUDE_SHIM`).
//! Everything else — provider discovery, bundling, the refinement-ledger writer,
//! the apply step, git checkpoints, the four-signal convergence gate, and the
//! `ah plan` gate — runs unmodified in a child `ah` process.
//!
//! ## What is REAL vs. scripted here (be honest)
//!
//! * REAL, driven through the `ah` binary (a child process):
//!   - `ah research refine` and `ah spec refine` run `--until-converged` to their
//!     gates: real provider discovery selects the on-PATH scripted `claude`
//!     agent, and the loop runs real bundle → review → triage → apply →
//!     consolidate rounds. The `claude:alpha` facet raises a real finding for its
//!     first two reviews then goes clean, `claude:beta` is always clean, so the
//!     loop STOPS after 2 dirty rounds (new-gap 1,1) + 2 clean re-sweeps (0,0),
//!     exactly when all four gate signals hold. The `.feature-discovery` /
//!     `.spec-refinement` ledgers are the real writer's output — no fixture is
//!     copied for the passed states (`assert_ledger_at_gate`).
//!   - `ah plan`'s build-from-scratch gate (`enforce_plan_gate` →
//!     `refinement_ledger_fully_converged`) runs for real and makes the real
//!     refuse decision on a real not-yet-passed ledger and the real PROCEED
//!     decision on the two real passed ledgers the loops wrote. Now that refine
//!     and the plan gate agree on `<project_dir>/../<ledger_dir>/` (fix
//!     6416515e6), the ledger the binary writes IS the one the gate reads — no
//!     relocation shim.
//!
//! * SCRIPTED: only the model/agent text (the shim's stdout). Nothing else.
//!
//! The lowest-layer counterpart — the same real rounds/gate/checkpoints with the
//! model mocked in-process — is covered by
//! `e2e_agentic_refine_drives_rounds_to_convergence` and
//! `test_agentic_refine_checkpoints_and_relaunches` in `crates/ah-cli/src/spec.rs`.
//!
//! The pipeline is asserted at its gate transitions:
//!   1. research reaches completeness for real, spec is only bootstrapped → the
//!      REAL `ah plan` gate refuses on the REAL not-yet-passed spec ledger
//!      (`assert_real_plan_refuses_while_spec_not_passed`).
//!   2. the two per-gate refusal detail messages (completeness-unmet vs
//!      convergence-unmet) are pinned via the `spec-writing-gate` fixtures.
//!   3. BOTH loops are driven to their gates for real → `ah plan` clears the gate
//!      and proceeds (`assert_real_binary_drives_loops_to_gate_then_plan_proceeds`).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

static TEST_LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Owns the per-test diagnostic log and advertises it only when the test fails.
///
/// This integration binary contains one end-to-end test. Keeping its complete
/// child-process output in a file prevents a failed real refinement loop from
/// flooding the test runner while preserving every byte for diagnosis.
struct TestLogGuard;

impl TestLogGuard {
    fn new() -> Self {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let repo_root = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(&manifest_dir);
        let log_dir = repo_root.join("target/test-logs/unified-e2e");
        std::fs::create_dir_all(&log_dir).expect("create unified E2E test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock predates Unix epoch")
            .as_nanos();
        let path = log_dir.join(format!(
            "spec-writing-from-scratch-{}-{nonce}.log",
            std::process::id()
        ));
        std::fs::File::create(&path).expect("create unified E2E test log");
        TEST_LOG_PATH
            .set(path)
            .expect("the unified E2E test log may only be initialized once");
        append_test_log(format_args!("unified spec-writing E2E started"));
        Self
    }
}

impl Drop for TestLogGuard {
    fn drop(&mut self) {
        if std::thread::panicking() {
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("{}", test_log_hint());
            }
        }
    }
}

fn append_test_log(message: std::fmt::Arguments<'_>) {
    let path = TEST_LOG_PATH.get().expect("test log initialized before use");
    let mut log = OpenOptions::new()
        .append(true)
        .open(path)
        .expect("open unified E2E test log for append");
    writeln!(log, "{message}").expect("append unified E2E test log");
}

fn test_log_hint() -> String {
    let path = TEST_LOG_PATH.get().expect("test log initialized before use");
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("full diagnostic log: {} ({size} bytes)", path.display())
}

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

/// The scripted-agent shim body. This is the ONLY mock in the whole test: a
/// throwaway `claude` CLI on `PATH` that stands in for the LLM. It is NOT a dumb
/// echo — it drives the real refine loop all the way to its four-signal gate by
/// returning DIFFERENT content per invocation, exactly like the in-process
/// reference mock `agentic_campaign_mock` in `crates/ah-cli/src/spec.rs`:
///
///   * `--version` → a parseable `X.Y.Z` so the real availability probe (which
///     runs `claude --version`) marks the agent present.
///   * Review dispatch (`# External Design Review`): the `alpha` facet raises a
///     real HIGH finding for its first two reviews, then goes clean; the `beta`
///     facet is always clean. So rounds 1–2 surface a new must-fix (new-gap
///     counts 1,1) and rounds 3–4 are clean re-sweeps (0,0) — the (1,1,0,0)
///     the gate needs. Per-facet review counts persist in `$AH_MOCK_STATE`
///     across the separate subprocess invocations the real loop makes.
///   * Triage (`# Un-primed Triage`): ACCEPT when the embedded review carries a
///     `SEVERITY: HIGH`, else ALREADY_PRESENT (no finding).
///   * Apply (`# Apply Specification-Refinement Findings`): edit the named
///     target in place with one more numbered bullet than last time — a REAL
///     diff so the real per-round git checkpoint commits, and no `key: value`
///     line so the real single-source-of-truth checker stays at zero.
///   * Consolidation (`# Specification Consolidation`): echo the document back
///     unchanged (nothing to collapse) so the pass is a no-op — no empty
///     checkpoint, no contradiction introduced.
///
/// The contract the shim satisfies is `parallel_query::query_agent_cli`'s
/// `claude --print <prompt>`: the prompt arrives as the last argv element, the
/// response goes to stdout, and exit 0 signals success.
const SCRIPTED_CLAUDE_SHIM: &str = r####"#!/usr/bin/env bash
set -euo pipefail

for a in "$@"; do
  if [ "$a" = "--version" ]; then echo "1.0.0 (mock)"; exit 0; fi
done

# Review/triage dispatch uses `claude --print "<prompt>"`, while the real
# in-place apply launcher supplies its prompt-file content on stdin. Query
# dispatch connects stdin to /dev/null, so reading it is bounded and lets one
# shim honor both production contracts.
stdin_prompt=$(cat)
if [ -n "$stdin_prompt" ]; then
  prompt="$stdin_prompt"
else
  prompt="${!#}"
fi

state="${AH_MOCK_STATE:?AH_MOCK_STATE must be set for the scripted agent}"
mkdir -p "$state"

bump() { # bump <counter-file> -> echoes the new value
  local f="$state/$1" n=0
  [ -f "$f" ] && n=$(cat "$f")
  n=$((n + 1))
  printf '%s' "$n" > "$f"
  printf '%s' "$n"
}

case "$prompt" in
  *"# External Design Review"*)
    # Distinguish the two facet reviewers by the persona substituted into the
    # prompt (`--reviewers claude:alpha,claude:beta`).
    if printf '%s' "$prompt" | grep -qi 'alpha'; then
      n=$(bump review_alpha)
      if [ "$n" -le 2 ]; then
        printf 'SEVERITY: HIGH\nLocation: Architecture.md / Reliability\n'
        printf 'Problem: Architecture.md omits bounded retries.\n'
        printf 'External dependencies I could not verify: none.\n'
      else
        printf 'SEVERITY: LOW\nLocation: Architecture.md / Reliability\n'
        printf 'Problem: No additional issues found in Architecture.md.\n'
        printf 'External dependencies I could not verify: none.\n'
      fi
    else
      printf 'SEVERITY: LOW\nLocation: Architecture.md / Reliability\n'
      printf 'Problem: No additional issues found in Architecture.md.\n'
      printf 'External dependencies I could not verify: none.\n'
    fi
    ;;
  *"# Un-primed Triage"*)
    if printf '%s' "$prompt" | grep -q 'SEVERITY: HIGH'; then
      printf -- '- STATUS: ACCEPT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n'
      printf '  SUMMARY: Define retry budgets.\n'
      printf '  INSTRUCTION: Specify bounded retries with exponential backoff.\n'
    else
      printf -- '- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n'
      printf '  SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n'
    fi
    ;;
  *"# Apply Specification-Refinement Findings"*)
    # Production refine runs a coding agent in the project directory and
    # requires it to edit this cwd-relative target in place; stdout is ignored.
    target=$(printf '%s\n' "$prompt" | awk '
      take { print; exit }
      $0 == "## Target File (edit this file in place)" { take=1 }
    ')
    if [ -z "$target" ]; then
      printf 'mock apply prompt has no target file\n' >&2
      exit 2
    fi
    n=$(bump apply)
    {
      printf '# Architecture\n\n## Reliability\n\n'
      printf -- '- Keep the first release simple.\n'
      i=1
      while [ "$i" -le "$n" ]; do
        printf -- '- Bound retries with exponential backoff (budget %s).\n' "$i"
        i=$((i + 1))
      done
    } > "$target"
    ;;
  *"# Specification Consolidation"*)
    # Echo the document back unchanged: everything after the `## Document:`
    # marker is the doc content. A no-op consolidation collapses nothing.
    printf '%s' "$prompt" | sed -n '/^## Document: /,$p' | tail -n +2
    ;;
  *)
    printf 'unexpected scripted-agent prompt\n' >&2
    exit 2
    ;;
esac
exit 0
"####;

/// Write the scripted `claude` shim (see [`SCRIPTED_CLAUDE_SHIM`]) into `bin_dir`.
/// Only `claude` is installed: both facet reviewers (`claude:alpha`,
/// `claude:beta`) resolve to the same on-PATH `claude` agent but carry distinct
/// perspective keys, so the loop counts them as two independent reviewers
/// without needing a second authenticated agent (e.g. `codex`, which would
/// require separate OpenAI credentials).
fn install_mock_agents(bin_dir: &Path) {
    std::fs::create_dir_all(bin_dir).unwrap();
    let p = bin_dir.join("claude");
    std::fs::write(&p, SCRIPTED_CLAUDE_SHIM).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&p, perms).unwrap();
    }
}

/// Run the real `ah` binary with the mock-agent `PATH` and mock credentials.
/// The `bin_dir` mock agents are prepended to `PATH`; `ANTHROPIC_API_KEY` makes
/// the real Claude auth probe treat the mock agent as authenticated;
/// `AH_MOCK_STATE` gives the scripted shim a per-drive directory for its
/// persistent per-facet review / apply counters (so its content varies across
/// the separate subprocess invocations the loop makes).
fn run_ah(
    ah: &Path,
    bin_dir: &Path,
    state_dir: &Path,
    cwd: &Path,
    args: &[&str],
) -> (String, String, bool) {
    let path = std::env::var("PATH").unwrap_or_default();
    let new_path = format!("{}:{}", bin_dir.display(), path);
    append_test_log(format_args!(
        "\n=== ah {args:?} ===\ncwd: {}\nstate: {}",
        cwd.display(),
        state_dir.display()
    ));
    let output = std::process::Command::new(ah)
        .args(args)
        .current_dir(cwd)
        .env("PATH", new_path)
        .env("ANTHROPIC_API_KEY", "sk-mock-test-key")
        .env("AH_MOCK_STATE", state_dir)
        // Keep the auth probe off the host keychain so the run is hermetic.
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .output()
        .unwrap_or_else(|error| {
            append_test_log(format_args!("spawn error: {error:#}"));
            panic!("failed to run ah; {}", test_log_hint());
        });
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    append_test_log(format_args!(
        "status: {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end ah ===",
        output.status
    ));
    (stdout, stderr, output.status.success())
}

/// Drive the REAL `ah research refine` / `ah spec refine` binary all the way to
/// its convergence/completeness GATE and return the path the binary wrote the
/// ledger to. Everything but the LLM text runs for real: provider discovery
/// selects the on-PATH scripted `claude` agent, the loop runs real bundle →
/// review → triage → apply → consolidate rounds, writes the REAL
/// `.milestones.org` ledger, makes REAL git checkpoint commits, and STOPS
/// exactly when the four-signal gate is satisfied.
///
/// The loop runs `--until-converged true` (no `--rounds` cap): the scripted
/// `claude:alpha` facet raises a real finding for its first two reviews then
/// goes clean, `claude:beta` is always clean, so the loop takes 2 dirty rounds
/// (new-gap 1,1) + 2 clean re-sweeps (0,0) to reach the gate.
///
/// `subcommand` is `"research"` or `"spec"`; `ledger_dir` is the matching
/// `.feature-discovery` / `.spec-refinement` root. Now that refine and the plan
/// gate agree on `<project_dir>/../<ledger_dir>/` (fix 6416515e6), the ledger the
/// binary writes IS the path the plan gate later reads — no relocation shim.
fn drive_real_refine_to_gate(
    ah: &Path,
    bin_dir: &Path,
    state_dir: &Path,
    repo_root: &Path,
    output_dir_rel: &str,
    project_name: &str,
    ledger_dir: &str,
) -> PathBuf {
    let is_research = ledger_dir == ".feature-discovery";
    let subcommand = if is_research { "research" } else { "spec" };
    // `ah research refine` names the reviewer-diversity flag `--facets`; the
    // `ah spec refine` analogue is `--reviewers`. Both facets resolve to the same
    // on-PATH `claude` agent but carry distinct perspective keys, so the loop
    // counts two independent reviewers.
    let reviewer_flag = if is_research {
        "--facets"
    } else {
        "--reviewers"
    };
    // Research and spec refinement intentionally share the same convergence
    // vocabulary so callers can drive either loop through the plan gate.
    let until_flag = "--until-converged";
    let (_out, _err, ok) = run_ah(
        ah,
        bin_dir,
        state_dir,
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
            "claude:alpha,claude:beta",
            // Drive the campaign to the gate, not a fixed round count.
            until_flag,
            "true",
        ],
    );
    // The real binary roots the ledger at `<output_dir_rel>/<project>/../<ledger_dir>`
    // = `<output_dir_rel>/<ledger_dir>`.
    let ledger = repo_root
        .join(output_dir_rel)
        .join(ledger_dir)
        .join(format!("{project_name}.milestones.org"));
    assert!(
        ok,
        "the REAL `ah {subcommand} refine` loop must run to its gate and exit 0 \
         (only the LLM was mocked); {}",
        test_log_hint(),
    );
    assert!(
        ledger.exists(),
        "the REAL `ah {subcommand} refine` binary must have written its ledger at {} \
         (only the LLM was mocked); {}",
        ledger.display(),
        test_log_hint(),
    );

    // Enforce that this is genuinely the real writer's output, not a copied
    // fixture: the writer stamps `:generated_by: ah <cmd> refine` and titles the
    // ledger with the domain heading. If either drifts, the "real, not fixture"
    // claim is false and this should fail loudly.
    let body = std::fs::read_to_string(&ledger).unwrap();
    append_test_log(format_args!(
        "\n=== ledger {} ===\n{body}\n=== end ledger ===",
        ledger.display()
    ));
    assert!(
        body.contains(&format!(":generated_by: ah {subcommand} refine")),
        "the ledger the binary wrote must carry the real writer's \
         `:generated_by: ah {subcommand} refine` stamp; {}",
        test_log_hint(),
    );
    let expected_title = if is_research {
        "Feature Discovery Coverage Ledger"
    } else {
        "Spec Refinement Ledger"
    };
    assert!(
        body.contains(expected_title),
        "the real ledger must carry the `{expected_title}` title; {}",
        test_log_hint(),
    );
    ledger
}

/// Round signals accumulated while parsing, before every field has been seen.
type PartialRoundSignals = Option<(Option<usize>, Option<usize>, Option<usize>, Option<usize>)>;

/// The `:PROPERTIES:` values of every `**** Round N` block for the (single)
/// subsystem in a real refinement ledger, in round order. Each tuple is
/// `(new_must_fix_count, contradictions_introduced, frame_challenge_open_count,
/// rounds_since_new_must_fix)`.
fn ledger_round_signals(ledger: &Path) -> Vec<(usize, usize, usize, usize)> {
    let body = std::fs::read_to_string(ledger).unwrap();
    let mut rounds = Vec::new();
    let mut cur: PartialRoundSignals = None;
    let field = |line: &str, key: &str| -> Option<usize> {
        line.trim().strip_prefix(key).and_then(|v| v.trim().parse::<usize>().ok())
    };
    let flush = |cur: &mut PartialRoundSignals, rounds: &mut Vec<(usize, usize, usize, usize)>| {
        if let Some((Some(a), Some(b), Some(c), Some(d))) = cur.take() {
            rounds.push((a, b, c, d));
        }
    };
    for line in body.lines() {
        if line.trim_start().starts_with("**** Round ") {
            flush(&mut cur, &mut rounds);
            cur = Some((None, None, None, None));
        } else if let Some(state) = cur.as_mut() {
            if let Some(v) = field(line, ":new_must_fix_count:") {
                state.0 = Some(v);
            } else if let Some(v) = field(line, ":contradictions_introduced:") {
                state.1 = Some(v);
            } else if let Some(v) = field(line, ":frame_challenge_open_count:") {
                state.2 = Some(v);
            } else if let Some(v) = field(line, ":rounds_since_new_must_fix:") {
                state.3 = Some(v);
            }
        }
    }
    flush(&mut cur, &mut rounds);
    rounds
}

/// Assert that a REAL ledger the refine loop wrote shows the subsystem at its
/// four-signal convergence gate, driven to a real STOP:
///   1. `clean_independent_reviewers >= 2` — the last round's two distinct
///      reviewers each surfaced no new must-fix (both facets clean);
///   2. `contradictions_introduced == 0` on the last round;
///   3. `frame_challenge_open_count == 0` on the last round;
///   4. `survived_re_reviews >= 2` — at least two consecutive clean re-sweeps.
///
/// It also asserts the durable subsystem milestone is marked completed and that
/// the recorded per-round new-gap sequence is exactly (1,1,0,0) — proving the
/// stop is gate-driven, not a mere sweep/round cap.
fn assert_ledger_at_gate(ledger: &Path) {
    let body = std::fs::read_to_string(ledger).unwrap();
    append_test_log(format_args!(
        "\n=== gate ledger {} ===\n{body}\n=== end gate ledger ===",
        ledger.display()
    ));
    let signals = ledger_round_signals(ledger);
    assert!(
        signals.len() >= 2,
        "the real loop must record at least two rounds before the gate; {}",
        test_log_hint(),
    );

    // Per-round new-gap counts: two rounds that raised a real finding, then two
    // clean re-sweeps. This is the (1,1,0,0) shape, not a sweep count.
    let new_gaps: Vec<usize> = signals.iter().map(|s| s.0).collect();
    assert_eq!(
        new_gaps,
        vec![1, 1, 0, 0],
        "the real loop must record new-gap counts (1,1,0,0): two dirty rounds \
         then two clean re-sweeps; {}",
        test_log_hint(),
    );

    let last = *signals.last().unwrap();
    // Signal 2: last round introduced zero contradictions.
    assert_eq!(
        last.1,
        0,
        "gate signal 2: the last real round must introduce zero contradictions; {}",
        test_log_hint(),
    );
    // Signal 3: frame-challenge lens empty on the last round.
    assert_eq!(
        last.2,
        0,
        "gate signal 3: the last real round must have an empty frame-challenge lens; {}",
        test_log_hint(),
    );
    // Signal 4: >= 2 clean re-reviews survived (rounds_since_new_must_fix).
    assert!(
        last.3 >= 2,
        "gate signal 4: the last real round must show >= 2 survived re-reviews \
         (got {}); {}",
        last.3,
        test_log_hint(),
    );
    // Signal 1: two distinct clean reviewers on the last round. The last round
    // had zero new must-fix (asserted above) and lists two distinct reviewers.
    assert!(
        body.contains(":latest_new_must_fix_count: 0"),
        "gate signal 1 precondition: the latest round must be clean; {}",
        test_log_hint(),
    );
    assert!(
        body.contains(":latest_reviewers: claude:alpha, claude:beta")
            || body.contains(":latest_reviewers: claude:beta, claude:alpha"),
        "gate signal 1: the latest round must list two distinct clean reviewers; {}",
        test_log_hint(),
    );
    // The durable subsystem milestone reached the converged terminal state.
    assert!(
        body.contains(":latest_convergence_verdict: converged"),
        "the real ledger must mark the subsystem converged at the gate; {}",
        test_log_hint(),
    );
    // Real per-round git checkpoints exist for the two dirty rounds (the field
    // is always emitted; a clean re-review records `none`).
    let checkpoints = body
        .lines()
        .filter(|l| {
            l.trim()
                .strip_prefix(":checkpoint_commit:")
                .is_some_and(|v| !v.trim().is_empty() && v.trim() != "none")
        })
        .count();
    assert!(
        checkpoints >= 2,
        "the two dirty rounds must each carry a real git checkpoint commit; {}",
        test_log_hint(),
    );
}

/// Run `ah plan` (non-dry-run) against the given input dirs and return
/// `(stdout, stderr)`.
///
/// `ah plan` is run WITHOUT the scripted-agent PATH and WITHOUT
/// `ANTHROPIC_API_KEY`, so once the gate clears, provider discovery finds no
/// local agent and stops with a deterministic "No available providers". That
/// makes the proceed case unambiguous (gate cleared → planning entered → stops
/// for lack of a provider) rather than depending on whatever agents the host
/// happens to have. The gate check runs BEFORE provider discovery regardless, so
/// the refusal cases are unaffected.
fn run_plan(ah: &Path, features_dir: &Path, spec_dir: &Path) -> (String, String) {
    // A minimal PATH with the standard system dirs but not the tmpdir shim, and
    // an empty HOME so a host developer's real `~/.claude` OAuth credentials
    // cannot make a provider "available" and mask the proceed-case assertion.
    let hermetic_path = "/usr/bin:/bin:/usr/local/bin";
    let clean_home = TempDir::new().unwrap();
    append_test_log(format_args!(
        "\n=== ah plan ===\nfeatures: {}\nspec: {}",
        features_dir.display(),
        spec_dir.display()
    ));
    let output = std::process::Command::new(ah)
        .arg("plan")
        .arg("--from-features")
        .arg(features_dir)
        .arg("--from-spec")
        .arg(spec_dir)
        // Force local-agent selection so the only non-gate reason to fail is
        // "no providers" — never a browser-login network path.
        .arg("--only-agents")
        .arg("Build a task management app from scratch")
        .env("PATH", hermetic_path)
        .env("HOME", clean_home.path())
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("OPENAI_API_KEY")
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .output()
        .unwrap_or_else(|error| {
            append_test_log(format_args!("spawn error: {error:#}"));
            panic!("failed to run ah plan; {}", test_log_hint());
        });
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    append_test_log(format_args!(
        "status: {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end ah plan ===",
        output.status
    ));
    (stdout, stderr)
}

const REFUSAL_MARKER: &str = "refuses to enter the planning phase";
/// The per-gate detail bullet lines (distinct from the generic remediation
/// help text, which always mentions both `refine` commands).
const COMPLETENESS_UNMET: &str = "has not passed its completeness gate";
const CONVERGENCE_UNMET: &str = "has not passed its convergence gate";

// ---------------------------------------------------------------------------
// Real-binary sub-phase: drive BOTH loops to their gates for real, then prove
// `ah plan` refuses mid-flight and proceeds only off the real passed ledgers.
// ---------------------------------------------------------------------------

/// Seed a git repo whose `specs/features` and `specs/product` project dirs each
/// carry a single `Architecture.md` (the doc the scripted apply rewrites and the
/// review/triage findings cite). The refine machinery infers the repo root and
/// expects a real git repo.
fn seed_real_repo(repo: &Path) -> (PathBuf, PathBuf) {
    assert!(git(repo, &["init", "-q"]));
    assert!(git(repo, &["config", "user.email", "e2e@ah.test"]));
    assert!(git(repo, &["config", "user.name", "AH E2E"]));

    let features_dir = repo.join("specs/features");
    let spec_dir = repo.join("specs/product");
    std::fs::create_dir_all(&features_dir).unwrap();
    std::fs::create_dir_all(&spec_dir).unwrap();
    let seed = "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n";
    std::fs::write(features_dir.join("Architecture.md"), seed).unwrap();
    std::fs::write(spec_dir.join("Architecture.md"), seed).unwrap();
    assert!(git(repo, &["add", "-A"]));
    assert!(git(repo, &["commit", "-qm", "seed"]));
    (features_dir, spec_dir)
}

/// REAL refusal sub-phase: drive the research loop fully to its gate but leave
/// the spec loop only bootstrapped (a single capped round → un-converged), then
/// prove the REAL `ah plan` gate refuses on the REAL not-yet-passed spec ledger
/// naming the spec convergence gate (features passed). No fixtures.
fn assert_real_plan_refuses_while_spec_not_passed(ah: &Path, bin_dir: &Path, state_root: &Path) {
    let ws = TempDir::new().unwrap();
    let repo = ws.path();
    let (features_dir, spec_dir) = seed_real_repo(repo);

    let features_ledger = drive_real_refine_to_gate(
        ah,
        bin_dir,
        &state_root.join("refuse-features"),
        repo,
        "specs",
        "features",
        ".feature-discovery",
    );
    assert_ledger_at_gate(&features_ledger);

    // Bootstrap the spec ledger with a single capped round → un-converged.
    let (_o, _e, _ok) = run_ah(
        ah,
        bin_dir,
        &state_root.join("refuse-spec-bootstrap"),
        repo,
        &[
            "spec",
            "refine",
            "--loop",
            "rigid",
            "--only-agents",
            "--project-name",
            "product",
            "--output-dir",
            "specs",
            "--reviewers",
            "claude:alpha,claude:beta",
            "--until-converged",
            "false",
            "--rounds",
            "1",
        ],
    );
    let spec_ledger = repo.join("specs/.spec-refinement/product.milestones.org");
    assert!(
        spec_ledger.exists(),
        "the real spec refine bootstrap must have written a ledger"
    );
    assert!(
        !ledger_is_converged(&spec_ledger),
        "the single-round bootstrap must leave the spec ledger un-converged"
    );

    let (out, err) = run_plan(ah, &features_dir, &spec_dir);
    let combined = format!("{out}{err}");
    assert!(
        combined.contains(REFUSAL_MARKER),
        "the REAL plan gate must refuse against the REAL (not-yet-passed) spec ledger \
         the `ah` binary wrote — features passed, spec not; {}",
        test_log_hint(),
    );
    assert!(
        combined.contains(CONVERGENCE_UNMET),
        "the refusal must name the (spec) convergence gate as unmet; {}",
        test_log_hint(),
    );
    assert!(
        !combined.contains(COMPLETENESS_UNMET),
        "the features completeness gate passed for real and must NOT be reported unmet; {}",
        test_log_hint(),
    );
}

/// The deliverable: drive BOTH refine loops all the way to their gates through
/// the real binary (only the LLM scripted), assert each REAL ledger shows the
/// four-signal gate satisfied with the (1,1,0,0) new-gap shape, and prove
/// `ah plan` PROCEEDS off the two real passed ledgers — no seeded fixtures for
/// the passed states, no relocation shim.
fn assert_real_binary_drives_loops_to_gate_then_plan_proceeds(
    ah: &Path,
    bin_dir: &Path,
    state_root: &Path,
) {
    let ws = TempDir::new().unwrap();
    let repo = ws.path();
    let (features_dir, spec_dir) = seed_real_repo(repo);

    // Drive the REAL research (completeness) loop to its gate. Each loop gets its
    // own scripted-agent state dir so their per-facet counters are independent.
    let features_ledger = drive_real_refine_to_gate(
        ah,
        bin_dir,
        &state_root.join("proceed-features"),
        repo,
        "specs",
        "features",
        ".feature-discovery",
    );
    assert_ledger_at_gate(&features_ledger);

    // Drive the REAL spec (convergence) loop to its gate.
    let spec_ledger = drive_real_refine_to_gate(
        ah,
        bin_dir,
        &state_root.join("proceed-spec"),
        repo,
        "specs",
        "product",
        ".spec-refinement",
    );
    assert_ledger_at_gate(&spec_ledger);

    // Both real ledgers now show passed → the REAL `ah plan` gate must PROCEED.
    // It enters planning and (no real LLM configured) stops at provider
    // discovery — that "No available providers" outcome proves the gate cleared.
    let (out, err) = run_plan(ah, &features_dir, &spec_dir);
    let combined = format!("{out}{err}");
    assert!(
        !combined.contains(REFUSAL_MARKER),
        "with BOTH real ledgers passed, ah plan must NOT refuse the gate; {}",
        test_log_hint(),
    );
    assert!(
        combined.contains("No available providers"),
        "with the gate cleared off the real passed ledgers, ah plan enters planning \
         and (no LLM configured) stops at provider discovery; {}",
        test_log_hint(),
    );
}

/// Whether the real refinement-ledger writer's output shows the subsystem
/// converged (mirrors `refinement_ledger_fully_converged`'s terminal marker).
fn ledger_is_converged(ledger: &Path) -> bool {
    std::fs::read_to_string(ledger)
        .map(|b| b.contains(":latest_convergence_verdict: converged"))
        .unwrap_or(false)
}

fn git(cwd: &Path, args: &[&str]) -> bool {
    append_test_log(format_args!(
        "\n=== git {args:?} ===\ncwd: {}",
        cwd.display()
    ));
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap_or_else(|error| {
            append_test_log(format_args!("spawn error: {error:#}"));
            panic!("failed to run git; {}", test_log_hint());
        });
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    append_test_log(format_args!(
        "status: {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end git ===",
        output.status
    ));
    output.status.success()
}

// ---------------------------------------------------------------------------
// The end-to-end test
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_from_scratch_chains_discover_refine_new_refine_plan() {
    let _test_log = TestLogGuard::new();
    let ah = require_ah_binary!();

    // Mock ONLY the LLM: a scripted `claude` agent CLI on PATH + a mock API key.
    let bin = TempDir::new().unwrap();
    install_mock_agents(bin.path());
    // A root for each sub-phase's / loop's scripted-agent counter state.
    let state = TempDir::new().unwrap();

    // --- REAL refusal sub-phase -------------------------------------------
    // Drive the research loop fully to its gate for real, leave the spec loop
    // only bootstrapped, and prove the REAL plan gate refuses on the REAL
    // not-yet-passed spec ledger (naming the spec convergence gate). No fixtures.
    assert_real_plan_refuses_while_spec_not_passed(&ah, bin.path(), state.path());

    // --- Fixture sub-phases: exercise BOTH per-gate refusal detail messages -
    // These reuse the `spec-writing-gate` fixtures purely to pin the exact
    // per-gate wording of the refusal (completeness-unmet vs convergence-unmet)
    // in a directory whose ledgers we can flip independently — the REAL
    // refuse/proceed decisions are covered by the real sub-phases above/below.
    let ws = TempDir::new().unwrap();
    let specs = ws.path().join("specs");
    let features_dir = specs.join("features");
    let spec_dir = specs.join("product");

    // Phase 1: research completeness NOT reached → refusal names it.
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
        "before the completeness gate passes, ah plan must refuse to enter planning; {}",
        test_log_hint(),
    );
    assert!(
        combined1.contains(COMPLETENESS_UNMET),
        "the refusal must report the (research) completeness gate as unmet; {}",
        test_log_hint(),
    );

    // Phase 2: research complete, spec NOT converged → refusal names the spec gate.
    install_ledger(
        &features_dir,
        ".feature-discovery",
        "features-complete.milestones.org",
    );
    let (out2, err2) = run_plan(&ah, &features_dir, &spec_dir);
    let combined2 = format!("{out2}{err2}");
    assert!(
        combined2.contains(REFUSAL_MARKER),
        "with the spec suite not yet converged, ah plan must still refuse; {}",
        test_log_hint(),
    );
    assert!(
        combined2.contains(CONVERGENCE_UNMET),
        "the phase-2 refusal must report the (spec) convergence gate as unmet; {}",
        test_log_hint(),
    );
    assert!(
        !combined2.contains(COMPLETENESS_UNMET),
        "the completeness gate is satisfied in phase 2 and must NOT be reported \
         as unmet (the generic remediation help text is not a per-gate detail); {}",
        test_log_hint(),
    );

    // --- REAL proceed sub-phase (the deliverable) -------------------------
    // Drive BOTH refine loops all the way to their four-signal gates through the
    // real binary (only the LLM scripted), assert each REAL ledger is at the gate
    // with the (1,1,0,0) new-gap shape, and prove `ah plan` PROCEEDS off the two
    // real passed ledgers — no seeded fixtures for the passed states.
    assert_real_binary_drives_loops_to_gate_then_plan_proceeds(&ah, bin.path(), state.path());
}
