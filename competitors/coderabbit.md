# CodeRabbit (`coderabbit.ai`) — Competitor Notes

<!-- cspell:ignore Anthropic Backgroundable CodeRabbit GDPR ISO Jira MCP OpenAI PostHog SAST ast-grep coderabbitai cursorrules docstring drizzle next-auth ripgrep subprocessors -->

Sources inspected (fetched `2025-12-30`):

- Product site + marketing pages: <https://www.coderabbit.ai/>, <https://www.coderabbit.ai/pricing>
- LLM navigation: <https://www.coderabbit.ai/llms.txt>
- Docs (selected):
  - Introduction: <https://docs.coderabbit.ai/overview/introduction>
  - Knowledge base (learnings + guideline auto-detect): <https://docs.coderabbit.ai/integrations/knowledge-base>
  - Agentic pre-merge checks: <https://docs.coderabbit.ai/pr-reviews/pre-merge-checks>
  - Review instructions (path + AST rules): <https://docs.coderabbit.ai/guides/review-instructions>
  - YAML config: <https://docs.coderabbit.ai/getting-started/yaml-configuration>
  - Linters & security tools (40+): <https://docs.coderabbit.ai/tools>
  - MCP server integrations (CodeRabbit as MCP client): <https://docs.coderabbit.ai/context-enrichment/mcp-server-integrations>
  - CLI overview: <https://docs.coderabbit.ai/cli/overview>
- Trust center: <https://r.jina.ai/https://trust.coderabbit.ai/>

## Core ideas (business)

### 1) Sell “review is the bottleneck” to AI-powered teams

- Positioning: AI makes teams ship faster, but review is now “impossible”; CodeRabbit claims to cut review time + bugs meaningfully (site + docs intro).
- “Verification layer” framing: a senior-reviewer-like agent that spots logic/security/architecture drift and reduces post-merge incidents (docs intro + site).

### 2) Distribution = wherever code review happens

- “2-click install” Git platform integration + the “bot in PRs” workflow as the default onboarding path (site + docs).
- Expansion surfaces beyond PRs:
  - IDE reviews (VS Code) for “review as you code” (site + docs).
  - CLI reviews for CI/pre-commit loops and agent workflows (docs CLI).

### 3) Monetize high-signal review + enterprise controls

- Pricing is per-developer with a 14-day trial; Pro adds unlimited PR reviews, Jira/Linear, SAST/linters, analytics/reports, docstring generation; Enterprise adds self-hosting + procurement/security features (pricing page).
- Seat model: billed for developers who create PRs (pricing FAQ), aligning spend with “AI increases PR volume”.
- Open-source wedge: “free for public repositories” noted in docs introduction; pricing page also advertises unlimited public/private repos on Free, but “comprehensive PR reviews” sit in Pro.

## Core ideas (tech)

### 1) “Context” as a product: code graph + knowledge base + external sources

- CodeRabbit claims “context-aware” review by combining:
  - **Code graph** (dependency + downstream-effect mapping) (docs intro).
  - **Guidelines auto-detection** from existing AI rules files (`.cursorrules`, `CLAUDE.md`, `.github/copilot-instructions.md`, etc.) to reuse a team’s existing “instructions-as-code” investment (knowledge base doc).
  - **Learnings** captured from natural-language feedback in PR comments (`@coderabbitai ...`) with repository-wide and line-specific preferences; can apply across repositories (knowledge base doc).
  - **Web search** for up-to-date library/framework context (docs intro).
  - **MCP ingestion**: CodeRabbit acts as an MCP client to pull context from external tools (docs MCP page).

### 2) “Verification-first” agentic review primitives inside PRs

- **Agentic pre-merge checks**: configurable checks that can run in a secure **read-only** environment on PRs; can use static search (mentions `ast-grep` + `ripgrep`), run sandboxed shell commands, consult public docs, and call MCP tools; emits `Passed` / `Failed` / `Inconclusive` (pre-merge checks doc).
- Enforcement modes (`off`/`warning`/`error`) and “request changes workflow” integration turn agent judgments into merge gates (pre-merge checks doc).
- **40+ linters/SAST/CI tools** run in “secure sandboxed environments”, with synthesized output and “1-click fixes” (tools doc).

### 3) Programmability and scoping

- Central config surface is `.coderabbit.yaml` (schema-published) stored in-repo and read from the PR’s source branch; config can also be exported from UI via `@coderabbitai configuration` (YAML config doc).
- Scoping primitives:
  - **Path-based instructions** via glob patterns.
  - **AST-based instructions** (rule system) advertised in review-instructions doc.
  - Default blocked paths (e.g. build output, dependency dirs, lockfiles) with explicit overrides (review-instructions doc).
- “Shared configuration” for self-hosted/air-gapped environments supports a remote config URL (YAML config doc).

### 4) “Agent-to-agent” loop via CLI

- CLI reviews uncommitted changes; docs explicitly show a workflow where a coding agent runs `coderabbit --prompt-only` (can take 7–30+ minutes), then implements fixes, then re-runs CodeRabbit as a second pass (CLI overview).

## Orchestration + reliability primitives (explicit)

- Backgroundable long-running review jobs (CLI docs recommend “run in the background” + periodic checks).
- Structured “noise control”:
  - Review profiles (`chill` vs `assertive`) for tool strictness (tools doc).
  - Learning-based suppression (knowledge base doc).
- “Additional context used” disclosure when MCP tools are invoked (MCP doc).

## Security / compliance (as documented)

- Trust center lists SOC 2 + GDPR + ISO 27001 “compliant” and ISO 42001 “in progress” (trust center).
- Trust center lists subprocessors including Anthropic and OpenAI (trust center).

## Open questions / follow-ups

- What exactly is the “sandbox” implementation (runtime isolation model, network policy, secrets policy) for tool execution and pre-merge checks?
- What storage/retention model is used for learnings and code graph (per repo/org; deletion semantics)?
- How are AST-based instructions authored/executed (rule DSL, supported languages, safety limits)?
