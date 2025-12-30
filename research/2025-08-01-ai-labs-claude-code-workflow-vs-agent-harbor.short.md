# TL;DR — AI LABS “How I ACTUALLY Use Claude Code… My Complete Workflow” vs Agent Harbor

<!-- cspell:ignore AILABS gitingest -->

- Workflow centers Claude Code **subagents** as the key primitive: chain specialized agents and (claimed) run them in parallel, with each agent getting its own large context window (video).
- Uses a staged, documentation-first pipeline: **UX research → sprint planning → UI design → “whimsy injection” → prototyping → implementation → test runner → performance benchmarker** (video + `contains-studio/agents` repo).
- Key reliability trick: agent-to-agent context is “too large to pass”; write intermediate outputs to **Markdown artifacts** and have later agents consume files (video).
- Recovery UX: Claude Code “checkpointing” lets you jump back to earlier “branches” representing prompt checkpoints (“escape twice” menu) (video).
- Trade-off: this style is **slow and token-heavy** (example claims: UX research 7 min / 53k tokens; frontend dev 18 min / 130k tokens), so a Terminal-Bench version would need tighter budgets (video).
