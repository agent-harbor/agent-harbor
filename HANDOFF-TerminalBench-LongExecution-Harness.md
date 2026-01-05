# Handoff Prompt — TerminalBench Long-Horizon Harness (Agent Harbor)

You are continuing work in `/home/georgizlatarev/code/repos/agent-harbor` on branch `coding-benchmarks-rebased`.

## Goals

1. Improve TerminalBench performance while staying “fair”:
   - No extra oracle access during the run.
   - No inflated timeouts beyond task defaults.
   - Reviewer uses the same model as implementor.
2. Track progress/results in `specs/Public/TerminalBench-Subset-Run.status.org`.

## Critical constraints (fairness + leakage)

- Do **NOT** read hidden verifier stdout/stderr in:
  - `jobs/**/supervisor_hidden/**`
  - `~/.cache/harbor/tasks/**/tests/`
- Only use allowed signals/logs:
  - `/logs/agent/supervisor/attempt-*/verify-last.txt`
  - `/logs/agent/supervisor/attempt-*/verify-black-box-summary.txt`
  - `/logs/agent/supervisor/attempt-*/verify-test-outputs-summary.txt`
  - job-level `jobs/**/result.json`

Fair-mode settings used in “fair” runs:

- `black_box_verifier=false`
- `override_timeout_sec=null` (no trial timeout override; use task defaults)
- reviewer model == implementor model (currently `gpt-5.1-codex`)

## Key source files

- Harness: `scripts/harbor_patches/supervised_agent.py`
  - Per-trial supervisor that starts Codex in-container (background) and optionally runs local probes.
  - “Black-box verifier” support exists, but must be **disabled** for fair runs (`black_box_verifier=false`).
- Prompts:
  - Fair v2 prompt: `bench/terminalbench/prompts/codex-ah/v30-terminalbench-minimal-cwd-agnostic.md.j2`
- Job configs:
  - Fair v2 mixed 10-task config (cwd-agnostic harness): `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20251231-061500.json`
  - Fair v2 full coverage (89 tasks, disjoint 10+20+30+29; gpt-5.2-codex xhigh):
    - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh.json`
    - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-20tasks-different-localregistry-20260102-113840-gpt52-codex-xhigh.json`
    - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-30tasks-different-localregistry-20260102-150040-gpt52-codex-xhigh.json`
    - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-remaining29-localregistry-20260103-034724-gpt52-codex-xhigh.json`
  - Fair v2 full coverage (89 tasks, split 45+44; gpt-5.2 default):
    - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-half45-localregistry-20260103-gpt52-default-20260103-143354.json`
    - `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-half44-localregistry-20260103-gpt52-default-20260104-032446.json`
- Run/status tracker: `specs/Public/TerminalBench-Subset-Run.status.org`

## Current harness behavior (as implemented)

- Launches implementor via `setsid codex exec --dangerously-bypass-approvals-and-sandbox --json` and monitors `codex.txt` growth.
- Writes per-attempt artifacts under the mounted agent logs:
  - `/logs/agent/supervisor/attempt-XX/instruction.txt`
  - `/logs/agent/supervisor/attempt-XX/codex.txt`
  - `/logs/agent/supervisor/attempt-XX/verify-last.txt`
  - Domain memory (persisted + reused across attempts):
    - `/logs/agent/supervisor/task_contract.json`
    - `/logs/agent/supervisor/attempt-XX/attempt_summary.json`
- Local probes:
  - Derived from task name + instruction; designed to be non-leaky.
  - In fair mode, “weak” probes (e.g. file existence, format-only checks) are marked `required=False` so they don’t trigger early stop or false PASS.
- Timeouts:
  - For tasks with no required probes and `black_box_verifier=false`, the supervisor no longer kills the implementor at `attempt_timeout_sec` / `stall_timeout_sec`; it defers to task-level timeouts.

## Latest completed fair runs

1. Full coverage (89 tasks; disjoint 10+20+30+29) — **gpt-5.2-codex, xhigh**
   - Aggregate: **63/89 passed**, mean **0.7078651685**
   - Job dirs:
     - `jobs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20260102-082903-gpt52-xhigh`
     - `jobs/tbench-codex-supervised-fair-v2-20tasks-different-localregistry-20260102-113840-gpt52-codex-xhigh`
     - `jobs/tbench-codex-supervised-fair-v2-30tasks-different-localregistry-20260102-150040-gpt52-codex-xhigh`
     - `jobs/tbench-codex-supervised-fair-v2-remaining29-localregistry-20260103-034724-gpt52-codex-xhigh`

2. Full coverage (89 tasks; split 45+44) — **gpt-5.2 default**
   - Aggregate: **56/89 passed**, mean **0.6292134831**
   - Job dirs:
     - `jobs/tbench-codex-supervised-fair-v2-half45-localregistry-20260103-gpt52-default-20260103-143354` (31/45 passed; mean 0.6889; `n_errors=2`)
     - `jobs/tbench-codex-supervised-fair-v2-half44-localregistry-20260103-gpt52-default-20260104-032446` (25/44 passed; mean 0.5682; `n_errors=6`)

## Known issues / next improvements (fair, non-leaky)

1. `mteb-leaderboard`:
   - Fair-mode probe is currently format-only (org/model). It does not provide a sharp correctness signal.
   - Desired: compute the “best model as of Aug 2025” from publicly available pinned data and compare equality **without printing the expected value**.
2. `overfull-hbox`:
   - The “protected files unchanged” probe used `python3` for hashing, but the container lacked `python3`, making the probe unreliable.
   - Rewrite probe to use `sha256sum` (or another portable hashing strategy) so it always runs.
3. `make-mips-interpreter` / `extract-moves-from-video`:
   - Both remain hard under default timeouts.
   - Improvements likely come from prompt/strategy changes (faster planning + fast verification loops), not from extra timeouts.

## How to run / monitor jobs

- Start a run (simple, detached):
  - `nohup bin/harbor-patched run --config <config.json> > jobs/<job>.nohup.log 2>&1 & echo $! > jobs/<job>.harbor.pid`
- Monitor:
  - `ps -p $(cat jobs/<job>.harbor.pid) -o pid=,etime=,cmd=`
  - `tail -n 50 jobs/<job>.nohup.log`
- Read results:
  - `cat jobs/<job>/result.json`

When making changes, keep them minimal and document new runs in `specs/Public/TerminalBench-Subset-Run.status.org`.
