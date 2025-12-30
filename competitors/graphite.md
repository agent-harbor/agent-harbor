# Graphite (`graphite.com`) — Competitor Notes

<!-- cspell:ignore Bugbot Lutsky downvote downvotes operationalize subprocessors upvote upvotes -->

Sources inspected (fetched `2025-12-30`):

- Product site: <https://graphite.com/>
- Docs overview + key pages:
  - <https://graphite.com/docs>
  - AI Reviews: <https://graphite.com/docs/ai-reviews>, <https://graphite.com/docs/ai-review-comments>, <https://graphite.com/docs/ai-review-customization>
  - Graphite Chat: <https://graphite.com/docs/graphite-chat>
  - Background Agents: <https://graphite.com/docs/background-agents>
  - GT MCP: <https://graphite.com/docs/gt-mcp>
  - Privacy & security: <https://graphite.com/docs/privacy-and-security>, <https://graphite.com/docs/ai-privacy-and-security>
  - Code indexing: <https://graphite.com/docs/code-indexing>, <https://graphite.com/docs/code-indexing-security>
- Pricing: <https://graphite.com/pricing>
- Company update: <https://graphite.com/blog/graphite-joins-cursor>

## What they lead with (product angles)

- **Code review as the bottleneck in the age of AI**: positioning that AI coding accelerates creation, making review/merge the limiting step (blog).
- **Stacked PRs + merge queue**: long-standing “Graphite core” (CLI + PR platform) and a merge queue product line (pricing + blog).
- **AI Reviewer embedded in PR workflow**:
  - **AI Reviews**: automatic PR comments focused on “bugs” (logic/edge/security/perf) plus fix suggestions and analytics (docs).
  - **Graphite Chat**: PR-native Q&A + apply edits + commit without leaving the PR page (docs).
- **“Background Agents”**: prompt → remote sandbox → draft PR (docs), explicitly “ship code without opening your IDE”.
- **Integration story with Cursor**: “one integrated platform where humans and agents create, review, and merge” and plan to combine Graphite AI Reviewer with Cursor Bugbot (blog).

## Core workflow (what’s explicitly documented)

### AI Reviews (auto comments on PRs)

- Enable per repo/org; Graphite Agent comments directly on PR diffs and suggests concrete fixes (docs).
- Tracks dashboards/metrics like issues found, acceptance rate, downvote rate, category breakdown (docs).
- Hard limit: AI review won’t run for very large PRs (docs mention a 100,000 character threshold for PR content).

### Graphite Chat (interactive PR reviewer + editor)

- Ask for summaries/context, investigate CI failures, and “apply edits + commit” from the PR review page (docs).
- Claims to be “codebase-aware” (full codebase + PR history + PR stack + CI failures) and to support search across the repo (docs).

### Background Agents (remote PR builder)

- Runs tasks in **isolated, ephemeral sandboxes**; each task spins up a fresh environment and is destroyed after completion (docs).
- Produces a **draft PR** for human review.
- Pricing/usage: includes **$10 free usage**, then “bring your own Claude API key” for unlimited usage (docs).

## Orchestration primitives (explicit)

- **PR-centric job model**: AI actions are scoped to PRs (AI Reviews + Chat) or produce PRs (Background Agents).
- **Stacking as a first-class decomposition primitive**:
  - Native stacked PR workflow via Graphite CLI.
  - **GT MCP** exposes stacking to external AI agents via MCP so an agent can break large diffs into sequential PRs (docs).
- **Code indexing (optional)** to improve latency/availability and avoid GitHub API rate limits; used by Graphite Chat, and planned to support AI Reviews/merge queue/PR pages (docs).

## Reliability / quality primitives (explicit)

- **Noise control + quality iteration** for AI Reviews:
  - Exclusions and custom rules; PR-level filtering by author/paths/labels/title/target branch (docs).
  - Analytics on rule effectiveness (acceptance/upvote/downvote metrics) to tune reviewer behavior (docs).
- **Size gating**: large PRs can be skipped (docs threshold).
- **“Commit suggestions”**: AI comments can include suggested edits that can be committed (docs).

## Tech stack / packaging signals (what’s visible from docs)

- Web app + GitHub App auth; web app calls GitHub API from client for PR data; Graphite stores profile metadata + auth token + PR filter view config (docs).
- CLI (`gt`) pushes branches directly to GitHub and sends metadata to Graphite so Graphite can open PRs (docs).
- Integrations called out in docs nav: VS Code extension, menu bar app (Mac), Slack notifications, Linear/Jira integrations (docs overview).

## Privacy / security posture (as documented)

- SOC 2 Type II; “continuous pen test”; trust center referenced (docs).
- GitHub App permissions enumerated; tokens stored in Postgres and described as encrypted in transit/at rest and “manually encrypted” with `aes-256-cbc` plus key management in AWS Secrets Manager (docs).
- AI features:
  - Separate AI subprocessors named: Anthropic and OpenAI; Graphite claims strict agreements prohibiting training on customer data (docs).
  - “By default” AI features do not include customer data; user approval is required before enabling features that include code/metadata in requests (docs).
  - Background Agents state “Zero Data Retention agreements with all model providers” when using Graphite-managed credits; BYO API key uses provider terms (docs).
- Code indexing is opt-in; indexed data deleted within 30 days of disabling (docs).

## Pricing (high-level)

- Tiered per-user pricing (Hobby free; Starter/Team/Enterprise) with AI features becoming “unlimited” in Team+ (pricing page).
- Hobby includes “limited access” to Graphite Agent / AI Reviews and includes MCP (pricing page).

## Team / credibility signals (lightweight)

- Claims “hundreds of thousands of engineers” at large companies use Graphite for review/merge (blog).
- CEO is Merrill Lutsky; blog names co-founders Tomas and Greg (blog).
- Joining Cursor announced via definitive agreement (blog).

## Agent Harbor learnings (practical)

- **PR is a powerful artifact boundary**: Graphite’s bet is that “review” is where reliability happens; background agents still funnel into PR review UX.
- **Stacking + reviewer analytics are the frontier**: GT MCP + rule effectiveness metrics operationalize “decompose + verify + tune reviewer noise”.
- **Indexing as reliability**: optional code indexing is framed as availability/rate-limit mitigation, not “AI memory”; could map to AH’s “artifact index” + caching strategy.

## Open questions / follow-ups

- What does “codebase-aware” mean operationally (index vs dynamic GitHub fetch, embedding strategy, refresh cadence)?
- How do Background Agents run tests/builds (available runtimes, secrets injection, network access policies, support for monorepos)?
- What’s the exact scope of “Zero Data Retention” across features other than Background Agents (AI Reviews, Chat)?
- What enterprise controls exist for AI feature governance beyond org-wide disable-by-support-email (policy-as-config, allowlists, auditability)?
