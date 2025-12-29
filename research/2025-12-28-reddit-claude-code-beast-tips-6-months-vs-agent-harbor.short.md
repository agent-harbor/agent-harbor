# TL;DR — Reddit “Claude Code is a Beast (6 months)” vs Agent Harbor

- Power-user thesis: long-horizon success comes from **workflow scaffolding**, not “better prompts” (plan → implement in chunks → review → iterate).
- “Skills don’t activate” → solved with **hooks** that detect intent/context and inject “use these skills” reminders before the model answers.
- Long-run continuity: per-task **dev docs** (`plan/context/tasks`) updated before compaction so a new session can resume cleanly.
- “No errors left behind”: post-edit tracking + stop-hook **build/typecheck gates**; escalate to a specialized error-fixer agent when errors are large.
- Caution: auto-formatting can cause huge `<system-reminder>` diff spam and burn context; prefer **out-of-band formatting** + summarized feedback.
- AH implication: productize **rules-based routing + verification gates + durable memory artifacts**, using harness signals (edits/commands) and time-travel/forking for recovery.
