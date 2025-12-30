# TL;DR — Imbue Sculptor vs Agent Harbor

- Sculptor is a “coding agent environment” built around **parallel agents** where each task runs in its own **Docker container + Git branch** (`sculptor/<auto-name>`).
- Core UX primitives: **Pairing Mode** (live-sync container state into your local IDE), **Merge Review UI** (explicit **Push/Pull** between container Git and local Git), and **Forking** (new agent/container from current state).
- Reliability primitives: container isolation (“agents never touch your machine”), **devcontainer-based warm-start images** (minutes→seconds startup), session persistence, and `/compact` for Claude tasks.
- “Suggestions” is a first-class **LLM verifier/reviewer** that audits diffs + conversation claims and emits actionable issues/fixes (manual or per turn).
- Interop bet: syncs Claude Code config into containers (`.claude/commands`, `.claude/agents`, MCP definitions/auth, `settings.json`), but **does not respect Claude “permissions” settings**.
- AH mapping: productize a **Pairing/bridge** primitive + fork-from-snapshot UX + structured verifier suggestions, on top of AH’s stronger substrate (snapshots/time-travel/multi-OS verification).
