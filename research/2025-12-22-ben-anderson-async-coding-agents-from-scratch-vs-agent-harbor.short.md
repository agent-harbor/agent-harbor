# TL;DR — Ben Anderson async coding agents “from scratch” vs Agent Harbor
- “Cloud+Slack+sandbox” isn’t a moat; baseline to beat is Claude Code/Codex harness quality.
- With stronger models, bottleneck is task selection/specs/context switching/testing, not raw ability.
- DIY stack: Slack trigger + GitHub App token + serverless orchestrator + headless harness runner.
- Use ephemeral, least-privilege tokens; copy only necessary secrets to the runner.
- Isolation requires per-agent storage sandboxes, not shared volumes.
- Add mechanical safety rails (deny destructive git/FS ops); don’t rely on prompts alone.
- Observability via JSON event streams→JSONL→viewer UI is essential for trust.
- AH takeaway: reinforces harness-first + isolation + secret scoping + observability/time-travel as core value.
