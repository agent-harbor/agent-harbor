# Content Authoring Guide

<!-- cspell:words quickstarts Daniele Procida Dunford Heavybit subheadline Bento Synthesising revolutionise Patronising behaviours -->

> A universal, project-agnostic engineering guide for AI agents and human authors producing user-facing documentation, GitHub `README.md` files, technical marketing and landing pages, CLI `--help` surfaces, and agent-discovery files (`/llms.txt` and `/llms-full.txt`).
>
> **Companion `ah-lib` Assets:**
>
> - [Authoring Prose and Specifications for AI Agents (`Authoring-Prose-For-Agents.md`)](./Authoring-Prose-For-Agents.md) — Token economy, associative density, and non-brittle constraints for internal specs and prompts.
> - [Commercialization & Marketing Playbook (`Commercialization-And-Marketing-Playbook.md`)](./Commercialization-And-Marketing-Playbook.md) — The repeatable end-to-end process from product understanding and market research to positioning, one-pagers, and rollout.
> - [Blind Persona Testing (`../skills/Blind-Persona-Testing.md`)](../skills/Blind-Persona-Testing.md) — Pre-launch hostile-buyer simulation and convergence protocol.
> - [Marketing Operations (`../skills/Marketing-Operations.md`)](../skills/Marketing-Operations.md) — Continuous monitor → draft → human-approve → act → learn marketing operations.
> - [Website Information Architecture Template (`../templates/Website-Information-Architecture.md`)](../templates/Website-Information-Architecture.md) — Universal structural template for public product websites.

---

## 1. The Universal / Project-Specific Boundary

Every public and in-product text surface is an executable interface. Human readers skim it under strict time budgets to decide whether to trust, install, adopt, or purchase the software; AI agents parse it in zero-shot tool calls to construct commands and API requests. When prose is vague, inflated with marketing superlatives, or structurally muddled, humans bounce and agents hallucinate flags.

To keep this guide reusable across any software project, separate **universal methodology** (this guide in `ah-lib`) from **project-specific fuel** (stored in the target project's `specs/` or documentation configuration):

### 1.1 What This Guide Owns (Universal Engine)

1. **Content Boundaries & Audience Separation** (§2)
2. **Documentation Information Architecture: Diátaxis + 3-Tier Progressive Disclosure** (§3)
3. **Executable Documentation & Provenance Discipline** (§4)
4. **Technical & B2B Positioning and Landing Page Copywriting** (§5)
5. **Linguistic Precision & Anti-AI-Slop Engineering** (§6)
6. **Surface-Specific Blueprints (`README.md`, Docs Site, Landing Page, CLI `--help`)** (§7)
7. **Agent-First Content Discovery (`/llms.txt`, `/llms-full.txt`, Self-Documenting CLIs)** (§8)
8. **Verification Loops: Automated Gates, Blind Persona Tests, and Blind Agent Experiments** (§9)

### 1.2 What Each Target Project Must Supply (Project Fuel)

Before authoring or overhauling content for a specific repository, read (or establish) the project's own specification artifacts:

1. **Reader & Buyer Personas (`Personas.md`)**: Who evaluates, adopts, operates, and purchases the product, what domain knowledge they already hold, and what objections or constraints govern their decisions.
2. **Canonical Glossary (`Glossary.md`)**: Exactly one canonical term per domain concept, enforced mechanically across docs, UI labels, and CLI flags.
3. **Positioning & Claims Knowledge Base (`Positioning.md`, `Claims.md`, `Do-Not-Say.md`, `Competitors.md`)**: The core thesis, ranked differentiators, verified evidence anchors, and forbidden claims.
4. **Locale & Style Configuration**: The project's chosen English variety (e.g., US English or British English in prose, configured in `.cspell.json` or equivalent linter) and documentation framework configuration.

---

## 2. Content Boundaries and Audience Separation

Never mix content written for different audiences or lifecycle stages on the same surface:

| Surface                                                                   | Primary Audience                                                           | Permitted Content                                                                                                             | Forbidden Leakages                                                                                                                           |
| :------------------------------------------------------------------------ | :------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------- |
| **Root `README.md` & User Documentation (`docs/`)**                       | End users, evaluators, operators, and third-party agents using the product | Value proposition, architecture overview, installation, quickstarts, how-to guides, reference manuals, troubleshooting        | Internal contributor test commands, compiler/linter internals, private roadmap milestones, developer-only environment variables              |
| **Marketing Website / Landing Pages**                                     | Technical evaluators, practitioners, and economic buyers                   | Differentiated wedge, concrete mechanisms, measurable proof/benchmarks, low-friction install/try CTA, pricing, trust/security | Unverified superlatives, strawman competitor attacks, exhaustive reference tables, multi-option install matrices that dilute the primary CTA |
| **Contributor Documentation (`docs/contributors/` or `CONTRIBUTING.md`)** | Open-source or internal engineers modifying the codebase                   | Build-from-source steps, internal crate/module architecture, test harness execution, PR conventions                           | End-user sales pitches or duplicate user tutorials                                                                                           |
| **Agent Instructions (`AGENTS.md` / `CLAUDE.md`)**                        | Coding agents operating inside the repository                              | Build/test/lint commands, architectural invariants, repo layout, operational guardrails                                       | Marketing prose or long expository narratives (see `Authoring-Prose-For-Agents.md`)                                                          |
| **Agent Discovery Files (`/llms.txt`, `/llms-full.txt`)**                 | Unprimed external LLMs, RAG pipelines, and tool-calling agents             | Token-efficient structural index (`/llms.txt`) and consolidated plain-text operational reference (`/llms-full.txt`)           | HTML chrome, JavaScript, marketing puffery, or unverified flags                                                                              |
| **Specifications (`specs/`)**                                             | Product architects, implementation agents, and review gates                | Authoritative requirements, state machines, wire protocols, security boundaries, and acceptance criteria                      | User-facing tutorial hand-holding                                                                                                            |

### 2.1 Surface Voice, Audience Frame, and Temporal Stance

Content boundaries specify _what topics_ belong on each surface, yet two authors following the same boundary table can still write mismatched copy if they do not define **audience frame**, **tone of voice**, and **temporal stance** per resource. Before authoring or rewriting public surfaces, define four attributes for each resource in the project's positioning specification:

1. **Audience Mindset & Time Budget**: Name who reads the surface and how long they spend (e.g., a 15–60 second executive and staff-engineer scan on the product website; a 2–5 minute code-first evaluation in the root `README.md`; a 15-minute task lookup in `docs/`; or a token-budgeted tool call reading `/llms.txt`).
2. **Tone of Voice & Register**:
   - **Marketing Website**: High-conviction, concrete, outcome-led, commercially transparent (hard benchmark plots, clear pricing units, zero puffery).
   - **Root `README.md`**: Peer-to-peer engineering craft — conceptually unifying, example-rich, mapping the architecture directly onto tools the reader already knows.
   - **User Documentation (`docs/`)**: Calm, austere, deterministic, and strictly typed by Diátaxis kind (§3.1).
   - **Agent Discovery (`/llms.txt`, Topic Guides)**: Terse, imperative, and topic-routed — linking to standalone `.md` topic files so an agent loads only the 1,000–2,000 tokens its task requires rather than duplicating prose manuals across repositories.
3. **Temporal Stance ("Intended Product" vs. "Executable Binary Parity")**:
   - **Product Website (pre-promotion and launch)**: Articulate the **complete intended product architecture** in confident present tense. Do not litter headlines or value propositions with internal roadmap caveats or defensive apologies.
   - **User Documentation (`docs/`) & CLI Reference**: Enforce **strict executable parity** with the shipped binary (§4.1); never present an unshipped flag or unrunnable step as live syntax.
   - **Root `README.md`**: State the unifying architectural vision boldly in the opening thesis while ensuring every Quickstart and installation command runs cleanly today.
4. **Shared Conceptual Spine**: Align the introductory thesis across Website, `README.md`, and User Documentation around the same competitive anchors and core abstraction so a reader moving from Website → GitHub → Docs experiences a continuous zoom-in rather than a change of subject.

---

## 3. Documentation Architecture: Diátaxis + Progressive Disclosure

### 3.1 The Four Diátaxis Document Kinds (The "No Blended Pages" Rule)

Following Daniele Procida's **Diátaxis** framework (used by Cloudflare, Stripe, and Supabase), user needs split across two axes — **Acquisition vs. Application** (studying vs. working) and **Action vs. Cognition** (practical steps vs. theoretical knowledge) — yielding four strict document kinds.

Every documentation page must declare and serve **exactly one kind**:

| Kind              | User Intent                                                         | Question Answered                                                       | Required Shape & Tone                                                                                                                 | What Must Never Appear Here                                                                                                 |
| :---------------- | :------------------------------------------------------------------ | :---------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------- |
| **`tutorial`**    | Learning by doing _(Acquisition + Action)_                          | _"Teach me how to succeed with a first real task."_                     | A single, deterministic, end-to-end path from clean state to verifiable output. Reassuring, ordered steps, concrete expected outputs. | Branching choices (_"you could also..."_), alternative flags, deep architectural tangents, or steps that can fail silently. |
| **`how-to`**      | Achieving a specific goal _(Application + Action)_                  | _"How do I accomplish X in my real workflow?"_                          | Goal-stated title (_"How to rotate API keys"_), assumes baseline competence, ordered actionable steps, handles real-world branching.  | Beginner onboarding explanations or exhaustive flag dictionaries.                                                           |
| **`reference`**   | Looking up exact facts _(Acquisition + Cognition)_                  | _"What are the exact parameters, types, flags, and defaults of Y?"_     | Austere, complete, structured tables and schemas mirroring the codebase or CLI parser. Zero narrative filler.                         | Opinions, tutorials, or incomplete lists ending in _"etc."_                                                                 |
| **`explanation`** | Understanding architecture & trade-offs _(Application + Cognition)_ | _"Why is the system designed this way, and how do its parts interact?"_ | Conceptual diagrams, mental models, design trade-offs, security boundaries, and failure-mode reasoning.                               | Step-by-step command recipes or unmaintained flag tables.                                                                   |

**Why strict separation matters for AI & RAG**: Vector search and coding agents perform poorly when a single page blends conceptual trade-offs, tutorial steps, and partial CLI reference tables. Separating pages by Diátaxis kind produces clean, single-intent retrieval chunks.

### 3.2 Navigation by User Journey, Not Internal Topology

Never organise sidebar navigation around internal org charts or repository directories (e.g., `/core-engine`, `/auth-service`, `/billing-worker`). Organise navigation around the **user's progression of intent**:

1. **Overview / Home**: What the product is, how its architecture fits together, and where to start.
2. **Getting Started (`tutorial`)**: Installation, 3-minute Quickstart, and First Task walkthrough.
3. **Core Features / Capabilities (`explanation` + links to `how-to` & `reference`)**: Deep dives into each major capability pillar.
4. **Workflows & Guides (`how-to`)**: Task-oriented recipes for real-world operational scenarios, including agent/CI automation and troubleshooting.
5. **Reference (`reference`)**: CLI commands, global flags, configuration keys, REST/RPC APIs, SDKs, and UI/TUI shortcuts.

### 3.3 Three-Tier Progressive Disclosure

Products with a large surface area must never dump every capability onto the entry page or hide major capabilities behind flat menus. Structure entry surfaces into three concentric tiers:

- **Tier 1 — The 30-Second Executive & Technical Pitch**:
  - One literal headline stating the category and differentiated outcome.
  - A high-signal architecture diagram (ASCII or Mermaid) showing how the components connect.
  - A scannable capability matrix mapping each problem domain to the product's mechanism.
- **Tier 2 — The 3-Minute Onboarding Funnel (Low-Friction Entry Paths)**:
  - Present the distinct ways a user can adopt the product ordered by friction (e.g., zero-config drop-in / CLI wrapper mode, full interactive/cloud workflow, and self-hosted/enterprise deployment).
  - Every command block must be copy-pasteable and work out of the box.
- **Tier 3 — The 30-Minute Deep Exploration**:
  - Rich cross-links from every Tier 1/Tier 2 section into the dedicated `how-to`, `reference`, and `explanation` pages covering every corner of the UX surface area.

---

## 4. Executable Documentation and Provenance Discipline

### 4.1 The Verifiability Law

**A documentation page may not assert a factual claim that nothing checks.** Stale documentation is worse than missing documentation because it misleads both humans and autonomous agents into broken commands.

Every factual assertion maps to a verification mechanism:

| Assertion Type                        | Required Verification Mechanism                                                                                                                         |
| :------------------------------------ | :------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **CLI Command / Flag**                | Verified against the compiled binary's `--help` output or generated directly from the parser definition.                                                |
| **Command Output**                    | Captured from a real execution in a clean environment; never hand-typed or fabricated.                                                                  |
| **Version Number**                    | Interpolated from the single source of truth at build time or omitted from prose.                                                                       |
| **Code Sample / Config Snippet**      | Parsed, compiled, or schema-validated in CI.                                                                                                            |
| **File Path or Subcommand**           | Asserted to exist in the current repository/binary tree.                                                                                                |
| **UI Label / Shortcut**               | Matched verbatim against the rendered application string or keybinding table.                                                                           |
| **Screenshot / Terminal Recording**   | Produced deterministically from a scripted scenario; never hand-cropped from an ad-hoc developer desktop.                                               |
| **Performance / Productivity Metric** | Cited with explicit measurement conditions, date, and source (`(disclosed)` primary source, reproducible benchmark target, or live telemetry endpoint). |

### 4.2 Provenance Metadata

Where supported by the documentation build system, each page should declare its kind, target persona, and verification dependencies in front-matter:

```yaml
---
title: <Action-Oriented or Literal Title>
description: <Single-sentence summary for search, SEO, and llms.txt indexing>
kind: tutorial | how-to | reference | explanation
persona: <target-persona-id>
verifies:
  commands: [...]
  tests: [...]
---
```

If a claim cannot yet be mechanically checked, either move the reasoning to an `explanation` page without hardcoding brittle facts, or mark it explicitly as tracked verification debt with an owner.

---

## 5. Technical Positioning and Marketing Copywriting

Synthesising **April Dunford's positioning methodology** (_Obviously Awesome_), **Jobs-to-be-Done**, and **Heavybit / Evil Martians developer marketing standards**, all outward-facing positioning (landing pages, product one-pagers, and `README.md` introductions) must follow five rules:

### 5.1 Anchor Against the Real Competitive Alternative

Users rarely compare your product against a single direct clone. They compare it against:

1. **The status quo / manual glue** (shell scripts, tmux tabs, spreadsheets, manual reviews).
2. **Adjacent single-layer tools** (an IDE plugin, a raw container/VM runner, a generic workflow builder).

State clearly what breaks in the status quo when scaling, and name the architectural layer your product provides.

### 5.2 The Claim → Mechanism → Proof Triad

Sceptical engineers and technical executives immediately reject unsupported adjectives. Every value claim must follow the **Claim → Mechanism → Proof** triad:

```
[Concrete Outcome / Capability]
  + [Exact Technical Mechanism that makes it possible]
  + [Measurable Proof: benchmark, live telemetry, test artifact, or copy-pasteable command]
```

- **Bad (Unverifiable Puffery)**: _"Our platform provides blazingly fast, enterprise-grade workspace isolation so your agents can collaborate seamlessly."_
- **Good (Claim → Mechanism → Proof)**: _"Spawn 20 parallel agent workspaces in under 100 ms without duplicating disk usage. Each branch mounts a copy-on-write filesystem overlay (APFS clonefile on macOS, Btrfs/ZFS snapshots or FUSE overlay on Linux, ReFS on Windows) so every agent compiles and runs tests in total isolation."_

### 5.3 Dual-Persona Alignment (Practitioner + Economic Buyer)

Technical products are adopted bottom-up by practitioners (engineers, operators, researchers) and approved top-down by economic buyers (CTOs, VPs, founders, department leads):

- **For the Economic Buyer / Executive**: Lead with orchestration leverage, governance, cost/quota control, cross-function throughput, and risk reduction.
- **For the Practitioner / Engineer**: Immediately show the exact CLI invocation, architecture diagram, escape hatches, self-hosting/exit story, and zero-lock-in file formats.

### 5.4 The 5-Second Landing Page & Hero Anatomy

Within 5 seconds of landing on a product's home page or GitHub `README.md`, a visitor must know:

1. **What the product is** (literal category + scale/scope).
2. **Who it is for** and **what problem it solves**.
3. **How to try or install it immediately**.

Structure technical landing pages in this sequence (aligned with `Website-Information-Architecture.md`):

1. **Hero Section**: Literal outcome-driven headline, mechanism-backed subheadline, copy-pasteable install one-liner or primary CTA, and a real product visual (interactive terminal, architecture diagram, or annotated UI — never abstract stock art).
2. **Early Proof / Dogfooding Block**: Production telemetry, reproducible benchmarks, open-source traction, or verifiable dogfooding evidence showing real workloads run through the system.
3. **Architecture & Differentiated Capabilities (Bento / Pillar Grid)**: Each card pairs one capability headline with the concrete mechanism underneath.
4. **The "Aha!" Workflow / Code Comparison**: Show how a 1-line command or declarative workflow replaces dozens of lines of fragile manual glue.
5. **Trust, Security & Exit Story**: Custody of credentials/data, sandboxing boundaries, open formats, and self-hosting options.
6. **Honest FAQ & Final CTA**: Address real buyer objections (pricing unit, rate limits, security model, maturity) directly.

### 5.5 Fair Competitor Comparisons (No Strawmen)

When comparing against competitors (`Competitors.md`, comparison tables, or migration guides):

- Compare against the **strongest, current version** of each competitor (re-verifying pricing and recent changelog releases before publishing).
- Acknowledge where a competitor is strong (e.g., single-editor inline autocomplete or turnkey SaaS onboarding), then state the structural trade-off and why your architecture solves the multi-system / scale problem they do not address.
- Never use disparaging tone or falsifiable absolutes; one inaccurate claim about a tool the reader already uses destroys trust in the entire page.

---

## 6. Linguistic Precision and Anti-AI-Slop Engineering

Unedited LLM prose exhibits statistically predictable lexical and structural habits (catalogued extensively in Wikipedia's _Signs of AI writing_ and technical editing standards). Apply these rules to strip robotic patterns from all authored content.

### 6.1 Voice, Tense, and Sentence Mechanics

- **Second person (`you`)**: Address the reader directly. Never use _"we"_ to describe actions the user performs (_"We run the migration"_ → _"Run the migration"_). Reserve _"we"_ strictly for signed engineering blog posts or dogfooding case studies.
- **Imperative mood for instructions**: Start procedural steps with an action verb (_"Create an isolated branch:"_, not _"You can create an isolated branch by..."_ or _"Let's create..."_).
- **Present tense for product behaviour**: Describe what the software does today in simple present tense (_"The proxy strips secret tokens before forwarding requests"_, never _"The proxy will strip..."_ or _"The proxy should strip..."_).
- **Active voice**: Name the component or actor performing the action (_"The daemon encrypts the vault with XChaCha20-Poly1305"_, not _"The vault is encrypted"_).
- **Front-loaded purpose**: Open every page with a single sentence stating what the reader will accomplish or learn. No throat-clearing preamble.
- **Paragraph & sentence length**: Keep paragraphs to one core idea (typically 2–4 sentences). Split sentences exceeding ~30 words into two sentences or a bulleted list.
- **Numbered lists vs. bulleted lists**: Use numbered lists (`1.`, `2.`, `3.`) **only** when sequence/order matters (step-by-step procedures, ranked priorities). Use bulleted lists or tables for unordered properties.

### 6.2 Banned AI-Slop Vocabulary

Do not use the following words and phrases in user-facing documentation, READMEs, or marketing copy:

| Category                          | Banned Words & Phrases                                                                                                                                                                                                     | Replacement Discipline                                                                                                                    |
| :-------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------- |
| **LLM Puffery Verbs**             | `delve`, `dive into`, `unleash`, `unlock`, `supercharge`, `harness`, `elevate`, `spearhead`, `revolutionize` / `revolutionise`, `transform`, `foster`, `underscore`, `empower`, `streamline`, `skyrocket`                  | Use literal technical verbs: `run`, `spawn`, `isolate`, `intercept`, `encrypt`, `route`, `verify`, `measure`, `enforce`.                  |
| **LLM Abstract Nouns**            | `tapestry`, `testament`, `beacon`, `realm`, `landscape`, `paradigm`, `synergy`, `ecosystem` (when used as filler), `journey`, `symphony`, `cornerstone`, `catalyst`                                                        | Name the concrete system object: `cluster`, `daemon`, `repository`, `sandbox`, `toolchain`, `workflow`, `market`.                         |
| **Empty Marketing Adjectives**    | `blazingly fast`, `lightning-fast`, `seamless` / `seamlessly`, `robust`, `cutting-edge`, `next-generation`, `game-changing`, `state-of-the-art`, `world-class`, `holistic`, `bespoke`, `frictionless`, `magic` / `magical` | State the measurable property or latency: `sub-second`, `zero-copy`, `kernel-enforced`, `mutually authenticated (mTLS)`, `single-binary`. |
| **Patronising Minimisers**        | `simply`, `just` (as in _"just run..."_), `easily`, `effortlessly`, `obviously`, `of course`, `trivially`, `merely`                                                                                                        | Delete the adverb and state the step directly. If a step fails, calling it _"simple"_ blames the user.                                    |
| **Throat-Clearing Filler**        | `In today's fast-paced world`, `In the ever-evolving landscape of`, `It is important to note that`, `It should be noted that`, `It is worth mentioning`, `Needless to say`, `As we all know`                               | Delete the preamble and start with the factual clause.                                                                                    |
| **Incomplete Reference Tailings** | `etc.`, `and so on`, `and more`, `among others` (inside reference tables or flag lists)                                                                                                                                    | In `reference` pages, list every supported value or link to the exhaustive enum/command; in overviews, write _"including X, Y, and Z"_.   |

### 6.3 Structural and Syntactic AI Tells to Eliminate

Beyond individual words, eliminate these six structural patterns characteristic of unedited LLM output:

1. **Negative-Parallelism Clichés (_"It's not just X — it's Y"_ / _"More than just a..."_)**:
   - _Bad_: _"It's not just a task runner — it's a complete operating system for your team."_
   - _Good_: _"It schedules, sandboxes, and records concurrent agent sessions across local workstations and cloud VMs."_
2. **Trailing Participial Significance Clauses (_"...thereby highlighting / ensuring / reflecting..."_)**:
   - _Bad_: _"The proxy redacts env vars in transit, thereby underscoring our commitment to enterprise security."_
   - _Good_: _"The proxy redacts declared environment variables in transit before requests leave the host."_
3. **Compulsive Rule-of-Three Cadence**:
   - Avoid stacking three rhythmic adjectives before every noun (_"fast, secure, and reliable"_) or ending every section with a three-noun summary triplet. Vary sentence length and structure naturally.
4. **Copula Avoidance (_"serves as"_, _"stands as"_, _"acts as a testament to"_)**:
   - Replace inflated linking phrases with `is` or a direct active verb.
5. **Vague Authority Attributions**:
   - Never write _"Industry leaders agree"_ or _"Studies show"_. Cite the specific benchmark, specification, or primary source with a date and link, or delete the claim.
6. **Summarising Conclusion Paragraphs**:
   - Never end a documentation page or section with _"In conclusion, X provides a powerful way to..."_. End with the last concrete step, verification output, or **"Next Steps"** link table.

### 6.4 Locale and Spelling Boundary Rules

- **Consistent Prose Locale**: Follow the English variety configured by the target project (e.g., US English or British English) consistently across all prose headings, paragraphs, and table descriptions.
- **Verbatim Code & Identifier Exemption**: Regardless of prose locale, **always preserve exact source spelling** inside:
  - Code blocks and inline command invocations
  - CLI flag names (e.g., `--color`, `--authorize`)
  - Configuration keys, JSON/YAML/TOML fields, and API endpoints
  - Proper product names, company names, and third-party package identifiers
- **Spellchecker Alignment**: Ensure the repository's spellchecker configuration (e.g., `.cspell.json`) includes the chosen prose dictionary plus all valid project domain terms so pre-commit and CI hooks pass cleanly.

---

## 7. Surface-Specific Blueprints

### 7.1 GitHub `README.md` Blueprint

A repository's root `README.md` is simultaneously its highest-traffic landing page and the primary file ingested by coding agents cloning the repo. Structure it in this exact order:

1. **Header & Badges**: Project title, 1-sentence value proposition, build/release/licence badges, and quick navigation links (`Docs`, `Quickstart`, `Architecture`, `CLI Reference`).
2. **Executive Framing & Core Thesis**: Explain _why_ the product exists and the mental model for operating it (speaking to both technical leadership and individual practitioners), backed by a capability summary table.
3. **Big-Picture Architecture Diagram**: An immediately readable diagram (ASCII or Mermaid) showing the major runtime components, data/control planes, and trust boundaries, followed by a brief breakdown of each tier.
4. **Ways to Get Started (Ordered by Friction)**:
   - Provide 2–3 clear adoption paths (e.g., Path 1: Zero-friction CLI/local start; Path 2: Drop-in wrapper / minimal-impact integration into existing workflows; Path 3: Self-hosted / cloud / enterprise deployment).
   - Include multi-method installation instructions (one-liner installer, package managers such as Homebrew/Scoop/Nix/apt/rpm, and verified release binaries).
5. **Production Proof / Benchmarks / Dogfooding Evidence**: Concrete, verifiable evidence of the tool in production (real workload tables, benchmark numbers with reproducible commands, or live telemetry badges).
6. **Feature Deep-Dive Matrix**: A structured table linking every major feature area to its documentation page and relevant CLI/API entry point.
7. **Community, Security & Licence Footer**: Links to contributor docs (`CONTRIBUTING.md` / `docs/contributors/`), security disclosure policy, and licence.

### 7.2 Documentation Site Page Blueprints

- **Landing Page (`docs/index` or `app/page.mdx`)**:
  - Must orient a new visitor in under 30 seconds: product synopsis, architecture diagram, the 3 ways to get started, and categorized navigation cards/tables leading into every documentation section.
- **Feature Page (`explanation` + `how-to` links)**:
  - 1-sentence capability summary → How the mechanism works (with diagram or data-flow steps) → Copy-pasteable CLI/config examples → Security/platform edge cases → Links to full CLI/API reference.
- **CLI / API Reference Page (`reference`)**:
  - Exact synopsis (`<bin> <subcommand> [OPTIONS] <ARGS>`) → Default behaviour table → Complete options/flags table (Flag, Type, Default, Description) → Practical invocation examples (interactive, non-interactive/CI, JSON output).

---

## 8. Agent-First Content Discovery (`/llms.txt`, `/llms-full.txt`, and CLI Introspection)

Third-party AI coding agents (`claude`, `codex`, `gemini`, `cursor`, `opencode`, `amp`) and web-connected LLM services increasingly discover and operate software tools autonomously without human priming.

### 8.1 Multi-Channel Agent Discovery Surfaces

An unprimed agent discovers how to install and use a software product through four primary channels, all of which must agree 100%:

1. **`/llms.txt` (The Curated Context Map)**:
   - Served at the documentation root (`https://docs.<domain>/llms.txt`), main domain root (`https://<domain>/llms.txt`), and repository root (`llms.txt`).
   - Follows the [llmstxt.org](https://llmstxt.org) specification:
     1. `# <Project Name>` (H1 title)
     2. `> <Dense 1-paragraph summary of what the product is, its core architecture, and its primary CLI/API entry points>` (blockquote)
     3. Concise operational synopsis (the 3 ways to start and critical agent-caller rules)
     4. `## <Section Name>` headings containing bulleted links `- [Page Title](URL): Concise 1-sentence description of what the page covers`
2. **`/llms-full.txt` (The Single-File Complete Operational Manual)**:
   - Served alongside `/llms.txt` for agents and RAG indexers that ingest the full operational documentation in a single HTTP fetch.
   - Contains the complete, self-contained technical manual: architecture, installation, default behaviours, decision matrix (_"When an agent wants to X → run command Y"_), full CLI command & flag reference, configuration schema, and troubleshooting/anti-patterns.
3. **HTTP Discovery Headers (Where Supported by Hosting)**:
   - Advertise `/llms.txt` and `/llms-full.txt` via HTTP `Link` headers on documentation responses:
     ```http
     Link: </llms.txt>; rel="llms-txt", </llms-full.txt>; rel="llms-full-txt"
     ```
4. **Self-Documenting CLI (`<bin> --help`, `<bin> <subcommand> --help`, `--json`)**:
   - Agents in a terminal environment probe `<bin> --help` first.
   - Ensure `<bin> --help` prints the canonical binary name (never an internal wrapper binary name), a clear 1-line description, a concise quick-reference example block in `long_about` (`--help`), and accurate `[default: ...]` values for every flag.

### 8.2 Designing Content for Agent Callers (Anti-Hang & Determinism Rules)

When documenting a CLI or SDK that another AI agent might invoke from inside a non-interactive tool call:

- **Explicitly document non-blocking / detached flags**: Highlight `--detach`, `--non-interactive`, `--yes`, and `--json` flags prominently in `llms.txt`, `llms-full.txt`, and `--help` so an orchestrating agent never launches an interactive TUI that hangs its own tool-execution shell.
- **Provide an Agent Decision Matrix**: Include a table mapping common agent goals (_"Start a background task"_, _"Inspect logs"_, _"Send follow-up input"_, _"Run in an isolated branch"_) to the exact idempotent command and JSON output field to parse.
- **Chunk Independence**: Keep individual documentation pages under ~2,000 tokens and make every H2/H3 section self-contained (repeating the subcommand or config section name rather than using ambiguous pronouns like _"this mode"_ or _"the above flag"_).

---

## 9. Verification Loops and Quality Gates

Never consider a documentation or copywriting overhaul complete until it passes all three verification tiers:

### 9.1 Tier 1 — Automated Build, Link, Style, and CLI Parity Gates

1. **Static Site & Search Index Build**: Run the documentation and website production builds (`build` + search index generation) and verify zero TypeScript, MDX, or broken internal link errors.
2. **CLI `--help` Parity Audit**: Execute `<bin> --help` and `<bin> <subcommand> --help` for every documented command and verify that every flag name, enum value, and `[default: ...]` documented in prose, `README.md`, and `llms-full.txt` matches the compiled binary.
3. **Anti-Slop & Linter Gate**: Run markdownlint, prettier, spellcheck (`cspell`), and a regex scan across all modified prose files for the banned words and rhetorical patterns in §6.2–§6.3.

### 9.2 Tier 2 — Blind Persona Testing (Human Buyer Simulation)

For positioning pages, one-pagers, landing pages, and `README.md` overviews, run the protocol in [`Blind-Persona-Testing.md`](../skills/Blind-Persona-Testing.md):

- Spawn fresh, isolated sub-agents role-playing sceptical buyer personas with no access to internal specs.
- Verify that each persona identifies the product category, core differentiator, and primary adoption path within a 30-second skim, and resolve every credibility or economic objection before publishing.

### 9.3 Tier 3 — Blind Unprimed Agent Discovery Experiments

Verify that a completely unprimed third-party agent can discover and operate the product accurately from scratch:

1. **Baseline Control Run (Zero Context)**:
   - Run an unprimed LLM agent in an empty directory with tools disabled (`--no-session-persistence`) and ask it to answer core architectural and operational questions about the product. Record its baseline score (establishing what is missing or stale in pre-cutoff training weights).
2. **Unprimed Discovery Run (Clean Environment + Discovery Artifacts)**:
   - Place only the public discovery artifacts (`llms.txt`, `llms-full.txt`, `README.md`, and the compiled CLI binary on `PATH`) in a clean temporary directory or VM.
   - Task a fresh, unprimed agent (`--no-session-persistence`) with discovering the product, explaining its architecture and default behaviours, and verifying the exact command sequence for a realistic multi-step workflow against `<bin> --help`.
3. **Discrepancy Resolution Loop**:
   - Require the blind agent to report any disagreement between `llms.txt` / `README.md` / docs and `<bin> --help`.
   - Fix every reported discrepancy in the docs or CLI help text and re-run the blind experiment until the unprimed agent achieves **100% factual and syntactic accuracy with zero docs-vs-binary disagreements**.
