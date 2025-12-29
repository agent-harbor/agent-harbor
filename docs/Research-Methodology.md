# Research Methodology (Competitors + Agentic Coding UX)

<!-- cspell:ignore llms jina -->

This document defines a repeatable, token-efficient way to research:

- **Competitors / adjacent products** (what they ship, how they work, why it matters)
- **Agentic coding UX posts** (tweets/blogs/write-ups about workflows, harnesses, and failure modes)

The goal is to produce **durable artifacts** we can reference later (and that survive context loss), while keeping research grounded in **primary sources**.

---

## Shared Principles (applies to all research)

- **Primary sources first**: prefer docs, READMEs, repos, specs, changelogs, and direct screenshots over commentary.
- **Post-first, then Agent Harbor**: capture what the author/product is _actually saying_ before mapping to AH.
- **Always record provenance**:
  - `Sources inspected` (URLs + repos)
  - `Fetch date`
  - `Commit SHA` (if OSS inspected)
- **Don’t guess**: if something is unclear, record it as an **open question** or `UNCONFIRMED`.
- **Token discipline**:
  - Don’t paste huge HTML/JS bundles into chat.
  - Keep raw extracts in files; keep chat summaries short.
- **Artifacts > narration**: store facts, key primitives, workflows, and unknowns as structured notes.
- **Interactive follow-ups**: when sharing a note in chat, ask 2–3 targeted questions after the TL;DR.
  - Ask at least 1 question about product direction/priorities.
  - Ask at least 1 question about what to validate next (facts to confirm / sources to inspect).
  - Keep these questions in chat only (don’t add them to the note files).

---

## Where Notes Live (file conventions)

**Competitors**

- Per competitor note: `competitors/<name>.md`
- Keep notes “lightweight but updateable” (scannable sections, explicit open questions).

**Agentic coding UX posts**

- Per post/thread note: `research/YYYY-MM-DD-<slug>-vs-agent-harbor.md`
- Optional short summary: `research/YYYY-MM-DD-<slug>-vs-agent-harbor.short.md`
- If applicable: transcripts/snapshots in `research/*.transcript.md` (only if useful downstream).

---

## Source Collection (token-efficient)

Preferred source entrypoints (in order):

- `llms.txt` (if present) and direct `.md` docs pages
- `sitemap.xml` for doc discovery
- `r.jina.ai/http(s)://…` to convert web pages to readable Markdown quickly
- OSS repositories (shallow clone + grep/inspect)

When content is behind login (X/Twitter, paywalls):

- Save a screenshot and use OCR (or paste text) so the research remains reproducible.

---

## Competitor Research Method

### Step 0 — Define the “angle” (what we’re trying to learn)

Examples:

- Is this a **substrate competitor** (sandbox/snapshots/multi-OS) or an **app-layer harness/UX**?
- What is their **core workflow** and how does it reduce verification cost?
- What is their **differentiator** (benchmarks, UX, integrations, distribution)?

### Step 1 — Capture “Angles” (product + tech)

**Product angles (positioning + story)**

- One-liner / category
- Top 3–7 lead angles (what they emphasize first)
- Differentiators (explicit contrasts)
- Primary workflow (setup → build → iterate → ship)
- Proof points (benchmarks, metrics, logos, pricing anchors)
- Constraints (platforms, stack, limits)

**Tech stack angles (implementation + operational reality)**

- Distribution: desktop vs web vs CLI; installer mechanics; auto-update model
- Execution model: local vs cloud; what runs where; approvals model
- Orchestration + long-horizon reliability: background jobs/subagents, session tree/job graph, cancellation/status/budgets, compaction/handoffs, anti-halting + resume/recovery
- Extensibility: plugins, agents, SDK, MCP, custom tools, templates
- Data/telemetry: analytics, logging, privacy/security signals (SOC2/SSO/etc.)

### Step 2 — Find team / credibility signals

Minimum:

- Founders/maintainers
- Hiring page / about page
- OSS signals (contributors, commit velocity, responsiveness)
- Public proof (investors, accelerators, community)

### Step 3 — If OSS exists: shallow clone and inspect

Checklist:

- Shallow clone into `/tmp/<name>_repo`
- Record `Commit SHA`
- Read `README.md` + architecture docs
- Inspect packaging/entrypoints (`package.json`, `Cargo.toml`, `pyproject.toml`, installers)
- `rg` for claimed differentiators and where the product runs (daemon/server/client split, storage paths)

### Output template: `competitors/<name>.md`

- Sources inspected (URLs + repo)
- Fetch date
- Commit SHA (if applicable)
- What they lead with (product angles)
- Tech stack angles
- Orchestration + anti-halting (job graph, background tasks, resume/continuation, timeouts/recovery)
- Pricing / packaging
- Team / credibility
- Agent Harbor learnings (actionable)
- Open questions

---

## Agentic Coding UX Posts Research Method

### Step 0 — Collect the corpus

- Add URLs to `research/agent-usage-posts.links.txt` (one per line).
- If any are not fetchable without login, attach screenshots or paste text into the note.

### Step 1 — Pass A: “Post-first” analysis (no Agent Harbor yet)

Capture:

- **Claim** (1–2 sentences)
- **Workflow** (actual steps, tools, artifacts)
- **Mechanism** (why it should work)
- **Orchestration primitives** (background tasks/job graph, handoffs, cancellation, budgets)
- **Evidence** (metrics, screenshots, repo links, benchmarks)
- **Failure modes / assumptions**
- **Reliability primitives** (anti-halting triggers, timeouts, compaction/recovery, verifiers)
- **Novel primitive** (new building block, not vibes)

### Step 2 — Pass B: Agent Harbor mapping

Answer:

- **Alignment** (what AH already does that this reinforces)
- **Gap** (what AH doesn’t yet provide)
- **Adoptability** (can we ship it without changing thesis?)
- **Risks** (security, UX cost, complexity, support)

### Step 3 — Competitive read (explicit classification)

Pick one:

- `substrate-complement`
- `app-layer`
- `infra-competitor`
- `model-layer`

### Step 4 — Synthesis (across posts)

Create:

- An index table (posts × tags × quick conclusions)
- A synthesis memo (themes, failure modes, what to build/ignore/watch)
- Backlog candidates phrased as: “If we add X, we enable Y; measure by Z”

### Output template: `research/YYYY-MM-DD-<slug>-vs-agent-harbor.md`

- Source:
- Essence:
- Workflow:
- Mechanism:
- Evidence:
- Failure modes / assumptions:
- AH mapping (align/gap/adoptability):
- Competitive read:
- Actionable takeaway:

---

## Useful Commands

- Find docs entrypoints: `curl -sI <url>/llms.txt`, `curl -sI <url>/sitemap.xml`
- Pull a small doc page: `curl -sL <doc-url> | sed -n '1,200p'`
- HTML → Markdown: `curl -sL https://r.jina.ai/https://example.com/page | sed -n '1,200p'`
- Clone OSS: `git clone --depth 1 <repo-url> /tmp/<name>_repo`
- Search repo: `rg -n "keyword" /tmp/<name>_repo -S | head`
