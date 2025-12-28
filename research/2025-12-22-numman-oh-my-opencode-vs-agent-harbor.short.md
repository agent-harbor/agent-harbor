# TL;DR — “Oh My OpenCode” (oh-my-opencode) vs Agent Harbor
- Numman claims oh-my-opencode (an OpenCode plugin) beats Claude Code/Codex CLI on complex tasks by “frankensteining” harness best-practices.
- Core pattern: a team-lead orchestrator + specialist subagents (oracle/librarian/explore/UI/docs/multimodal) with heavy delegation.
- Anti-halting is explicit (“Todo Continuation Enforcer” + optional auto-resume): the harness prevents “quit halfway” failures.
- Agents get IDE-grade tools (LSP + AST-grep) for safer refactors, navigation, and diagnostics vs “grep + guess”.
- Context failures are treated as expected: output truncation + context monitoring + auto-compaction + session recovery.
- Safety is enforced via per-agent tool permissions (ask/allow/deny) and scoped capabilities.
- AH takeaway: combine these harness primitives with AH’s substrate moat (sandbox + time-travel + multi-OS verification) and add cost controls for high fan-out.
