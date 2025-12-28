# TL;DR — Anthropic Long-Running Agent Harnesses vs Agent Harbor
- Compaction isn’t enough: long-running agents one-shot, run out of context, or declare victory early.
- Use two prompts: an initializer (first run) + an incremental coding agent (every run after).
- Initializer writes: `init.sh`, a progress log, a structured feature checklist, and an initial git commit.
- Feature checklist is JSON; later agents only flip `passes` booleans (don’t rewrite/remove “tests”).
- Each session starts: read git log + progress + checklist, run a baseline E2E smoke test, fix regressions first.
- Each session ends: implement one feature, verify end-to-end, commit + update progress + toggle `passes=true`.
- E2E tools (e.g., Puppeteer MCP) materially improve correctness; vision/tool limits still leave gaps.
- AH fit: sandbox makes “YOLO for hours” safe; time-travel + traces complement git checkpoints and artifact continuity.
- AH takeaway: ship harness templates (initializer + checklist + smoke tests) and consider specialist multi-agent roles (tester/QA/cleanup).
