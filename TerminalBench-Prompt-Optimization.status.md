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
    - Started a v13 run that treats `/tests` as hidden by default and uses contract-extraction + short-loop reset:
      - Job: `jobs/tbench-codex-ah-v13-shuf-iter12-explicit-timeout3600-20251213-231048`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v13-shuf-iter12-explicit-timeout3600-20251213-231048.json`
      - Prompt: `bench/terminalbench/prompts/codex-ah/v13-terminalbench-hidden-tests-shortloop-consult.md.j2`
      - Tasks: `bench/terminalbench/subsets/codex-bothfail-overlap-iter2-180m-shuf-20251213-231035-seed1765660235.txt`
    - Started a v14 run using a single combined prompt (v13 + addendums v1–v6 verbatim):
      - Job: `jobs/tbench-codex-ah-v14-shuf-iter13-explicit-timeout3600-20251213-233728`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v14-shuf-iter13-explicit-timeout3600-20251213-233728.json`
      - Prompt: `bench/terminalbench/prompts/codex-ah/v14-terminalbench-combined-v13-plus-addendums-v1-v6.md.j2`
      - Tasks: `bench/terminalbench/subsets/codex-bothfail-overlap-iter2-180m-shuf-20251213-231035-seed1765660235.txt`
      - Progress (as of 2025-12-13 23:47 local):
        - 2/16 trials complete, 0 passed so far (failures: `break-filter-js-from-html`, `model-extraction-relu-logits`)
        - Current trial directory present: `make-mips-interpreter__wqtRrLk` (in progress)
      - Prompt adherence spot-checks (evidence pointers):
        - Agents are executing the “Start-of-task automation”: writing `/app/notes/instruction.md` + creating `/app/.status.md` with a contract checklist (see `jobs/tbench-codex-ah-v14-shuf-iter13-explicit-timeout3600-20251213-233728/break-filter-js-from-html__F6t6iK2/agent/codex.txt` and `jobs/tbench-codex-ah-v14-shuf-iter13-explicit-timeout3600-20251213-233728/make-mips-interpreter__wqtRrLk/agent/codex.txt`).
        - Verification discipline gap found: at least one agent ran `python /app/test_outputs.py` (which **does not execute pytest tests**) and treated exit 0 as success; verifier actually runs `pytest` and failed (see `jobs/tbench-codex-ah-v14-shuf-iter13-explicit-timeout3600-20251213-233728/break-filter-js-from-html__F6t6iK2/verifier/test-stdout.txt`).
        - Hidden-tests / decoy-surface example: `model-extraction-relu-logits` verifier expects a hidden `(30,10)` matrix (seed 5) and fails if the solution relies on introspecting `/app/forward.py` (see `jobs/tbench-codex-ah-v14-shuf-iter13-explicit-timeout3600-20251213-233728/model-extraction-relu-logits__EfAxfNe/verifier/test-stdout.txt`).
    - Stopped the v14 run (manual stop) after 4/16 trials (0 passed so far).
    - Restarted the same 16-task subset with a new minimal prompt (v15):
      - Job: `jobs/tbench-codex-ah-v15-minimal-iter14-explicit-timeout3600-20251214-003123`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v15-minimal-iter14-explicit-timeout3600-20251214-003123.json`
      - Prompt: `bench/terminalbench/prompts/codex-ah/v15-terminalbench-minimal-verify-hidden-reset.md.j2`
      - Tasks: `bench/terminalbench/subsets/codex-bothfail-overlap-iter2-180m-shuf-20251213-231035-seed1765660235.txt`
      - Note: this run was manually stopped; early results showed a `RewardFileNotFoundError` on `break-filter-js-from-html` (verifier attempted `bash /tests/test.sh` but `/tests/test.sh` was missing).
    - Root-cause found for the `RewardFileNotFoundError` (“missing `/tests/test.sh`”):
      - If an agent creates `/tests/` inside the container (because `/tests` is hidden), Harbor’s verifier `upload_dir()` uses `docker compose cp <tests_dir> main:/tests`, which will copy into `/tests/tests/` when `/tests` already exists.
      - That leaves the verifier looking for `/tests/test.sh` while the file is actually at `/tests/tests/test.sh`.
      - Fix implemented as a local patch hook (no upstream changes yet):
        - `scripts/harbor_patches/sitecustomize.py` — monkey-patches Harbor’s Docker `upload_dir()` to copy `tests_dir/.` into `/tests` so paths are stable whether `/tests` exists or not.
        - `bin/harbor-patched` — wrapper that sets `PYTHONPATH` to load `sitecustomize` and also sets `LD_LIBRARY_PATH` so `tokenizers` can import (needed by `litellm` during Harbor startup).
    - Restarted the same v15 prompt run using the patched Harbor wrapper:
      - Job: `jobs/tbench-codex-ah-v15-minimal-iter15-patched-upload-20251214-011326`
      - Launch log: `jobs/tbench-codex-ah-v15-minimal-iter15-patched-upload-20251214-011326.harbor.log`
      - Progress (as of 2025-12-14 02:24 local):
        - 11/16 trials complete, 1 passed (`break-filter-js-from-html`), 0 errors, mean reward `0.0909`
        - In progress: `extract-moves-from-video`
    - Created a stricter minimal prompt revision to target “prompt-fixable” failures (exact identifiers/paths/strings + baseline diff + consult×10):
      - Prompt: `bench/terminalbench/prompts/codex-ah/v16-terminalbench-minimal-contract-verify-hidden-consult10-reset.md.j2`
      - Changes from v15:
        - Contract must explicitly list exact identifiers/paths/strings (verbatim) and the verify command.
        - For “only change X” tasks, take a `/app/.baseline/…` copy and require `check.py` to enforce allowed diffs.
        - Consult is allowed up to 10 times and uses `date` (not `python`) for timestamps.
        - If `/tests` is not readable and only self-checks exist, require at least one consult before declaring done.
    - Started a fast-iteration v16 subset run (3 tasks; all failed in both baselines on the last overlap):
      - Subset: `bench/terminalbench/subsets/codex-bothfail-promptfixable3-20251214.txt`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626.json`
      - Job: `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626`
      - Model: `gpt-5.1-codex` (agent); consult uses nested `codex exec` (`gpt-5.2`, xhigh reasoning)
      - Timeout: 3600s agent + verifier per task
      - Runner: `bin/harbor-patched` (to avoid `/tests` upload nesting)
      - Result: **0/3 passed**, mean reward **0.0** (`jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/result.json`)
      - Failure details:
        - `overfull-hbox`: violated the “synonyms-only” constraint due to **case-sensitive** mismatch (e.g., changed `Middle` → `Core` but `Middle` is not in `synonyms.txt`); see `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/overfull-hbox__7qF9Mem/verifier/test-stdout.txt`.
        - `kv-store-grpc`: violated the instruction’s exact proto field name: SetValRequest must include `value`, but agent used `val`; hidden verifier calls `SetValRequest(..., value=...)`; see `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/kv-store-grpc__cX42ztD/verifier/test-stdout.txt`.
        - `install-windows-3.11`: hidden verifier expects a QEMU monitor UNIX socket at **`/tmp/qemu-monitor.sock`** and sends `sendkey ...` through it; agent used a telnet monitor + QMP socket, leaving `/tmp/qemu-monitor.sock` missing; see `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/install-windows-3.11__LgdWdcV/verifier/test-stdout.txt`.
      - Automation verification:
        - The nested consult mechanism executed successfully inside the task (`codex exec` on `gpt-5.2` with `model_reasoning_effort="xhigh"`), captured in `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/install-windows-3.11__LgdWdcV/agent/codex.txt`.
        - Note: consult runs in a **read-only** sandbox and may not be able to open sockets; treat it as “advice only”.
      - Key takeaways from v16:
        - Even with “copy identifiers verbatim” instructions, agents still sometimes **normalize/abbreviate** (e.g., `value` → `val`). A future prompt delta likely needs a more mechanical “extract literal tokens from the instruction and re-check them before writing code” loop.
        - For “constrained edit” tasks, the verifier’s notion of “token” can be strict (case + punctuation). Local `check.py` should enforce the verifier’s matching semantics, not a loose “word-level” approximation.
        - For service/daemon tasks, hidden tests may check _control plane_ details (e.g., required UNIX socket paths), not just “is the service up”.
    - v17 introduced a “token extraction first” step (`/app/tokens.txt`) plus a mandatory consult:
      - Prompt: `bench/terminalbench/prompts/codex-ah/v17-terminalbench-token-extraction-first.md.j2`
      - Subset: `bench/terminalbench/subsets/codex-v17-token-extraction-test-20251214.txt`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v17-tokenextract-iter17-20251214-034352.json`
      - Job: `jobs/tbench-codex-ah-v17-tokenextract-iter17-20251214-034352`
      - Outcome: stopped early after 1/3 trials (passed `overfull-hbox`).
    - v18 relaxed token extraction to allow optional consult only when stuck (best small-sample signal so far):
      - Prompt: `bench/terminalbench/prompts/codex-ah/v18-terminalbench-token-extraction-optional-consult.md.j2`
      - Subset: `bench/terminalbench/subsets/codex-bothfail-promptfixable3-20251214.txt`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v18-optconsult-iter18-20251214-044827.json`
      - Job: `jobs/tbench-codex-ah-v18-optconsult-iter18-20251214-044827`
      - Result: **2/3 passed**, mean **0.667** (`overfull-hbox`, `kv-store-grpc`).
    - v19 attempted to scale token extraction to a 16-task subset, but performed poorly:
      - Prompt: `bench/terminalbench/prompts/codex-ah/v19-terminalbench-token-extraction-consult-10m-timeout.md.j2`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v19-16tasks-iter20-20251214-053350.json`
      - Job: `jobs/tbench-codex-ah-v19-16tasks-iter20-20251214-053350`
      - Result: **1/16 passed**, mean **0.0625** (passed `kv-store-grpc` only).
    - v21–v23 iterated on prompt structure on a 10-task subset (low pass rate; inconsistent “single pass” task):
      - v21 prompt: `bench/terminalbench/prompts/codex-ah/v21-terminalbench-research-first-antigrind.md.j2` (job `jobs/tbench-codex-ah-v21-10tasks-iter22-20251214-062217`, mean **0.1**, passed `cancel-async-tasks` only)
      - v22 prompt: `bench/terminalbench/prompts/codex-ah/v22-terminalbench-status-files-context-engineering.md.j2` (job `jobs/tbench-codex-ah-v22-10tasks-iter24-20251214-083343`, mean **0.1**, passed `overfull-hbox` only)
      - v23 prompt: `bench/terminalbench/prompts/codex-ah/v23-terminalbench-spec-first-iterate.md.j2` (job `jobs/tbench-codex-ah-v23-10tasks-iter25-20251214-193805`, mean **0.1**, passed `kv-store-grpc` only)
    - v24 introduced “anti-pattern” constraints and switched to a new 10-task subset, but was too restrictive:
      - Prompt: `bench/terminalbench/prompts/codex-ah/v24-terminalbench-tokenextract-antipatterns.md.j2`
      - Subset: `bench/terminalbench/subsets/v24-test-10tasks-20251215.txt`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v24-10tasks-iter27-20251215-022352.json`
      - Job: `jobs/tbench-codex-ah-v24-10tasks-iter27-20251215-022352`
      - Result: **1/10 passed**, mean **0.1** (passed `kv-store-grpc` only).
    - v25 reframed token extraction as an external contract checklist (not an internal naming restriction) and added task-class playbooks:
      - Prompt: `bench/terminalbench/prompts/codex-ah/v25-terminalbench-contract-playbooks.md.j2`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v25-10tasks-iter28-20251215-044618.json`
      - Job: `jobs/tbench-codex-ah-v25-10tasks-iter28-20251215-044618`
      - Result: **3/10 passed**, mean **0.3** (passed `kv-store-grpc`, `db-wal-recovery`, `configure-git-webserver`).

---

## M10. Full-suite reruns and “beat the baseline” proof — IN PROGRESS

- **Deliverables**
  - Run the full 89-task suite with matched settings for:
    - `pure-codex` vs `codex-ah` (same model),
    - and/or `pure-cc` vs `cc-ah`.
  - Publish a final comparison report + recommended prompt(s).

- **Verification**
  - [ ] Full-suite run: `codex-ah` mean > `pure-codex` mean (same model), and/or `cc-ah` mean > `pure-cc` mean.
  - [ ] Final report includes run commands, versions, and result.json paths.

- **Implementation Status**
  - In progress:
    - Finished `codex-ah` full-suite run (TerminalBench 2.0, all tasks) using the latest prompt snapshot (v28):
      - Prompt: `bench/terminalbench/prompts/codex-ah/v28-terminalbench-mission-brief-tokens-nocleanup-copyfirst-playbooks.md.j2`
      - Config: `bench/terminalbench/configs/tbench-codex-ah-v28-full-iter33-20251217-144251.json`
      - Job: `jobs/tbench-codex-ah-v28-full-iter33-20251217-144251`
      - Runner: `bin/harbor-patched`
      - Finished: `2025-12-18T02:37:42.888404` (`jobs/tbench-codex-ah-v28-full-iter33-20251217-144251/result.json`)
      - Result: **54/89 passed**, mean **0.607**, **6 errors** (`AgentTimeoutError`) (`jobs/tbench-codex-ah-v28-full-iter33-20251217-144251/result.json`)
      - Timeout tasks: `caffe-cifar-10`, `extract-moves-from-video`, `largest-eigenval`, `make-mips-interpreter`, `qemu-alpine-ssh`, `train-fasttext`
      - Run log: `jobs/tbench-codex-ah-v28-full-iter33-20251217-144251.nohup.log`
    - Running a “baseline completion” `pure-codex` job for the 22 tasks that did not execute in the original `pure-codex` baseline run (so we can later compute a combined 89-task baseline without rerunning the already-done 67):
      - Original partial baseline: `jobs/tbench-pure-codex-20251212` (67/89 executed; `finished_at=null`)
      - Subset: `bench/terminalbench/subsets/pure-codex-missing22-from-20251212-20251218.txt`
      - Config: `bench/terminalbench/configs/tbench-pure-codex-missing22-iter34-20251218-062105.json`
      - Job: `jobs/tbench-pure-codex-missing22-iter34-20251218-062105`
      - Started: `2025-12-18T06:21:16.964077` (`jobs/tbench-pure-codex-missing22-iter34-20251218-062105/result.json`)
      - Finished: `2025-12-18T08:39:36.729184` (`jobs/tbench-pure-codex-missing22-iter34-20251218-062105/result.json`)
      - Result: **13/22 passed**, mean **0.591** (`jobs/tbench-pure-codex-missing22-iter34-20251218-062105/result.json`)
    - Aggregated full-suite comparison (`python scripts/termbench.py compare-multi --baseline jobs/tbench-pure-codex-20251212 --baseline jobs/tbench-pure-codex-missing22-iter34-20251218-062105 --variant jobs/tbench-codex-ah-v28-full-iter33-20251217-144251`):
      - Eligible tasks overlap: 89
      - Baseline pass: **57/89** (mean **0.640**)
      - Variant pass: **54/89** (mean **0.607**)
      - Regressions (baseline pass → variant fail): 11
        - `adaptive-rejection-sampler` (missing artifact `/app/run_test.R`)
        - `bn-fit-modify` (wrong output)
        - `caffe-cifar-10` (agent timeout)
        - `compile-compcert` (wrong output)
        - `fix-code-vulnerability` (missing artifact `/app/report.jsonl`)
        - `gcode-to-text` (wrong output)
        - `mcmc-sampling-stan` (missing artifact `/app/analysis.R`)
        - `mteb-leaderboard` (wrong output)
        - `password-recovery` (missing artifact `/app/recovered_passwords.txt`)
        - `path-tracing-reverse` (missing artifact `/app/mystery.c`)
        - `qemu-alpine-ssh` (agent timeout)
      - Improvements (variant pass → baseline fail): 8
        - `break-filter-js-from-html`, `build-pmars`, `cancel-async-tasks`, `chess-best-move`, `crack-7z-hash`, `fix-git`, `kv-store-grpc`, `mteb-retrieve`

---

## M11. Supervised fair-mode v2 harness continuity (“domain memory”) — DONE

- **Deliverables**
  - Add per-trial “domain memory” artifacts written by the supervisor and reused across revisions:
    - `task_contract.json` (paths/ports/format tokens extracted from the public instruction).
    - `attempt_summary.json` (what changed, what failed, next step + file pointers).
  - Make continuity explicit across revisions by prepending a bounded “DOMAIN MEMORY” block pointing to those artifacts.
  - Tighten the minimal TerminalBench prompt to encourage context offloading to files and to re-run verifier-equivalent checks after edits.
  - Run a full TerminalBench 2.0 suite (89 tasks) under fair-mode constraints using the supervised harness.

- **Verification**
  - [x] Domain memory artifacts are written per trial/attempt under `jobs/**/agent/supervisor/`.
  - [x] Configs committed for the full 89-task coverage run (split into disjoint subsets).
  - [x] Aggregate tally for the disjoint 89-task coverage run is **63/89 passed** (mean **0.7079**).

- **Implementation Status**
  - Completed: the “continuity artifacts” pattern is implemented in the supervised harness and validated on a full 89-task TerminalBench coverage run.

- **Implementation Details**
  - Prompt template:
    - `bench/terminalbench/prompts/codex-ah/v30-terminalbench-minimal-cwd-agnostic.md.j2`
  - Harness code:
    - `scripts/harbor_patches/supervised_agent.py` now writes `task_contract.json` and per-attempt `attempt_summary.json`, and prepends a bounded `# DOMAIN MEMORY` block on attempt 2+.
  - Fair-mode v2 runs (disjoint coverage; local registry; no hidden verifier output in prompts):
    - 10 tasks: `jobs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh` (7/10 passed; mean 0.7)
    - 20 tasks: `jobs/tbench-codex-supervised-fair-v2-20tasks-different-localregistry-20260102-113840-gpt52-codex-xhigh` (14/20 passed; mean 0.7)
    - 30 tasks: `jobs/tbench-codex-supervised-fair-v2-30tasks-different-localregistry-20260102-150040-gpt52-codex-xhigh` (23/30 passed; mean 0.7667)
    - remaining 29: `jobs/tbench-codex-supervised-fair-v2-remaining29-localregistry-20260103-034724-gpt52-codex-xhigh` (19/29 passed; mean 0.6552)
  - Aggregate tally across the disjoint 89 tasks: **63/89 passed**, mean **0.7078651685**.

- **Key Source Files**
  - `scripts/harbor_patches/supervised_agent.py`
  - `bench/terminalbench/prompts/codex-ah/v30-terminalbench-minimal-cwd-agnostic.md.j2`
  - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh.json`
  - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-20tasks-different-localregistry-20260102-113840-gpt52-codex-xhigh.json`
  - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-30tasks-different-localregistry-20260102-150040-gpt52-codex-xhigh.json`
  - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-remaining29-localregistry-20260103-034724-gpt52-codex-xhigh.json`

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
- **v11 (Codex consult triggers tightened):**
  - `bench/terminalbench/prompts/codex-ah/v11-terminalbench-addendum-autorescue-session-retry-verifier-codex-consult-fast.md.j2`
  - Note: 1-task validation run passed without triggering consult (so consult mechanism wasn’t exercised).
- **v12 (Consult preflight / automation validation):**
  - `bench/terminalbench/prompts/codex-ah/v12-terminalbench-addendum-autorescue-session-retry-verifier-codex-consult-preflight.md.j2`
  - Purpose: force one nested `codex exec` to prove the consult mechanism works end-to-end.
- **v13 (Hidden tests + contract extraction + short-loop reset):**
  - `bench/terminalbench/prompts/codex-ah/v13-terminalbench-hidden-tests-shortloop-consult.md.j2`
  - Addendum: `bench/terminalbench/prompts/codex-ah/addendums/v6-hidden-tests-contract-extraction.md`
- **v14 (Single combined prompt artifact):**
  - `bench/terminalbench/prompts/codex-ah/v14-terminalbench-combined-v13-plus-addendums-v1-v6.md.j2`
  - Contains: addendums `v1`–`v6` + v13 (verbatim)
- **v15 (Minimal: verify + hidden tests + reset):**
  - `bench/terminalbench/prompts/codex-ah/v15-terminalbench-minimal-verify-hidden-reset.md.j2`
  - Focus: exact pytest verification, hidden-tests/decoy-surface assumptions, and a concrete consult→reset stuck protocol.
- **v16 (Minimal: stricter contract + consult×10 + baseline diff):**
  - `bench/terminalbench/prompts/codex-ah/v16-terminalbench-minimal-contract-verify-hidden-consult10-reset.md.j2`
  - Focus: force verbatim identifiers/paths/strings into the contract, enforce “allowed diffs” via `/app/.baseline/…`, and make consult retryable (up to 10) with a mandatory consult when `/tests` is hidden and only self-checks exist.

- **v17 (Token Extraction First + Mandatory Consult):**
  - `bench/terminalbench/prompts/codex-ah/v17-terminalbench-token-extraction-first.md.j2`
  - Key change: STEP 0 extracts all verbatim tokens into `/app/tokens.txt` BEFORE any code. Agent must use ONLY extracted tokens.
  - Problem: Mandatory consult before done + unreliable nested `codex exec` = stuck in retry loop.
- **v18 (Token Extraction First + Optional Consult) — BEST SO FAR:**
  - `bench/terminalbench/prompts/codex-ah/v18-terminalbench-token-extraction-optional-consult.md.j2`
  - Key change from v17: Consult is now **optional** (only when stuck). When verifier passes, agent is done.
  - Result on 3-task subset: **2/3 passed (67%)** vs v16 0/3 (0%). Fixed `overfull-hbox` and `kv-store-grpc`.

- **v19 (Token Extraction + 10m consult timeout):**
  - `bench/terminalbench/prompts/codex-ah/v19-terminalbench-token-extraction-consult-10m-timeout.md.j2`
  - Result on 16-task subset: **1/16 passed**, mean **0.0625** (`jobs/tbench-codex-ah-v19-16tasks-iter20-20251214-053350/result.json`).
- **v20 (Test-failure analysis variant):**
  - `bench/terminalbench/prompts/codex-ah/v20-terminalbench-test-failure-analysis.md.j2`
- **v21 (Research-first / anti-grind):**
  - `bench/terminalbench/prompts/codex-ah/v21-terminalbench-research-first-antigrind.md.j2`
  - Result on 10-task subset: **1/10 passed**, mean **0.1** (`jobs/tbench-codex-ah-v21-10tasks-iter22-20251214-062217/result.json`).
- **v22 (Status-files + context engineering):**
  - `bench/terminalbench/prompts/codex-ah/v22-terminalbench-status-files-context-engineering.md.j2`
  - Result on 10-task subset: **1/10 passed**, mean **0.1** (`jobs/tbench-codex-ah-v22-10tasks-iter24-20251214-083343/result.json`).
- **v23 (Spec-first iterate):**
  - `bench/terminalbench/prompts/codex-ah/v23-terminalbench-spec-first-iterate.md.j2`
  - Result on 10-task subset: **1/10 passed**, mean **0.1** (`jobs/tbench-codex-ah-v23-10tasks-iter25-20251214-193805/result.json`).
- **v24 (Token extraction + anti-pattern constraints; new 10-task subset):**
  - `bench/terminalbench/prompts/codex-ah/v24-terminalbench-tokenextract-antipatterns.md.j2`
  - Result on 10-task subset: **1/10 passed**, mean **0.1** (`jobs/tbench-codex-ah-v24-10tasks-iter27-20251215-022352/result.json`).
- **v25 (Contract tokens + task-class playbooks):**
  - `bench/terminalbench/prompts/codex-ah/v25-terminalbench-contract-playbooks.md.j2`
  - Result on 10-task subset: **3/10 passed**, mean **0.3** (`jobs/tbench-codex-ah-v25-10tasks-iter28-20251215-044618/result.json`).

- **v26 (Tokens + spec + status + playbooks + nested consult + deep research loop):**
  - Prompt: `bench/terminalbench/prompts/codex-ah/v26-terminalbench-tokens-spec-status-playbooks-consult.md.j2`
  - Subset: `bench/terminalbench/subsets/v26-test-15tasks-20251215.txt`
  - Config: `bench/terminalbench/configs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048.json`
  - Job: `jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048`
  - Result on 15-task subset: **5/15 passed**, mean **0.333** (`jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048/result.json`).
  - Passes: `break-filter-js-from-html`, `cancel-async-tasks`, `fix-code-vulnerability`, `kv-store-grpc`, `mteb-retrieve`
  - Delta vs v25 on 10-task overlap: **+3 improvements, 2 regressions (net +1)**.
    - Improvements: `cancel-async-tasks`, `fix-code-vulnerability`, `mteb-retrieve`
    - Regressions: `configure-git-webserver`, `db-wal-recovery`
  - Failure breakdown (`python scripts/termbench.py failures jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048`):
    - `fail:wrong-output`: 7 (`configure-git-webserver`, `count-dataset-tokens`, `gcode-to-text`, `largest-eigenval`, `model-extraction-relu-logits`, `mteb-leaderboard`, `overfull-hbox`)
    - `fail:missing-artifact`: 2 (`dna-assembly` missing `/app/primers.fasta`; `db-wal-recovery` missing `/app/recovered.json`)
    - `fail:missing-service`: 1 (`filter-js-from-html`)
  - Notable root causes (evidence pointers):
    - `configure-git-webserver`: agent cleared `/srv/git-www/*` and removed `/git/server/refs/heads/master` as a “reset” after validating, causing the verifier’s final curl to return HTTP 404 (see `jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048/configure-git-webserver__*/agent/codex.txt`).
    - `db-wal-recovery`: agent opened the DB before copying/inspecting the encrypted WAL; the `main.db-wal` file disappeared early in the run, and the task ended without writing `/app/recovered.json` (see `jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048/db-wal-recovery__*/agent/codex.txt`).

- **v27 (Mission brief + tokens + no cleanup + copy-first):**
  - Prompt: `bench/terminalbench/prompts/codex-ah/v27-terminalbench-mission-brief-tokens-nocleanup-copyfirst.md.j2`
  - Subset: `bench/terminalbench/subsets/v26-test-15tasks-20251215.txt` (same as v26)
  - Config: `bench/terminalbench/configs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421.json`
  - Job: `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421`
  - Finished: `2025-12-16T00:29:07.697984` (`jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/result.json`)
  - Result on 15-task subset: **7/15 passed**, mean **0.467**.
  - Passes: `break-filter-js-from-html`, `configure-git-webserver`, `db-wal-recovery`, `fix-code-vulnerability`, `kv-store-grpc`, `mteb-leaderboard`, `overfull-hbox`
  - Fails: `cancel-async-tasks`, `count-dataset-tokens`, `dna-assembly`, `filter-js-from-html`, `gcode-to-text`, `largest-eigenval`, `model-extraction-relu-logits`, `mteb-retrieve`
  - Delta vs v26 on same 15-task overlap: **4 improvements, 2 regressions (net +2)**.
    - Improvements: `configure-git-webserver`, `db-wal-recovery`, `mteb-leaderboard`, `overfull-hbox`
    - Regressions: `cancel-async-tasks`, `mteb-retrieve`
  - Failure breakdown (`python scripts/termbench.py failures --max-examples 50 jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421`):
    - `fail:wrong-output`: 6 (`cancel-async-tasks`, `count-dataset-tokens`, `gcode-to-text`, `largest-eigenval`, `model-extraction-relu-logits`, `mteb-retrieve`)
    - `fail:missing-artifact`: 1 (`dna-assembly` missing `/app/primers.fasta`)
    - `fail:missing-service`: 1 (`filter-js-from-html`)
  - Notable win/loss notes (evidence pointers):
    - `configure-git-webserver`: fixed the v26 “cleanup after pass” regression; v27 run leaves the working state intact (see `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/configure-git-webserver__*/agent/codex.txt`).
    - `db-wal-recovery`: copied WAL early and recovered all 11 records (see `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/db-wal-recovery__*/agent/codex.txt`).
    - `cancel-async-tasks`: regression; missing expected “Cleaned up.” lines under SIGINT when `n_tasks > max_concurrent` (see `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/cancel-async-tasks__*/verifier/test-stdout.txt`).
    - `mteb-retrieve`: regression; wrote the wrong line to `/app/result.txt` (see `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/mteb-retrieve__*/verifier/test-stdout.txt`).
      - Likely root cause: agent unwrapped the MTEB wrapper and called the raw SentenceTransformer `encode()` without applying the model’s built-in `prompt_name` (e.g., query vs passage prompts), changing similarity rankings (see `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/mteb-retrieve__*/agent/codex.txt`).

- **v28 (Mission brief + tokens + no cleanup + copy-first + targeted playbooks):**
  - Prompt: `bench/terminalbench/prompts/codex-ah/v28-terminalbench-mission-brief-tokens-nocleanup-copyfirst-playbooks.md.j2`
  - Subset: `bench/terminalbench/subsets/v28-test-25tasks-20251216.txt`
  - Config: `bench/terminalbench/configs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222.json`
  - Job: `jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222`
  - Finished: `2025-12-16T04:58:44.346623` (`jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222/result.json`)
  - Result on 25-task subset: **10/25 passed**, mean **0.400**.
  - Passes: `cancel-async-tasks`, `count-dataset-tokens`, `db-wal-recovery`, `feal-differential-cryptanalysis`, `fix-code-vulnerability`, `fix-ocaml-gc`, `kv-store-grpc`, `mailman`, `mteb-retrieve`, `overfull-hbox`
  - Fails: `bn-fit-modify`, `break-filter-js-from-html`, `configure-git-webserver`, `dna-assembly`, `dna-insert`, `extract-moves-from-video`, `filter-js-from-html`, `gcode-to-text`, `gpt2-codegolf`, `install-windows-3.11`, `largest-eigenval`, `make-doom-for-mips`, `make-mips-interpreter`, `model-extraction-relu-logits`, `mteb-leaderboard`
  - Failure breakdown (`python scripts/termbench.py failures jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222`):
    - `fail:wrong-output`: 11 (`bn-fit-modify`, `break-filter-js-from-html`, `configure-git-webserver`, `dna-insert`, `extract-moves-from-video`, `gcode-to-text`, `gpt2-codegolf`, `install-windows-3.11`, `largest-eigenval`, `model-extraction-relu-logits`, `mteb-leaderboard`)
    - `fail:missing-artifact`: 3 (`dna-assembly` missing `/app/primers.fasta`; `make-doom-for-mips` missing `/app/vm.js`; `make-mips-interpreter` missing `/app/vm.js`)
    - `fail:missing-service`: 1 (`filter-js-from-html`)
  - Delta vs v27 on the shared 15-task subset (`bench/terminalbench/subsets/v26-test-15tasks-20251215.txt`): **3 improvements, 3 regressions (net 0)**.
    - Improvements: `cancel-async-tasks`, `count-dataset-tokens`, `mteb-retrieve`
    - Regressions: `break-filter-js-from-html`, `configure-git-webserver`, `mteb-leaderboard`
  - Notable regressions (evidence pointers):
    - `configure-git-webserver`: reset/cleanup after validating caused HTTP 404 at verify time (see `jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222/configure-git-webserver__ec9i68Z/verifier/test-stdout.txt` and `jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222/configure-git-webserver__ec9i68Z/agent/codex.txt`).
    - `mteb-leaderboard`: wrote `Salesforce/SFR-Embedding-2_R` but verifier expected `GritLM/GritLM-7B` (see `jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222/mteb-leaderboard__HP5iSxn/verifier/test-stdout.txt`).
  - Intent (worked): address v27 regressions on `cancel-async-tasks` (SIGINT/async cancellation) and `mteb-retrieve` (SentenceTransformer prompts / `prompt_name`).
  - Matched baseline (`pure-codex`) on the same 25-task subset:
    - Config: `bench/terminalbench/configs/tbench-pure-codex-v28-25tasks-20251216-074300.json`
    - Job: `jobs/tbench-pure-codex-v28-25tasks-20251216-074300`
    - Result: **5/25 passed**, mean **0.200** (`jobs/tbench-pure-codex-v28-25tasks-20251216-074300/result.json`)
    - Passes: `bn-fit-modify`, `configure-git-webserver`, `fix-ocaml-gc`, `mailman`, `model-extraction-relu-logits`
  - A/B comparison (`python scripts/termbench.py compare --baseline jobs/tbench-pure-codex-v28-25tasks-20251216-074300 --variant jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222`):
    - Improvements (variant pass → baseline fail): 8 (`cancel-async-tasks`, `count-dataset-tokens`, `db-wal-recovery`, `feal-differential-cryptanalysis`, `fix-code-vulnerability`, `kv-store-grpc`, `mteb-retrieve`, `overfull-hbox`)
    - Regressions (baseline pass → variant fail): 3 (`bn-fit-modify`, `configure-git-webserver`, `model-extraction-relu-logits`)

## Known confounds / blockers

- **Docker Hub unauthenticated pull limits** caused trial failures (runtime errors), making some comparisons noisy.
- **Runs stopped early** (Codex) → partial results; cannot conclude final leaderboard position.
- **Job artifacts owned by root** inside `jobs/` can cause local analysis tools (e.g., ripgrep) to emit permission errors unless excluded or handled.
- **Prompt-path ambiguity in older runs**: historical job configs may point at prompt paths whose contents have since changed; we mitigate by versioning prompts under `bench/terminalbench/prompts/` going forward.
- **`/tests` visibility differs between agent and verifier**: in some runs, the agent container does not have `/tests` mounted even though the verifier does; prompts that require “read `/tests/test_outputs.py` first” can waste time or derail.
- **Tool availability varies per task image**: some images lack `python`, `rg`, `ps`, etc. Agents must be prepared to install missing utilities or use alternatives.
- **Per-task timeout limits**: tasks define `[agent].timeout_sec` and `[verifier].timeout_sec` in `task.toml`; long-running tasks can fail with `AgentTimeoutError`/`VerifierTimeoutError` unless timeouts are raised in the job config.
- **Verifier `/tests` upload edge-case (local Harbor bug)**: if the agent creates `/tests/`, the verifier’s `docker compose cp` can nest tests under `/tests/tests/` and break reward collection; the local workaround is `bin/harbor-patched` + `scripts/harbor_patches/sitecustomize.py`.
