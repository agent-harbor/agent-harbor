# TL;DR — Karpathy “Software Is Changing (Again)” vs Agent Harbor
- Software shifts from 1.0 (code) + 2.0 (weights) to 3.0: prompts as programs written in English.
- LLMs act like utilities (metered tokens; outages = “intelligence brownout”) and like early operating systems (1960s time-sharing era).
- LLMs are “people simulations”: superhuman in pockets but hallucinate, are jagged, forgetful across sessions, and prompt-injection-prone.
- Winning products are partial-autonomy apps with context mgmt, multi-call orchestration, and a domain GUI for fast auditing.
- Key primitive: an autonomy slider (small assist → whole-file edits → full agent).
- Human bottleneck is verification; keep the generation→verification loop fast and keep AI “on a leash” (avoid huge diffs).
- Vibe coding expands who can build, but “make it real” ops work (auth/payments/deploy) is still the slow part.
- “Build for agents”: agent-legible docs (markdown), replace “click” with API/CLI commands; MCP is a direct agent interface.
- AH fit: sandbox + time-travel + traces/diffs are the scaffolding to safely push the autonomy slider rightward over time.
