# TL;DR — Addy Osmani LLM coding workflow (2026) vs Agent Harbor
- Treat LLMs as fast juniors: you remain accountable; verify everything.
- Start with `spec.md` + a step plan; iterate on requirements before coding.
- Break work into small chunks; implement→test→fix loops, not monolithic prompts.
- “Context pack” ruthlessly: show relevant code/docs/constraints and “don’t do X”.
- Swap models / use a second model for review when stuck or uncertain.
- Tests/linters/CI are the force multiplier; without them agents ship confident breakage.
- Commit often as “save points”; use branches/worktrees to isolate experiments.
- Use rules files/custom instructions (`CLAUDE.md`, etc.) to enforce style/process.
- AH takeaway: productize spec/plan, context bundling, verification gates, safe branching/time-travel, reviewer-agent mode.
