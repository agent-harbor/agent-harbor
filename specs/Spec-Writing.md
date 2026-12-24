---
title: Automated Specification Writing
status: Draft
last_updated: 2025-12-16
---

# Automated Specification Writing

## Overview

`ah spec` is the command for the whole **specification lifecycle** — not just a
one-shot generator. It has two jobs, run by two different kinds of loop:

- **Generation** (`ah spec new`, modes `--quick` / `--deep`) turns a brief
  description into a document suite. This is a mostly-**deterministic pipeline**
  (a known set of documents produced from templates), so it runs as a rigid loop
  with rigid tool calls.
- **Refinement** (`ah spec refine`) hardens an _existing_ suite by subjecting it
  to rounds of independent, adversarial, open-ended external design review, and
  iterating to a strict convergence bar. Refinement is **judgment-heavy and
  open-ended**, so it runs as an **agentic loop** (a supervising agent that calls
  rigid tools for the mechanical sub-steps).

The split matters: the earlier design tried to bolt "refine until quiet" onto the
generator as a fixed pipeline, which produces false convergence (see
[Specification Refinement Methodology](#specification-refinement-methodology) and
the [Agentic-Loop Design Insights](Agentic-Loop-Design-Insights.md)). Generation
and refinement are different problems and get different loop modes.

## Goals

- Turn a brief description into an actionable, machine-parseable document suite
  (generation), and take an existing suite from "internally plausible" to
  "independently reviewed and found sound" (refinement).
- Make refinement a **first-class, resumable, checkpointed campaign** — like
  `ah implement` — with an honest convergence ledger, not a one-shot pass.
- **Refinement revises design, never the requirements.** A
  finding that would change a requirement goes to the developer
  as a `requirements.change` decision (see
  [Findings against requirements](#findings-against-requirements)).
- **Keep specifications compressed, never turning specs into prose code.**
  Express contracts in minimal tokens by referencing established protocols,
  domain terminology, and standard patterns
  ([Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md#specifications-as-token-efficient-semantic-compression)),
  relying on periodic consolidation passes to strip code-like bloat.
- **Ground design in adopted Design Principles, online state-of-the-art research, and verifiable truthfulness.**
  Generation and refinement evaluate designs against
  [`Design-Principles.md`](Design-Principles.md) (adopted Shared Principles
  1–18, plus `AH-P1`..`AH-P3`), privacy-safe online state-of-the-art research
  (informing choices without acting as standalone authority), pragmatic
  spec–implementation co-evolution, and the three-part truthfulness contract in
  [Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md#verifiable-truthfulness-of-specifications-and-product-claims).
- **Track requirement provenance and require first-hand developer confirmation before changing developer-approved Requirements or Design Principles.**
  Requirement statuses record whether a card is developer-confirmed
  (`[status:approved]`), policy-distilled sufficiently close to what the
  developer already stated (`[status:approved by policy:…]` under `FM-REQ50`,
  flagged as policy-approved and reviewable), or agent-proposed
  (`[status:proposed]`). First-hand developer confirmation (`by operator` /
  named human developer in a direct channel, never an agent or manager relay)
  gates all changes to `Design-Principles.md`, dated developer rulings,
  modifications or deletions of previously developer-approved
  (`[status:approved]`) or policy-distilled (`[status:approved by policy:…]`)
  `<NS>-REQ<n>` requirements, and requirement proposals under
  `[areq-ledger] approval = "manual"`; agent-proposed (`[status:proposed]`)
  requirements and revisable `Design` prose may be changed more freely in
  light of implementation or field-use evidence under independent review,
  while `[milestones] spec-approval = "required"` continues to require
  first-hand developer approval until the `[PROPOSED]` diff-aware
  `design-approved` gate ships
  ([Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md#pragmatic-specimplementation-co-evolution-and-requirement-scoped-approval)).
- **Agentic where judgment dominates, rigid where it doesn't**: an agentic
  supervisor for refinement that calls deterministic, verifiable tools
  (bundle / review / triage / apply / lint / commit) for every mechanical step.
- Reuse existing machinery rather than reinvent it: **named bundles**
  (`ah bundle` + the `[bundles.*]` config, see [Configuration.md](Configuration.md)),
  `ah ask` (with `--attach-bundle`, `--private` isolation, and `--browser`
  real-Chromium), the `ah implement --loop` runtime + loop driver, its workspace
  isolation modes, and sub-agents.
- Bake in the scaffolding that agentic loops need (checkpoint-per-round, external
  relaunch watchdog, incremental commits, output verification) so refinement
  survives multi-hour runs.

## `ah spec` — command architecture

### Subcommands

| Command                                  | Loop mode             | What it does                                                                                       |
| ---------------------------------------- | --------------------- | -------------------------------------------------------------------------------------------------- |
| `ah spec new <description>`              | rigid                 | Generate a document suite (`--quick` \| `--deep`). Replaces the bare `ah spec <description>` form. |
| `ah spec refine [<subsystem-glob>]`      | **agentic** (default) | Run the external-design-review refinement loop to convergence over one or more subsystems.         |
| `ah spec consolidate [<subsystem-glob>]` | smart                 | Run only a consolidation/simplification pass (remove redundancy, resolve contradictions).          |
| `ah spec status`                         | —                     | Render the refinement ledger: per-subsystem convergence signals.                                   |

`ah spec <description>` (no subcommand) remains a shortcut for `ah spec new`.

Refinement operates over **named bundles**, not a bespoke packer. Each subsystem
is a bundle declared in `[bundles.*]` config and produced by the general
[`ah bundle`](CLI.md#ah-bundle) command; `ah spec refine` calls `ah bundle` for
the bundle step and never shells out to `repomix` directly. `<subsystem-glob>`
selects bundles by name.

### Execution model

- **Generation** is a rigid pipeline: resolve the document set → generate each
  from a template (fan out across providers, take the best) → write. `--deep`
  hands off to `ah spec refine` instead of the old single, un-applied coherence
  pass.
- **Refinement** defaults to `--loop agentic`, reusing the `ah implement`
  agentic runtime (`run_agentic`: a supervising agent session + a per-campaign
  REST server + sub-agents). The supervisor is driven by a new
  `ah-lib/workflows/subagent-spec-refinement.md` (analogous to
  `subagent-milestone-execution.md`); it runs the loop below and **calls rigid
  tools** for every mechanical step. `--loop rigid` provides a deterministic,
  weaker fallback (fixed rounds, no consolidation judgment); `--loop smart` is
  reserved.
- **Isolation & scale**: refinement inherits the standard `ah` workspace
  isolation modes (`--sandbox`, `--working-copy` — e.g. a `worktree` or
  `cow-overlay` working copy), so a long run never blocks the primary tree.
  Worktree isolation is one option, not a requirement; the loop is
  isolation-agnostic. The agentic runtime supplies the
  [relaunch watchdog](Long-Horizon-Task-Execution.md#relaunch-watchdog) and
  checkpoint discipline
  the [case study](Agentic-Loop-Case-Studies/2026-07-external-review-and-login-campaign.md)
  showed are mandatory.

### The refinement loop (per subsystem, per round)

Driven by the agentic supervisor; every numbered step is a rigid tool call the
supervisor makes and verifies:

1. **Bundle** — `ah bundle <subsystem>` emits the subsystem's review pack (its
   `primer` — Glossary + Architecture-Map — plus the subsystem's specs), sized
   for one review submission.
2. **Review** — dispatch the pack to **≥2 independent reviewers** (distinct models
   via `ah ask --include chatgpt,gemini`, distinct personas via the
   `{{REVIEWER_PERSONA}}` slot: security / SRE / cost, and/or **local agents**
   fed the same prompt and told to use web research via `ah ask --with-agents` /
   `--only-agents`), each in an **isolated fresh session** (browser `--private`
   temporary chat, or a fresh local-agent session), using the open-ended
   [External Design Review Prompt](#external-design-review-prompt). The
   **query modality is a knob** (see below): each review can run as a
   deep-research session, an extended-thinking (`--deep-think`) session, or a
   regular `ah ask`. **Verify each output is on-topic** before accepting; reject
   and retry any review that bleeds another subsystem's context.
3. **Triage** — spawn **un-primed** triage sub-agents that dedup each finding
   against the current spec, separating "already present" from genuinely-new
   (never told what proportion to expect).
4. **Apply** — fold genuinely-new findings into the spec in **design-as-planned
   voice** (no changelog / history markers); **commit** the round.
5. **Consolidate** (every _N_ rounds, and before declaring convergence) — remove
   redundancy, resolve contradictions, question whether the subsystem can be
   simplified/merged. A round that _introduces_ a contradiction is a **regression**.
6. **Update the ledger and gate** — record the round's signals; mark the
   subsystem `converged` only under the strict test below, else queue another
   round.

### Subsystem bundles and reviewer configuration

- **Subsystem bundles.** Each subsystem is a named bundle in `[bundles.*]`
  config (see [Configuration.md](Configuration.md) and
  [`ah bundle`](CLI.md#ah-bundle)), giving its `include` globs and `primer`
  (Glossary + Architecture-Map). This replaces the ad-hoc `repomix-*` Justfile
  targets — those become bundle declarations. `<subsystem-glob>` on any `ah spec`
  command selects bundles by name.
- **Reviewers.** `--reviewers <spec>` — e.g. `chatgpt,gemini` (models),
  `chatgpt:security,chatgpt:sre,chatgpt:cost` (personas), or `--with-agents` /
  `--only-agents` to add/route to **local agents** (fed the same review prompt
  and told to use web research). Default is **≥2 distinct** perspectives; a
  single-reviewer run is refused for a convergence claim (correlated blind spots
  — see the insights doc). Reviews always run in an isolated session
  (browser `--private` temporary chat, or a fresh agent session).
- **Query modality.** A review is an **ask**, and inherits the modality
  vocabulary of `ah ask` — `deep-research` (default for the deepest passes),
  `deep-think` (extended thinking), or `instant` — chosen per campaign or per
  round. This is orthogonal to reviewer identity: any reviewer can run in any
  modality.

  Mechanically the loop calls `sdk.ask()`, which is
  `POST /api/v1/ask` ([Task-Orchestration-SDK](Task-Orchestration-SDK.md)); the
  server performs the fan-out. This matters for more than plumbing: reviewer
  isolation (`incognito`), reviewer selection, and the modality above are the
  loop's to choose, while **which browser profile is authenticated, whether a
  login must be re-acquired, and which LLM endpoint a local agent is pinned at
  are the deployment's** and are never visible to the loop. A campaign
  therefore carries no provider credential of its own, which is what makes
  loops safe to override in `ah-lib/`.

### The refinement ledger (state, resumability, honesty)

Refinement is a campaign with durable state, recorded in a
`.spec-refinement/<project>.milestones.org` file using the standard
[milestone-file format](Milestones-Files.md) — the single progress-tracking
format (there is no separate `.status.org`). Each **subsystem is a tracked
unit** whose `:status:` advances `planned → in_progress → completed` where
`completed` means _converged_. Per round the unit records: reviewers used, **new
must-fix findings**, **contradictions introduced**, **rounds since the last new
must-fix**, consolidation passes run, and the convergence verdict. This file is
the resumable campaign state _and_ the honest dashboard `ah spec status` renders
(the standard milestone index/status table). These signals — not "the reviewer
had less to say" — define progress.

#### Round artifacts and the decision record

Each review round keeps its own artifacts beside the ledger: the raw reviewer
answers under `reviews/<bundle>/round-<n>/` and the round's findings document at
`findings/<bundle>.round-<n>.findings.org`. Nothing a later round writes
replaces them. The primed evaluator records its verdict (`accept` / `reject` /
`defer`) and a one-line rationale on every finding of the round, rejected ones
included, in that document. It is the campaign's decision record: the next
round's judgment of whether a finding repeats one already rejected, and the
operator's audit of the campaign, both read it.

A reviewer answer shorter than a review with its mandatory sections can be (400
characters) is not a verdict. Chat automation has returned exit-0 answers that
were a citation chip or a single code span; sent on to triage, such an answer
reads as "nothing to report". The review sub-tool re-asks once, then records the
reviewer as unreadable: it is omitted from `:reviewers:` and the round can not
certify anything through it.

A bundle selector that names a bundle while no bundle configuration is visible is
refused rather than resolved to the whole project directory, and a bundle whose
`include` or `primer` pattern matches no file is refused rather than packed
without that document.

#### The round record (normative)

Every round is one `**** Round <n>` entry whose properties are defined below.
Each is a signal the round **observed**; none is a verdict the round reached, and
[`ah spec record-round`](CLI.md#ah-spec) re-derives the verdict from them.

- `:reviewers:` — **the reviewers whose verdicts this round could READ**, by
  identity, deduplicated; `none` when there were no such reviewers. A reviewer is
  recorded here whether it came back clean or came back with must-fix findings —
  the field is the roster of opinions **obtained**, not of opinions solicited and
  not of opinions that agreed. A reviewer that was dispatched and whose answer
  nobody could parse is **omitted**: it certified nothing, and counting it would
  let a parse failure advance a gate that reads this field as "independent
  reviewers". A round in which two reviewers read and both filed must-fix gaps
  therefore records both, and is a _productive_ round rather than an empty one —
  a ledger in which `:reviewers:` recorded only the agreeing reviewers could not
  tell that round apart from a round nobody reviewed.
- `:new_must_fix_count:` — genuinely-new must-fix findings accepted in triage
  this round. Zero means triage accepted nothing, which is why clause 5 of
  [Convergence, defined](#convergence-defined) requires a history that is not
  zero throughout.
- `:contradictions_introduced:` — internal contradictions this round's apply step
  created that the pre-round snapshot did not have.
- `:frame_challenge_open_count:` — open challenges the frame-challenge lens
  returned. A lens whose answer could not be read counts as **one open
  challenge**, never as an empty one.
- `:rounds_since_new_must_fix:` — re-derived by the writer from the history; a
  caller does not supply it.
- `:consolidation_passes:` — consolidation passes run during this round. A
  consolidation pass is not a review and never contributes to `:reviewers:`.
- `:convergence_verdict:` — re-derived by the writer from the gate below.
- `:checkpoint_commit:` — the commit this round's applied edits landed in, or
  `none` when the round applied nothing.

### Convergence gate (normative)

A subsystem is marked `converged` only when **all** hold (see
[Convergence, defined](#convergence-defined)):

1. ≥2 independent reviewers surface **no new must-fix design gap**;
2. the most recent round introduced **zero new internal contradictions**;
3. a **frame-challenge lens is empty**;
4. the subsystem has **survived ≥2 independent re-reviews**; and
5. **≥1 round in the subsystem's history recorded a new must-fix finding** — a
   campaign that has never found anything has not shown it can.

`ah spec refine` stops a subsystem when it converges and continues the others;
`--until-converged` (default) runs to the gate, `--rounds N` caps the work.

## Workflow Commands

The slash-commands below are the WebUI/TUI [workflow-command](Glossary.md) surface
for the `ah spec` subcommands defined in
[command architecture](#ah-spec--command-architecture): `/quickspec` →
`ah spec new --quick`, `/deepspec` → `ah spec new --deep`, `/refinespec` →
`ah spec refine`. They share one implementation; the CLI form is authoritative.

### `/quickspec <description>`

A lightweight specification process suitable for:

- New features within existing products
- Small subsystems with clear scope
- Time-sensitive projects requiring rapid documentation
- Projects where requirements are relatively well-understood

**Characteristics:**

- Uses standard thinking models (Claude Sonnet, GPT-4o)
- **Skips refinement entirely** — generates the suite in a single pass and
  stops (no convergence-gate campaign). Maps to `ah spec new --quick`.
- Generates core documents only (5-8 documents)
- Completes in 15-30 minutes of agent time

### `/deepspec <description>`

A comprehensive specification process suitable for:

- New products or major product lines
- Complex systems with significant architectural decisions
- Projects requiring extensive market research
- Enterprise software with compliance requirements

**Characteristics:**

- Uses deep research capabilities (Perplexity Deep Research, Claude with extended thinking, GPT Pro)
- **Generation then refinement to the convergence gate** — after generating the
  suite, `/deepspec` chains straight into `ah spec refine` and drives the
  campaign until the ledger's convergence gate passes (not a fixed round count).
  Maps to `ah spec new --deep`, which hands off to `ah spec refine
--until-converged`.
- Generates full document suite (15-30+ documents)
- May take 1-4 hours of agent time
- Includes business and marketing documents

### `/refinespec [<subsystem-glob>]`

A **refinement** process that hardens an **existing** specification suite through
rounds of independent, adversarial external design review — as opposed to
`/quickspec` and `/deepspec`, which _generate_ a suite from a description.
Refinement is the workflow that takes a spec from "internally plausible" to
"reviewed by strong independent critics and found sound." Suitable for:

- Maturing a spec before an implementation campaign commits engineering time
- Enterprise/commercial specs where design defects are expensive to discover late
- Any suite that has grown large enough that cross-document contradictions and
  under-specified seams are likely

**Characteristics:**

- Bundles the suite into focused per-subsystem review packs (see
  [Refinement methodology](#specification-refinement-methodology)); an optional
  `<subsystem-glob>` restricts the round to matching packs.
- Sends each pack to **independent external reviewers** (distinct models, and
  distinct framings) for **open-ended** design review, not a fixed checklist.
- Deduplicates findings against the current spec with an **un-primed** triage,
  applies genuinely-new findings in **design-as-planned voice**, and **re-reviews
  to convergence**, with periodic **consolidation** passes that remove redundancy
  and resolve contradictions.
- Runs indefinitely by design: a subsystem is "converged" only under the strict
  test in the methodology section, and refinement is expected to keep finding
  frame-level improvements long after gap-finding tapers off.

## Document Taxonomy

### Tier 1: Core Documents (Both quickspec and deepspec)

These documents are always generated:

| Document                        | Description                                   | Purpose                                                   |
| ------------------------------- | --------------------------------------------- | --------------------------------------------------------- |
| `Authoritative-Requirements.md` | The developer's authoritative, certain intent | Record what we are _sure_ the developer wants (see below) |
| `Initiative-Brief.md`           | One-page executive summary                    | Align stakeholders on vision                              |
| `PRD.md`                        | Product Requirements Document                 | Define what to build and why                              |
| `MVP-Definition.md`             | Minimum Viable Product scope                  | Establish initial release boundaries                      |
| `UX-Flows.md`                   | User experience flows and journeys            | Define user interactions                                  |
| `Architecture.md`               | Software component architecture               | Guide technical implementation                            |
| `API-Contracts.md`              | High-level API definitions                    | Establish component interfaces                            |
| `Information-Architecture.md`   | URL schemes, data models                      | Structure information hierarchy                           |
| `Deployment-Overview.md`        | High-level deployment strategy                | Plan release and operations                               |

#### Provenance: developer intent vs agent-decided content

A core principle of Agent Harbor's spec-driven design is distinguishing **what we are certain
the [developer](Glossary.md) wants** from **what the agents decided or inferred**. The
former is authoritative and must not be overridden by agents; the latter is revisable. Two
mechanisms encode this:

1. **`Authoritative-Requirements.md`** (Tier 1, always generated) — the developer's authoritative
   intent, captured **verbatim or explicitly confirmed** from their description: the project's
   purpose, mandated features, hard constraints, and non-negotiables. It is the canonical
   source of the **requirements** that the [Manager Agent](Manager-Agent.md) stays
   aligned with. Content here is _developer-authoritative_; agents may propose additions
   but must mark them as proposals until the developer confirms. Everything else in the
   spec set (the agent-generated `PRD.md`, `Architecture.md`, the discovered table-stakes
   features, etc.) is _agent-decided_ and revisable.
2. **Per-item provenance** — where individual requirements/features can be either
   developer-stated or agent-inferred, they carry a provenance marker so the distinction
   survives at item granularity (see [Feature-Catalog.md](Feature-Catalog.md) `:origin:`).

The spec-producing process MUST populate `Authoritative-Requirements.md` from the developer's
input (not from agent inference) and MUST set provenance on generated items. Downstream
consumers — most importantly the Manager Agent — **read these files**; the authoritative
requirements are never re-derived ad hoc or injected as free text.

How to write requirements (as outcomes, with required means labelled as
non-negotiable constraints) and how design traces to them is defined once, in
[Spec-Driven-Development.md § Requirements vs. Design](../ah-lib/guides/Spec-Driven-Development.md#requirements-vs-design).
The generated suite follows it: architecture components and technology decisions carry a
`Serves:` field (see the [Architecture Template](#architecture-template)).

### Tier 2: Technical Documents (Both, expanded in deepspec)

| Document                      | Description                           | When Generated            |
| ----------------------------- | ------------------------------------- | ------------------------- |
| `Database-Schema.md`          | Data models and relationships         | When persistence required |
| `REST-API.md`                 | Detailed REST endpoint specifications | When HTTP APIs exist      |
| `GraphQL-Schema.md`           | GraphQL type definitions              | When GraphQL APIs exist   |
| `CLI-Reference.md`            | Command-line interface specification  | When CLI exists           |
| `Configuration.md`            | Configuration options and defaults    | Always                    |
| `Error-Handling.md`           | Error codes, messages, recovery       | Always                    |
| `Security-Requirements.md`    | Auth, encryption, secrets             | Always                    |
| `Performance-Requirements.md` | Latency, throughput, scalability      | When applicable           |
| `Testing-Strategy.md`         | Test categories and coverage          | Always                    |

#### CLI Specifications vs. Domain Specifications

CLI command specifications (e.g. `CLI-Reference.md` or modular files under `specs/CLI/<command>.md`) define the **user and process invocation contract**, not the internal architecture of the subsystem.

- **CLI Specifications Own**: Command-line syntax, arguments, options, flags, environment variable mappings (`AH_*`), interactive vs non-interactive execution modes, terminal allocation, TTY detection, pipe handling (e.g., `SIGPIPE`), exit code taxonomy, stdout/stderr formatting (`--json` vs tables), and local argument validation. They MUST reference and link the authoritative domain specifications.
- **Domain Specifications Own**: Core subsystem architecture, data models, invariant boundaries, state machine transitions, cryptographic protocols, wire formats, and backend persistence. Domain specifications MUST NOT describe transient CLI flag mechanics or CLI-only presentation formatting.

### Tier 3: Business Documents (deepspec only)

| Document                      | Description                                    |
| ----------------------------- | ---------------------------------------------- |
| `Business-Case.md`            | Value framing and ROI analysis                 |
| `Problem-Statement.md`        | Opportunity assessment with evidence           |
| `Success-Criteria.md`         | Business objectives and metrics                |
| `Value-Proposition.md`        | Marketing-friendly positioning                 |
| `Assumptions-Dependencies.md` | Critical assumptions and external dependencies |
| `User-Research-Plan.md`       | Research questions, methods, participants      |
| `Personas.md`                 | Target user archetypes                         |

### Tier 4: Compliance Documents (deepspec only)

| Document                        | Description                                     |
| ------------------------------- | ----------------------------------------------- |
| `Regulatory-Assessment.md`      | Industry-specific requirements                  |
| `Data-Protection-Assessment.md` | DPIA, privacy considerations                    |
| `Terms-Changes.md`              | TOS, privacy policy, cookie policy updates      |
| `Threat-Model.md`               | Abuse cases and mitigations                     |
| `Security-Checklist.md`         | Auth, secrets, logging, encryption requirements |
| `Pen-Test-Plan.md`              | Security testing approach                       |

### Tier 5: Go-to-Market Documents (deepspec only)

| Document                  | Description                                                                                                                         |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------------------------- |
| `GTM-Plan.md`             | Audience, channels, timing, messaging                                                                                               |
| `Launch-Brief.md`         | External narrative for press/marketing                                                                                              |
| `Product-Messaging.md`    | Claims and proof points                                                                                                             |
| `FAQ.md`                  | External and internal Q&A                                                                                                           |
| `Sales-Enablement.md`     | Value props, objection handling                                                                                                     |
| `Battlecards.md`          | Competitive positioning                                                                                                             |
| `Pricing-Packaging.md`    | How to quote, edge cases                                                                                                            |
| `Onboarding-Materials.md` | Guides, checklists, templates                                                                                                       |
| `Product-One-Pagers.md`   | One self-contained pitch per offering — the blind-test artifacts (see [Market Validation](#market-validation-and-the-stage-ladder)) |
| `Website-IA.md`           | Design-handoff information architecture: full sitemap with URLs, page templates, nav spec, user flows                               |
| `Legal-Readiness.md`      | Launch-phased legal document plan (ToS, DPA, certificates/claims review) with spend gates                                           |

## Document Status Lifecycle

Every claim, decision, or requirement within specification documents carries a status indicator. This enables readers (human and AI) to understand which parts are authoritative.

### Status Values

```
proposed    → Under consideration, not yet reviewed
draft       → Being actively developed, expect changes
review      → Submitted for stakeholder review
approved    → Accepted as authoritative, implementation may proceed
implemented → Reflected in shipped code
deprecated  → No longer applicable, superseded by other content
rejected    → Explicitly decided against
```

### Status Application

Status applies at multiple granularities:

**Document-level status** (in YAML frontmatter):

```yaml
---
title: MVP Definition
status: approved
last_updated: 2025-12-16
approved_by: ['@alice', '@bob']
---
```

**Section-level status** (inline markers):

```markdown
## Authentication Flow [status:approved]

Users authenticate via OAuth 2.0 with PKCE...

## Session Management [status:proposed]

Sessions are maintained using JWT tokens...
```

**Requirement-level status** (list markers):

```markdown
### Functional Requirements

- [approved] User can create new projects from templates
- [proposed] User can share projects with team members
- [draft] User can export project as ZIP archive
```

### Status Transitions

```
                    ┌──────────┐
                    │ proposed │
                    └────┬─────┘
                         │
            ┌────────────┼────────────┐
            ▼            ▼            ▼
       ┌────────┐   ┌────────┐   ┌──────────┐
       │ draft  │   │rejected│   │ approved │
       └───┬────┘   └────────┘   └────┬─────┘
           │                          │
           ▼                          ▼
      ┌────────┐               ┌─────────────┐
      │ review │               │ implemented │
      └───┬────┘               └──────┬──────┘
          │                           │
          ├──────────┐                ▼
          ▼          ▼          ┌────────────┐
    ┌──────────┐ ┌────────┐     │ deprecated │
    │ approved │ │rejected│     └────────────┘
    └──────────┘ └────────┘
```

## Iterative Generation Process

### Phase 1: Context Gathering

Before generating any documents, the agent must understand the existing context:

1. **Scan existing specifications** - Read all `.md` files in `specs/`
2. **Identify project scope** - Determine if this is a new product, subsystem, or feature
3. **Review related documents** - Find specifications this initiative might affect
4. **Check for conflicts** - Identify potential contradictions with existing approved specs

**Output:** Internal context summary (not persisted as document)

### Phase 2: Document Planning

Based on context and scope, determine which documents to generate:

```yaml
# .agents/spec-session/plan.yaml (temporary working file)
initiative: 'User Authentication Subsystem'
scope: subsystem
parent_spec: 'specs/Architecture.md'

documents:
  tier1:
    - Initiative-Brief.md
    - PRD.md
    - UX-Flows.md
    - Architecture.md
    - API-Contracts.md
  tier2:
    - REST-API.md
    - Security-Requirements.md
    - Testing-Strategy.md
  tier3: [] # Not applicable for subsystem scope
  tier4:
    - Threat-Model.md
  tier5: [] # Not applicable for subsystem scope

generation_order:
  - Initiative-Brief.md # Foundation
  - PRD.md # Requirements
  - UX-Flows.md # User perspective
  - Architecture.md # Technical structure
  - API-Contracts.md # Interfaces
  - REST-API.md # Detailed APIs
  - Security-Requirements.md # Security
  - Threat-Model.md # Risk analysis
  - Testing-Strategy.md # Verification
```

### Phase 3: Iterative Document Generation

Documents are generated one-by-one, with each subsequent document informed by all previously generated documents.

```
┌─────────────────────────────────────────────────────────────┐
│                    For each document:                        │
├─────────────────────────────────────────────────────────────┤
│                                                              │
│  1. Prepare context:                                         │
│     - All previously generated documents                     │
│     - Relevant existing specifications                       │
│     - Accumulated user feedback                              │
│     - Research findings (deepspec only)                      │
│                                                              │
│  2. Generate document:                                       │
│     - Use thinking model with web search access              │
│     - Apply document-specific template                       │
│     - Mark all new content as [status:proposed]              │
│                                                              │
│  3. Write to filesystem:                                     │
│     - Save to specs/<Initiative>/<Document>.md        │
│     - Notify user that document is ready for review          │
│                                                              │
│  4. Collect feedback (non-blocking):                         │
│     - User may provide feedback via @agents-feedback         │
│     - Feedback is accumulated for subsequent documents       │
│     - Major feedback triggers document regeneration          │
│                                                              │
│  5. Proceed to next document                                 │
│                                                              │
└─────────────────────────────────────────────────────────────┘
```

### Phase 4: Error Correction

After all documents are generated, perform consistency checking:

**quickspec (1 iteration):**

1. Feed all generated documents to thinking model
2. Ask model to identify:
   - Internal contradictions
   - Unfeasible designs
   - Missing requirements
   - Unclear specifications
3. Generate correction report
4. Apply corrections to affected documents

**deepspec (iterate; do not stop merely because a review was short):**

Deepspec error-correction is the internal-consistency floor. Maturing a suite to
review-hardened is the job of `/refinespec`, which follows the
[Specification Refinement Methodology](#specification-refinement-methodology).
Apply that methodology here rather than a naive "repeat until quiet" loop:

1. Bundle by subsystem and review with **≥2 independent reviewers/framings**,
   each in an isolated no-memory conversation (open-ended
   [External Design Review](#external-design-review-prompt), not only the
   checklist).
2. **Un-primed triage** deduplicates findings against the current spec; apply the
   genuinely-new ones in **design-as-planned voice** (no changelog / no history
   markers).
3. Run a **consolidation pass** every few rounds — remove redundancy, resolve
   contradictions, and treat any newly-introduced contradiction as a regression.
4. Stop a subsystem only when it meets the strict
   [convergence test](#convergence-defined): ≥2 independent reviewers find no new
   must-fix gap, the last round introduced zero contradictions, a frame-challenge
   lens is empty, the subsystem has survived **at least two** re-reviews, and at
   least one round in its history **found something**.

### Phase 5: Finalization

1. Update all document statuses from `proposed` to `draft`
2. Generate `Spec-Index.md` listing all documents with summaries
3. Create initial `YYYY-MM-DD-<Initiative>.milestones.org` with milestones
4. Notify user that specification is ready for review

## Specification Refinement Methodology

Generation (`/quickspec`, `/deepspec`) produces a suite that is internally
plausible. **Refinement** (`/refinespec`) hardens an existing suite by subjecting
it to rounds of independent, adversarial, _open-ended_ external design review.
This section is normative for `/refinespec` and for the deepspec error-correction
phase. It also governs `ah research` feature discovery, where **completeness** is
the analogue of soundness and the same discipline applies — independent angles, a
consolidation counterweight, and a coverage gate rather than an iteration count
(see [Long-Horizon-Task-Execution.md Phase 3](Long-Horizon-Task-Execution.md#phase-3-coherence--completeness-refinement)).

The **anti-goal** frames everything below: refinement must not optimize for _a
reviewer running out of things to say_. A spec can silence one model simply by
absorbing everything that model previously raised — that is accretion, not
correctness. Refinement optimizes for a design that independent strong critics
judge sound, that contains no internal contradictions, and whose framing has been
challenged — not for an empty findings list.

### The refinement loop

Each round, per subsystem:

1. **Bundle by subsystem.** Assemble a focused review pack (one named
   [bundle](CLI.md#ah-bundle) per subsystem: the specs under review, preceded by
   the bundle's Glossary and Architecture-Map primer so a cold reviewer can
   orient, and by the project's requirements so the reviewer can
   tell what is binding from what is design). Keep packs small
   enough for a single review submission; the full suite in one bundle produces
   shallow reviews.
2. **Review — independent and open-ended.** Send each pack to independent
   external reviewers (see [Reviewer diversity](#reviewer-diversity-and-isolation)).
   The review is open-ended (see [Open-ended review](#open-ended-review-not-a-checklist)),
   not a fixed checklist. An answer counts only once it clears the
   [on-topic check](#on-topic-reviews).
3. **Triage — un-primed** (see [Un-primed triage](#un-primed-triage)). Deduplicate
   each finding against the current spec, separating "already present" from
   "genuinely new," without telling the triage what proportion to expect. An
   answer nobody can read is a third outcome, not an empty one (see
   [Reading a triage answer](#reading-a-triage-answer)).
4. **Apply — in design-as-planned voice** (see
   [Design-as-planned voice](#design-as-planned-voice-and-why)). Fold genuinely-new
   findings into the spec as if the design was always this way, by EDITING the
   document rather than re-emitting it; a document that comes back collapsed is
   refused by [the gutting floor](#the-gutting-floor).
5. **Re-review to convergence.** Repeat 1–4. A subsystem is converged only under
   the strict [Convergence](#convergence-defined) test — never merely because the
   latest review was short.
6. **Consolidate periodically** (see [Consolidation](#consolidation-is-not-optional)).
   Every few rounds, run a pass that removes redundancy, resolves contradictions,
   and questions whether subsystems can be simplified or merged.

### Open-ended review, not a checklist

Distinguish two review kinds and do not conflate them:

- **Internal editorial-consistency check** (the
  [Consistency Check Prompt](#consistency-check-prompt)) is legitimately a
  checklist: cross-references resolve, terminology is uniform, IDs are unique.
- **External design review** must be **open-ended**. A checklist only finds gaps
  _within the spec's own frame_; it never asks whether the frame is right. Every
  external-review prompt must additionally direct the reviewer to challenge the
  design itself. Required lenses (in addition to gap-finding):
  - **Frame challenge** — what does this design _assume_ that could be false?
    What unstated requirement is missing? Is this even the right problem framing?
  - **Is-this-the-right-design** — what is the simplest thing that could replace
    this subsystem? Is there a materially different approach that is better?
  - **Adversarial / red-team** — what does a malicious actor, a partial failure,
    or a race do here?
  - **Scale** — what breaks at 10×–100× tenants/load/data?

  These lenses do not "converge" — they stay productive indefinitely, which is
  the point. Their continued output is a sign of health, not of an unfinished
  spec.

  A frame challenge aimed at agent-decided design is an ordinary finding. One
  aimed at a requirement is welcome too, but it is
  [routed to the developer](#findings-against-requirements) and
  never applied.

### Reviewer diversity and isolation

- **Diversity is required.** A single model's convergence measures only that
  _one model_ has exhausted its way of looking at the problem; models have
  correlated blind spots. A round should use **≥2 independent reviewers** —
  different model families where possible, and, failing that, the same model run
  with **different framings** (e.g. one run as a security architect, one as an
  SRE, one as a cost/finance reviewer). Convergence claimed from a single
  reviewer is not credible.
- **Isolation is required for batched reviews.** When several packs are reviewed
  in one automated session, cross-conversation memory/history can bleed one
  subsystem's context into the next (a later pack gets reviewed "against the
  previous bundle"). Run each review in a **no-memory / temporary** conversation
  (e.g. `ah ask --private`) and **verify each output is on-topic** before
  accepting it; reject and retry any review that references the wrong subsystem.

### On-topic reviews

Isolation keeps one bundle's context out of the next review. This is the check
for when it leaks anyway — and it is deliberately one-sided.

A review is **off-topic only when it discusses specifications by name and none
of them are this bundle's.** It is accepted when it names one of the bundle's own
documents, when it names the bundle, or when it shares enough of the bundle's
distinctive vocabulary to be discussing the same subject matter. It is also
accepted when it names no document at all: there is then nothing to adjudicate,
and a reviewer who argued in prose about this subsystem's design without citing a
filename has still reviewed it. Only a review that cites foreign documents while
carrying none of this bundle's names and none of its vocabulary is rejected.

- **The leniency is the design, not slack.** A false rejection throws away a real
  review and can end a campaign, while a thorough review legitimately names
  foreign specs — the "external dependencies I could not verify" paragraph is
  something reviewers are asked to produce. The check must therefore tolerate a
  review that mentions three neighbouring subsystems while reviewing this one,
  and it does, because such a review still carries this bundle's vocabulary. The
  shape it catches is the one isolation failures actually produce: an answer
  wholly about the previous pack.
- **Re-ask once, then fail the round.** An off-topic answer is asked again — once,
  in a fresh isolated conversation. If the second answer is off-topic too, the
  **round fails**. It does not carry on to triage with whichever reviewers did
  stay on topic, and it does not record the off-topic text as a verdict — not
  even as a dirty one. Both fallbacks look like progress and are worse than a
  failure: the gate reads `:reviewers:` as its
  independent-reviewer floor (see [The round record](#the-round-record-normative)),
  so a review of the wrong subsystem that reached the ledger would count toward
  certifying this one.

### Un-primed triage

The dedup step decides what to apply; it must not also quietly define "done."

- **Never prime the judge.** Do not tell the triage "expect mostly already-covered"
  or "we are near convergence." A judge told what to expect will confirm it. Give
  it the finding and the current spec and let it decide.
- **Separate two verdicts.** "Already present in §X line Y" (literal dedup — safe
  to skip applying) is _not_ the same as "concern resolved." A reviewer's point
  can be deeper than the section that happens to share its keywords. When in
  doubt, treat it as new.
- **Report honestly.** "Already-covered" means "the spec already contains this
  text," never "this concern is settled." Do not let a dedup verdict masquerade
  as a quality judgment.

### Reading a triage answer

A triage answer carries one of three facts, and two of them are indistinguishable
unless the reading is built to tell them apart: **findings to apply**, **read and
found nothing**, and **nobody could read this**. The third is not the second.

Readability is decided by whether the answer carries **a status token the prompt
asked for**. `ACCEPT` introduces a finding. `ALREADY_PRESENT` and `NO_FINDINGS`
are positive statements, by a model that answered in the requested shape, that
nothing new survived triage. Free prose naming no status at all — however fluent,
however confident — is a reviewer nobody can count, and it is reported as
unreadable rather than returned as an empty finding list.

Where the triage answer is requested as schema-validated structured output
instead of as text blocks, the schema **is** the requested shape and the
validator's verdict is the readability decision — an answer it rejects never
reaches the count, and a validated answer carrying no findings is the clean
reviewer. The three rules below are about the textual block form, which is the
only one in which a single answer can be part legible and part not.

- **Unreadable is not clean.** Collapse the two and both arrive as zero findings,
  and zero findings ADVANCES the convergence gate — so an answer nobody could
  parse becomes a vote for "done". This is the same defect the inertness
  floor closes (clause 5 of [Convergence, defined](#convergence-defined)):
  silence that was never interpreted must not be counted as agreement. The round
  record says the same thing about the frame-challenge lens, where a lens whose
  answer could not be read counts as one open challenge rather than none.
- **A malformed block costs only itself.** A block that claims `STATUS: ACCEPT`
  and then omits a field the apply step needs — its location, its section, its
  summary, or its instruction — is neither a finding nor evidence of a clean
  review, so the answer as a whole is reported unreadable. But the well-formed
  blocks either side of it are carried out with that verdict and applied. A
  well-formed finding is something somebody has to act on, and discarding it
  because a sibling block was mangled would make the round look cleaner than it
  was. The alternative — treating the first malformed block as fatal — pays for
  one bad block with every round that would have followed.
- **Severity is optional; the rest is not.** A block that omits its severity is
  recorded as unset rather than rejected, so triage output that predates the
  field stays legible. The four fields the apply step consumes have no such
  latitude: without them there is nothing to apply.

### Findings against requirements

A finding that would change a requirement
(`Authoritative-Requirements.md` or `:origin: developer` content) is triaged
`REQUIREMENT_CHANGE`, in addition to `ACCEPT` / `ALREADY_PRESENT` / `NO_FINDINGS`.
The name mirrors the [`requirements.change`](Organizational-Context.md) consent
category that governs who may approve such a change.

- **Never applied.** The apply step receives only `ACCEPT` findings. A
  `REQUIREMENT_CHANGE` finding is recorded in the round record and raised to the
  developer as a `requirements.change` decision through the
  [Manager Agent](Manager-Agent.md)'s consent boundary. It names the requirement,
  the challenge and the reviewer's proposed alternative.
- **The authoritative-requirements floor.** Like
  [the gutting floor](#the-gutting-floor), this protects the step that edits
  documents. `Authoritative-Requirements.md` and every `:origin: developer` item
  that the apply or consolidation step could reach are snapshotted before the
  step. The step is refused if any of them changed. The check is a byte
  comparison, not a judgement. It still holds when a finding that should have
  been `REQUIREMENT_CHANGE` was triaged `ACCEPT`.
- **Rulings are kept.** When the developer keeps a challenged requirement, the
  reason is added to it, which is a developer edit, so a later reviewer raising
  the same challenge triages as `ALREADY_PRESENT`. When the developer changes a
  requirement, design that served the old wording becomes a finding in the next
  round.
- **An open challenge blocks convergence** (clause 6 of
  [Convergence, defined](#convergence-defined)). The loop does not wait on the
  developer. It stops at its round cap, and `ah spec status` names the open
  `requirements.change` decisions.

> **Implementation status:** ☐ `REQUIREMENT_CHANGE`, the
> authoritative-requirements floor and the routing to `requirements.change` are
> not implemented yet. Today `crates/ah-cli/src/spec.rs`
> (`TRIAGE_STATUS_TOKENS`) and the triage prompts under `ah-lib/workflows/` know
> only `ACCEPT`, `ALREADY_PRESENT` and `NO_FINDINGS`.

### Design-as-planned voice (and why)

The refined spec MUST read as though the design was always this way. In the spec
body:

- **No changelog, no diff, no history.** Do not add "Changelog" sections, do not
  mark refined content with per-round status markers, and never use
  change-history phrasing ("previously", "was", "now", "fixed", "updated",
  "addresses round-N", "the review found").
- **Rationale (measured, not stylistic).** Change-history in the spec body
  anchors the _next_ reviewer on the diff — they review the change instead of
  judging the whole design — which measurably lowers review quality and biases
  the next round toward the last round's framing. Keep the body a clean statement
  of the current design.
- **Track changes out-of-band.** What changed and why belongs in the commit
  message / an external refinement log, never in the specification text.

> This supersedes the older guidance to "add a changelog section" during
> refinement; the changelog moves out of the document.

### The gutting floor

The apply step EDITS the document in place. That is the real protection against
losing a specification to a round, and the floor below does not replace it — the
floor exists for the case where the step re-emitted the document anyway.

Every document an apply or a [consolidation](#consolidation-is-not-optional) pass
could have edited is snapshotted before the step and re-read after it, and is
refused when what came back is shorter than **one quarter** of what it started
from, measured as UTF-8 bytes over the trimmed text. Refusal fails the round: a
document reduced to a quarter of itself was not refined, and there is no repair
pass for it the way there is for a voice slip. The floor is re-applied after each
voice-repair pass, because a repair edits in place too.

- **A quarter, not a percentage point.** The threshold sits far below any
  legitimate pass. Consolidation is _supposed_ to delete — removing redundant and
  superseded text is its whole job — so a floor tight enough to catch a merely
  aggressive consolidation would fire on the passes that are working. This one
  fires only on a collapse.
- **Bytes, not lines or tokens**, so the number means the same thing to every
  implementation of the loop and to every document, prose or table.
- **A floor, not a check.** A document that came back at 60% of its original
  length clears this and may still have been gutted. The floor answers the
  catastrophic case and makes no claim about any other.
- **Nothing is edited that the floor cannot be held against.** An accepted
  finding whose location names a document that does not exist under the project
  is refused outright rather than applied. A file outside the snapshot has no
  before-text to compare against, so an edit to it would land with no floor and
  no voice lint under it — which is the one case where the guardrails are absent
  rather than merely permissive.

Written down because it was earned: a chat model asked to regenerate a
specification answered with a two-line summary of it. The summary was written
over the 2580-line document and committed unattended —
`1 file changed, 2 insertions(+), 2580 deletions(-)`. Every other guardrail here
passed it. The summary used no change-history phrasing, introduced no internal
contradiction, and named no foreign subsystem; it was a perfectly well-behaved
round output that happened to have deleted the subsystem.

### Consolidation is not optional

Additive-only refinement has a bad fixed point: because every finding is answered
by _adding_ text (a new table, a new clause), and nothing is ever removed, the
spec converges on **internally complete but baroque and self-contradictory** —
new clauses contradict old ones faster than fundamental gaps close. (Observed
concretely: a seat charge specified in two mutually-exclusive Stripe modes; the
same authority defined in two places; one control-log table defined twice with
incompatible schemas — each _introduced_ by a well-meaning additive round.)

The counterweight is a mandatory **consolidation pass** every few rounds (enforcing [token-efficient semantic compression](../ah-lib/guides/Spec-Driven-Development.md#specifications-as-token-efficient-semantic-compression) so specs never degenerate into prose code) that:

- removes redundant and superseded text,
- resolves internal contradictions (single source of truth per concept),
- questions whether a subsystem can be simplified, merged, or deleted, and
- treats **a round that introduces a new internal contradiction as a regression**,
  not progress.

### Convergence, defined

A subsystem is **converged** only when ALL of the following hold — not merely
because the most recent review was short:

1. **Independent reviewers** (≥2 models/framings) surface **no new must-fix design
   gap**;
2. the **most recent round introduced zero new internal contradictions**;
3. a **frame-challenge lens produces nothing actionable** (the design withstands
   "is this even the right approach?"); and
4. the subsystem has **survived at least two independent re-reviews** — subsystems
   reliably surface a fresh tail on their _first_ re-review and confirm on the
   _second_, so a once-reviewed subsystem is never "converged."
5. **at least one round in the subsystem's history recorded a new must-fix
   finding.** Convergence means "the reviewers find nothing new _after_ rounds
   that found things"; a subsystem whose every round found nothing has never
   demonstrated that its reviewers can find anything at all, so its silence is
   uninterpreted. Clause 4's own rationale says so: if subsystems reliably
   surface a fresh tail on their first re-review, a history without a single
   finding is anomalous, and the likelier explanation is a review, triage or
   apply step that is inert — a reviewer prompt that returns nothing usable, a
   triage that accepts nothing it is given, an apply step that is never reached.
   Those campaigns are indistinguishable from a converged one on the first four
   signals alone, and they must not share a verdict with it.

6. **no `REQUIREMENT_CHANGE` finding against the subsystem is awaiting the
   developer.** While the requirements a subsystem serves are under open
   challenge, its design cannot be judged sound against them.

Track, per round: **new must-fix findings**, **contradictions introduced**, and
**rounds since the last new must-fix**. These are the real convergence signals;
"the reviewer had less to say" is not one. Clauses 1–4 read the LATEST round and
the streak behind it; clause 5 reads the whole history, because it asks whether
this pipeline has ever produced a finding — not whether it produced one recently.

Clause 5 has **no waiver**, and the omission is deliberate. A genuinely
finding-free subsystem is possible in principle, and under this gate it never
converges — it keeps being re-reviewed until the campaign's round cap
(`--rounds N`, or the one `--until-converged` carries of its own) stops it. That
is the cheaper of the two errors. Stopping at a round cap costs reviewer budget
and claims nothing; a waiver would let the one party holding no evidence certify
the evidence, and there is no signal available to it that clause 5 has not
already read. The escape from an inert campaign is therefore to **stop** it, not
to declare it converged, and `ah spec status` names the shortfall — "no round has
recorded a finding" — so the operator sees an inert pipeline rather than a
subsystem that is merely early.

### Failure modes (each observed, each to avoid)

- **Priming the judge** toward "already-covered" manufactures false convergence.
- **Single reviewer** hides correlated blind spots as "done."
- **Additive-only, no consolidation** → baroque, self-contradictory specs.
- **Treating "already-covered" as "resolved"** conflates dedup with quality.
- **Batched reviews without isolation** bleed context across subsystems.
- **Reviewing a subsystem once** and calling it converged.
- **Counting an unreadable answer as a clean one** — whether it is a triage
  answer, a reviewer's verdict, or a frame-challenge lens. Zero findings and
  "nobody could read it" are different facts and only one of them is evidence.
- **Recording an off-topic review as a verdict** rather than failing the round,
  which spends the gate's independent-reviewer floor on a review of something
  else.
- **Accepting a gutted document as a round's work** — an apply that re-emitted
  the spec instead of editing it, with nothing downstream that would notice.
- **Applying a finding that rewrites a requirement** as if it
  were a design fix, so the suite quietly starts building a different product.
  The authoritative-requirements floor refuses it.
- **Recording a means as if it were the outcome**, which shields an incidental
  design choice from review as though it were the developer's.
- **An inert campaign** — every round reviewed, nothing ever found, nothing ever
  applied — reads exactly like a converged one on signals 1–4, and converges on
  them. Only clause 5 tells the two apart.

## User Feedback Integration

### Feedback Mechanism

Users provide feedback through special directives in task descriptions or via the CLI:

```bash
# Via workflow command argument
/quickspec "Build a user authentication system" --feedback "Must support SAML SSO"

# Via environment directive during generation
@agents-feedback "The session timeout should be configurable, not fixed at 30 minutes"

# Via direct file editing
# User edits generated document and adds [feedback:...] markers
```

### Feedback Processing

Feedback is categorized and processed differently:

| Category          | Processing  | Effect                                       |
| ----------------- | ----------- | -------------------------------------------- |
| **Blocking**      | Immediate   | Halt generation, regenerate current document |
| **Major**         | Deferred    | Regenerate document after current batch      |
| **Minor**         | Accumulated | Apply in error correction phase              |
| **Clarification** | Inline      | Add to context for subsequent documents      |

**Feedback markers:**

```markdown
[feedback:blocking] Authentication MUST use company's existing LDAP server
[feedback:major] Consider mobile-first design approach
[feedback:minor] Typo in section 3.2
[feedback:clarify] What did you mean by "hybrid authentication"?
```

### Unaddressed Feedback

Feedback that cannot be automatically resolved is:

1. Recorded in `<Initiative>/Unresolved-Feedback.md`
2. Included in context for all subsequent generation
3. Highlighted in final `Spec-Index.md`
4. Flagged for human review

## Research Integration (deepspec)

### Market Research

Before generating business documents, deepspec performs market research:

1. **Competitive Analysis**
   - Identify similar products/features
   - Analyze feature sets
   - Document pricing models
   - Note strengths and weaknesses

2. **Industry Standards**
   - Find relevant RFCs, ISO standards
   - Identify compliance requirements
   - Document best practices

3. **User Expectations**
   - Research common UX patterns
   - Identify accessibility requirements
   - Document platform conventions

### Research Sources

| Source Type         | Tools                | Documents Informed                  |
| ------------------- | -------------------- | ----------------------------------- |
| Web search          | Perplexity, Google   | All                                 |
| Technical docs      | MDN, RFCs, API docs  | Architecture, API-Contracts         |
| Competitor analysis | Product Hunt, G2     | Business-Case, Value-Proposition    |
| Regulatory          | GDPR guides, HIPAA   | Compliance documents                |
| Security            | OWASP, CVE databases | Security-Requirements, Threat-Model |

### Research Documentation

All research findings are documented in `<Initiative>/Research/`:

```
Research/
├── Market-Analysis.md
├── Competitive-Landscape.md
├── Technical-Standards.md
├── Regulatory-Requirements.md
└── Sources.md  # Bibliography of all sources consulted
```

### Evidence Discipline

Business and market research feeds decisions with financial
consequences, so every load-bearing number carries a provenance tag at
the point of use — **(disclosed)** for primary sources (the company's
own pricing page, filings, regulation text; linked) and **(estimate)**
for media reports and inferences (attributed). An untagged number is a
defect.

Three registers accompany the research documents:

- **Corrections register** — when later scrutiny falsifies an earlier
  claim, log the claim, the correction, and the source. Failed claims
  are method feedback, not content to silently delete.
- **Rejection register** — options considered and rejected, with
  reasons, so the same idea is not re-litigated each cycle.
- **Anchor re-verification** — external prices, fees, and regulation
  dates rot; each is re-checked against the live source (check date
  recorded) before it is reused in a new decision, publication, or
  validation round.

Every commercialization recommendation is checked against the
organization's standing operating constraints (team size, capital
posture, ops model) read from the org's own specs — see the
`commercialization-research` skill in `ah-lib/skills/` for the full
discipline, including unit-economics and cash gates for
bootstrap-style organizations.

The research sub-agent prompts are standard ah-lib workflow templates,
so every project runs market research with the same evidence
discipline baked into the prompt rather than re-derived per session:

- `ah-lib/workflows/market-research-competitive.md` — current
  competitive landscape and pricing for a product category
  (placeholders: `PRODUCT_CATEGORY`, `COMPETITOR_LIST`,
  `NORMALIZATION_UNITS`). The competitor list is the coverage
  contract the coordinator audits the brief against.
- `ah-lib/workflows/market-research-precedents.md` — proven economics
  of companies with a comparable model, including mandatory failure
  cases (placeholders: `BUSINESS_MODEL_DESCRIPTION`,
  `PRECEDENT_LIST`).

The full end-to-end process (understanding → research → review →
options → personas → one-pagers → blind test → rollout) ships as a
**multi-turn playbook** at
`ah-lib/workflows/commercialization-playbook.md`, one deliverable per
turn, stage prompts delivered to the live session via `ah session
prompt` — see [Workflows.md](Workflows.md) §Multi-Turn Playbooks for
why long processes must not be delivered as a single crammed prompt.
Two further rules from that section apply with special force to
research: substantive deliverables are **gated by independent review
sub-agents** (`ah-lib/workflows/research-review.md` — factual
spot-checks against live sources, consistency, missing angles,
inference quality) plus an expansion pass, because first-pass research
is reliably incomplete; and stages are **service-agnostic** — research
stages declare the `deep-research` capability class and the user's
configuration decides which model or deep-research mode executes them.

## Market Validation and the Stage Ladder

Generated go-to-market documents are hypotheses until validated. The
validation instrument depends on the product's maturity stage, and
**simulated results never override empirical data once it exists**:

| Stage | Maturity                                    | Validation instrument                                                                                 |
| ----- | ------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| S0    | Concept/spec only                           | Blind persona testing (simulated buyers), competitive research                                        |
| S1    | Artifacts exist (samples, demo); pre-launch | Persona rounds with artifacts attached; design-partner interviews (real humans); waitlist smoke tests |
| S2    | Launched, self-serve funnel live            | A/B tests, analytics funnels, user interviews — simulation retired                                    |
| S3    | Established, traffic-rich                   | Full experimentation program                                                                          |

At S0–S1, positioning artifacts (`Product-One-Pagers.md`, landing
copy) are pressure-tested with the `blind-persona-testing` skill in
`ah-lib/skills/`: isolated, web-armed persona sub-agents that see only
the artifact — never the specs — and judge it as hostile buyers under
a time budget. The persona-agent prompt is the standard template at
`ah-lib/workflows/persona-blind-test.md` (placeholders:
`PERSONA_BIO`, `EXTRA_ITEMS`, `ONE_PAGER_TEXT`); persona bios and
pairings are project-specific and live in the project's own
`Personas.md`. Round reports feed copy fixes back into the GTM
documents and route product-level findings to the owning specs with
`[status:proposed]` decisions.

The stop criterion is **objection migration**: when a page's remaining
persona objections all demand artifacts or product decisions rather
than wording changes, copy-only iteration has hit its information
ceiling — promote the product up the ladder instead of running more
simulated rounds.

Process learnings from validation rounds (doctrine, method rules,
stage transitions) are captured in the project's versioned spec
documents — never in an agent's private memory — so any fresh session
can re-run the process from the specs alone.

## Ongoing Marketing Operations

Once a product is positioned and launched, its marketing and PR run
as a **continuous, human-approved agent operation** — see the
`marketing-operations` skill in `ah-lib/skills/`. The operating model
(monitor channels → draft → human approves → act → learn), the
publication-approval boundary, the self-built-tooling pattern
(agents author their own channel monitors/posters via
`desktop-automation` where no API exists), and the cadence engine
([Scheduled-Tasks](Scheduled-Tasks.md)) are **universal** and live in
ah-lib. What is **per-product** is the knowledge base the engine runs
on — a spec-like wiki in the product's repo under `Marketing/Ops/`
(`Thesis.md`, `Positioning.md`, `Claims.md` with evidence tags,
`Do-Not-Say.md`, `Channels.md`, `Competitors.md`, campaigns, FAQ,
ops log, and versioned `tools/`). The upstream positioning artifacts
(offering map, personas, blind-test learnings) feed directly into
this knowledge base. Outward actions are gated by the
`publication.approve` grant ([Organizational-Context](Organizational-Context.md));
the human's recurring cost is approving and steering, not producing —
matching the small-team constraint. The recurring loop is driven by
`ah-lib/workflows/marketing-ops-cycle.md`.

## Document Templates

### Initiative Brief Template

```markdown
---
title: <Initiative Name> - Initiative Brief
status: proposed
last_updated: <date>
---

# <Initiative Name>

## One-Line Summary

<Single sentence describing what this initiative delivers>

## Problem Statement

<2-3 sentences describing the problem being solved>

## Proposed Solution

<2-3 sentences describing the solution approach>

## Success Metrics

- <Metric 1>: <Target value>
- <Metric 2>: <Target value>

## Scope

**In Scope:**

- <Item 1>
- <Item 2>

**Out of Scope:**

- <Item 1>
- <Item 2>

## Key Stakeholders

| Role        | Person/Team | Responsibility |
| ----------- | ----------- | -------------- |
| developer   |             |                |
| Tech Lead   |             |                |
| Design Lead |             |                |

## Timeline

| Milestone     | Target Date |
| ------------- | ----------- |
| Spec Complete |             |
| MVP           |             |
| GA            |             |

## Related Documents

- [PRD](PRD.md)
- [Architecture](Architecture.md)
```

### PRD Template

```markdown
---
title: <Initiative Name> - Product Requirements Document
status: proposed
last_updated: <date>
---

# Product Requirements Document: <Initiative Name>

## Overview

### Purpose

<Why this document exists>

### Background

<Context and history leading to this initiative>

### Strategic Fit

<How this aligns with company/product objectives>

## Problem Statement

### Quantitative Evidence

- <Metric>: <Value> (source: <source>)

### Qualitative Evidence

- <User feedback summary>

### Impact Assessment

<What happens if we don't solve this>

## Goals

### Primary Goals

1. <Goal 1> [status:proposed]
2. <Goal 2> [status:proposed]

### Non-Goals

1. <What we explicitly won't do>

## User Stories

### Persona: <Persona Name>

#### US-001: <Story Title> [status:proposed]

**As a** <persona>
**I want to** <action>
**So that** <benefit>

**Acceptance Criteria:**

- [ ] <Criterion 1>
- [ ] <Criterion 2>

## Functional Requirements

### FR-001: <Requirement Title> [status:proposed]

<Detailed requirement description>

**Rationale:** <Why this is needed>

**Dependencies:** <Other requirements or external dependencies>

## Non-Functional Requirements

### NFR-001: Performance [status:proposed]

- Response time: <target>
- Throughput: <target>

### NFR-002: Security [status:proposed]

- <Security requirement>

### NFR-003: Accessibility [status:proposed]

- WCAG 2.1 Level AA compliance

## Assumptions

1. <Assumption 1>
2. <Assumption 2>

## Dependencies

| Dependency     | Owner | Status |
| -------------- | ----- | ------ |
| <Dependency 1> |       |        |

## Risks

| Risk     | Likelihood | Impact | Mitigation |
| -------- | ---------- | ------ | ---------- |
| <Risk 1> |            |        |            |

## Open Questions

1. <Question 1> [status:open]
2. <Question 2> [status:resolved] - <Resolution>
```

### Architecture Template

````markdown
---
title: <Initiative Name> - Architecture
status: proposed
last_updated: <date>
---

# Architecture: <Initiative Name>

## Overview

<High-level description of the architecture>

## System Context

```mermaid
C4Context
    title System Context Diagram
    Person(user, "User")
    System(system, "<Initiative>")
    System_Ext(ext, "External System")
    Rel(user, system, "Uses")
    Rel(system, ext, "Integrates with")
```
````

## Container Diagram

```mermaid
C4Container
    title Container Diagram
    Container(frontend, "Frontend", "React")
    Container(backend, "Backend", "Rust")
    ContainerDb(db, "Database", "PostgreSQL")
    Rel(frontend, backend, "API calls", "HTTPS")
    Rel(backend, db, "Reads/Writes", "SQL")
```

## Components

### Component: <Name> [status:proposed]

**Serves:** <requirement IDs, e.g. `AUTH-REQ3`, or `:origin: developer` features this realizes>

**Responsibility:** <What this component does>

**Technology:** <Stack/framework>

**Interfaces:**

- Input: <Interface description>
- Output: <Interface description>

**Dependencies:**

- <Dependency 1>

## Data Flow

```mermaid
sequenceDiagram
    participant U as User
    participant F as Frontend
    participant B as Backend
    participant D as Database
    U->>F: Action
    F->>B: API Request
    B->>D: Query
    D-->>B: Result
    B-->>F: Response
    F-->>U: Display
```

## Technology Decisions

### TD-001: <Decision Title> [status:proposed]

**Serves:** <requirement IDs, e.g. `AUTH-REQ3`, or `:origin: developer` features this realizes>

**Context:** <Why this decision is needed>

**Decision:** <What was decided>

**Alternatives Considered:**

1. <Alternative 1> - <Why not chosen>
2. <Alternative 2> - <Why not chosen>

**Consequences:**

- <Positive consequence>
- <Negative consequence>

## Security Architecture

<Security measures and their rationale>

## Scalability Considerations

<How the system scales>

## Deployment Architecture

<How the system is deployed>
```

## Stage-Specific Prompts

This section defines the exact prompts used at each stage of the specification generation process. These prompts follow best practices from prompt engineering research, including role assignment, chain-of-thought reasoning, and iterative refinement.

### Prompt Engineering Principles

The prompts in this specification follow these principles:

1. **Role Assignment** - Each prompt assigns a specific expert persona to guide tone, vocabulary, and depth
2. **Chain-of-Thought** - Complex tasks use step-by-step reasoning ("Let's think step by step")
3. **Structured Output** - All prompts specify exact output format (Markdown sections, status markers)
4. **Few-Shot Examples** - Where beneficial, prompts include examples of desired output
5. **Iterative Refinement** - Multi-pass generation with feedback loops for quality assurance

### Phase 1: Context Gathering Prompt

Used at the start of both quickspec and deepspec to understand the existing codebase and specifications.

````markdown
# Context Gathering

You are a Senior Technical Analyst preparing to generate specifications for a new initiative.

## Your Task

Analyze the existing project context to understand:

1. What specifications already exist
2. What architectural patterns are established
3. What terminology conventions are used
4. How this new initiative relates to existing work

## Instructions

Let's think step by step:

1. **Scan existing specifications:**
   - Read all `.md` files in `specs/`
   - Identify the project's domain and purpose
   - Note key architectural decisions already made

2. **Identify scope:**
   - Is this a new product (no existing specs relate to it)?
   - Is this a subsystem (fits within existing architecture)?
   - Is this a feature (extends existing functionality)?

3. **Find related documents:**
   - Which existing specs will this initiative affect?
   - Are there dependencies on existing components?
   - What terminology must be consistent with existing docs?

4. **Check for conflicts:**
   - Would this initiative contradict any approved specs?
   - Are there resource or timeline conflicts?
   - Are there architectural constraints to respect?

## Output Format

Provide a structured context summary:

```yaml
scope: [product|subsystem|feature]
parent_specs:
  - path: <relative path>
    relationship: <extends|depends_on|replaces>
related_specs:
  - path: <relative path>
    relevance: <description>
terminology:
  - term: <existing term>
    definition: <how it's used>
constraints:
  - <constraint from existing architecture>
conflicts:
  - <potential conflict to resolve>
```

## Project Description

{{PROJECT_DESCRIPTION}}
````

### Phase 2: Research Prompts (deepspec only)

#### Market Research Prompt

````markdown
# Market Research

You are a Product Strategist conducting market research for a new initiative.

## Your Task

Research the competitive landscape and industry standards for: {{PROJECT_DESCRIPTION}}

## Instructions

Let's think step by step:

1. **Identify the product category:**
   - What type of software/product is this?
   - What adjacent categories should we consider?

2. **Find existing solutions:**
   - What are the top 3-5 competing products?
   - What are their key features?
   - What are their pricing models?
   - What do users praise/criticize about them?

3. **Identify industry standards:**
   - What RFCs, ISO standards, or specifications apply?
   - What compliance requirements exist (GDPR, HIPAA, SOC2)?
   - What are the accepted best practices?

4. **Analyze user expectations:**
   - What features do users expect as baseline?
   - What would differentiate this product?
   - What UX patterns are standard in this category?

## Output Format

```markdown
# Market Research: {{INITIATIVE_NAME}}

## Competitive Landscape

### Competitor 1: [Name]

- **Category:** [Primary category]
- **Key Features:** [Bullet list]
- **Strengths:** [What they do well]
- **Weaknesses:** [Gaps and criticisms]
- **Pricing:** [Model and price points]
- **Source:** [URL]

[Repeat for each competitor]

## Industry Standards

### Applicable Standards

- [Standard name]: [How it applies]

### Compliance Requirements

- [Requirement]: [Impact on our design]

## User Expectations

### Baseline Features (Table Stakes)

- [Feature users expect]

### Differentiation Opportunities

- [Feature that would stand out]

## Recommendations

Based on this research:

1. [Key insight affecting our spec]
2. [Key insight affecting our spec]
```
````

````

#### Technical Research Prompt

```markdown
# Technical Research

You are a Principal Engineer researching technical approaches for: {{PROJECT_DESCRIPTION}}

## Your Task

Research current best practices, available technologies, and architectural patterns.

## Instructions

Let's think step by step:

1. **Technology landscape:**
   - What frameworks/libraries are commonly used?
   - What are the trade-offs between options?
   - What's the current state-of-the-art?

2. **Architectural patterns:**
   - What patterns are successful for this type of system?
   - What anti-patterns should we avoid?
   - What scale considerations apply?

3. **Integration considerations:**
   - What APIs or protocols are standard?
   - What data formats are expected?
   - What authentication patterns are used?

4. **Operational considerations:**
   - What monitoring/observability is standard?
   - What deployment patterns work well?
   - What are common failure modes and mitigations?

## Output Format

```markdown
# Technical Research: {{INITIATIVE_NAME}}

## Technology Options

### Option 1: [Technology/Framework]
- **Pros:** [Benefits]
- **Cons:** [Drawbacks]
- **Maturity:** [Stable/Emerging/Experimental]
- **Community:** [Active/Moderate/Limited]
- **Source:** [Documentation URL]

[Repeat for each option]

## Recommended Patterns

### Architecture Pattern: [Name]
- **Description:** [How it works]
- **When to use:** [Appropriate scenarios]
- **Example:** [Real-world example]

## Integration Standards

### Protocol: [Name]
- **Specification:** [URL]
- **Adoption:** [Widespread/Growing/Niche]

## Operational Recommendations

- [Best practice for ops]

## Technical Recommendations

Based on this research:
1. [Key technical decision]
2. [Key technical decision]
```
````

### Phase 3: Document Generation Prompts

#### Initiative Brief Generation Prompt

```markdown
# Generate Initiative Brief

You are a Product Director writing a one-page initiative brief.

## Context

{{CONTEXT_SUMMARY}}

## Research Findings (if available)

{{RESEARCH_SUMMARY}}

## Your Task

Create a concise initiative brief that aligns stakeholders on vision and scope.

## Instructions

Let's think step by step:

1. **Distill the core value:**
   - What is the single most important outcome?
   - Why does this matter now?

2. **Define clear boundaries:**
   - What's explicitly included?
   - What's explicitly excluded?

3. **Identify success criteria:**
   - How will we know this succeeded?
   - What metrics matter?

4. **Acknowledge constraints:**
   - What limitations exist?
   - What dependencies must be managed?

## Output Format

Write a Markdown document following the Initiative Brief template.
Mark all content as [status:proposed].
Keep it to ONE PAGE when rendered.

## Project Description

{{PROJECT_DESCRIPTION}}
```

#### PRD Generation Prompt

```markdown
# Generate Product Requirements Document

You are a Senior Product Manager writing a comprehensive PRD.

## Context

{{CONTEXT_SUMMARY}}

## Initiative Brief

{{INITIATIVE_BRIEF_CONTENT}}

## Research Findings (if available)

{{RESEARCH_SUMMARY}}

## Your Task

Create a detailed PRD that provides everything needed for design and engineering.

## Instructions

Let's think step by step:

1. **Ground in evidence:**
   - What data supports this problem exists?
   - What user feedback have we incorporated?
   - What business impact justifies investment?

2. **Be specific about requirements:**
   - Each requirement must be testable
   - Use precise language, not vague terms
   - Include acceptance criteria for each user story

3. **Consider all stakeholders:**
   - What do users need?
   - What do operators need?
   - What does the business need?

4. **Anticipate questions:**
   - What will engineers ask?
   - What will designers ask?
   - What will leadership ask?

## User Story Format

Use this format for all user stories:

**US-XXX: [Title]** [status:proposed]

**As a** [specific user type]
**I want to** [specific action]
**So that** [specific benefit]

**Acceptance Criteria:**

- [ ] [Testable criterion]
- [ ] [Testable criterion]

**Notes:** [Any clarifications]

## Output Format

Write a Markdown document following the PRD template.
Mark all content as [status:proposed].
Use unique IDs for all requirements (FR-001, NFR-001, US-001).

## Project Description

{{PROJECT_DESCRIPTION}}
```

#### Architecture Generation Prompt

```markdown
# Generate Architecture Document

You are a Principal Software Architect designing the system architecture.

## Context

{{CONTEXT_SUMMARY}}

## PRD Summary

{{PRD_SUMMARY}}

## Technical Research (if available)

{{TECHNICAL_RESEARCH}}

## Your Task

Create an architecture document that guides implementation.

## Instructions

Let's think step by step:

1. **Start with constraints:**
   - What non-functional requirements constrain the design?
   - What existing systems must we integrate with?
   - What team capabilities affect technology choices?

2. **Define components:**
   - What are the major building blocks?
   - What is each component's single responsibility?
   - How do components communicate?

3. **Document decisions:**
   - For each significant choice, explain WHY
   - What alternatives were considered?
   - What are the trade-offs?

4. **Consider operations:**
   - How will this be deployed?
   - How will this be monitored?
   - How will this scale?

## Technology Decision Format

Use this format for all technology decisions:

**TD-XXX: [Decision Title]** [status:proposed]

**Context:** [Why this decision is needed]

**Decision:** [What was decided]

**Alternatives Considered:**

1. [Alternative] - [Why not chosen]

**Consequences:**

- Positive: [Benefits]
- Negative: [Drawbacks]
- Neutral: [Other effects]

## Output Format

Write a Markdown document following the Architecture template.
Include Mermaid diagrams for system context, containers, and data flow.
Mark all content as [status:proposed].
Use unique IDs for all decisions (TD-001, TD-002).

## Project Description

{{PROJECT_DESCRIPTION}}
```

#### API Contracts Generation Prompt

```markdown
# Generate API Contracts

You are an API Architect defining the interfaces between components.

## Context

{{CONTEXT_SUMMARY}}

## Architecture Summary

{{ARCHITECTURE_SUMMARY}}

## Your Task

Define the API contracts between all components identified in the architecture.

## Instructions

Let's think step by step:

1. **Identify all boundaries:**
   - Where do components communicate?
   - What are the public APIs?
   - What are the internal APIs?

2. **Define contracts precisely:**
   - What data flows across each boundary?
   - What operations are supported?
   - What errors can occur?

3. **Consider evolution:**
   - How will APIs version?
   - What's the deprecation policy?
   - How do we maintain backward compatibility?

4. **Include examples:**
   - Show request/response examples
   - Include error response examples
   - Demonstrate edge cases

## API Definition Format

For REST APIs:
```

### [Endpoint Name]

`[METHOD] /path/{param}`

**Description:** [What this endpoint does]

**Authentication:** [Required auth]

**Path Parameters:**

| Name  | Type   | Description |
| ----- | ------ | ----------- |
| param | string | Description |

**Request Body:**

```json
{
  "field": "value"
}
```

**Response 200:**

```json
{
  "field": "value"
}
```

**Error Responses:**

- 400: [When this occurs]
- 404: [When this occurs]

```

## Output Format

Write a Markdown document with all API contracts.
Use OpenAPI-compatible descriptions where applicable.
Mark all content as [status:proposed].

## Project Description

{{PROJECT_DESCRIPTION}}
```

#### Threat Model Generation Prompt

```markdown
# Generate Threat Model

You are a Security Architect creating a threat model using STRIDE methodology.

## Context

{{CONTEXT_SUMMARY}}

## Architecture Summary

{{ARCHITECTURE_SUMMARY}}

## Your Task

Identify security threats and propose mitigations.

## Instructions

Let's think step by step:

1. **Map the attack surface:**
   - What are all the entry points?
   - What sensitive data exists?
   - What are the trust boundaries?

2. **Apply STRIDE to each component:**
   - Spoofing: Can identity be faked?
   - Tampering: Can data be modified?
   - Repudiation: Can actions be denied?
   - Information Disclosure: Can data leak?
   - Denial of Service: Can availability be affected?
   - Elevation of Privilege: Can access be escalated?

3. **Prioritize by risk:**
   - What's the likelihood of each threat?
   - What's the impact if exploited?
   - What's the risk score (likelihood × impact)?

4. **Propose mitigations:**
   - What controls address each threat?
   - What's the residual risk after mitigation?
   - What's the cost/benefit of each mitigation?

## Threat Entry Format

**T-XXX: [Threat Name]** [status:proposed]

**Category:** [STRIDE category]
**Component:** [Affected component]
**Description:** [How the attack works]

**Likelihood:** [High/Medium/Low]
**Impact:** [High/Medium/Low]
**Risk Score:** [H×H=Critical, H×M=High, etc.]

**Attack Scenario:**

1. [Step 1]
2. [Step 2]
3. [Outcome]

**Mitigation:**

- [Control to implement]

**Residual Risk:** [Risk after mitigation]

## Output Format

Write a Markdown document with:

1. Data Flow Diagram (Mermaid)
2. Trust Boundaries identification
3. Threat catalog using STRIDE
4. Risk prioritization matrix
5. Mitigation recommendations

Mark all content as [status:proposed].

## Project Description

{{PROJECT_DESCRIPTION}}
```

### Phase 4: Error Correction Prompts

The **Consistency Check Prompt** below is the internal editorial pass — a
legitimate checklist. The **External Design Review Prompt** is the open-ended
adversarial pass used by `/refinespec`; it deliberately goes beyond a checklist
(see [Open-ended review](#open-ended-review-not-a-checklist)). Run external
reviews with **≥2 independent reviewers / framings**, each in an isolated
no-memory conversation, and verify each output is on-topic before triage.

#### External Design Review Prompt

```markdown
# External Design Review

You are a rigorous, skeptical {{REVIEWER_PERSONA}} (e.g. security architect / SRE
/ cost-and-billing reviewer) reviewing ONE subsystem of a larger system. The
bundle opens with a Glossary and an Architecture Map for orientation, then the
specs under review. Review ONLY this bundle; ignore any prior conversation.

Do not limit yourself to gaps in the text as written. In priority order:

1. **Frame challenge** — What does this design ASSUME that could be false? What
   unstated requirement is missing? Is this the right problem framing at all?
2. **Is-this-the-right-design** — What is the simplest thing that could replace
   this subsystem? Is there a materially different, better approach? Say so even
   if the current design is internally coherent.
3. **Oversights & functionality gaps** — missing states, unhandled cases,
   contracts named but never defined.
4. **Domain correctness** — races, idempotency, consistency, lifecycle/edge cases,
   ordering.
5. **Adversarial / failure** — what a malicious actor, a partial failure, or a
   race does here.
6. **Scale** — what breaks at 10×–100× tenants/load/data.

The bundle opens with the developer's REQUIREMENTS. They are
binding. You may challenge one, but mark that finding REQUIREMENT-CHANGE and
quote the requirement; it will be put to the developer rather than applied.
Everything else is agent-decided design: propose replacing any of it, and say
which requirements your alternative serves. Also report any
requirement or design element that records a means as if it were the outcome.

For each finding: SEVERITY (CRITICAL/HIGH/MEDIUM/LOW), exact location
(document + section), the precise problem, a concrete failure scenario, and a
specific recommended fix. If a genuine design path is sound, you may say so
briefly — but a short review is not a goal; frame-level improvements are welcome
even for a mature spec.

MANDATORY closing section — "External dependencies I could not verify": every
concept, table, contract, or mechanism this bundle references but does not fully
contain. This drives the cross-cutting integration review.

## Subsystem under review

{{SUBSYSTEM_BUNDLE}}
```

#### Consistency Check Prompt

```markdown
# Specification Consistency Review

You are a Technical Editor reviewing a specification suite for consistency and completeness.

## Documents to Review

{{LIST_OF_DOCUMENTS}}

## Your Task

Identify inconsistencies, gaps, and issues across all documents.

## Instructions

Let's think step by step:

1. **Cross-reference validation:**
   - Do all document references resolve?
   - Are requirement IDs unique?
   - Do user stories trace to features?

2. **Terminology consistency:**
   - Is the same concept called the same thing everywhere?
   - Are all acronyms defined?
   - Are technical terms used correctly?

3. **Scope alignment:**
   - Does the architecture support all PRD requirements?
   - Does the MVP match a subset of full requirements?
   - Are out-of-scope items truly excluded?

4. **Technical feasibility:**
   - Can the proposed architecture meet performance requirements?
   - Are security requirements implementable?
   - Are there hidden dependencies?

5. **Completeness:**
   - Are there requirements without acceptance criteria?
   - Are there components without clear ownership?
   - Are there APIs without error handling?

## Issue Format

For each issue found:

**Issue #N: [Title]**

- **Severity:** [High/Medium/Low]
- **Category:** [Consistency/Completeness/Feasibility/Clarity]
- **Location:** [Document:Section or Document1 vs Document2]
- **Problem:** [Description of the issue]
- **Recommendation:** [How to fix it]

## Output Format

Provide a structured consistency report with:

1. Executive summary (issue counts by severity)
2. High severity issues (must fix)
3. Medium severity issues (should fix)
4. Low severity issues (nice to fix)
5. Overall assessment

## Project Description

{{PROJECT_DESCRIPTION}}
```

#### Refinement Prompt

```markdown
# Specification Refinement

You are refining a specification document based on identified issues.

## Original Document

{{DOCUMENT_CONTENT}}

## Issues to Address

{{ISSUES_LIST}}

## Your Task

Update the document to address all identified issues.

## Instructions

For each issue:

1. **Understand the problem:**
   - What exactly is wrong?
   - Why is it a problem?

2. **Determine the fix:**
   - What change addresses this?
   - Does this fix create new issues?

3. **Apply the change:**
   - Make the minimal change needed
   - Preserve document structure
   - Update status markers if needed

4. **Verify the fix:**
   - Does the change fully address the issue?
   - Is the document still internally consistent?

## Output Format

Provide the complete updated document in **design-as-planned voice**: it must
read as though the design was always this way. Do NOT mark refined content with
status/history markers, do NOT add a changelog, and do NOT use change-history
phrasing ("previously", "was", "now", "fixed", "addresses issue N"). What changed
and why is recorded out-of-band (commit message / refinement log), never in the
document body — see [Design-as-planned voice](#design-as-planned-voice-and-why).

Before returning, check that no change you made contradicts existing text; a fix
that introduces a new internal contradiction is a regression, not a fix.
```

### Phase 5: Finalization Prompts

#### Spec Index Generation Prompt

````markdown
# Generate Specification Index

You are creating an index document that provides an overview of all generated specifications.

## Generated Documents

{{LIST_OF_DOCUMENTS_WITH_SUMMARIES}}

## Your Task

Create a Spec-Index.md that helps readers navigate the specification suite.

## Output Format

```markdown
---
title: {{INITIATIVE_NAME}} - Specification Index
status: proposed
last_updated: {{DATE}}
---

# {{INITIATIVE_NAME}} Specification Index

## Overview

[2-3 sentence summary of the initiative]

## Document Map

| Document                                   | Status   | Description          |
| ------------------------------------------ | -------- | -------------------- |
| [Initiative-Brief.md](Initiative-Brief.md) | proposed | Executive summary    |
| [PRD.md](PRD.md)                           | proposed | Product requirements |

[... for each document]

## Reading Order

For different audiences:

### For Executives

1. Initiative-Brief.md
2. Business-Case.md (if exists)

### For Product Managers

1. Initiative-Brief.md
2. PRD.md
3. MVP-Definition.md
4. UX-Flows.md

### For Engineers

1. PRD.md (requirements sections)
2. Architecture.md
3. API-Contracts.md
4. Technical documents as needed

### For Security/Compliance

1. Security-Requirements.md
2. Threat-Model.md
3. Data-Protection-Assessment.md (if exists)

## Key Decisions

[List of major decisions made in these specs]

## Open Questions

[List of unresolved questions flagged for follow-up]

## Unresolved Feedback

[Any user feedback that couldn't be addressed]
```
````

#### Milestone File Generation Prompt

```markdown
# Generate Initial Milestone File

You are creating a milestone file to track implementation of this specification.

## PRD Summary

{{PRD_SUMMARY}}

## Architecture Summary

{{ARCHITECTURE_SUMMARY}}

## Your Task

Create an initial .milestones.org file with milestones derived from the specification.

## Instructions

Let's think step by step:

1. **Identify natural milestones:**
   - What are the major deliverables?
   - What has clear verification criteria?
   - What can be developed independently?

2. **Order by dependencies:**
   - What must be built first?
   - What can be parallelized?
   - What are the integration points?

3. **Define verification:**
   - What tests prove each milestone complete?
   - What can be automated?
   - What requires manual verification?

## Output Format

Create a milestone file following the Milestones-Files.md specification.
All milestones should have status: planned.
All tests should have status: pending.

## Project Description

{{PROJECT_DESCRIPTION}}
```

### Feedback Integration Prompt

```markdown
# Integrate User Feedback

You are incorporating user feedback into an existing specification document.

## Current Document

{{DOCUMENT_CONTENT}}

## User Feedback

{{FEEDBACK_CONTENT}}

## Feedback Category

{{FEEDBACK_CATEGORY}} (blocking/major/minor/clarification)

## Your Task

Update the document to incorporate this feedback appropriately.

## Instructions

Based on feedback category:

**If blocking:**

- This feedback fundamentally changes the approach
- Revise affected sections completely
- Update status to [status:proposed] for changed content
- Note the change prominently

**If major:**

- This feedback requires significant additions or changes
- Add or revise sections as needed
- Update status markers appropriately

**If minor:**

- This feedback is a correction or clarification
- Make the specific change requested
- No status changes needed

**If clarification:**

- The feedback asks for more detail
- Add clarifying content where appropriate
- Consider if a new section is needed

## Output Format

Provide the updated document.
Add a note at the point of change: `<!-- Updated per user feedback: {{SUMMARY}} -->`
```

### Prompt Engineering Research References

The prompts in this specification are grounded in established research and industry best practices:

#### Foundational Techniques

| Technique                  | Description                                                           | Source                                                                             |
| -------------------------- | --------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| **Chain-of-Thought (CoT)** | Adding "Let's think step by step" improves reasoning on complex tasks | [Wei et al., 2022 - Chain-of-Thought Prompting](https://arxiv.org/abs/2201.11903)  |
| **Zero-Shot CoT**          | CoT without examples; effective for ~100B+ parameter models           | [Kojima et al., 2022](https://arxiv.org/abs/2205.11916)                            |
| **Role Prompting**         | Assigning expert personas improves output quality and domain accuracy | [Kong et al., 2024 - Better Zero-Shot Reasoning](https://arxiv.org/abs/2311.10054) |
| **Few-Shot Prompting**     | 2-5 examples guide output format better than descriptions alone       | [Brown et al., 2020 - GPT-3 Paper](https://arxiv.org/abs/2005.14165)               |

#### Iterative Refinement

| Technique                        | Description                                                        | Source                                                                                                                |
| -------------------------------- | ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------- |
| **Self-Refine**                  | FEEDBACK → REFINE → FEEDBACK loops achieve 95%+ reliability        | [Madaan et al., 2023 - Self-Refine](https://arxiv.org/abs/2303.17651)                                                 |
| **Chain-of-Verification (CoVe)** | Self-verification reduces hallucinations and inconsistencies       | [Dhuliawala et al., 2023](https://arxiv.org/abs/2309.11495)                                                           |
| **Iterative Prompt Refinement**  | Multi-pass generation with 3-5 rounds significantly reduces errors | [Latitude Blog - Iterative Refinement Guide](https://latitude.so/blog/iterative-prompt-refinement-step-by-step-guide) |

#### Document Generation

| Resource                    | Description                                                                                     | Source                                                                                                                                                           |
| --------------------------- | ----------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **GitHub Spec Kit**         | Spec-driven development with AI; `/speckit.specify`, `/speckit.plan`, `/speckit.tasks` workflow | [GitHub Spec Kit Repository](https://github.com/github/spec-kit)                                                                                                 |
| **Spec-Driven Development** | Invert power structure: specs generate implementation, not vice versa                           | [GitHub Blog - Spec-Driven Development](https://github.blog/ai-and-ml/generative-ai/spec-driven-development-with-ai-get-started-with-a-new-open-source-toolkit/) |
| **PRD Generation with AI**  | Templates and prompts for AI-assisted PRD writing                                               | [ChatPRD Resources](https://www.chatprd.ai/resources/using-ai-to-write-prd)                                                                                      |
| **AI PRD Template**         | OpenAI Product Lead's PRD structure                                                             | [Product Compass - AI PRD Template](https://www.productcompass.pm/p/ai-prd-template)                                                                             |

#### Enterprise Best Practices

| Resource                        | Description                                        | Source                                                                                                                      |
| ------------------------------- | -------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| **Palantir Prompt Engineering** | Enterprise guidelines for LLM prompt engineering   | [Palantir AIP Best Practices](https://www.palantir.com/docs/foundry/aip/best-practices-prompt-engineering)                  |
| **AWS Bedrock Guidelines**      | Structured formatting and constraint specification | [Amazon Bedrock Prompt Guidelines](https://docs.aws.amazon.com/bedrock/latest/userguide/prompt-engineering-guidelines.html) |
| **Anthropic Prompt Chaining**   | Multi-step prompts with context passing            | [Claude Prompt Chaining Docs](https://docs.anthropic.com/en/docs/build-with-claude/prompt-engineering/chain-prompts)        |

#### Security & Architecture

| Resource                                 | Description                                                                           | Source                                                                                                                                               |
| ---------------------------------------- | ------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| **STRIDE Threat Modeling**               | Spoofing, Tampering, Repudiation, Information Disclosure, DoS, Elevation of Privilege | [OWASP Threat Modeling Cheat Sheet](https://cheatsheetseries.owasp.org/cheatsheets/Threat_Modeling_Cheat_Sheet.html)                                 |
| **Architecture Documentation with LLMs** | Patterns for generating architecture docs                                             | [Software Architect Skills - LLMs for Architecture](https://www.softwarearchitectskills.com/how-llms-can-transform-your-architecture-documentation/) |
| **Prompt Patterns for Software Design**  | Academic analysis of effective prompts for design tasks                               | [Chuniversiteit - Prompt Patterns](https://chuniversiteit.nl/papers/prompt-patterns-for-software-design)                                             |

#### Research Integration (RAG)

| Resource                           | Description                                                     | Source                                                                               |
| ---------------------------------- | --------------------------------------------------------------- | ------------------------------------------------------------------------------------ |
| **Retrieval-Augmented Generation** | Grounding outputs in retrieved documents reduces hallucinations | [AWS - What is RAG?](https://aws.amazon.com/what-is/retrieval-augmented-generation/) |
| **RAG with Web Search**            | Combining real-time search with generation                      | [Dev.to - RAG with Web Search](https://dev.to/spara_50/rag-with-web-search-2c3e)     |
| **Prompting Guide - RAG**          | Comprehensive RAG implementation patterns                       | [Prompting Guide - RAG](https://www.promptingguide.ai/research/rag)                  |

#### General Prompt Engineering

| Resource                            | Description                                           | Source                                                                                         |
| ----------------------------------- | ----------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| **Prompting Guide**                 | Comprehensive open-source prompt engineering resource | [promptingguide.ai](https://www.promptingguide.ai/)                                            |
| **Learn Prompting**                 | Educational resource for prompt techniques            | [learnprompting.org](https://learnprompting.org/)                                              |
| **OpenAI Prompt Engineering Guide** | Official OpenAI best practices                        | [OpenAI Docs - Prompt Engineering](https://platform.openai.com/docs/guides/prompt-engineering) |

## CLI Integration

### Workflow Scripts

The workflow commands are implemented as scripts in `.agents/workflows/`:

**`.agents/workflows/quickspec`**

```bash
#!/usr/bin/env bash
# Quick specification generation workflow
# Usage: /quickspec <description>

set -euo pipefail

DESCRIPTION="$*"
SESSION_ID=$(date +%Y%m%d-%H%M%S)
OUTPUT_DIR="specs/quickspec-${SESSION_ID}"

echo "@agents-setup SPEC_SESSION_ID=${SESSION_ID}"
echo "@agents-setup SPEC_OUTPUT_DIR=${OUTPUT_DIR}"
echo "@agents-setup SPEC_MODE=quick"

cat << 'PROMPT'
You are initiating a quickspec session. Your task is to generate a comprehensive
but focused specification from the provided description.

## Instructions

1. First, review existing specifications in specs/ to understand context
2. Determine if this is a new product, subsystem, or feature
3. Generate Tier 1 and relevant Tier 2 documents (see Spec-Writing.md)
4. Mark all content as [status:proposed]
5. Generate the suite in a single pass and stop — quickspec skips the
   refinement campaign (no convergence-gate loop)
6. Finalize with Spec-Index.md and initial milestone file

## Project Description

PROMPT

echo "${DESCRIPTION}"
```

**`.agents/workflows/deepspec`**

```bash
#!/usr/bin/env bash
# Deep specification generation workflow
# Usage: /deepspec <description>

set -euo pipefail

DESCRIPTION="$*"
SESSION_ID=$(date +%Y%m%d-%H%M%S)
OUTPUT_DIR="specs/deepspec-${SESSION_ID}"

echo "@agents-setup SPEC_SESSION_ID=${SESSION_ID}"
echo "@agents-setup SPEC_OUTPUT_DIR=${OUTPUT_DIR}"
echo "@agents-setup SPEC_MODE=deep"
echo "@agents-setup USE_DEEP_RESEARCH=true"

cat << 'PROMPT'
You are initiating a deepspec session. Your task is to generate a comprehensive
specification suite with extensive research and multiple error-correction passes.

## Instructions

1. First, conduct market research using web search and deep research tools
2. Review existing specifications in specs/ to understand context
3. Determine if this is a new product, subsystem, or feature
4. Generate all applicable documents from Tiers 1-5 (see Spec-Writing.md)
5. Mark all content as [status:proposed]
6. Hand off to `ah spec refine` and drive the refinement campaign to the
   convergence gate (not a fixed pass count) using extended thinking
7. Finalize with Spec-Index.md, Research/ folder, and initial milestone file

## Project Description

PROMPT

echo "${DESCRIPTION}"
```

### Environment Variables

| Variable            | Description                                 |
| ------------------- | ------------------------------------------- |
| `SPEC_SESSION_ID`   | Unique identifier for the spec session      |
| `SPEC_OUTPUT_DIR`   | Directory where generated specs are written |
| `SPEC_MODE`         | Either `quick` or `deep`                    |
| `USE_DEEP_RESEARCH` | Enable deep research capabilities           |
| `SPEC_FEEDBACK`     | Accumulated user feedback                   |

## Error Correction Process

### Consistency Checks

The error correction phase checks for:

1. **Cross-Reference Validity**
   - All document references resolve to existing files
   - Section references exist within referenced documents
   - Requirement IDs are unique and properly formatted

2. **Terminology Consistency**
   - Same concepts use same terms throughout
   - Acronyms are defined on first use
   - Technical terms are used correctly

3. **Requirement Traceability**
   - Every functional requirement traces to a user story
   - Every technical decision traces to a requirement
   - Every test strategy traces to requirements

4. **Scope Consistency**
   - In-scope items in PRD match architecture components
   - Out-of-scope items are not inadvertently included
   - MVP definition matches subset of full requirements

5. **Technical Feasibility**
   - Proposed architecture supports stated requirements
   - Performance requirements are achievable with chosen tech
   - Security requirements are implementable

6. **Business Alignment**
   - Technical decisions support business goals
   - MVP delivers stated business value
   - Success metrics are measurable

### Correction Report Format

```markdown
# Specification Consistency Report

## Summary

- Documents analyzed: 12
- Issues found: 7
- High severity: 2
- Medium severity: 3
- Low severity: 2

## High Severity Issues

### Issue #1: Contradictory Requirements

**Location:** PRD.md:FR-003 vs Architecture.md:TD-002

**Problem:** PRD requires real-time sync, but Architecture specifies
eventual consistency with 5-minute delay.

**Recommendation:** Clarify with stakeholders. If real-time is required,
Architecture TD-002 must be revised to use WebSocket connections.

**Resolution:** [pending]

### Issue #2: Missing Security Consideration

**Location:** API-Contracts.md:POST /users

**Problem:** User creation endpoint does not specify rate limiting,
creating potential for enumeration attacks.

**Recommendation:** Add rate limiting requirement: max 10 requests
per minute per IP for unauthenticated endpoints.

**Resolution:** [pending]

## Medium Severity Issues

...

## Low Severity Issues

...
```

## Integration with Existing Infrastructure

### Relationship to Milestone Files

Generated specifications create an initial `.milestones.org` file with:

- Milestones derived from PRD phases
- Deliverables derived from functional requirements
- Verification criteria derived from acceptance criteria

### Relationship to Long-Horizon Task Execution

Specifications generated by quickspec/deepspec are designed to be consumed by the Long-Horizon Task Execution supervisor:

- Clear milestone boundaries
- Testable acceptance criteria
- Machine-parseable status markers

### Relationship to Scenario Format

UX flows in generated specifications can be converted to Scenario Format for automated testing:

- User journeys map to scenario steps
- Acceptance criteria map to assertions
- Edge cases map to negative scenarios

## Quality Attributes

### Generated Specification Quality Criteria

1. **Completeness** - All necessary information present for implementation
2. **Consistency** - No contradictions within or between documents
3. **Clarity** - Unambiguous language, concrete examples
4. **Traceability** - Clear links between requirements, design, and tests
5. **Testability** - Acceptance criteria are objectively verifiable
6. **Maintainability** - Easy to update as requirements evolve

### Measurement

Quality is measured by:

- Number of clarification questions during implementation
- Number of specification changes after implementation starts
- Code review comments referencing unclear specifications
- Defects traced to specification ambiguity

## Examples

### Example: quickspec for New Feature

```bash
/quickspec "Add dark mode support to the Agent Harbor WebUI with system preference detection and manual toggle"
```

**Generated Documents:**

```
specs/quickspec-20251216-143022/
├── Initiative-Brief.md
├── PRD.md
├── UX-Flows.md
├── Architecture.md
├── API-Contracts.md
├── Configuration.md
├── Testing-Strategy.md
├── Spec-Index.md
└── 2025-12-16-Dark-Mode.milestones.org
```

### Example: deepspec for New Product

```bash
/deepspec "Build a credential management system for AI agents that supports OAuth, API keys, and secrets rotation with audit logging"
```

**Generated Documents:**

```
specs/deepspec-20251216-150000/
├── Research/
│   ├── Market-Analysis.md
│   ├── Competitive-Landscape.md
│   ├── Technical-Standards.md
│   └── Sources.md
├── Initiative-Brief.md
├── PRD.md
├── MVP-Definition.md
├── UX-Flows.md
├── Architecture.md
├── API-Contracts.md
├── Information-Architecture.md
├── Deployment-Overview.md
├── Database-Schema.md
├── REST-API.md
├── CLI-Reference.md
├── Configuration.md
├── Error-Handling.md
├── Security-Requirements.md
├── Performance-Requirements.md
├── Testing-Strategy.md
├── Business-Case.md
├── Problem-Statement.md
├── Success-Criteria.md
├── Value-Proposition.md
├── Assumptions-Dependencies.md
├── Personas.md
├── Threat-Model.md
├── Security-Checklist.md
├── Consistency-Report.md
├── Spec-Index.md
└── 2025-12-16-Credential-Management.milestones.org
```

## Future Enhancements

### Planned Capabilities

1. **Interactive Mode** - Real-time collaboration during generation
2. **Version Diffing** - Track changes between specification versions
3. **Dependency Graphing** - Visualize requirement dependencies
4. **Automated Updates** - Propagate changes across related documents
5. **Multi-Language** - Generate specifications in multiple languages
6. **Export Formats** - PDF, Confluence, Notion export

### Integration Opportunities

1. **CI/CD Integration** - Validate spec changes in pull requests
2. **Issue Tracker Sync** - Create issues from requirements
3. **Test Generation** - Generate test stubs from acceptance criteria
4. **Documentation Site** - Auto-publish to docs site

## References

- [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md) - Milestone file format specification
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) - Supervisor agent orchestration
- [Scenario-Format.md](Scenario-Format.md) - Test scenario format
- [Workflows.md](Workflows.md) - Workflow command specification
- [IEEE 29148](https://www.iso.org/standard/72089.html) - Requirements engineering standard
- [GitHub Spec Kit](https://github.blog/ai-and-ml/generative-ai/spec-driven-development-with-ai-get-started-with-a-new-open-source-toolkit/) - AI-assisted specification methodology
