# TL;DR — Greptile State of AI Coding 2025 vs Agent Harbor
- Greptile claims AI is making PRs bigger/denser (their team: PR size +33%, lines/dev +76%, lines/file +20%).
- If output scales, review + verification become the bottlenecks → agents must ship smaller, test-backed increments.
- Ecosystem signal: repo “rules files” are mainstream (CLAUDE.md cited as 67% adoption in their sample).
- Memory infra is active but unsettled (mem0 cited as 59% share; vector DB market fragmented).
- Model UX tradeoff: Anthropic wins TTFT (≈2s p50) while OpenAI wins throughput (≈62 tok/s p50).
- Costs vary (8k in/1k out multipliers: Sonnet 2×, Opus 3.3× vs GPT-5 Codex baseline).
- Paper theme: context quality/retrieval > raw context length (distraction-aware retrieval, KV-level retrieval, constant-memory agents).
- AH fit: sandbox + traces + time-travel + multi-agent roles are the scaffolding needed as change volume grows.
- AH takeaway: schedule models by workload (TTFT vs throughput/cost) and harden agentic review/verification workflows.
