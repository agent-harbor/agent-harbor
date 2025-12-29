# Competitor Research — Handoff (checkpoint `2025-12-29`)

<!-- cspell:ignore terragon terragonlabs llms jina humanlayer Codebuff codebuff Capy capy Scrapybara appbench codecapy scrapybara -->

This folder contains lightweight competitor/benchmark notes meant to be updated over time without blowing up context windows. Follow `competitors/research-guidelines.md:1`.

Canonical methodology lives in `docs/Research-Methodology.md`.

## How to continue (process)

- Start with **angles** first: product + tech stack + team (per `competitors/research-guidelines.md:1`).
- Explicitly capture **orchestration + reliability**:
  - Orchestration primitives: session tree/job graph, background tasks/subagents, follow-up queues, cancellation/status/budgets.
  - Reliability primitives: anti-halting triggers, timeouts, loop/stall detection, compaction/recovery, verifiers.
- Prefer token-efficient sources:
  - `llms.txt`, `sitemap.xml`, docs `.md` pages.
  - `r.jina.ai/http(s)://…` for “HTML → Markdown” extraction.
  - Avoid pasting raw JS/HTML bundles into chat; store conclusions in files under `competitors/`.
- If OSS exists: **shallow clone** to `/tmp/<name>_repo`, record **commit SHA** + key entrypoints, then summarize in `competitors/<name>.md`.

## What’s in the folder (current state)

- `competitors/research-guidelines.md:1` — house process + note template.
- `competitors/humanlayer.md:1` — baseline competitor note (style reference).
- `competitors/orchids.md:1`
  - Angles: AI IDE + “vibe coding”, UI selection/editing, built-in browser “grab UI”, multimodal (screen+voice), checkpointing, opinionated “real app” integrations (Supabase/Stripe/Vercel/GitHub/analytics).
  - Proof: #1 on App-Bench and UI-Bench leaderboards (captured in note).
  - Open questions: where code runs, default stack, model/provider routing, privacy/data retention.
- `competitors/codebuff.md:1`
  - Angles: “most performant coding agent” + eval-driven story; multi-agent + customizable agents; OpenRouter “any model”.
  - Tech: NPM shim downloads Bun-compiled native binary; remote API + local tool execution; programmatic agents in QuickJS sandbox; React TUI via OpenTUI; hosted app is Next.js + next-auth/drizzle + Postgres + Stripe + PostHog; eval harness is commit reconstruction.
  - Open questions: infra/runtime details, privacy/data retention, approvals model for local tools.
- `competitors/capy.md:1`
  - Angles: “Ship software you can’t code”; “AI software engineer” in the cloud; end-to-end issue triage → isolated VM execution → GitHub PRs; “multiplayer” + “jams” concurrency; explicit support for `AGENTS.md`.
  - Tech signals: Next.js/Vercel, Clerk auth, Sentry; hiring calls out Terraform/Kubernetes/QEMU + AWS/GCP; likely built on Scrapybara's virtual desktop / computer-use platform.
  - Open questions: what a “jam” is; what “multiplayer” means in practice; model routing; security/retention; approvals for risky actions.
- `competitors/cursor-codex-harness.md:1`
  - Notes from Cursor’s Codex harness blog + a tweet summarizing key levers: tool naming aligned to shell patterns, explicit “read_lints after edits”, avoid “preserve tokens” refusal mode, preserve reasoning traces for continuity (~30% perf drop if dropped).
- `competitors/manus-context-engineering.md:1`
  - Notes from Manus context engineering writeup: reduce/offload/isolate context; schema summaries; planner vs `todo.md` overhead; model routing + caching; “bitter lesson” harness future-proofing.
- `competitors/app-bench.md:1`
  - Benchmark notes: 6 full-stack app tasks, best-of-3 one-shot generations, manual binary rubric scoring by 2 engineers; dataset published (HF) + example prompt/rubric repo.
- `competitors/opencode.md:1`
- `competitors/conductor.md:1`
- `competitors/terragonlabs.md:1`

Newer notes (2025-12-29 checkpoint) focus heavily on:

- **Parallelism primitives** (workspaces/worktrees, task concurrency, follow-up queues)
- **Time travel / checkpointing** (git-refs checkpoints, session fork/revert)
- **Anti-halting** as a harness feature, not a user responsibility

## Suggested next research tasks (prioritized)

- **Capy**
  - Clarify the primitives: define “jam” and “multiplayer” by finding docs/help content or UI copy.
  - Inspect Scrapybara OSS + public repos for Capy-specific concepts (e.g., search for “jam”, “capy.yaml”, “agents”, “PR bot”) and note any architecture clues.
  - Identify team/credibility signals beyond YC (founders, prior work, investors) from public sources.
- **Orchids**
  - Find team signals (founders, investors, hiring, socials) and “where does code run” (cloud vs local).
  - Identify default generated-app stack (Next/React? other?) and privacy/data retention details.
- **Codebuff**
  - Confirm local/remote split and permission model from docs (what runs locally, what is uploaded).
  - Capture team signals and any published benchmarks beyond their internal evals.
- **Benchmarks**
  - Add a `competitors/ui-bench.md` note (methodology + what it measures) to mirror `competitors/app-bench.md`.
  - Consider an Agent Harbor “capstone” benchmark: single ambiguous app task + hidden acceptance tests (App-Bench-style rubric but automated).

- **Conductor**
  - Clarify how checkpoints are implemented/retained (private refs naming/GC) and whether Codex gets the same safety surface as Claude Code.
  - Validate the “spotlight testing” mechanism and its failure modes (state drift between worktree and repo root).

- **Terragon**
  - Clarify semantics of queued follow-ups vs follow-up tasks, and whether it forms a real job graph (dependencies) or a simple FIFO queue.
  - Validate sandbox lifecycle details (hibernation/resume) and how CI failures are routed back into the agent loop.

## Temp artifacts (not committed)

- `/tmp/appbench_docs_repo` — `AfterQuery/appbench.ai-docs` clone
- `/tmp/codecapy_repo` — `Scrapybara/codecapy` clone
- `/tmp/scrapybara_oss_repo` — `Scrapybara/scrapybara-oss` clone
