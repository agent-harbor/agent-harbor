# Spec-Driven Development: Specifications and Milestones

Authoritative guide for structuring specifications, milestone execution plans, and living documentation for AI agent workflows.

In Agent Harbor sessions this guide is the reference of the `spec-driven-development` practice, which is enabled by default; the practice's prompt fragments carry the short form of these rules. Completing a milestone through `ah milestone complete` is not part of the practice: it is a rule of Agent Harbor's milestone tooling and holds whichever practices are enabled.

## The Core Separation: Specs vs. Milestones

Each document type answers exactly one fundamental question. Blurring this boundary causes specifications to rot and milestones to become unmaintainable:

| Document Type                          | Core Question                              | Owns                                                                                        | Does NOT Own                                                            |
| -------------------------------------- | ------------------------------------------ | ------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| **Specification** (`.md`)              | _What should the software be?_             | Architecture, wire formats, contracts, data models, invariant boundaries, UI states.        | Implementation sequencing, historical narratives, temporary task lists. |
| **Milestone Plan** (`.milestones.org`) | _How do we get from one state to another?_ | Dependency ordering, granular deliverables, empirical test criteria, verification evidence. | Product definitions, format specifications, UI schemas.                 |

### Two Golden Rules

1. **Milestones do not define the product**: A milestone names what work occurs and how it is verified; it links to the spec that defines the behavior. If you find yourself describing wire fields, database columns, or UI interactions in a milestone, move that text to a spec and link to it.
2. **Specs describe target reality, not history**: A spec always describes the current/intended contract. Never include historical baggage ("in v1 this used to be...", "we refactored this because..."). Historical narratives belong in commit messages and changelogs.

## Separation of Concerns: CLI Specs vs. Domain Specs

A common failure mode in modular specifications is burying domain architecture inside command-line interface documents, or conversely, cluttering architectural specifications with transient CLI flag mechanics.

| Specification Class                                | Role                    | Owns                                                                                                                                                                                                                                              | Does NOT Own                                                                                                        |
| :------------------------------------------------- | :---------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------ |
| **CLI Specifications** (`specs/CLI/<cmd>.md`)      | **Interface Contracts** | Command syntax, flags, argument types, ENV variable mappings (`AH_*`), interactive vs. non-interactive modes, TTY detection, pipe handling (e.g. `SIGPIPE`), exit code taxonomy, stdout/stderr formatting (`--json`), and local input validation. | Domain state machines, cryptographic algorithms, protocol wire frames, storage schemas, and backend business logic. |
| **Domain Specifications** (`specs/<Subsystem>.md`) | **System Architecture** | Subsystem architecture, invariants, data models, state transitions, security boundaries, and wire protocols.                                                                                                                                      | Transient command flags, shell completion scripts, and CLI formatting conventions.                                  |

### The Golden Rule of CLI Specifications

**CLI specifications define the terminal interface and delegate architecture to domain specs.**
A CLI specification MUST link to its supporting domain specifications for all underlying semantics. Conversely, domain specifications MUST NOT depend on CLI argument parsers or describe CLI flag conventions.

## Specifications as Wikis: The Agent-Friendly Knowledge Graph

Agents operate with finite per-file read buffers (typically 40–50 KB) and strict context window budgets. Giant monolithic specifications cause truncation, attentional dispersion, and hallucinated gaps.

Structure specifications as a **modular, chunk-friendly wiki** (the Karpathy wiki pattern):

- **Atomic, Single-Topic Documents**: Keep specification files focused (~100–300 lines). Each file governs one component, wire protocol, or interface.
- **DRY (Don't Repeat Yourself)**: Maintain a single source of truth for every schema, enum, or invariant. Never duplicate definitions across multiple files; cross-reference the canonical spec.
- **Dense Cross-Linking**: Connect related documents using explicit relative markdown links (e.g. `[Session Protocol](../protocols/session.md)`). Dense links create an explorable knowledge graph that agents can traverse systematically.
- **Root Indexes as Routing Tables**: Root index files should be lightweight directories of pointers, not consolidated copy-pastes of detail pages.

## Specifications as Token-Efficient Semantic Compression

Specifications are **not code**. Their purpose is to compress what the software must do into as few tokens as possible so the prose remains fast, clear, and easy to read for both humans and AI agents (see [Authoring-Prose-For-Agents.md](Authoring-Prose-For-Agents.md)):

- **Compress via Established Concepts**: Refer to standard protocols, well-known computer-science primitives, and established industry patterns (for example, _POSIX child exit-status propagation_, _RFC 9700 / BCP 212 backend-for-frontend session cookies_, _transactional outbox_, _cgroup v2 `populated` emptiness_) instead of re-deriving standard mechanics in prose.
- **Keep Implementation Mechanics in Code**: Do not turn specifications into prose pseudo-code (line-by-line control flow, internal helper signatures, or language-specific struct boilerplate). Specifications own requirements, external contracts, security boundaries, and architectural invariants; code and automated tests own implementation mechanics.

## Design Principles and Mandatory Online State-of-the-Art Research

Recurring engineering trade-offs are settled once through **Design Principles** rather than re-litigated across narrow tickets:

- **Three-Layer Principles Architecture**: Shared cross-product principles live in [`metacraft-dev-guidelines/policies/design-principles.md`](https://github.com/metacraft-labs/metacraft-dev-guidelines/blob/latest/policies/design-principles.md); each product family selects the shared principles it follows and adds domain-specific principles in its own `Design-Principles.md` (for Agent Harbor, [`specs/Design-Principles.md`](../../specs/Design-Principles.md); clauses marked `PENDING` carry no autonomous force until confirmed first-hand by the developer).
- **Mandatory Online State-of-the-Art Research**: Before making, reviewing, or auto-answering any non-trivial design choice, survey the current state of the art online across leading open-source and commercial systems, formal standards and RFCs, upstream vendor documentation, and recent engineering literature. Web research informs engineering trade-offs within requirements and approved principles and never acts as an authority of its own. A search query states the generic technical question only, never the workspace's code, internal names, paths, or private content.

## Verifiable Truthfulness of Specifications and Product Claims

Specifications, user documentation, capability tables, and CLI surfaces follow a three-part truthfulness contract during development:

1. **Mechanism and Measurement Backing**: Every normative guarantee, capability matrix cell, CLI verb or option, contract clause, and quantitative performance or scale claim must be backed on every claimed tier by an active enforcement mechanism and an automated verification check or reproducible benchmark under stated conditions.
2. **Same-Change Alignment of Descriptive Overstatements**: Whenever non-requirement design prose, command help, or user documentation asserts broader behavior than the system enforces or measures, close the gap in the same change—either by implementing and verifying the mechanism, or by scoping the statement concisely to its verified boundary and withholding unmeasured numbers (without bloating the specification into pseudo-code).
3. **Inviolability of Owner Requirements**: Agents and implementers must never narrow, weaken, or delete an owner requirement to match incomplete code. When fulfilling an owner requirement proves infeasible or unmeasured at a milestone boundary, escalate the concrete gap and trade-offs to the developer.

## Pragmatic Spec–Implementation Co-Evolution and Requirement-Scoped Approval

Specifications and implementation co-evolve under explicit authority rules
([`specs/Design-Principles.md`](../../specs/Design-Principles.md) Principle 14):

- **Specifications Outrank Plans by Default, Without Freezing Flawed Designs**:
  When a milestone plan disagrees with an accurate specification, correct the
  plan in a spec-first commit. When implementation or testing uncovers a flaw,
  omission, or superior mechanism in a specification's revisable `Design`
  sections, correct the specification first (with the supporting evidence) and
  report the reversible diff—never bend code to fit known-wrong prose.
- **Advance Unbuilt Slices Through Spec-Defined States**: While upstream
  dependencies remain unbuilt, land narrow vertical slices that emit states the
  specification already defines (such as `unknown` verdicts, aged observations,
  or stateless fallbacks) rather than weakening guarantees or inventing
  undocumented shims.
- **Provenance-Calibrated Requirement and Principle Approval**: Every
  requirement's status records its provenance—**developer-confirmed**
  (`[status:approved]`, approved or confirmed by the developer),
  **policy-distilled** (`[status:approved by policy:…]` when distilled
  sufficiently close to what the developer already stated without re-asking
  under `[areq-ledger] approval`,
  [`specs/Manager-Agent.md` → `FM-REQ50`](../../specs/Manager-Agent.md#fm-req50-the-approval-policy-decides-which-requirements-land-approved),
  remaining flagged as policy-approved and reviewable), or **agent-proposed**
  (`[status:proposed]` / `proposed by an agent`). `Design-Principles.md`,
  dated developer rulings, any change that modifies, narrows, or deletes a
  previously **developer-approved** (`[status:approved]`) or
  **policy-distilled** (`[status:approved by policy:…]`) requirement
  (`<NS>-REQ<n>`), and requirement proposals under
  `[areq-ledger] approval = "manual"` require **first-hand developer**
  **confirmation** in an untainted developer channel (never an agent, owning
  manager, or manager relay). By contrast, **agent-proposed**
  (`[status:proposed]`) requirements (and routine
  **Design (`Serves: <NS>-REQ<n>`)** prose satisfying existing requirements
  under approved Design Principles and privacy-safe online state-of-the-art
  research) may be introduced and changed more freely by agents in light of
  evidence obtained during implementation or field use of the software, while
  keeping their provenance visible for review; where
  `[milestones] spec-approval = "required"` gates milestone completion
  ([`ah-lib/specs/Milestones-Files.md`](../specs/Milestones-Files.md)),
  `Spec Changes` entries continue to require first-hand `by operator` / named
  developer approval until the `[PROPOSED]` diff-aware `design-approved` gate
  is implemented.

<a id="authoritative-requirements-vs-design"></a>

## Requirements vs. Design

Every statement in a specification is one of two kinds, and they differ sharply in who may change them:

| Kind                                                          | What it is                                                                                                                                              | Who changes it                                                                                                                   |
| ------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| **Requirements**, aka **areqs** (see [Glossary][glossary-ar]) | What the developer (whoever drives the product's development) has stated or explicitly confirmed: intent, mandated features, non-negotiable constraints | Only the developer, by an explicit decision with a recorded reason. Binding on every agent and reviewer                          |
| **Design**                                                    | Everything else: components, protocols, data models, decision records, invariants in code                                                               | Anyone who shows that a replacement serves the same requirements at least as well. Proposing better design is what review is for |

[glossary-ar]: ../../specs/Glossary.md

Rules:

1. **Give each requirement a greppable ID and its own place.** Requirements sit in a dedicated section before any design, one heading per requirement, or one table row for a family of numeric targets. The heading or row carries an ID `<NS>-REQ<n>`, where `<NS>` is the initiative's namespace, the same prefix its milestones use (e.g. `AUTH-REQ3` beside `AUTH-M1`). IDs are unique within the repository and never reused or renumbered. References from another repository add the repository name. Non-goals are requirements that state an exclusion and share the same series. Each requirement states its outcome, a one-line rationale and how satisfaction is observed. When the developer changes a requirement, the reason goes in the commit message or in a decision record the requirement links to.
2. **State requirements as outcomes.** Apply the **substitution test**: a requirement that two materially different designs could both satisfy is stated as an outcome. One that names a technology, vendor, table, protocol or parameter value is stated as a means. A means written as if it were the outcome forbids every alternative, including ones the developer would accept. "All products MUST use provider X as the sole identity authority" hides the outcome "a customer signs in once across our products", and it rules out audiences that are not the developer's customers.
3. **Label required means as non-negotiable constraints.** When the developer really does require a means ("Use SQLite, not Postgres"), record it as a requirement and label it a non-negotiable constraint. A reviewer can then tell a deliberate constraint from an incidental design choice.
4. **Soft requirements are targets the implementation may relax, a little, on evidence.** The developer may mark a requirement soft, typically a quantitative target such as a latency or size budget. Planning and spec review never change a soft requirement. If measurements of the implementation show a target is unattainable or disproportionately costly, the implementer may relax it by up to its tolerance: 25% of the target unless the requirement states otherwise. The relaxed value and the measurement are recorded in the requirement, and the developer is notified. A larger relaxation, or one without measurements, is a change to the areq.
5. **Design serves requirements.** Each significant design element names the requirements it serves (`Serves: AUTH-REQ3`). Design that serves none is a finding: either a requirement is missing or the design is unnecessary.
6. **Review never rewrites requirements.** Findings against design are applied normally. A finding that would change a requirement is raised to the developer as an open question, never applied by a reviewer or an agent. If the developer keeps the requirement, the reason is added to it, so the next reviewer sees the question already answered. In an Agent Harbor session, this question is a `requirements.change` decision, and `ah spec refine` enforces the rule ([Spec-Writing.md](../../specs/Spec-Writing.md#findings-against-requirements)).

## Spec Evolution: Early Design vs. Mature Specs

Specifications are living contracts that mature as code is built and shipped.

### 1. Early Specs (Design & Exploration)

In the planning phase, specifications capture requirements, architectural invariants, and trade-offs:

- **Problem Definition & Scope**: What problem is being solved and what is out of scope.
- **Contract Drafts**: Proposed data structures, protocol frames, and API endpoints.
- **Open Questions & Assumptions**: Explicit sections for unresolved design choices (`> **Decision Needed:** ...`) and external assumptions.

### 2. Mature Specs (Living Ground Truth)

When a component is implemented and ships, the specification graduates into an authoritative system contract by adding three standard sections:

#### Implementation Status Markers

A clear visual marker at the top of the document or per component:

| Marker | Meaning                                                               |
| ------ | --------------------------------------------------------------------- |
| ✓      | **Implemented**: Working today and covered by automated tests         |
| 🚧     | **In Progress**: Actively being implemented                           |
| ☐      | **Planned**: Specified in roadmap; development not started            |
| ⚠     | **Partial**: Functional with known limitations or experimental status |
| ❌     | **Deprecated**: Phased out or superseded                              |

#### `## Implementation` (Codebase Entry Points)

Explicit pointers to primary source code entry points using relative links. This eliminates blind repository searching for agents:

```markdown
## Implementation

The authentication service is implemented in [crates/ah-auth](crates/ah-auth):

- Token verification and JWT validation: [validator.rs](crates/ah-auth/src/validator.rs)
- Principal session storage: [session.rs](crates/ah-auth/src/session.rs)
```

#### `## Key Integration Tests`

Pointers to the primary integration test suites that prove the specification's invariants hold:

```markdown
## Key Integration Tests

- [test_token_refresh.rs](crates/ah-auth/tests/token_refresh.rs): Verifies token rotation, concurrent refresh deduplication, and clock-skew tolerance.
- [test_session_eviction.rs](crates/ah-auth/tests/session_eviction.rs): Verifies LRU session cache eviction under memory pressure.
```

### Graduation of Planned Features

New features often start in cross-cutting design documents (`Planned-Features/`). Once a feature is implemented and verified, its permanent behavior graduates into the owning component or protocol spec. The design document retains only what remains unbuilt.

## Milestone Hygiene & Verification Discipline

Milestone execution files (`.milestones.org`) track progress and coordinate execution:

- **Namespace Milestone IDs**: Use unique, greppable IDs (e.g. `AUTH-M1`, `FS-M2`, `CLI-M0`, `SC13`, `BI2`) to prevent collisions across campaigns.
- **Dedicated Milestone Directory**: Maintain all milestone files in a dedicated `milestones/` directory at the repository root. Keeping execution ledgers consolidated in one directory separates ephemeral tracking state from permanent specification documents, prevents clutter in specification trees, and makes milestone discovery trivial for automation.
- **Status Claims Ground Truth**: A milestone is marked complete only when deliverables exist in the tree and verification tests actively pass in CI.
- **High-Assurance Verification**: Pair critical tests with mutation proofs (`falsifying_mutation`), anti-vacuity guards (`vacuity_guard`), and negative controls (`negative_control`).
- **Nudge Towards Real Boundaries**: Prefer execution against real compilers and filesystems; declare `allowed_mocks` with clear rationale when strategic mocks are necessary.

## Universal Structural Patterns for Agentic Specs

Three structural patterns consistently deliver exceptional clarity and token efficiency across agentic workflows:

### 1. Authoritative Glossary (`Glossary.md`)

Every non-trivial specification suite must maintain an authoritative, alphabetical glossary.

- **Why Agents Need It (Greppable Grounding)**: LLM agents frequently grep the repository when encountering unfamiliar domain concepts, acronyms, or protocol terms. A centralized glossary provides an unambiguous grounding anchor. Without it, agents guess meanings from partial context, leading to subtle semantic drift and hallucinated invariants.
- **Content Rules**:
  - **Single Term Per Heading**: `### Term Name` formatted for easy grep matching.
  - **Precise Invariant Definition**: Explain what the term is, what it is _not_, and link to the canonical specification governing it.
  - **Synonyms & Anti-Patterns**: Explicitly call out deprecated synonyms or prohibited terms (e.g. "_Do not confuse with Task Session_").
- **Workflow Integration**: Subsystem review bundles (`ah bundle <subsystem>`) routinely include `Glossary.md` as part of the review primer so independent reviewers grade against consistent terminology.

### 2. Repository Layout & Component Architecture Docs (`Repository-Layout.md` / `Architecture.md`)

Maintain a single, comprehensive inventory of the codebase architecture and repository layout.

- **Why Agents Need It (Instant Orientation)**: Autonomous agents burn large amounts of context and tool calls running directory traversals trying to understand where code lives. A repository layout document maps directory trees, crate/package taxonomies, prefix conventions (`ah-*`, `sandbox-*`), and process boundaries in one place.
- **Content Rules**:
  - **Directory Inventory**: Describe the single responsibility of each top-level directory and package.
  - **Prefix Conventions**: State architectural layering rules governed by naming prefixes.
  - **Entry Points**: Explicitly identify binary entry points versus reusable libraries.
  - **Boundary Rules**: Document IPC, RPC, or process isolation boundaries between components.

### 3. Greppable Milestone Identifiers

Milestones must be assigned globally unique, greppable identifiers rather than generic numbers.

- **Why Agents Need It (Traceable Discovery)**: Generic labels like `Milestone 1` match thousands of false positives across documentation and code comments. A distinct, greppable token (e.g. `AUTH-M1`, `IP-M3`, `SC13`, `BI2`) makes the entire lifecycle of a milestone traceable with a single ripgrep:
  - Commit subjects: `feat(auth): implement session validation [AUTH-M1]`
  - Code comments: `// Required by AUTH-M1 for token refresh`
  - Verification tests: `test_auth_m1_token_rotation()`
  - Git history: `git log --grep="AUTH-M1"`
- **Rules**:
  - Prefix with the subsystem, initiative, or campaign acronym.
  - Keep IDs short, hyphenated, and alphanumeric.
  - Never reuse milestone IDs across different milestone files.
