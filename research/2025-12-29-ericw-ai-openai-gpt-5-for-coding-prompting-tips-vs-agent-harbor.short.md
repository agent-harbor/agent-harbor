# TL;DR — GPT‑5 for Coding prompting tips (via @ericw_ai) vs Agent Harbor

<!-- cspell:ignore ericw -->

- Key message: GPT‑5 is strong at following instructions, but performs worse with **vague/conflicting rule files** (e.g., `AGENTS.md`, `.cursor/rules`).
- Prefer **structured (XML-like) task specs** and explicit constraints over “vibe” instructions.
- Avoid “BE THOROUGH” language; use **bounded exploration** (tool budgets, targeted file reads) to prevent over-scanning.
- Expose/choose the right **reasoning effort**: high for hard problems; lower for routine edits to avoid overthinking.
- AH opportunity: add a **rules conflict linter + synthesized effective ruleset**, plus per-run tool budgets and planning/verification artifacts.
