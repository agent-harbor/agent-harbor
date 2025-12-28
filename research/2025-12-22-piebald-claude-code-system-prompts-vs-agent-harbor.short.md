# TL;DR — Piebald “Claude Code System Prompts” vs Agent Harbor
- Claude Code is not “one system prompt”; it’s 40+ modular prompts (main prompt + tool descriptions + subagents + utilities + reminders).
- This repo makes those components readable/versioned and adds token counts per component (prompt footprint becomes measurable).
- Explore/Plan subagents are explicitly read-only (no file edits, even no `/tmp` writes): safety-by-role.
- Subagent spawning is treated as a context-management primitive (reduce main-context search, run parallel where possible).
- Session notes are first-class continuity artifacts with a required “Current State” update after compaction.
- Sandbox/permission bypass is treated as an exceptional path (avoid “disable-sandbox drift”; don’t allowlist sensitive paths).
- AH takeaway: treat prompt/rules/tool-descriptions as code (modular + versioned + token budgets) and combine with AH’s substrate moat (sandbox + time-travel + reproducibility).
