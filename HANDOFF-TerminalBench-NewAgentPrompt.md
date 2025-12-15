# New Agent Bootstrap Prompt — TerminalBench Prompt Optimization (Agent Harbor)

You are a new coding agent continuing work in the repo at:

- `/home/georgizlatarev/code/repos/agent-harbor`

## Goal

Beat TerminalBench 2.0 mean reward using **Codex + Agent Harbor methodology prompts** (`codex-ah`) while keeping comparisons fair vs `pure-codex` (same model, dataset, and harness settings).

Hard constraints:

- **Never overwrite** old prompts, subsets, configs, or results. Always add new versions/files.
- Treat the verifier as ground truth. Assume `/tests` may be hidden from the agent but visible to the verifier.
- Use `bin/harbor-patched` for TerminalBench runs (local workaround for a Harbor `/tests` upload edge-case).

## First actions (do these before starting anything)

1. Read these files for full context and history:
   - `TerminalBench-Prompt-Optimization.status.md`
   - `HANDOFF-TerminalBench-Comparison.md`
   - `HANDOFF-TerminalBench-Followup.md`
   - `docs/AgentHarbor-SDD-Methodology.md`
2. Check for background benchmark jobs and do not start overlapping runs:
   - `pgrep -af "harbor run" || true`
   - `ls -la jobs/*.harbor.pid 2>/dev/null || true`
   - For any pidfile, confirm with `ps -p <pid> -o pid,etime,cmd || true`
3. If a job is running and you need to stop it:
   - `kill "$(cat jobs/<job>.harbor.pid)"`

Current state (at time of writing): no `harbor run` processes are running, but old `jobs/*.harbor.pid` files exist and may be stale. Always trust `ps`, not the pidfile alone.

## Where the benchmark artifacts live

- Prompt templates: `bench/terminalbench/prompts/`
- Subsets (task lists): `bench/terminalbench/subsets/`
- Generated configs: `bench/terminalbench/configs/`
- Run outputs: `jobs/<job_name>/`
- Analysis tooling: `scripts/termbench.py`

## Latest concrete results (most important recent signal)

v25 10-task subset run (finished):

- Prompt: `bench/terminalbench/prompts/codex-ah/v25-terminalbench-contract-playbooks.md.j2`
- Subset: `bench/terminalbench/subsets/v24-test-10tasks-20251215.txt`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v25-10tasks-iter28-20251215-044618.json`
- Job: `jobs/tbench-codex-ah-v25-10tasks-iter28-20251215-044618`
- Result: mean reward `0.30` (`jobs/tbench-codex-ah-v25-10tasks-iter28-20251215-044618/result.json`)
- Passed: `kv-store-grpc`, `db-wal-recovery`, `configure-git-webserver`
- Failed: `cancel-async-tasks`, `fix-code-vulnerability`, `count-dataset-tokens`, `gcode-to-text`, `mteb-leaderboard`, `mteb-retrieve`, `overfull-hbox`

v24 comparison on the same 10-task subset:

- Prompt: `bench/terminalbench/prompts/codex-ah/v24-terminalbench-tokenextract-antipatterns.md.j2`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v24-10tasks-iter27-20251215-022352.json`
- Job: `jobs/tbench-codex-ah-v24-10tasks-iter27-20251215-022352`
- Result: mean reward `0.10` (passed `kv-store-grpc` only)

Older signal: v16 “prompt-fixable 3” subset run (finished, all failed):

- Prompt: `bench/terminalbench/prompts/codex-ah/v16-terminalbench-minimal-contract-verify-hidden-consult10-reset.md.j2`
- Subset: `bench/terminalbench/subsets/codex-bothfail-promptfixable3-20251214.txt`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626.json`
- Job: `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626`
- Result: mean reward `0.0` (`jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/result.json`)

Failure breakdown:

- `overfull-hbox`: synonym replacement constraints are **case-sensitive**; agent made an illegal substitution. See `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/overfull-hbox__7qF9Mem/verifier/test-stdout.txt`.
- `kv-store-grpc`: instruction requires SetValRequest field name **`value`**, but agent used `val`; verifier uses `SetValRequest(..., value=...)`. See `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/kv-store-grpc__cX42ztD/verifier/test-stdout.txt`.
- `install-windows-3.11`: hidden verifier expects QEMU monitor UNIX socket at **`/tmp/qemu-monitor.sock`** for `sendkey ...` via `socat`. See `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/install-windows-3.11__LgdWdcV/verifier/test-stdout.txt`.

Automation validation:

- The nested “consult smarter model” command did execute in-task (gpt-5.2 xhigh). See `jobs/tbench-codex-ah-v16-promptfixable3-iter16-20251214-030626/install-windows-3.11__LgdWdcV/agent/codex.txt`.
- Consult runs in a restrictive sandbox; treat it as advice, not a place to run socket/network checks.

## Known harness pitfalls / required local workaround

- If an agent creates `/tests` inside the container, Docker `cp` semantics can cause verifier tests to land at `/tests/tests/...` and break reward collection.
- Local workaround is implemented in:
  - `scripts/harbor_patches/sitecustomize.py`
  - `bin/harbor-patched`

## Runbook for starting a new subset run (do not reuse old files)

1. Create a new prompt template file under `bench/terminalbench/prompts/codex-ah/` (new version).
2. Create a new subset file under `bench/terminalbench/subsets/` (new name).
3. Generate a config:

```bash
python scripts/termbench.py make-config \
  --agent codex \
  --job-name-prefix <new_job_prefix> \
  --model-name gpt-5.1-codex \
  --prompt-template <path_to_new_prompt_template> \
  --tasks-file <path_to_new_subset_file> \
  --explicit-tasks \
  --timeout-sec 3600
```

4. Run it (patched runner):

```bash
bin/harbor-patched run --config bench/terminalbench/configs/<job_name>.json
```

5. Summarize results in `TerminalBench-Prompt-Optimization.status.md` with exact file pointers.
