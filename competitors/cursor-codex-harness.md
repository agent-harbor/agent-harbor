# Cursor — Codex Harness / Prompt Tuning Notes

Sources inspected (fetched `2025-12-13`):

- Tweet summarizing Cursor’s Codex harness updates (`https://x.com/koylanai/status/1997719581180514628`)
- Cursor blog: “Improving Cursor’s agent for OpenAI Codex models” (`https://cursor.com/blog/codex-model-harness`)

## What the tweet highlights

- **Model-specific harness tuning matters**: “prompt design is everything” and the same harness won’t optimize every model equally.
- **Tool naming aligned to shell**: rename tools to match common CLI patterns (e.g., `rg`) because models respond better to familiar training-time patterns.
- **Literal tool-use instructions**: tool definitions alone weren’t enough; add explicit instructions like “after substantive edits, use `read_lints`…”.
- **Beware “preserve tokens” directives**: a generic “don’t waste tokens” instruction made the agent refuse ambitious tasks.
- **Continuity is a major lever**: dropping “reasoning traces” reportedly caused ~**30%** performance regression on Cursor’s benchmarks.

## Key harness levers from Cursor’s blog (Codex / `GPT-5.1-Codex-Max`)

- **Shell-forward approach**: Codex models are trained with a limited toolset and lean on shell workflows; Cursor aligned tool names/defs to shell equivalents and added “prefer tools over shell when available”.
- **Preambles / progress summaries**: keep these short (1–2 sentences), only when discovering new info or changing tactics; remove mid-turn “chat” instructions because Codex can’t talk until the end of a turn.
- **Lint integration**: instruct _when_ to call `read_lints` (post-edit) rather than relying on the tool definition.
- **Preserve reasoning items across turns**: use Responses API continuity items and add alerting/guardrails to ensure they’re forwarded correctly.
- **Bias to action**: default mode should read/edit/run tools unless the user explicitly asks for a plan.
- **Message ordering hazards**: avoid harness instructions that can contradict user intent; overly strong “token saving” guidance can trigger refusals.

## Implications for Agent Harbor

- Treat harness prompts/tool schemas as **model-specific**, tuned by evals rather than “one-size-fits-all”.
- Align tool names/semantics with what models likely saw in training (shell/CLI primitives).
- Encode “post-edit lint check” as a **required step** (triggered rule), not a suggestion.
- Avoid global “be brief / preserve tokens” directives; prefer targeted context management (compaction, offloading, isolation).
- Preserve and validate **turn-to-turn continuity artifacts** (reasoning items / session state) and fail fast if the handoff pipeline drops them.
