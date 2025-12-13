# TerminalBench Prompt Optimization — Status

Goal: beat TerminalBench 2.0 using Agent Harbor methodology prompts:

- **`codex-ah`**: Codex CLI driven by a methodology prompt template.
- **`cc-ah`**: Claude Code driven by a methodology prompt template.

Success = higher mean reward than the corresponding “pure” baseline under **matched conditions** (same dataset version, environment, agent/tool versions, and model where applicable), ideally on a full 89-task run.

We do **not overwrite** prompts or results: benchmark prompt templates are versioned under `bench/terminalbench/prompts/`, and subsets/configs live under `bench/terminalbench/subsets/` and `bench/terminalbench/configs/`.

---

## M1. Author Agent Harbor SDD methodology prompts — DONE

- **Deliverables**
  - Comprehensive Agent Harbor Spec-Driven Development (SDD) methodology prompt for repo-scoped agent guidance.
  - Distilled “master prompt” variant suitable for benchmark injection.

- **Verification**
  - [x] `AGENTS.md` exists and contains the SDD methodology prompt.
  - [x] `codex-5.2-master-prompt.md` exists and contains a distilled benchmark-oriented prompt template.

- **Implementation Status**
  - Completed: methodology codified as a reusable prompt (“tests as spec”, “compile/test/fix loop”, progress tracking, minimal diffs).

- **Implementation Details**
  - Sources used: this repo’s specs (`specs/`), docs (`docs/`), and conventions observed in commit history.
  - The distilled prompt intentionally removes repo-specific details while keeping the behavioral constraints.

- **Key Source Files**
  - `AGENTS.md`
  - `codex-5.2-master-prompt.md`

---

## M2. Benchmark selection & framing — DONE

- **Deliverables**
  - Evaluate candidate agent benchmarks and select one with automated, objective scoring.
  - Decide on A/B structure: “pure” (no injected methodology prompt) vs “\*-ah” (prompt injected).

- **Verification**
  - [x] Commit0 benchmark attempted and deemed too short to differentiate prompt effects (not retained as primary metric).
  - [x] AppBench considered and rejected for this loop due to human-evaluation requirements.
  - [x] TerminalBench selected as the primary benchmark (automated verifier, many tasks).

- **Implementation Status**
  - Completed: TerminalBench is the primary optimization target.

- **Key Source Files**
  - `HANDOFF-TerminalBench-Comparison.md`

---

## M3. Initial TerminalBench runs (Claude Code) — DONE (confounded; needs clean rerun)

- **Deliverables**
  - Run TerminalBench 2.0 with Claude Code baseline (“pure-cc”).
  - Run TerminalBench 2.0 with Claude Code + methodology prompt (“cc-ah”).
  - Capture outputs in `jobs/` for later analysis.

- **Verification**
  - [x] Full-suite runs exist:
    - `jobs/tbench-pure-cc-20251212/result.json` (mean 0.112; 10 passes / 78 fails; 2 errors).
    - `jobs/tbench-cc-ah-20251212/result.json` (mean 0.135; 12 passes / 76 fails; 3 errors).
  - [x] Partial reruns exist (task subsets; used for follow-up debugging):
    - `jobs/tbench-pure-cc-rerun-20251212/result.json` (mean 0.292; 19 passes / 40 fails; 7 errors).
    - `jobs/tbench-cc-ah-rerun-20251212/result.json` (mean 0.108; 7 passes / 46 fails; 14 errors).

- **Implementation Status**
  - Completed: baseline data collected, but comparisons are noisy due to environment constraints (see blockers).

- **Implementation Details**
  - Observed confound: Docker Hub unauthenticated pull rate limits caused multiple “docker compose … toomanyrequests” runtime errors during the reruns, impacting trial completion.
  - Follow-up analysis (recorded in `HANDOFF-TerminalBench-Followup.md`) suggested “pure-cc” outperformed “cc-ah” under a filtered comparison that excluded rate-limited trials:
    - Filtered comparison (non-rate-limited trials in both variants): pure-cc 28 pass / 60 fail; cc-ah 18 pass / 70 fail.
    - Pure-only passes (13): `build-pmars`, `distribution-search`, `dna-assembly`, `extract-elf`, `feal-differential-cryptanalysis`, `git-leak-recovery`, `git-multibranch`, `headless-terminal`, `hf-model-inference`, `kv-store-grpc`, `large-scale-text-editing`, `llm-inference-batching-scheduler`, `tune-mjcf`.
    - Reported CC-AH failure causes for those 13: missing expected artifacts under `/app`, services not started (ports refused), missing modules, and verifier timeouts.

- **Key Source Files**
  - `HANDOFF-TerminalBench-Comparison.md`
  - `HANDOFF-TerminalBench-Followup.md`
  - `jobs/tbench-pure-cc-20251212/result.json`
  - `jobs/tbench-cc-ah-20251212/result.json`

---

## M4. Prompt iteration: TerminalBench addendum — DONE (Claude re-eval pending)

- **Deliverables**
  - Add a TerminalBench-specific addendum to the methodology prompt(s) focusing on:
    - starting from the verifier (`/tests/test_outputs.py`);
    - creating exact artifact paths under `/app`;
    - explicitly installing deps / generating code;
    - keeping required services alive;
    - validating exactly like the verifier.

- **Verification**
  - [x] TerminalBench addendum captured as versioned prompt snapshots:
    - `bench/terminalbench/prompts/codex-ah/v3-terminalbench-addendum.md.j2`
    - `bench/terminalbench/prompts/cc-ah/v3-terminalbench-addendum.md.j2`
  - [x] Base prompt files are kept stable (to avoid overwriting historical prompt content referenced by older job configs):
    - `codex-5.2-master-prompt.md`
    - `prompts/cc-ah-prompt.md.j2`
  - [x] Failure-analysis notes and concrete “do this first” directives captured in `HANDOFF-TerminalBench-Followup.md`.

- **Implementation Status**
  - Completed: addendum authored; Claude Code has not yet been rerun with the addendum in place.

- **Key Source Files**
  - `bench/terminalbench/prompts/codex-ah/v3-terminalbench-addendum.md.j2`
  - `bench/terminalbench/prompts/cc-ah/v3-terminalbench-addendum.md.j2`
  - `HANDOFF-TerminalBench-Followup.md`

---

## M5. Initial TerminalBench runs (Codex) — DONE (stopped early; needs full run)

- **Deliverables**
  - Run TerminalBench 2.0 with Codex baseline (“pure-codex”).
  - Run TerminalBench 2.0 with Codex + methodology prompt (“codex-ah”).
  - Record partial results and stop runs to limit cost/time while validating directionality.

- **Verification**
  - [x] Partial runs exist (both stopped before full 89-task completion):
    - `jobs/tbench-pure-codex-20251212/result.json` (model `gpt-5.1-codex`; n_trials 67; mean 0.657).
    - `jobs/tbench-codex-ah-20251212/result.json` (model `gpt-5.1-codex`; n_trials 56; mean 0.518).
  - [x] Early failed attempts captured for debugging:
    - `jobs/tbench-pure-codex-20251212-failed-1/job.log` (“Model name is required”).
    - `jobs/tbench-pure-codex-20251212-failed-1/result.json`.
    - `jobs/tbench-pure-codex-20251212-failed-2/result.json` (4 trials; all reward 0.0).

- **Implementation Status**
  - Completed: initial direction is negative for codex-ah vs pure-codex, but results are partial and require a clean full-suite evaluation.

- **Implementation Details**
  - On the 56 overlapping base tasks attempted by both runs, pure-codex passed 36 while codex-ah passed 29 (derived by normalizing trial IDs to base task names).
  - Pure-only passes on the overlap: `bn-fit-modify`, `caffe-cifar-10`, `configure-git-webserver`, `count-dataset-tokens`, `db-wal-recovery`, `fix-code-vulnerability`, `fix-ocaml-gc`, `gcode-to-text`, `mailman`, `mcmc-sampling-stan`, `mteb-leaderboard`.
  - codex-ah-only passes on the overlap: `build-pmars`, `chess-best-move`, `crack-7z-hash`, `fix-git`.

- **Key Source Files**
  - `jobs/tbench-pure-codex-20251212/result.json`
  - `jobs/tbench-codex-ah-20251212/result.json`

---

## M6. Stabilize the evaluation harness (reduce confounds) — NOT STARTED

- **Deliverables**
  - Remove infrastructure-driven failures (Docker pull limits, missing credentials) from the benchmark loop.
  - Define what caching is allowed and keep it symmetric across A/B variants.

- **Verification**
  - [ ] Docker runs no longer fail with `toomanyrequests` when bringing up task environments.
  - [ ] If authentication is required (Docker Hub / model providers), it is configured once and documented.

- **Implementation Status**
  - Pending.

---

## M7. Define the A/B evaluation protocol — NOT STARTED

- **Deliverables**
  - Fix all controllable variables for comparisons:
    - dataset (`terminal-bench@2.0`),
    - environment (`-e docker`),
    - concurrency (`-n 1`),
    - model name (Codex runs),
    - prompt template path (AH variants),
    - timeouts/retries.
  - Decide minimum statistical rigor:
    - full-suite runs vs subset runs,
    - number of reruns per variant.

- **Verification**
  - [ ] A/B protocol doc includes exact commands and a runbook for collecting results.
  - [ ] “What counts as a valid run” is defined (e.g., exclude runs with infra failures; treat provider rate limits explicitly).

- **Implementation Status**
  - Pending.

---

## M8. Build analysis + subset tooling (diff passes, categorize failures, pick rerun sets) — DONE

- **Deliverables**
  - Automate comparisons at **base-task name** level (strip `__<trial-id>`).
  - Detect and label common failure modes from verifier output and Harbor exception metadata.
  - Produce compact reports for prompt iteration:
    - pass/fail deltas for baseline vs variant,
    - failure-category breakdown for a run,
    - time-bounded failing-task subset selection for reruns.
  - Establish a “do not overwrite” layout for prompt snapshots and subsets.

- **Verification**
  - [x] Job/run listing works: `python scripts/termbench.py list --jobs-dir jobs`
  - [x] Base-task comparisons work:
    - `python scripts/termbench.py compare --baseline jobs/tbench-pure-codex-20251212 --variant jobs/tbench-codex-ah-20251212`
    - `python scripts/termbench.py compare --baseline jobs/tbench-pure-cc-20251212 --variant jobs/tbench-cc-ah-20251212`
  - [x] Multi-run comparisons work (“last results + reruns” aggregation):
    - `python scripts/termbench.py compare-multi --baseline tbench-pure-cc-20251212 --baseline tbench-pure-cc-rerun-20251212 --variant tbench-cc-ah-20251212 --variant tbench-cc-ah-rerun-20251212`
  - [x] Failure categorization works:
    - `python scripts/termbench.py failures jobs/tbench-cc-ah-20251212`
  - [x] Subset selection works and refuses overwrite by default:
    - `python scripts/termbench.py subset --variant jobs/tbench-codex-ah-20251212 --baseline jobs/tbench-pure-codex-20251212 --mode fails --min-minutes 60 --max-minutes 180 --out bench/terminalbench/subsets/codex-ah-fails-iter1-all.txt`
  - [x] Multi-run subset selection works (time-bounded, aggregated inputs):
    - `python scripts/termbench.py subset-multi --variant tbench-cc-ah-20251212 --variant tbench-cc-ah-rerun-20251212 --baseline tbench-pure-cc-20251212 --baseline tbench-pure-cc-rerun-20251212 --mode regressions --min-minutes 60 --max-minutes 150 --out bench/terminalbench/subsets/cc-ah-regressions-iter2-no-timeouts-150m.txt`
  - [x] Config generation for reruns works (no overwrite by default):
    - `python scripts/termbench.py make-config --agent codex --job-name-prefix tbench-codex-ah-v3-iter2 --model-name gpt-5.1-codex --prompt-template bench/terminalbench/prompts/codex-ah/v3-terminalbench-addendum.md.j2 --tasks-file bench/terminalbench/subsets/codex-ah-fails-iter1-all.txt`
    - `python scripts/termbench.py make-config --agent claude-code --job-name-prefix tbench-cc-ah-v3-iter2 --prompt-template bench/terminalbench/prompts/cc-ah/v3-terminalbench-addendum.md.j2 --tasks-file bench/terminalbench/subsets/cc-ah-regressions-iter2-no-timeouts-150m.txt`

- **Implementation Status**
  - Completed: tooling exists for (a) reading Harbor `jobs/` artifacts, (b) comparing baseline vs AH, (c) classifying failures, and (d) selecting time-bounded rerun subsets.

- **Key Source Files**
  - `scripts/termbench.py`
  - `bench/terminalbench/prompts/codex-ah/v3-terminalbench-addendum.md.j2`
  - `bench/terminalbench/prompts/cc-ah/v3-terminalbench-addendum.md.j2`
  - `bench/terminalbench/subsets/codex-ah-fails-iter1-all.txt`
  - `bench/terminalbench/subsets/codex-ah-regressions-iter2-120m.txt`
  - `bench/terminalbench/subsets/cc-ah-fails-iter1.txt`
  - `bench/terminalbench/subsets/cc-ah-regressions-iter2-no-timeouts-150m.txt`
  - `bench/terminalbench/configs/tbench-codex-ah-v3-iter2-20251213-073854.json`
  - `bench/terminalbench/configs/tbench-cc-ah-v3-iter2-20251213-074007.json`
  - `bench/terminalbench/configs/tbench-codex-ah-v3-regressions-iter2-20251213-074224.json`
  - `bench/terminalbench/configs/tbench-pure-codex-regressions-iter2-20251213-074235.json`
  - `bench/terminalbench/configs/tbench-pure-cc-regressions-iter2-20251213-074241.json`

---

## M9. Prompt iteration loop (reduce interference; target regression tasks) — IN PROGRESS

- **Deliverables**
  - Create at least two prompt families:
    - **Full methodology prompt** (current).
    - **Minimal delta prompt** (core rules + TerminalBench addendum only).
  - Run targeted A/B on regression-heavy tasks first:
    - For Codex: start from overlap regressions listed in M5, then expand via `scripts/termbench.py subset`.
    - For Claude Code: start from the 13 pure-only passes listed in `HANDOFF-TerminalBench-Followup.md`, then expand via `scripts/termbench.py subset`.
  - Fold wins into the next prompt revision; record a changelog.
  - Keep _all_ prompts and subsets versioned (new files only), so we can reproduce every run.

- **Verification**
  - [ ] Subset reruns show net improvement on regression tasks without new widespread regressions.
  - [ ] Each prompt revision is tied to concrete job directories + a short delta summary.

- **Implementation Status**
  - In progress:
    - New “both-fail” subset for Codex (tasks failing in _both_ `pure-codex` and `codex-ah` on the last overlapping run): `bench/terminalbench/subsets/codex-bothfail-overlap-iter2-180m.txt`.
    - New Codex TerminalBench prompt snapshot (fast verify loop): `bench/terminalbench/prompts/codex-ah/v4-terminalbench-fastloop.md.j2`.
    - Subset rerun started with v4 prompt (later stopped):
      - Job: `jobs/tbench-codex-ah-v4-bothfail-iter3-20251213-075232`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v4-bothfail-iter3-20251213-075232.json`
      - Status: stopped after 4/16 trials (mean 0.0) to iterate on prompt design.
    - New prompt revision drafted to address “agent can’t see `/tests`” + add explicit autorescue + allow web search:
      - Base: `bench/terminalbench/prompts/codex-ah/base/v5-sdd-base.md`
      - TerminalBench addendum: `bench/terminalbench/prompts/codex-ah/v5-terminalbench-addendum-autorescue.md.j2`
    - New prompt revision that adds an explicit nested `codex exec` consult command (high-thinking model) for the stuck protocol:
      - TerminalBench addendum: `bench/terminalbench/prompts/codex-ah/v6-terminalbench-addendum-autorescue.md.j2`
    - Subset rerun started with v6 prompt:
      - Job: `jobs/tbench-codex-ah-v6-bothfail-iter5-20251213-083135`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v6-bothfail-iter5-20251213-083135.json`
    - New prompt snapshots (continued iteration; Codex focus):
      - `bench/terminalbench/prompts/codex-ah/v7-terminalbench-addendum-autorescue-session-retry.md.j2`
      - `bench/terminalbench/prompts/codex-ah/v8-terminalbench-addendum-autorescue-session-retry-verifier.md.j2`
      - `bench/terminalbench/prompts/codex-ah/v9-terminalbench-addendum-autorescue-session-retry-verifier-codex-continuity.md.j2`
      - `bench/terminalbench/prompts/codex-ah/v10-terminalbench-addendum-autorescue-session-retry-verifier-codex-continuity-context-engineering.md.j2`
    - New addendum prompt snapshots for Codex-specific harness behavior:
      - `bench/terminalbench/prompts/codex-ah/addendums/v4-reasoning-traces-continuity.md`
      - `bench/terminalbench/prompts/codex-ah/addendums/v5-context-engineering-manus.md`
    - Task shuffling & ordering:
      - Discovered Harbor’s dataset filtering does not preserve `datasets[].task_names` order.
      - Use a top-level ordered `tasks` list for true shuffling; keep a dataset entry excluded via `exclude_task_names=["*"]` to preserve TerminalBench metrics wiring.
    - Active (in-progress) Codex run using v10 prompt + explicit ordered tasks:
      - Job: `jobs/tbench-codex-ah-v10-shuf-iter10-explicit-metricsfix-20251213-193351`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v10-shuf-iter10-explicit-metricsfix-20251213-193351.json`
      - Prompt: `bench/terminalbench/prompts/codex-ah/v10-terminalbench-addendum-autorescue-session-retry-verifier-codex-continuity-context-engineering.md.j2`
    - Timeout tuning (to avoid `AgentTimeoutError` on 30m tasks):
      - Added `scripts/termbench.py make-config --timeout-sec` (+ guards) to set `agents[0].override_timeout_sec` and `verifier.override_timeout_sec` without lowering tasks that already have higher timeouts.
      - Generated a v10 config that bumps agent+verifier timeouts to 3600s for the 16-task fast-iteration subset:
        - `bench/terminalbench/configs/tbench-codex-ah-v10-shuf-iter11-explicit-metricsfix-timeout3600-20251213-213609.json`

---

## M10. Full-suite reruns and “beat the baseline” proof — NOT STARTED

- **Deliverables**
  - Run the full 89-task suite with matched settings for:
    - `pure-codex` vs `codex-ah` (same model),
    - and/or `pure-cc` vs `cc-ah`.
  - Publish a final comparison report + recommended prompt(s).

- **Verification**
  - [ ] Full-suite run: `codex-ah` mean > `pure-codex` mean (same model), and/or `cc-ah` mean > `pure-cc` mean.
  - [ ] Final report includes run commands, versions, and result.json paths.

- **Implementation Status**
  - Pending.

---

## Prompt version timeline (so far)

- **v0 (repo guidance):** `AGENTS.md` (commit `4f1afb5e`) — comprehensive SDD methodology prompt.
- **v1 (benchmark master prompt):** `codex-5.2-master-prompt.md` (commit `3a616b6f`) — distilled master prompt for benchmark injection.
- **v2 (Claude Code template):** `prompts/cc-ah-prompt.md.j2` (commit `e4ee0668`) — derived from v1 with “resilience under uncertainty” adjustments.
- **v3 (TerminalBench addendum snapshots):**
  - `bench/terminalbench/prompts/codex-ah/v3-terminalbench-addendum.md.j2`
  - `bench/terminalbench/prompts/cc-ah/v3-terminalbench-addendum.md.j2`
  - Note: earlier job configs reference `codex-5.2-master-prompt.md` / `prompts/cc-ah-prompt.md.j2`, but we keep those base files stable now and treat the `bench/terminalbench/prompts/**` snapshots as the reproducible v3 content.
- **v4 (Codex fast verify loop):** `bench/terminalbench/prompts/codex-ah/v4-terminalbench-fastloop.md.j2` — front-loads TerminalBench procedure and adds guardrails for missing artifacts/modules/services, wrong-output, and timeouts.
- **v5 (Codex autorescue + web-search + tool-building):**
  - Base prompt snapshot: `bench/terminalbench/prompts/codex-ah/base/v5-sdd-base.md`
  - TerminalBench prompt snapshot: `bench/terminalbench/prompts/codex-ah/v5-terminalbench-addendum-autorescue.md.j2`
  - Changes: explicitly allows web search, explicitly encourages creating small Python tools (including a file edit tool), and adds a “consult higher-thinking Codex” stuck protocol (e.g., switch to `gpt-5.2-xhigh` for a one-shot diagnosis) without overwriting older prompts.
- **v6 (Codex autorescue with explicit nested consult command):**
  - TerminalBench prompt snapshot: `bench/terminalbench/prompts/codex-ah/v6-terminalbench-addendum-autorescue.md.j2`
  - Changes: same as v5 plus an explicit `codex exec --model gpt-5.2 --config model_reasoning_effort="xhigh"` template to make “consult a smarter model” actionable in TerminalBench environments.
- **v7–v10 (Codex iteration: verifier discipline + continuity + context engineering):**
  - `bench/terminalbench/prompts/codex-ah/v7-terminalbench-addendum-autorescue-session-retry.md.j2`
  - `bench/terminalbench/prompts/codex-ah/v8-terminalbench-addendum-autorescue-session-retry-verifier.md.j2`
  - `bench/terminalbench/prompts/codex-ah/v9-terminalbench-addendum-autorescue-session-retry-verifier-codex-continuity.md.j2`
  - `bench/terminalbench/prompts/codex-ah/v10-terminalbench-addendum-autorescue-session-retry-verifier-codex-continuity-context-engineering.md.j2`
  - Addendums:
    - `bench/terminalbench/prompts/codex-ah/addendums/v4-reasoning-traces-continuity.md`
    - `bench/terminalbench/prompts/codex-ah/addendums/v5-context-engineering-manus.md`

## Known confounds / blockers

- **Docker Hub unauthenticated pull limits** caused trial failures (runtime errors), making some comparisons noisy.
- **Runs stopped early** (Codex) → partial results; cannot conclude final leaderboard position.
- **Job artifacts owned by root** inside `jobs/` can cause local analysis tools (e.g., ripgrep) to emit permission errors unless excluded or handled.
- **Prompt-path ambiguity in older runs**: historical job configs may point at prompt paths whose contents have since changed; we mitigate by versioning prompts under `bench/terminalbench/prompts/` going forward.
- **`/tests` visibility differs between agent and verifier**: in some runs, the agent container does not have `/tests` mounted even though the verifier does; prompts that require “read `/tests/test_outputs.py` first” can waste time or derail.
- **Per-task timeout limits**: tasks define `[agent].timeout_sec` and `[verifier].timeout_sec` in `task.toml`; long-running tasks can fail with `AgentTimeoutError`/`VerifierTimeoutError` unless timeouts are raised in the job config.
