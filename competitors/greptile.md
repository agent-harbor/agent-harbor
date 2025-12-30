# Greptile (`greptile.com`) — Competitor Notes

<!-- cspell:ignore Anthropic DPA Greptile MCP OpenAI SAML greptileai llms monorepo -->

Sources inspected (fetched `2025-12-30`):

- Product site: <https://www.greptile.com/>
- LLM navigation: <https://www.greptile.com/llms.txt>
- Docs (selected):
  - Introduction: <https://www.greptile.com/docs/introduction>
  - Key features: <https://www.greptile.com/docs/code-review-bot/key-features>
  - Graph-based codebase context: <https://www.greptile.com/docs/how-greptile-works/graph-based-codebase-context>
  - Memory and learning: <https://www.greptile.com/docs/how-greptile-works/memory-and-learning>
  - Reducing nitpicks: <https://www.greptile.com/docs/how-greptile-works/nitpicks>
  - Custom context: <https://www.greptile.com/docs/code-review-bot/custom-context>
  - Repo config: <https://www.greptile.com/docs/code-review-bot/greptile-json>
  - Auto-resolve workflow via GitHub MCP server: <https://www.greptile.com/docs/code-review-bot/auto-resolve-with-mcp>
- Benchmarks: <https://www.greptile.com/benchmarks>
- Pricing: <https://www.greptile.com/pricing>
- Security: <https://www.greptile.com/security>

## Core ideas (business)

### 1) Sell “bug catch rate” + “merge speed” with an evaluation narrative

- Above-the-fold claim: “merge 4× faster, catch 3× more bugs” and “full context of your codebase” (site).
- “Objective” differentiation: publishes a 50-bug evaluation comparing multiple AI review tools, with a strict definition of “caught” (benchmarks page).
- “Verification layer for AI coding” positioning shows up explicitly in their `llms.txt` (treat as marketing unless corroborated elsewhere).

### 2) Single-player wedge → team-wide default

- Product installs as a GitHub/GitLab bot that “automatically reviews every PR” in ~minutes; team benefit accrues by reducing reviewer load (docs intro).
- Pricing aligns spend with “AI increased PR volume”: `$30 / active dev / month` with “unlimited code reviews”; open-source is free (pricing + `llms.txt`).

### 3) Enterprise credibility = self-hosting + security posture

- Enterprise plan explicitly includes self-hosting, SSO/SAML, GitHub Enterprise support, custom DPA/terms (pricing + docs intro).
- Fundraising and customer logos appear prominently (docs banner + homepage customers list).

## Core ideas (tech)

### 1) Graph-first context retrieval (the “Greptile engine”)

- Greptile claims it builds a **complete codebase graph**: parse files → extract code elements → map relationships (calls/imports/deps/usage) → store graph for fast querying during reviews (graph-based context doc).
- Review-time behavior is framed as “query the pre-built graph” to:
  - find call sites/usage and downstream impact
  - compare against “similar patterns” elsewhere in the repo (graph-based context + key features doc).

### 2) Learning system as a noise-suppression mechanism

- Learns from:
  - team PR comment patterns,
  - replies to Greptile comments,
  - 👍/👎 reactions,
  - and “commit analysis” (compare first vs last commit to infer whether suggestions were acted upon) (memory/learning + nitpicks docs).
- Explicitly separates “suppressed if consistently ignored” vs “never suppressed” (security/logic issues) as a product promise (nitpicks doc).

### 3) Customization primitives that stay close to PR workflow

- Conversational follow-ups: `@greptileai <question>` in PR comment threads (key features doc).
- Custom context inputs:
  - natural-language rules
  - references to style guides/docs
  - free-form context (“domain rules”) (custom context doc).
- Scoping: per-repo and per-file glob patterns; if not scoped, Greptile claims to “intelligently determine” applicability (custom context doc).
- Repo-local config file `greptile.json` overrides dashboard defaults; includes:
  - triggers (labels/keywords/branches/authors),
  - strictness level (1–3),
  - comment types (logic/syntax/style),
  - sections included in PR summary (confidence score, issues table, sequence diagrams),
  - cross-repo “pattern repositories” for additional context (greptile.json doc + key features doc).

### 4) “Resolve the bot’s comments” as an agentic integration pattern

- Greptile documents a workflow using GitHub’s MCP server to fetch Greptile PR comments, have an AI editor implement fixes, and then resolve comments (auto-resolve-with-mcp doc).

## Benchmarks (as published by Greptile)

- Methodology summary: 50 bug-fix PRs across 5 OSS repos/languages; recreate “introducing-bug” PRs; run each tool with default settings; “caught” requires an explicit line-level comment pointing to faulty code and impact (benchmarks page).
- Greptile reports higher catch rate than several competitors in that July 2025 run; treat as a strong marketing lever and something to validate independently for fairness (benchmarks page).

## Security / privacy (as documented)

- Greptile is available hosted (AWS/Azure) or self-hosted; inference uses OpenAI and Anthropic APIs in hosted mode; self-hosting can use self-hosted or BYO LLM endpoints (security page).
- Security page explicitly says Greptile **stores customer code** “on an encrypted filesystem” and caches it until access is revoked; also stores vector embeddings of file paths/docs/AI-generated docstrings (security page).
- `llms.txt` claims “No code storage” (only ephemeral processing + embeddings), which conflicts with the security page. This needs validation / updated policy (`UNCONFIRMED` which is current).

## Open questions / follow-ups

- Which data retention statement is correct today (code storage vs ephemeral) and how does it differ between hosted vs self-hosted?
- How is the codebase graph represented and updated (incremental indexing cadence, monorepo scaling limits)?
- What “confidence score” actually means (calibration, what it’s conditioned on) and how it is used operationally by teams?
