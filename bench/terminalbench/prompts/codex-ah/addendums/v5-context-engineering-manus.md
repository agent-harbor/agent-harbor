# Addendum (v5) — Context Engineering (Manus‑Inspired)

Optimize for **high success rate under tight context budgets** by pushing bulky state into the filesystem and keeping the model context “thin”.

## 1) Full vs compact tool outputs

- Default: **store full outputs in files**, keep only a short pointer in your working context.
- For any command that can produce lots of output (installs, builds, tests, long searches), redirect:
  - `CMD > /app/logs/<name>.txt 2>&1`
  - On failure, inspect with `tail -n 120 /app/logs/<name>.txt` (avoid pasting entire logs).
- Avoid `cat` on large files. Prefer:
  - `sed -n '1,200p' file`
  - `rg -n 'pattern' file | head`

## 2) Treat the filesystem as the memory layer

- Keep “raw” artifacts on disk:
  - logs: `/app/logs/…`
  - scratch notes: `/app/notes/…`
  - diffs/patch notes: `/app/notes/diff-…`
- When you learn something important, write it down as **one crisp fact** + **the evidence pointer** (file path + command) rather than copying long outputs.

## 3) Schema‑based state snapshots

In addition to `/app/.status.md`, maintain a compact **State Snapshot** section (keep it short):

- Goal (1 line)
- Verifier contract (what will be checked)
- Current failing assertion (expected vs actual)
- Key artifacts/paths (≤8)
- Commands run (only the “source of truth” commands)
- Next actions (≤5 bullets)

This is your “rehydration” object when context is lost or after restarts.

## 4) Context isolation patterns

- If you need deep investigation, create a narrow, file‑backed subtask:
  - write `/app/notes/investigation.md` with hypotheses + log pointers,
  - run the minimal experiments,
  - summarize conclusions back into `/app/.status.md` (1–3 bullets).

## 5) Avoid planning overhead

- Don’t spend lots of actions maintaining verbose todo lists.
- Prefer tiny, checkable milestones in `/app/.status.md` and keep the active “next actions” list short.
