# TL;DR — Codebuff vs Agent Harbor
- Codebuff positions itself as a “harness” optimizing model performance (speed + UX + subagents), not just a prompt.
- It ships explicit multi-agent roles (file explorer/planner/editor/reviewer) plus a flicker-free TUI (OpenTUI) and trace artifacts (`.agents/traces`).
- Interesting primitive: “best-of-n editor” → generate N candidate patches, rank/review, then apply + verify.
- Their evals emphasize **interactive, multi-turn** work: reconstruct real git commits (up to 5 rounds) guided by a prompting agent.
- Judging is multi-metric (completion/efficiency/code quality/overall) and tracks time + cost; uses 3 judges (median) to reduce noise.
- AH takeaway: add “commit reconstruction” eval tracks and treat trace artifacts + operator UX as moat; combine with AH’s sandbox + time-travel + multi-OS verification.
