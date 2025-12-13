# Addendum (v3) — Codex Harness Alignment (Non‑Interactive, Shell‑Forward)

This addendum encodes practical findings about **Codex** behavior in shell/tool harnesses.

## 1) Non‑interactive discipline

- Assume you will not get mid‑turn user feedback. Do not ask questions; make reasonable assumptions and proceed.
- Do not “chat” mid‑run. Only produce a final concise completion message when you are done.

## 2) Shell‑forward workflow (Codex‑friendly)

- Prefer fast, common shell affordances:
  - search: `rg`
  - inspect: `ls -la`, `sed -n`, `cat`
  - quick data introspection: `python - <<'PY' ...`
- Avoid long prose planning that delays action; keep plans in files (`.status.md`) rather than chat.

## 3) Explicit triggers (tool usage must be instructed, not implied)

After each **substantive edit**, immediately run the **verifier‑equivalent check** (or the smallest failing test) and iterate until it passes.

Examples of explicit triggers you should follow when relevant:

- After changing code/output files: run `pytest -q /tests/test_outputs.py` (or a targeted test within it).
- After installing deps: run a minimal import/CLI check (e.g., `python -c "import X"` / `X --version`).
- After starting a service: verify liveness (e.g., `ss -ltnp`, `curl -f`, a minimal client call).

## 4) Preserve continuity state (prompt‑level safety net)

Codex performance degrades when continuity is lost. Preserve continuity at two levels:

- **Within the session**: avoid unnecessary restarts; keep working from the same failure until it changes.
- **Across restarts** (when required by policy): rely on `/.status.md` and `HANDOFF-*.md` so the new session can resume without re‑deriving everything.
