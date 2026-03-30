# TerminalBench 89-Task AH Ask Handoff

## Current State

- Branch: `termbench-harness-ah-ask`
- Commit: `e66ac94cd`
- Worktree status when this handoff was written: clean

This branch contains two kinds of changes:

1. The TerminalBench harness files were imported from `origin/coding-benchmarks-rebased`:
   - `bench/terminalbench/`
   - `scripts/termbench.py`
2. The TypeScript loop-driver was extended to support optional headful `ah ask`
   augmentation during:
   - research
   - planning
   - review

## What Was Verified

- `corepack yarn workspace @agent-harbor/loop-driver run test:run`
  - Passed: 4 test files, 22 tests
- `python3 -m py_compile scripts/termbench.py`
  - Passed

Repo-wide Rust / `prek` checks were intentionally skipped.

## Key Files

- Loop-driver `ah ask` CLI/config:
  - `packages/loop-driver/src/cli.ts`
  - `packages/loop-driver/src/types.ts`
- Loop-driver `ah ask` integration logic:
  - `packages/loop-driver/src/ah-ask.ts`
  - `packages/loop-driver/src/strategies/planning.ts`
  - `packages/loop-driver/src/prompts/planning-prompt.ts`
  - `packages/loop-driver/src/driver.ts`
  - `packages/loop-driver/src/dump/recorder.ts`
- Imported TerminalBench harness:
  - `scripts/termbench.py`
  - `bench/terminalbench/configs/`
  - `bench/terminalbench/prompts/`
  - `bench/terminalbench/subsets/`

## Important Constraint

The imported best-scoring full-coverage fair-v2 run was not a single 89-task job.
It was a 4-way disjoint coverage aggregate:

- `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh.json`
- `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-20tasks-different-localregistry-20260102-113840-gpt52-codex-xhigh.json`
- `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-30tasks-different-localregistry-20260102-150040-gpt52-codex-xhigh.json`
- `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-remaining29-localregistry-20260103-034724-gpt52-codex-xhigh.json`

Recorded aggregate result on the source branch:

- `63/89` passed
- mean `0.7078651685`

If the goal is "run the full 89 tasks with the `ah ask` addition", the safest path is
to reuse this 4-config split first, not invent a new single 89-task config unless there
is a strong reason to do so.

## Important Open Question

The imported configs reference:

- `supervised_agent:SupervisedCodexAgent`

That runtime implementation is not present in this repo search. This means the next
agent must confirm where the eval environment resolves that import path and where the
supervised harness launches the long-horizon loop / planning flow.

This matters because the `ah ask` support was added to `packages/loop-driver`, but the
next agent still needs to ensure the TerminalBench execution path actually uses the
loop-driver and passes the new `ahAsk` configuration through to it.

Do not assume the imported config files alone are enough to activate `ah ask`.

## AH Ask Runtime Settings

The intended `ah ask` mode is headful, using the authenticated ChatGPT browser profile.

Use these values unless you discover a better local setup:

- browser profile: `chatgpt-pro`
- service: `chatgpt`
- `ah` binary: `/Users/georgizlatarev/agent-harbor/target/debug/ah`
- Chrome path: `/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`

Relevant environment variables / loop-driver settings:

- `AH_LOOP_DRIVER_AH_ASK_BROWSER_PROFILE=chatgpt-pro`
- `AH_LOOP_DRIVER_AH_ASK_SERVICE=chatgpt`
- `AH_LOOP_DRIVER_AH_ASK_BINARY=/Users/georgizlatarev/agent-harbor/target/debug/ah`
- `AH_LOOP_DRIVER_AH_ASK_CHROMIUM_PATH=/Applications/Google Chrome.app/Contents/MacOS/Google Chrome`

Avoid the old true-headless browser-executable path for ChatGPT. Earlier manual QA showed
it gets blocked on the Cloudflare / "Just a moment..." interstitial, while the headful path
works once the profile is logged in.

## Recommended Restart Plan

1. Check out `termbench-harness-ah-ask` at `e66ac94cd`.
2. Read:
   - `notes/termbench-89-ah-ask-handoff.md`
   - `packages/loop-driver/src/ah-ask.ts`
   - `packages/loop-driver/src/strategies/planning.ts`
   - `scripts/termbench.py`
   - the 4 fair-v2 configs listed above
3. Verify the local ChatGPT browser profile still works with a small manual smoke test:
   - use `target/debug/ah ask --service chatgpt --browser-profile chatgpt-pro ...`
   - prefer headful Chrome via `AH_CHROMIUM_PATH`
4. Locate the actual runtime path for `supervised_agent:SupervisedCodexAgent`.
5. Wire the new loop-driver `ahAsk` options into that path if they are not already passed.
6. Smoke-test on a small config first.
   - Use the 10-task fair-v2 config before spending time on the larger splits.
7. Launch the full 4-way 89-task coverage run.
8. Aggregate and record results with:
   - `scripts/termbench.py list`
   - `scripts/termbench.py compare-multi`
9. Record:
   - per-job result summaries
   - aggregate pass count / mean
   - whether `ah ask` materially improved, regressed, or did nothing

## Candidate Smoke-Test Targets

Start with:

- `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh.json`

Then move to the remaining 20 / 30 / 29 task configs only after the `ah ask` path is
confirmed to be active and stable.

## Notes On Local Tooling

- `scripts/termbench.py` is an analysis / config-generation helper.
- `scripts/run-evals.py` and `docs/Running-Agent-Harbor-Evals.md` document the generic eval
  runner entrypoints.
- The next agent may need to inspect the external eval environment or vendor harness to
  find where the imported Harbor config files are actually executed.

## Prompt For The Restarted Agent

Use this as the first prompt after restart:

```text
You are on branch termbench-harness-ah-ask at commit e66ac94cd.

Context:
- The TerminalBench harness files were imported from coding-benchmarks-rebased.
- The TypeScript loop-driver now supports headful ah ask augmentation in research, planning, and review.
- The best historical full-coverage fair-v2 result was an aggregate 63/89 pass over 4 disjoint configs:
  - bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh.json
  - bench/terminalbench/configs/tbench-codex-supervised-fair-v2-20tasks-different-localregistry-20260102-113840-gpt52-codex-xhigh.json
  - bench/terminalbench/configs/tbench-codex-supervised-fair-v2-30tasks-different-localregistry-20260102-150040-gpt52-codex-xhigh.json
  - bench/terminalbench/configs/tbench-codex-supervised-fair-v2-remaining29-localregistry-20260103-034724-gpt52-codex-xhigh.json

Your goal:
1. Confirm how the TerminalBench runtime resolves supervised_agent:SupervisedCodexAgent and where it launches the long-horizon supervised harness.
2. Ensure that execution path actually uses the loop-driver ahAsk settings:
   - browser profile chatgpt-pro
   - service chatgpt
   - ah binary /Users/georgizlatarev/agent-harbor/target/debug/ah
   - AH_CHROMIUM_PATH=/Applications/Google Chrome.app/Contents/MacOS/Google Chrome
3. Smoke-test the ah ask path on the 10-task fair-v2 config first.
4. If the smoke test is good, run the full 4-way 89-task fair-v2 coverage set.
5. Aggregate and summarize the results, including whether ah ask improved pass rate or review quality.

Constraints:
- Prefer the existing 4-way 89-task split over inventing a new single 89-task config unless necessary.
- Use the headful ChatGPT browser flow, not the old true-headless path.
- Record exact commands, job dirs, and aggregate metrics.
- If the ah ask settings are not actually reaching the supervised runtime, patch that first before launching the full run.
```
