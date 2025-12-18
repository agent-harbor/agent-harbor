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

Current state:

- FINISHED: `jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222` — **10/25 passed**, mean **0.400** (`jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222/result.json`)
- FINISHED: `jobs/tbench-codex-ah-v28-full-iter33-20251217-144251` — **54/89 passed**, mean **0.607**, 6 timeouts (`jobs/tbench-codex-ah-v28-full-iter33-20251217-144251/result.json`)
  - Timeout tasks: `caffe-cifar-10`, `extract-moves-from-video`, `largest-eigenval`, `make-mips-interpreter`, `qemu-alpine-ssh`, `train-fasttext`
- The `.harbor.pid` file is now stale; always trust `ps`, not pidfiles alone.
- FINISHED: `jobs/tbench-pure-codex-missing22-iter34-20251218-062105` — baseline completion run for the 22 tasks that did not execute in the original `pure-codex` baseline (`jobs/tbench-pure-codex-20251212`)
  - Config: `bench/terminalbench/configs/tbench-pure-codex-missing22-iter34-20251218-062105.json`
  - Subset: `bench/terminalbench/subsets/pure-codex-missing22-from-20251212-20251218.txt`
  - Started: `2025-12-18T06:21:16.964077` (`jobs/tbench-pure-codex-missing22-iter34-20251218-062105/result.json`)
  - Finished: `2025-12-18T08:39:36.729184` (`jobs/tbench-pure-codex-missing22-iter34-20251218-062105/result.json`)
  - Result: **13/22 passed**, mean **0.591** (`jobs/tbench-pure-codex-missing22-iter34-20251218-062105/result.json`)
- Aggregated full-suite baseline vs v28 full-suite (`python scripts/termbench.py compare-multi --baseline jobs/tbench-pure-codex-20251212 --baseline jobs/tbench-pure-codex-missing22-iter34-20251218-062105 --variant jobs/tbench-codex-ah-v28-full-iter33-20251217-144251`):
  - Baseline pass: **57/89** (mean **0.640**)
  - `codex-ah` v28 full-suite pass: **54/89** (mean **0.607**)
  - Regressions: 11; Improvements: 8

## Where the benchmark artifacts live

- Prompt templates: `bench/terminalbench/prompts/`
- Subsets (task lists): `bench/terminalbench/subsets/`
- Generated configs: `bench/terminalbench/configs/`
- Run outputs: `jobs/<job_name>/`
- Analysis tooling: `scripts/termbench.py`

## Latest concrete results (most important recent signal)

v28 full-suite run (finished; matched baseline aggregation indicates v28 is behind baseline):

- Prompt: `bench/terminalbench/prompts/codex-ah/v28-terminalbench-mission-brief-tokens-nocleanup-copyfirst-playbooks.md.j2`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v28-full-iter33-20251217-144251.json`
- Job: `jobs/tbench-codex-ah-v28-full-iter33-20251217-144251`
- Result: **54/89 passed**, mean **0.607**, 6 timeouts (`jobs/tbench-codex-ah-v28-full-iter33-20251217-144251/result.json`)
- Run log: `jobs/tbench-codex-ah-v28-full-iter33-20251217-144251.nohup.log`

v27 15-task subset run (finished):

- Prompt: `bench/terminalbench/prompts/codex-ah/v27-terminalbench-mission-brief-tokens-nocleanup-copyfirst.md.j2`
- Subset: `bench/terminalbench/subsets/v26-test-15tasks-20251215.txt`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421.json`
- Job: `jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421`
- Result: **7/15 passed**, mean **0.467** (`jobs/tbench-codex-ah-v27-15tasks-iter30-20251215-225421/result.json`)
- Improvements vs v26: `configure-git-webserver`, `db-wal-recovery`, `mteb-leaderboard`, `overfull-hbox`
- Regressions vs v26: `cancel-async-tasks`, `mteb-retrieve`

v26 15-task subset run (baseline for v27 comparison):

- Prompt: `bench/terminalbench/prompts/codex-ah/v26-terminalbench-tokens-spec-status-playbooks-consult.md.j2`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048.json`
- Job: `jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048`
- Result: **5/15 passed**, mean **0.333** (`jobs/tbench-codex-ah-v26-15tasks-iter29-20251215-201048/result.json`)
- Passes: `break-filter-js-from-html`, `cancel-async-tasks`, `fix-code-vulnerability`, `kv-store-grpc`, `mteb-retrieve`

Latest run: v28 25-task subset (broader coverage, finished):

- Prompt: `bench/terminalbench/prompts/codex-ah/v28-terminalbench-mission-brief-tokens-nocleanup-copyfirst-playbooks.md.j2`
- Subset: `bench/terminalbench/subsets/v28-test-25tasks-20251216.txt`
- Config: `bench/terminalbench/configs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222.json`
- Job: `jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222`
- Result: **10/25 passed**, mean **0.400** (`jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222/result.json`)
- Passes: `cancel-async-tasks`, `count-dataset-tokens`, `db-wal-recovery`, `feal-differential-cryptanalysis`, `fix-code-vulnerability`, `fix-ocaml-gc`, `kv-store-grpc`, `mailman`, `mteb-retrieve`, `overfull-hbox`
- Failure breakdown (`python scripts/termbench.py failures jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222`):
  - `fail:wrong-output`: 11 (`bn-fit-modify`, `break-filter-js-from-html`, `configure-git-webserver`, `dna-insert`, `extract-moves-from-video`, `gcode-to-text`, `gpt2-codegolf`, `install-windows-3.11`, `largest-eigenval`, `model-extraction-relu-logits`, `mteb-leaderboard`)
  - `fail:missing-artifact`: 3 (`dna-assembly` missing `/app/primers.fasta`; `make-doom-for-mips` missing `/app/vm.js`; `make-mips-interpreter` missing `/app/vm.js`)
  - `fail:missing-service`: 1 (`filter-js-from-html`)
- Matched baseline (`pure-codex`) on the same 25-task subset:
  - Config: `bench/terminalbench/configs/tbench-pure-codex-v28-25tasks-20251216-074300.json`
  - Job: `jobs/tbench-pure-codex-v28-25tasks-20251216-074300`
  - Result: **5/25 passed**, mean **0.200** (`jobs/tbench-pure-codex-v28-25tasks-20251216-074300/result.json`)
  - A/B compare: `python scripts/termbench.py compare --baseline jobs/tbench-pure-codex-v28-25tasks-20251216-074300 --variant jobs/tbench-codex-ah-v28-25tasks-iter31-20251216-012222`
    - Improvements (variant pass → baseline fail): 8
    - Regressions (baseline pass → variant fail): 3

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
  --prompt-template <path_to_new_prompt_template> \
  --tasks-file <path_to_new_subset_file>
```

4. Run it (patched runner):

```bash
bin/harbor-patched run --config bench/terminalbench/configs/<job_name>.json
```

5. Summarize results in `TerminalBench-Prompt-Optimization.status.md` with exact file pointers.

## tmux reminder

- New session: `tmux new -s <name>`
- Attach: `tmux a -t <name>`
- List: `tmux ls`
- Detach: `Ctrl-b d`
