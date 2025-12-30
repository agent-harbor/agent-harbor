<!-- cspell:ignore CodeRabbit Greptile Graphite MCP -->

# TL;DR — Commercial agentic PR review tools (Graphite, CodeRabbit, Greptile)

- The shared business wedge is “AI makes PRs bigger → review becomes the bottleneck”, so PR review becomes the control plane teams pay for.
- The shared technical wedge is **codebase context + noise control**: indexing/graphs + tunable rules/learnings to keep comments high-signal.
- The reliability wedge is **verifiers**: bundle deterministic tools (linters/SAST/pre-merge checks) into the agent loop so teams can trust/merge faster.
- MCP shows up as both a **context bus** (ingest docs/trackers/designs into review) and an **action bus** (resolve PR comments via AI editors).
- Key differences: Graphite emphasizes stacking/merge-queue platform + background agents; CodeRabbit emphasizes verifier packs + AST rules; Greptile emphasizes graph retrieval + learning + benchmark narrative.
