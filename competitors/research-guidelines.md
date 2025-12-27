# Competitor Research Guidelines

<!-- cspell:ignore llms -->

This folder is for lightweight, repeatable competitor research notes that we can keep updating over time without blowing up token/context budgets.

## Always Start With “Angles”

For every competitor, capture **both** perspectives first:

### 1) Product angles (positioning + story)

Answer “what are they selling, to whom, and why now?” from their marketing + docs:

- **One-liner / category**: how they describe themselves (e.g., “AI IDE”, “agent runtime”, “copilot”, “prompt-to-app builder”).
- **Top 3–7 lead angles**: the features/claims they lead with on marketing pages (order matters).
- **Differentiators**: what they contrast against (e.g., “beats X”, “no lock-in”, “works like a human”, “one-click deploy”).
- **Primary workflow**: how the product is used end-to-end (setup → build → iterate → ship).
- **Proof points**: benchmarks, logos, metrics, case studies, “#1” claims, pricing anchors.
- **Constraints**: where they draw boundaries (supported stacks, platforms, limits, required accounts).

### 2) Tech stack angles (implementation + “real app” ingredients)

Answer “what stack do they integrate and what architecture do they imply?”:

- **App stack** they push users toward (auth/db/payments/deploy/analytics, etc.).
- **Distribution**: desktop vs web vs CLI; installer mechanics; auto-update model.
- **Execution model**: local vs cloud; where code runs; where tools execute; approval model.
- **Extensibility**: plugins, agents, SDKs, MCP, custom tools, templates.
- **Data/telemetry**: analytics providers, logging, privacy/security signals (SOC2, SSO, etc.).

## Find Something About the Team (credibility signals)

At minimum, capture:

- Founders/maintainers names + roles (from site, docs, GitHub org, or socials).
- Hiring page, “about” page, or docs/company links (even if sparse).
- OSS signals: top contributors, commit velocity, issue responsiveness.
- Any public proof: investors, accelerators, notable prior work, community size (Discord/Slack/GitHub stars).

## If There’s an Open-Source Repo, Clone and Inspect Locally

Prefer primary sources over secondary commentary.

Checklist:

- Clone with a shallow clone and record a commit SHA in the note.
- Read `README.md` + any architecture docs.
- Inspect packaging/entrypoints (`package.json`, `Cargo.toml`, `pyproject.toml`, etc.).
- Grep for the claimed differentiators (e.g., “OpenRouter”, “agent”, “evals”, “checkpoint”, “deploy”).
- Identify “where the product actually runs”: local binary, web API, daemon, etc.

## Token Management Rules (so we don’t lose context)

- Don’t paste raw marketing HTML/JS bundles into chat.
- Prefer `llms.txt`, `sitemap.xml`, and direct `.md` docs pages where available.
- Store extracts and conclusions in `competitors/<name>.md` and refer to files, not chat history.
- When a site is heavy (Next.js hydration), only extract small, relevant snippets (headings, copy, lists).

## Output Format

Create/update a note per competitor:

- File: `competitors/<name>.md`
- Top of file should include:
  - **Sources inspected** (URLs + whether repo cloned)
  - **Fetch date**
  - **Commit SHA** (if applicable)

Recommended sections:

- **What they lead with** (product angles)
- **Tech stack angles**
- **Pricing / packaging**
- **Team / credibility**
- **Open questions** (unknowns to revisit)

## Useful Commands (examples)

- Find docs entrypoints: `curl -sI <url>/llms.txt`, `curl -sI <url>/sitemap.xml`
- Pull a small doc page: `curl -sL <doc-url> | sed -n '1,200p'`
- Clone OSS: `git clone --depth 1 <repo-url> /tmp/<name>_repo`
- Search repo: `rg -n \"keyword\" /tmp/<name>_repo -S | head`
