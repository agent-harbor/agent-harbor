# TL;DR — Stevey Yegge Beads (bd) vs Agent Harbor
- Beads is a git-backed, dependency-aware issue graph meant to replace messy markdown TODO plans for agents.
- Canonical state is `.beads/issues.jsonl` (git-tracked); SQLite is a local cache for fast queries.
- `bd ready` turns the dependency graph into “next unblocked work” for long-horizon autonomy.
- `bd prime` + hooks inject a small (~1–2k token) workflow briefing; prefers CLI+hooks over MCP to avoid huge schema overhead.
- `bd compact` is “memory decay”: summarize old closed work while keeping recoverability via `bd restore` (git history).
- Built-in “no PR pollution” patterns: separate metadata branch (`beads-metadata`) or separate planning repo (`~/.beads-planning`).
- Explicit sandbox mode disables daemons/auto-sync to avoid stale-state loops in restricted environments.
- For AH: Beads-like task DAG can augment/replace backlog+plan tracking, but should not replace specs/tests or verifier-driven `.status.md` milestones.
- Best integration is layered: specs/tests define correctness, Beads tracks work/decisions/deps, AH enforces safe execution + time-travel + auditability.
