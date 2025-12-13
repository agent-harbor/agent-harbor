# Addendum (v2) — Verifier-As-Tests Discipline

For benchmark tasks, treat the benchmark verifier as your test suite.

## Rules

- Identify the exact verification the benchmark will run (files/paths, ports/services, commands, thresholds).
- Treat those verification steps as **blocking tests**:
  - do not stop early,
  - do not “move on” after writing code,
  - do not claim success until the verifier-equivalent checks pass.
- Re-run the relevant verifier-equivalent check after each meaningful change.
- If the verifier checks are not directly runnable in your sandbox (missing `/tests`, missing deps, etc.):
  - write a small `/app/check.py` (or similar) that replicates the verifier’s assertions as closely as possible,
  - run that check until it passes,
  - record the exact commands and outcomes in your `.status.md`.
