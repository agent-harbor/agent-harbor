# TL;DR — “Oh My OpenCode” (oh-my-opencode) vs Agent Harbor

<!-- cspell:ignore nummanali yeon gyu Sisyphus -->

- oh-my-opencode is a full “harness layer” plugin for OpenCode (not just prompts): it ships custom tools + event hooks + an installer.
- Multi-model “Sisyphus” orchestrator + specialist subagents with opinionated defaults (Claude Opus lead, GPT-5.2 oracle, Grok-code explore, Gemini UI/multimodal).
- “Subagent messages queued to parent” is implemented as separate OpenCode sessions (`parentID` + `promptAsync`) that notify the parent on completion (`background_task` / `background_output`).
- Anti-halting is concrete: when a session goes idle with incomplete todos, it injects a continuation prompt after a short countdown (`todo-continuation-enforcer`).
- Context reliability is engineered: preemptive compaction by token-usage threshold + forced handover template + Anthropic token-limit recovery.
- Agents get IDE-grade semantic tools (11 LSP tools + AST-grep), plus session search/read helpers and a `look_at` multimodal file extractor.
- Unique harness trick: “rules injection” — when the agent touches a file, it appends matching rule files (AGENTS-like) into tool output, with deduplication + truncation.
- AH takeaway: adopt these harness primitives (job graph + structured handoffs + semantic tools + anti-halting) on top of AH’s substrate moat (sandbox + time-travel + multi-OS verification), with stronger default safety boundaries.
