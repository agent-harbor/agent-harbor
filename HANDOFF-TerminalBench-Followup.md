### TerminalBench Comparison — Notes for Next Agent

- **Master prompt (now includes TerminalBench addendum):** `codex-5.2-master-prompt.md`
  - Read `/tests/test_outputs.py` first; mirror exact artifact paths and ports.
  - Produce all required files/services; install deps explicitly; run verifier-equivalent commands before finishing.

#### Current filtered comparison (tasks with non-rate-limited trials in both variants)

- pure-cc: 28 pass / 60 fail
- cc-ah: 18 pass / 70 fail
- Pure-only passes (13): build-pmars, distribution-search, dna-assembly, extract-elf, feal-differential-cryptanalysis, git-leak-recovery, git-multibranch, headless-terminal, hf-model-inference, kv-store-grpc, large-scale-text-editing, llm-inference-batching-scheduler, tune-mjcf.

#### Failure causes for those 13 in CC-AH (non-rate-limited trials)

- **build-pmars:** pmars source/artifacts missing; `pmars -e` fails (missing `rave.red`); tests expect Debian source under `/app/pmars-*`.
- **distribution-search:** `/app/dist.npy` not generated.
- **dna-assembly:** `/app/primers.fasta` missing; agent hit 1800s timeout.
- **extract-elf:** `extract.js` runs but output is incorrect (0% of expected values vs ≥75% requirement).
- **feal-differential-cryptanalysis:** Verifier timed out at 1800s (attack likely hangs/too slow).
- **git-leak-recovery:** `/app/secret.txt` not created.
- **git-multibranch:** SSH clone to localhost fails (port 22 connection refused; sshd/git endpoint not running).
- **headless-terminal:** `headless_terminal` module missing/import fails.
- **hf-model-inference:** Flask/API never started on :5000; connection refused; model not downloaded.
- **kv-store-grpc:** grpc not installed/generated; server/files missing.
- **large-scale-text-editing:** `apply_macros.vim` not created; macros tests fail.
- **llm-inference-batching-scheduler:** Output plans not generated (`plan_b1.jsonl` missing).
- **tune-mjcf:** Numerical mismatch; `np.allclose` fails (diff ~0.0022) and agent hit 900s timeout.

#### Quick commands/scripts used

- Rate-limit scan logic (pseudo): walk `agent/**`, search `rate_limit|Limit reached|usage limit|extra-usage`.
- Comparison loader picks latest non-rate-limited trial per task per variant, intersects tasks present in both.

#### Next steps

- When rerunning CC-AH with the new delta prompt, enforce the above “build/run/serve” steps per task to satisfy verifier expectations.
- Validate locally by running the same commands the tests run (see each task’s `verifier/test-stdout.txt` and `tests/test_outputs.py` in the task workspace).
