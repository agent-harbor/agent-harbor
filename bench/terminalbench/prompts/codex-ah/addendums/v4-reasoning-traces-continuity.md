# Addendum (v4) — Codex Continuity / “Reasoning Traces”

Codex performance in shell/tool harnesses depends heavily on **continuity state** (“reasoning traces”) between tool calls. If the harness drops this continuity, Codex tends to forget subgoals, re‑plan poorly, or loop.

## Agent rules (within a task)

- Prefer a single continuous session; **do not restart** unless the stuck protocol explicitly tells you to.
- Don’t re‑plan from scratch after every tool call. Incorporate new evidence and continue the same line of attack.
- If you notice “trace loss” symptoms (repeating the same steps, forgetting recent commands/outputs, re‑discovering files you already read):
  - stop and re‑ground using your written state (`/app/.status.md` + latest `HANDOFF-*.md`),
  - re‑run the smallest failing verifier‑equivalent check,
  - proceed from that concrete failing assertion.

## Harness/operator requirements (if you control the runner)

If you control the harness integration (not always true in benchmarks), treat trace loss as a production bug:

- Use the **OpenAI Responses API** end‑to‑end for Codex (avoid “chat transcript shims”).
- Preserve the continuation handle (`previous_response_id` / response lineage) so the model retains continuity.
- Persist and replay full response objects (including non‑text output items) across tool calls; don’t strip “reasoning” items.
- Add a degraded mode: when continuity can’t be preserved, inject a short state recap from `/app/.status.md` before continuing.
