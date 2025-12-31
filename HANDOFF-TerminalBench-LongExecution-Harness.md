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
  - Fair v2 mixed 10-task config: `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20251231-061500.json`
- Run/status tracker: `specs/Public/TerminalBench-Subset-Run.status.org`

## Current harness behavior (as implemented)

- Launches implementor via `setsid codex exec --dangerously-bypass-approvals-and-sandbox --json` and monitors `codex.txt` growth.
- Writes per-attempt artifacts under the mounted agent logs:
  - `/logs/agent/supervisor/attempt-XX/instruction.txt`
  - `/logs/agent/supervisor/attempt-XX/codex.txt`
  - `/logs/agent/supervisor/attempt-XX/verify-last.txt`
- Local probes:
  - Derived from task name + instruction; designed to be non-leaky.
  - In fair mode, “weak” probes (e.g. file existence, format-only checks) are marked `required=False` so they don’t trigger early stop or false PASS.
- Timeouts:
  - For tasks with no required probes and `black_box_verifier=false`, the supervisor no longer kills the implementor at `attempt_timeout_sec` / `stall_timeout_sec`; it defers to task-level timeouts.

Recent key fix (important):

- Commit `fe44ac468`: removed hard `cwd="/app"` assumptions and reduced premature time-slicing when no verifier-equivalent signal is available.

## Latest completed fair run (v2 mixed 10-task subset)

- Supervisor session id: `sup-041d56e77bcf48cf8808ee662c3a52e4`
- Config: `bench/terminalbench/configs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20251231-061500.json`
- Job dir: `jobs/tbench-codex-supervised-fair-v2-10tasks-mixed-localregistry-20251231-061500`
- Result: **mean=0.6 (6/10 pass)**; `n_errors=2` (`jobs/.../result.json`)
  - Pass: `build-pov-ray`, `code-from-image`, `compile-compcert`, `db-wal-recovery`, `kv-store-grpc`, `prove-plus-comm`
  - Fail: `extract-moves-from-video`, `make-mips-interpreter`, `mteb-leaderboard`, `overfull-hbox`
  - Notable: `db-wal-recovery` recorded `AgentTimeoutError` but still achieved reward `1.0` (passed).

This run clears the “beat 57%” target on this specific 10-task subset, while keeping fair-mode constraints.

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

- Start a run (detached):
  - `ah supervisor start --detach --harbor-config <config.json> specs/Public/TerminalBench-Subset-Run.status.org`
- Monitor:
  - `ah supervisor status --json <sup-id>`
- Read results:
  - `cat jobs/<job-name>/result.json`

When making changes, keep them minimal and document new runs in `specs/Public/TerminalBench-Subset-Run.status.org`.
