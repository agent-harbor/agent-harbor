# Content Authoring Guide

> **Status:** Normative across Agent Harbor (`agent-harbor`, `agent-harbor-public`, `agent-harbor.com`, `docs.agent-harbor.com`) and sibling Metacraft products.
> **Companion Documents:**
>
> - [User Documentation Policy (`metacraft-dev-guidelines/policies/user-documentation.md`)](../../../metacraft-dev-guidelines/policies/user-documentation.md) — Organization-wide rules for executable documentation, Diátaxis document kinds, and language standards.
> - [Product Install & Onboarding Domains (`metacraft-dev-guidelines/policies/product-install-domains.md`)](../../../metacraft-dev-guidelines/policies/product-install-domains.md) — Standard `get.<product-domain>` and `install.<product-domain>` onboarding surfaces.
> - [Authoring Prose and Specifications for AI Agents (`Authoring-Prose-For-Agents.md`)](./Authoring-Prose-For-Agents.md) — Token economy, associative density, and non-brittle constraints for internal specs and prompts.
> - [Blind Persona Testing (`../skills/Blind-Persona-Testing.md`)](../skills/Blind-Persona-Testing.md) — Pre-launch hostile-buyer simulation and convergence protocol.
> - [Commercialization & Marketing Playbook (`Commercialization-And-Marketing-Playbook.md`)](./Commercialization-And-Marketing-Playbook.md) & [Marketing Operations (`../skills/Marketing-Operations.md`)](../skills/Marketing-Operations.md) — End-to-end positioning workflow and continuous human-approved outreach.

This guide defines the engineering, structural, and linguistic standards for authoring user-facing documentation, GitHub `README.md` files, marketing and landing-page copy, CLI help text (`ah --help`), and agent-consumable documentation (`/llms.txt`, `/llms-full.txt`, and skill files).

---

## 1. Purpose, Scope, and Content Boundaries

Every public and in-product text surface is an executable interface. Human operators skim it to decide whether to install, adopt, or purchase the software; AI agents parse it in zero-shot tool calls to construct command lines. When prose is vague, inflated with marketing superlatives, or structurally flat, humans bounce and agents hallucinate flags.

### 1.1 Relationship to Companion Guides

| Guide / Policy                      | Primary Scope                                                                                                                                                                  | How It Interacts with This Guide                                                                                                                                                                                                            |
| :---------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **`user-documentation.md`**         | Cross-organisation doctrine (`tutorial`, `how-to`, `reference`, `explanation`), executable provenance (`verifies:`), British English, and `isonim-docs` requirements (F1–F14). | Supplies the baseline law. This guide supplies the Agent Harbor personas, glossary, 3-layer progressive disclosure architecture, and surface-specific templates required by `user-documentation.md` §1.2.                                   |
| **`product-install-domains.md`**    | Onboarding URLs (`get.<product-domain>`, `/sh`, `/pwsh`) and package manager channel rules.                                                                                    | Governs how installation commands are presented on marketing pages versus documentation and `README.md` files (§6.1–§6.3).                                                                                                                  |
| **`Authoring-Prose-For-Agents.md`** | Internal specifications (`specs/*.md`), `.milestones.org` plans, and orchestration prompt templates (`ah-lib/workflows/`).                                                     | Optimises internal agent-to-agent specs for associative density and KV-cache reuse. Section 7 of this guide extends those principles to _external_, unprimed agents discovering Agent Harbor via `/llms.txt`, `README.md`, and `ah --help`. |
| **`Blind-Persona-Testing.md`**      | Pre-launch evaluation of positioning pages, one-pagers, READMEs, and documentation entry points using isolated sub-agents.                                                     | Provides the verification harness (§8.2) used to test artefacts authored under this guide against hostile buyer personas and zero-shot tool-calling agents.                                                                                 |

### 1.2 Strict Audience Separation across Repository Files

Per `user-documentation.md` §1.3, repositories maintain a hard boundary between four classes of documentation. Mixing them in a single file is a defect:

1. **User Documentation (`apps/docs.agent-harbor.com/`, `docs/`, `/llms.txt`) and Root `README.md`**:
   Written exclusively for **developers and operators consuming Agent Harbor**. Covers installation, onboarding, workflows, CLI/API reference, and architecture from the consumer's perspective. **Never** place contributor build instructions, `cargo nextest` invocations, Nix development shell bootstrapping, Btrfs/ZFS test-pool setup, or internal crate layouts in the root `README.md`.
2. **Contributor Documentation (`CONTRIBUTING.md`, `docs/contributors/*.md`)**:
   Written for engineers building Agent Harbor from source, running the internal test suite, or modifying Rust/TypeScript crates.
3. **Workspace Agent Instructions (`AGENTS.md`, `ah-lib/AGENTS.md`)**:
   Operational routing tables and repository invariants for coding agents modifying the codebase.
4. **Authoritative Specifications (`specs/*.md`, `milestones/*.milestones.org`)**:
   Internal architecture, wire protocols, security models, and verification gates.

---

## 2. Audience & Persona Routing

Agent Harbor spans four distinct reader personas. Every page, section, or help screen must know which persona it serves, what that reader already knows, and which failure mode makes them close the tab or fail a tool call.

### 2.1 Persona Definitions

#### Persona A — Individual Developer ("Drop-in Supercharger")

- **Profile**: Senior software engineer already using Claude Code, Codex, Gemini CLI, Cursor, OpenCode, or Amp in local git checkouts. Sceptical of wrapper tools that hijack terminal UIs, break muscle memory, or force cloud lock-in.
- **Jobs to Be Done**:
  - Run existing agents (`ah claude`, `ah codex`, `ah gemini`) in **Minimal-Impact Mode** with zero workflow change.
  - Confine untrusted agent runs inside an OS sandbox (Linux bubblewrap/Landlock + seccomp; macOS Seatbelt) and keep `.env` secrets out of outbound LLM traffic via **Outbound Secret Shielding** (`--shield-from .env`).
  - Eliminate stalled runs and permission-prompt deadlocks via the **Anti-Halting Monitor**.
  - Spin up instant **Copy-on-Write Branches** (`ah branch create`) costing ~38 KiB per snapshot instead of duplicating multi-hundred-megabyte `git worktree` checkouts.
  - Record every session to an inspectable **AHR Recording** (`.ahr`) and attach remotely from a browser or mobile device when away from the desk.
- **Voice & Register**: Direct, CLI-first, mechanism-oriented. Show exact shell commands, flag behaviour, and measured overhead within the first scroll.
- **Immediate Turn-Offs**: Vague promises of "AI productivity", hiding the underlying CLI behind a mandatory GUI, or omitting how native agent flags (`-- --full-auto`) pass through.

#### Persona B — Engineering Lead / Fleet Operator ("Autonomous Squad")

- **Profile**: Tech lead, staff engineer, or platform operator responsible for team throughput, code quality, security posture, and LLM spend across multiple repositories and machines.
- **Jobs to Be Done**:
  - Pool heterogeneous hardware (Linux workstations, macOS build hosts, Windows machines, and auto-scaled cloud VMs) as enrolled **Executors** (`ah executor enroll`, `ah vm`) connected to a **Central Hub** (`ah server`).
  - Run **Adversarial Multi-Agent Review** (`ah review`) across 18 specialised review lenses with an **Auditor** and **Supervisor** that reproduce bugs in real tests and verify fixes before landing.
  - Drive long-horizon initiatives through structured phase workflows (`ah research` → `ah spec` → `ah plan` → `ah implement`) gated by `ah lint` and `.milestones.org` verification criteria.
  - Share provider credentials and browser sessions across the team without exposing raw keys using **Envelope Encryption** (`UMK`, `DEK`, `Team Key`) and **Soft Credential** synchronisation (`ah credentials`).
  - Enforce token budgets, rate-limit fallbacks, and **Execution Profiles** (`ah execution-profile`) across the **Organization** and its **Teams**.
- **Voice & Register**: Systems architecture and operational governance. Lead with topology diagrams, security boundaries, cryptographic primitives, and deterministic verification gates.
- **Immediate Turn-Offs**: Hand-waving about "autonomous agents" without explaining how goal abandonment, hallucinated tests, secret leakage, or runaway API bills are prevented.

#### Persona C — Founder / C-Suite / Cross-Department Operator ("Agentic Company")

- **Profile**: Founder, CEO, COO, or department head operating an organisation where hundreds of concurrent agents execute software engineering, product design (`ah design`), market research, continuous marketing (`marketing-operations`), accounting (`Accounting-Operations`), and compliance/legal workflows.
- **Jobs to Be Done**:
  - Interact with Agent Harbor as an executive team — delegating high-level objectives to the **Manager Agent** and querying workspace state through the persistent **Coordinator** (`@coordinator`) without micromanaging individual terminal sessions.
  - Steer work and approve outward-facing actions (`publication.approve`, `spend.approve`) from any **Control Surface**: WebUI dashboard, native **Desktop App** (**Launcher** + tray **Background Process**), mobile PWA, Slack, Discord, Microsoft Teams, Email, or hands-free **Voice Channel** / **Voice Memos** with **Domain Error Correction**.
  - Maintain organisational alignment via versioned **Authoritative Requirements** (`areqs`), departmental knowledge bases (`Marketing/Ops/`), and scheduled recurring operations.
- **Voice & Register**: Outcome-focused, governance-aware, concrete. Emphasise leverage, explicit consent gates (`publication.approve`), cross-department visibility, and self-hosted data custody.
- **Immediate Turn-Offs**: Requiring terminal multiplexer fluency to check task status, or autonomous outward publishing without human approval gates.

#### Persona D — Unprimed AI Agent ("Zero-Shot Tool Caller")

- **Profile**: An LLM coding or orchestration agent (Claude, Codex, Gemini, OpenCode, or a custom harness) running inside a shell (`IN_AGENT_SHELL=1` or an external harness) that discovers Agent Harbor at runtime via `/llms.txt`, `/llms-full.txt`, `README.md`, or `ah --help`.
- **Jobs to Be Done**:
  - Identify the right command family on the first attempt (`ah session new` vs `ah <agent>` vs `ah implement` vs `ah review`).
  - Create isolated Copy-on-Write branches (`ah branch create --working-copy cow-overlay --json`), launch non-interactive detached sessions (`--non-interactive --detach --json`), monitor completion without polling (`ah agent monitor --session <id>`), converse turn-by-turn (`ah session prompt <id> "..."`), inspect outcomes (`ah session report <id>`), and clean up resources (`ah session stop` && `ah branch delete`).
- **Voice & Register**: High associative density, explicit decision tables, copy-pasteable POSIX/PowerShell pipelines with `--json` parsing, and unambiguous negative constraints ("Never launch an interactive TUI without `--detach` inside an agent tool call").
- **Immediate Turn-Offs**: Prose that buries required flags (`--detach`, `--non-interactive`) in paragraph four, ambiguous command names (confusing `ah branch`, `ah session branch`, and `ah session children`), or interactive commands that hang the calling agent's foreground shell indefinitely.

### 2.2 Persona Routing Matrix

| Persona                                  | Primary Entry Surfaces                                                                                                  | Lead Value Wedge                                                                                                                                                     | Mandatory Proof Artefact                                                                                                                                  |
| :--------------------------------------- | :---------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :-------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A: Individual Developer**              | `README.md` Quick Start, `get.agent-harbor.com`, `ah --help`, Layer 1 & Layer 2 CLI guides                              | Prepend `ah` (`ah claude`, `ah codex`) for instant OS sandboxing, secret shielding, CoW branches, and `.ahr` recording with zero workflow change.                    | Side-by-side command showing `claude` vs `ah claude --shield-from .env`, plus measured CoW snapshot cost (38 KiB / 649 ms).                               |
| **B: Engineering Lead / Fleet Operator** | `docs.agent-harbor.com` Fleet, Review & Security sections, Architecture Overview                                        | Multi-host executor pools, 18-lens adversarial `ah review`, spec-driven milestone loops, and zero-knowledge E2EE team vault.                                         | Fleet topology diagram, `ah review` defect-reproduction workflow, and envelope encryption key hierarchy (`RUK` → `UMK`/`Team Key` → `DEK`).               |
| **C: Founder / C-Suite Operator**        | `agent-harbor.com`, Product One-Pagers, C-Suite & Channels guide                                                        | Run an agentic organisation across engineering, design, marketing, and finance from WebUI, desktop hotkey, mobile, Slack/Teams, or voice under human approval gates. | Multi-surface control diagram (Voice/Slack/WebUI → Manager Agent & `@coordinator` → `publication.approve` gate).                                          |
| **D: Unprimed AI Agent**                 | `/llms.txt`, `/llms-full.txt`, `README.md` Agent section, `ah <cmd> --help`, `Agentic-Development-With-Agent-Harbor.md` | Deterministic non-blocking orchestration via `--detach --non-interactive --json` and event-driven `ah agent monitor`.                                                | Decision tree + copy-pasteable 5-step core loop (`ah branch create` → `ah session new` → `ah agent monitor` → `ah session prompt` → `ah session report`). |

---

## 3. Information Architecture: Diátaxis + Progressive Disclosure

### 3.1 Why Flat Documentation Fails High-Surface-Area Products

Single-layer developer tools (a standalone CLI agent, a single-host terminal multiplexer, or a cloud-only sandbox API) have a small conceptual footprint and can survive with a flat list of ten documentation pages.

Agent Harbor operates across roughly ten times that surface area: it wraps 11+ CLI and GUI agents, enforces per-OS kernel sandboxes and MITM secret shielding, provides a custom Copy-on-Write filesystem layer (**AgentHarborFS**), orchestrates multi-OS **Executors** and cloud VMs over QUIC, runs multi-stage **Spec-Driven Development** and 18-lens **Adversarial Multi-Agent Review** loops, manages a hardware-backed E2EE credential vault, and exposes six **Control Surfaces** (CLI, TUI, WebUI, Desktop App, Messaging Adapters, Voice).

When documentation for a system of this scope is presented as a flat list of features:

1. **Persona A** drowns in enterprise fleet and C-suite concepts before learning that `ah claude` works out of the box in five seconds.
2. **Persona B** sees only the local CLI wrapper and misses multi-host execution, `ah review`, and team credential governance.
3. **Persona C** sees kernel sandbox flags and assumes the product is only a developer terminal utility.
4. **Persona D** consumes 50,000 tokens of unstructured prose and picks the wrong subcommand.

### 3.2 The 3-Click / 3-Layer Progressive Disclosure Rule

Every entry surface (`README.md`, `agent-harbor.com`, and `docs.agent-harbor.com`) must organise information into three strict layers of progressive disclosure. A reader must reach any concrete command, configuration key, or architectural answer within **at most three clicks** from the entry page.

```
┌────────────────────────────────────────────────────────────────────────────┐
│ LAYER 1: 30-Second Value & Entry (Homepage / README Top / /llms.txt Header)│
│  • 1-sentence mechanism-backed value proposition                           │
│  • The 3 Ways to Start (1. Fleet UI/TUI, 2. Prepend `ah`, 3. Cloud Images) │
│  • High-level Architectural Big Picture & Persona Routing Tiles            │
└─────────────────────────────────────┬──────────────────────────────────────┘
                                      │ (Click 1: Choose Persona / Job)
                                      ▼
┌────────────────────────────────────────────────────────────────────────────┐
│ LAYER 2: Workflows & Capabilities (Task-Oriented How-To Guides & Tutorials)│
│  1. Direct Agent Launchers (`ah claude`, `ah codex`, Minimal-Impact Mode)  │
│  2. Sandboxing & Outbound Secret Shielding (`--sandbox-type`, `--shield-*`)│
│  3. Copy-on-Write Branches, Snapshots & Time Travel (`ah branch`, `.ahr`)  │
│  4. Fleet & Cloud Executors (`ah server`, `ah executor`, `ah vm`)          │
│  5. Multi-Agent Review & Spec Pipelines (`ah review`, `ah spec/implement`) │
│  6. Cross-Department C-Suite & Messaging Channels (`@coordinator`, Voice)  │
└─────────────────────────────────────┬──────────────────────────────────────┘
                                      │ (Click 2–3: Deep Link to Exact Schema)
                                      ▼
┌────────────────────────────────────────────────────────────────────────────┐
│ LAYER 3: Exhaustive Reference & Deep Links (Generated & Complete)          │
│  • Every `ah` CLI subcommand and flag (`cli-reference/commands/*`)         │
│  • Every `.agents/config.toml` & `.ah-workspace/config.toml` key           │
│  • Every REST API endpoint, SSE stream, and ACP extension                  │
│  • Every `AH_*` environment variable and exit code                         │
└────────────────────────────────────────────────────────────────────────────┘
```

#### Layer 1 Mandate: The 3 Ways to Start

Every top-level onboarding surface (`README.md`, `docs.agent-harbor.com` landing page, and `agent-harbor.com` get-started section) must present the **three canonical entry paths** side by side so Personas A, B, and C immediately recognise their path:

1. **Path 1 — Install, log in, and launch across your fleet (WebUI, Desktop App, or TUI)**:
   Install `ah`, run `ah login`, and steer sessions across your local workstation and remote machines from the browser dashboard (`ah webui`), the native desktop **Launcher**, mobile PWA, Slack/Teams, or the interactive terminal dashboard (`ah tui`).
2. **Path 2 — Change nothing in your workflow (Minimal-Impact Mode)**:
   Stay in your current terminal and checkout. Prepend `ah` to the coding agent you already use — `ah claude`, `ah codex`, `ah gemini`, `ah cursor`, `ah opencode`. You keep the agent's native TUI and in-place working directory while gaining OS sandboxing, **Outbound Secret Shielding**, **Anti-Halting** supervision, and **AHR Recording** automatically.
3. **Path 3 — Self-host on your own infrastructure via prepared cloud images**:
   Deploy a dedicated **Central Hub** (`ah server`) and auto-scaling **Executors** (`ah executor`) on AWS, GCP, Azure, Hetzner, or on-premises KVM/Proxmox using pre-built NixOS/cloud-init machine images (`ah vm` / `ah-vm-image-templates`).

#### Layer 2 Mandate: Six Core Capability Pillars

Layer 2 organises tutorials and how-to guides by the job the user wants to accomplish, never by internal Rust crate names:

1. **Direct Agent Launchers & Minimal-Impact Mode** (`ah <agent>`, argument passthrough after `--`, GUI-class launchers `ah cursor-gui` and `ah antigravity`).
2. **Sandboxing & Outbound Secret Shielding** (OS confinement profiles, network/container grants, reversible proxy tokenisation via `--secret-shield`, `--shield-from`, `--shield-secret`).
3. **Copy-on-Write Branches, Snapshots & Session Recording** (`ah branch`, `ah snapshot`, **AgentHarborFS**, `.ahr` replay, `ah session branch` time-travel forking).
4. **Fleet Orchestration, Remote Executors & Cloud VMs** (`ah server`, `ah executor enroll`, `ah vm`, **Soft Credential** and `SessionBundle` synchronisation, **Execution Profiles**).
5. **Adversarial Multi-Agent Review & Spec-Driven Pipelines** (`ah review`, `ah research`, `ah spec`, `ah plan`, `ah implement`, `--loop rigid|smart|agentic|program`, `ah lint`).
6. **Cross-Department C-Suite, Persistent Oracles & Channels** (**Manager Agent**, `@coordinator`, `@spec-index`, **Extensions** via `--with`, Slack/Discord/Teams/Email adapters, **Voice Channel**, and `publication.approve` marketing/finance operations).

#### Layer 3 Mandate: Zero Orphaned Capabilities

Every Layer 2 guide must end with a **Reference & Related Links** block linking directly to the Layer 3 reference pages for every command, flag, configuration section, and environment variable mentioned on the page. Conversely, every Layer 3 reference page must link back to the Layer 2 workflow guide that shows the feature in context.

### 3.3 Adapting Diátaxis: The Four Document Kinds and Templates

Per `user-documentation.md` §2 and §3, every documentation page declares exactly one `kind` in its YAML front-matter (`tutorial`, `how-to`, `reference`, or `explanation`) alongside its target `persona` and executable `verifies:` provenance mapping. Mixing kinds on a single page is forbidden.

| Kind              | Reader Question                  | Rules (`user-documentation.md` §2.1)                                                                                                                                                                    |
| :---------------- | :------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **`tutorial`**    | _"Teach me by doing"_            | Must succeed end-to-end from a clean state, backed by an executed CI scenario. Teaches **one** path — no "alternatively, you could…" branching.                                                         |
| **`how-to`**      | _"How do I accomplish X?"_       | Assumes baseline competence. States the goal in the title. May branch for OS/agent variants (using tabbed content). Does not teach foundational concepts.                                               |
| **`reference`**   | _"What exactly is Y?"_           | Complete, structured, and generated from the parser/schema source of truth wherever one exists. Zero narrative padding.                                                                                 |
| **`explanation`** | _"Why is it designed this way?"_ | Discusses architecture, trade-offs, and threat models. The only kind where "we" (the makers) may appear. Any concrete fact (flag, default, benchmark number) still requires a §3.1 verification source. |

#### Template 1: `tutorial` Page

````markdown
---
title: 'Your First Sandboxed & Recorded Session'
kind: tutorial
persona: individual-developer
verifies:
  scenario: tests/scenarios/docs/first_sandboxed_session.yaml
  commands:
    - ah claude
    - ah session list
    - ah session report
---

Run Claude Code inside an OS sandbox with automatic secret shielding and inspect the recorded session report in under three minutes.

## Prerequisites

- Agent Harbor installed (`ah --version`).
- An authenticated Claude Code installation or `ANTHROPIC_API_KEY` configured in your environment.
- A local Git repository.

## 1. Launch Claude Code in Minimal-Impact Mode

Navigate to your repository and run `ah claude` with a single-turn prompt and `.env` secret shielding enabled:

```bash
ah claude --non-interactive --shield-from .env "List the top-level modules and summarise the entry point."
```

Agent Harbor confines the process in the local OS sandbox, replaces any secret values from `.env` with reversible tokens before requests leave your machine, and records every tool call and shell command.

## 2. Inspect the Session List

List your recent sessions to retrieve the session ID:

```bash
ah session list --limit 1
```

```text
ID        AGENT   STATUS     AGE   SUMMARY
a8f3c912  claude  completed  12s   List the top-level modules and summarise the entry point.
```

## 3. Read the Structured Session Report

Generate the human-readable report for your session:

```bash
ah session report a8f3c912
```

## Next Steps

- Create a Copy-on-Write workspace branch: [Isolate Experimental Work with `ah branch`](../how-to/cow-branches.md)
- Explore the CLI reference: [`ah claude` Reference](../../cli-reference/commands/ah-claude.md)
````

#### Template 2: `how-to` Page

````markdown
---
title: 'Keep Local Secrets Out of LLM Traffic with Outbound Secret Shielding'
kind: how-to
persona: individual-developer
verifies:
  scenario: tests/scenarios/docs/outbound_secret_shielding.yaml
  commands:
    - ah claude
    - ah codex
    - ah review
  tests:
    - crates/llm-api-proxy/tests/secret_shielding_roundtrip.rs
---

Configure Outbound Secret Shielding so local API keys, `.env` files, and PEM certificates are reversibly tokenised by the local proxy before reaching external LLM providers.

## Prerequisites

- Agent Harbor (`ah`) installed.
- Monitoring enabled (the default; do not pass `--no-monitoring`, which bypasses the proxy).

## Shield Secrets for a Single Command

Pass `--shield-from` with a file path or glob and `--secret-shield strict` to fail closed if an outbound payload cannot be scanned:

```bash
ah claude --secret-shield strict --shield-from .env --shield-from "*.pem" \
  "Verify the database connection string format in .env and update config.rs"
```

When the agent reads `.env`, the local process sees the real file or tokenised placeholders, the outbound HTTPS request to the LLM provider carries only synthetic `<AH_SECRET_...>` tokens, and tool responses are rehydrated locally.

## Enable Secret Shielding Permanently in Repository Configuration

Add a `[secret-shielding]` section to `.agents/config.toml`:

```toml
[secret-shielding]
mode = "strict"
shield_from = [".env", ".env.*", "secrets/*.pem"]
shield_patterns = true
```

## Reference & Related Guides

- CLI Flags: [Global Outbound Secret Shielding Options](../../cli-reference/commands/ah.md#outbound-secret-shielding-flags)
- Configuration Schema: [`[secret-shielding]` in `Configuration.md`](../../configuration/guide.md#secret-shielding)
- Architecture: [How the Active Proxy Enforces Secret Shielding](../../explanation/active-proxy-architecture.md)
````

#### Template 3: `reference` Page

````markdown
---
title: 'ah branch'
kind: reference
persona: individual-developer
verifies:
  commands:
    - ah branch
    - ah branch create
    - ah branch list
    - ah branch exec
    - ah branch enter
    - ah branch delete
---

Manage Copy-on-Write filesystem branches for isolated agent workspaces.

> **Disambiguation:** `ah branch` manages **filesystem branches**. To fork a session's conversation timeline, use [`ah session branch`](./ah-session.md#ah-session-branch). To list child sessions spawned by a parent session, use [`ah session children`](./ah-session.md#ah-session-children).

<!-- BEGIN GENERATED CLI REFERENCE: ah branch -->

## Synopsis

```text
ah branch [SUBCOMMAND] [OPTIONS]
```

## Subcommands

| Subcommand | Description                                                           |
| :--------- | :-------------------------------------------------------------------- |
| `create`   | Create a new isolated workspace branch (`cow-overlay` or `worktree`). |
| `list`     | List active workspace branches in the current repository.             |
| `exec`     | Execute a command inside an existing workspace branch.                |
| `enter`    | Open an interactive shell inside an existing workspace branch.        |
| `delete`   | Delete a workspace branch and release its filesystem substrate.       |

<!-- END GENERATED CLI REFERENCE: ah branch -->

## Examples

```bash
# Create a Copy-on-Write branch and capture its ID as JSON
branch=$(ah branch create --name parser-spike --working-copy cow-overlay --json | jq -r .branch_id)

# Launch a non-interactive detached session inside the branch
session=$(ah session new --branch "$branch" --agent codex --non-interactive --detach --json | jq -r .session_id)

# Release the branch when finished
ah session stop "$session" && ah branch delete "$branch"
```

## See Also

- How-To: [Run Competing Agent Approaches in Parallel Branches](../../guides/parallel-branches.md)
- Reference: [`ah snapshot`](./ah-snapshot.md), [`ah session`](./ah-session.md)
````

#### Template 4: `explanation` Page

```markdown
---
title: 'Why Agent Harbor Separates the Session DAG from the Branch DAG'
kind: explanation
persona: fleet-operator
verifies:
  tests:
    - crates/ah-local-db/tests/session_dag_vs_branch_dag.rs
---

Understand why Agent Harbor tracks timeline forks (the Branch DAG) separately from spawned sub-sessions (the Session DAG), and which CLI commands inspect each graph.

## The Two Graphs

When an agent executes complex work, two independent relationships arise:

1. **Timeline Forking (The Branch DAG)**: A developer or agent rewinds a session to an earlier turn and forks a new conversation line to try an alternative prompt while preserving the KV-cache prefix.
2. **Sub-Session Spawning (The Session DAG)**: A coordinator, loop driver, or parent agent spawns child sessions (such as the 18 reviewers in `ah review` or a short-lived `--btw` fork) to execute delegated work.
   ...
```

---

## 4. Voice, Tone, Language & Anti-Slop Rules

### 4.1 Spelling: British English in Prose, Exact Identifiers in Code

Per `user-documentation.md` §4.5, all user-facing prose, headings, table cells, and UI descriptions use **British English**:

- **`-our` over `-or`**: `behaviour`, `colour`, `flavour`, `honour`, `labour`, `neighbour`.
- **`-ise` / `-isation` over `-ize` / `-ization`**: `organise`, `organisation` (when used as a generic lowercase noun; see below for the capitalised entity `Organization`), `authorise`, `synchronise`, `tokenise`, `minimise`, `prioritise`, `customise`, `initialise`, `materialise`, `summarise`.
- **`-re` over `-er`**: `centre`, `fibre`, `metre` (unit of length; use `meter` only when referring to a usage meter).
- **Doubled `-ll-`**: `cancelled` (except when quoting the enum literal `cancelled`, which happens to match), `labelled`, `modelled`, `modelling`, `signalling`, `travelling`.
- **Noun vs Verb pairs**: `licence` (noun) / `license` (verb); `practice` (noun, including the canonical term **Enabled Practice**) / `practise` (verb).
- **`-ogue` over `-og`**: `catalogue` (in prose; use `Catalog` when citing a proper spec title such as `Sandbox Profile Catalog`), `dialogue`, `analogue`.

**Mandatory Exemptions (Never British-ise These)**:

1. **Proper Brand and Subsystem Nouns**: Always write **Agent Harbor** (never _Agent Harbour_), **AgentHarborFS**, **GitHub**, **CodeTracer**, **Organization** (when naming the canonical customer entity `Organization` / `org_id` from `Glossary.md`).
2. **Code, CLI Flags, Config Keys, and Wire Protocols**: Always quote exact literals verbatim (`--color`, `--authorize`, `organization_id`, `canceled` if in an external API payload, `materialize_mode`).

### 4.2 Voice, Tense, and Sentence Mechanics

1. **Address the reader as "you"**: Never use "we" to describe an action the reader takes (_Wrong_: "Next, we create a branch." _Right_: "Create a branch."). "We" refers exclusively to the makers of Agent Harbor and is permitted only in `explanation` pages or explicit vendor-posture commitments ("If a free alternative covers your use case, we tell you up front").
2. **Imperative mood for instructions**: Start procedural steps with an action verb ("Run", "Pass", "Configure", "Verify"), never "You can run…" or "Let's configure…".
3. **Present tense for product behaviour**: State what the software does today ("`ah claude` confines the process in a local sandbox"), never future tense ("`ah claude` will confine…") and never tentative modal verbs ("`ah claude` should confine…"). If a feature is planned and not yet shipped, label it `[Planned]` explicitly or omit it from user docs.
4. **Active voice naming the actor**: State which component performs the action ("The local daemon streams `.ahr` events over QUIC to the Central Hub", not "Events are streamed to the server").
5. **Zero preamble**: Every page opens with a single sentence stating what the reader will accomplish or what the page specifies. Do not open with rhetorical questions or industry throat-clearing.
6. **Sentence length and list discipline**: Target ≤ 30 words per sentence. Use numbered lists (`1.`, `2.`) when sequence matters and bulleted lists (`-`) when order does not. Every fenced code block must declare a language tag (`bash`, `powershell`, `toml`, `json`, `text`).

### 4.3 Complete Banned Vocabulary & AI-Slop Blocklist

The following words and phrases are **strictly banned** across all user-facing prose, READMEs, landing pages, CLI help strings, and `/llms.txt` files. A single occurrence in prose fails the style gate (§8.1).

| Category                                  | Banned Words & Constructions                                                                                                                                                                                                                                                                                       | Required Replacement / Fix                                                                                                                                               |
| :---------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Marketing Adjectives & Adverbs**        | `seamless`, `seamlessly`, `effortless`, `effortlessly`, `powerful`, `robust`, `cutting-edge`, `next-gen`, `game-changing`, `revolutionary`, `blazingly fast`, `blazing`, `supercharge`, `battle-tested`, `best-in-class`, `world-class`, `holistic`, `synergy`, `frictionless`, `magic`, `magical`, `unparalleled` | State the concrete mechanism or measured figure (e.g., instead of "blazingly fast branching", write "creates a Copy-on-Write branch in 649 ms using 38 KiB of disk").    |
| **AI-Slop Verbs & Metaphors**             | `delve`, `tapestry`, `leverage` (as a verb), `utilize`, `utilise`, `empower`, `foster`, `elevate`, `spearhead`, `orchestrate` (when used as vague filler; permitted only for concrete task/session scheduling), `streamline`                                                                                       | Use plain verbs: **use** (instead of _leverage_ or _utilise_), **inspect** (instead of _delve_), **allow** or **let** (instead of _empower_).                            |
| **Cliché Openers & Throat-Clearing**      | `unlock the power of`, `harness the power of`, `in today's fast-paced world`, `in the rapidly evolving landscape of`, `it's worth noting that`, `it is worth mentioning`, `note that`, `it should be noted`, `whether you're a … or a …`, `look no further`, `at the end of the day`                               | Delete the opener entirely and state the fact directly.                                                                                                                  |
| **Condescending Minimisers**              | `simply`, `just`, `easy`, `easily`, `obvious`, `obviously`, `of course`, `trivial`, `straightforward`, `merely`                                                                                                                                                                                                    | Delete. Minimisers blame a reader who hits an environment edge case (`user-documentation.md` §4.2).                                                                      |
| **Hedges & Incomplete Reference Markers** | `should` (for Agent Harbor's own behaviour), `typical`, `typically` (in pricing/perf claims), `etc.`, `and so on`, `among others`, `please`, exclamation marks (`!`)                                                                                                                                               | State exact deterministic behaviour; make reference lists exhaustive or state the selection rule; remove `please` and `!`.                                               |
| **Unbounded Absolutes**                   | `correct by construction`, `zero missed`, `100% secure`, `never fails`, `impossible to leak`, `every language`                                                                                                                                                                                                     | Hostile buyers reject absolutes immediately (`Blind-Persona-Testing.md` Copy Doctrine). State the exact mechanism and publish the boundary ("What this does not cover"). |

### 4.4 The Claim–Mechanism–Evidence Triad

Every capability claim in documentation, READMEs, or marketing copy must contain three elements in the same paragraph or table row:

1. **Outcome**: The concrete problem solved or capability gained by the user.
2. **Mechanism**: The technical subsystem, OS primitive, or protocol that enforces the outcome.
3. **Evidence / Verification Command**: A runnable `ah` command, configuration snippet, downloadable `.ahr` artefact, or reproducible benchmark measurement.

#### Triad Rewrite Examples

| Surface / Persona                              | ❌ Defective Draft (AI-Slop & Unverified Claims)                                                                                                                    | ✅ Normative Rewrite (Claim–Mechanism–Evidence Triad)                                                                                                                                                                                                                                                                                                                                                       |
| :--------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Persona A (Secret Protection)**              | _Agent Harbor seamlessly empowers you to supercharge your Claude Code workflow with robust, world-class security so you never have to worry about leaked API keys!_ | **Keep local secrets out of LLM provider requests.** When you pass `--shield-from .env`, Agent Harbor's local Active Proxy intercepts outbound HTTPS payloads and replaces secret values with reversible `<AH_SECRET_*>` tokens before they leave your machine, rehydrating them on tool execution. Verify with `ah claude --secret-shield strict --shield-from .env "Check the keys in .env"`.             |
| **Persona B (Workspace Isolation)**            | _Leverage our cutting-edge, blazingly fast branching system to effortlessly spin up multiple agents in parallel without any disk overhead._                         | **Run parallel agent experiments without duplicating checkouts.** `ah branch create --working-copy cow-overlay` provisions an isolated Copy-on-Write filesystem branch (APFS clonefile on macOS, Btrfs/ZFS/AgentHarborFS overlay on Linux). Across a 288 MiB repository, 120 snapshots consume 4.6 MiB total (~38 KiB per snapshot), and branch creation plus teardown completes in 649 ms.                 |
| **Persona C (Marketing & Outward Governance)** | _Whether you're a solo founder or an enterprise CEO, harness the power of autonomous marketing agents that handle all your social media effortlessly._              | **Automate channel monitoring and drafting under mandatory human approval.** Scheduled tasks run the `marketing-operations` loop to monitor HN, Reddit, Discord, and X via AMPA adapters or desktop automation, drafting replies grounded in `Marketing/Ops/Claims.md`. Every outward post is held at the `publication.approve` gate until an authorised operator approves it from WebUI, Slack, or mobile. |

---

## 5. Canonical Terminology & Capitalization Glossary

Use exactly one canonical term per concept (`user-documentation.md` §4.3, `specs/Glossary.md`). Where UI labels appear in prose, match the rendered UI capitalisation verbatim.

| Canonical Term                                                   | CLI / Code Identifier                                                                                                                                                                       | Definition & Mandatory Usage Rule                                                                                                                                                                                                                                                                                                                                                                               | Deprecated / Forbidden Synonyms                                                                                                                             |
| :--------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | :-------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Agent Harbor**                                                 | `ah`                                                                                                                                                                                        | Always two words, both capitalised in prose (`specs/Brand-Style-Guide.md`). The CLI binary is `ah`. Lowercase `agent harbor` is permitted only inside the ASCII diamond logo.                                                                                                                                                                                                                                   | `AgentHarbor` (except in `AgentHarborFS` and `agentharbor://`), `Agent Harbour`, `AH CLI` (use `ah` or `Agent Harbor CLI`).                                 |
| **Developer**                                                    | —                                                                                                                                                                                           | The human or upstream agent who drives Agent Harbor — authors intent, runs `ah`, and approves gates. Use **the developer** whenever distinguishing the Agent Harbor operator from users of the software being built.                                                                                                                                                                                            | `End-User` (when referring to the Agent Harbor user), bare `the user` in ambiguous contexts.                                                                |
| **End User**                                                     | —                                                                                                                                                                                           | A consumer of the _software the developer is building_ with Agent Harbor — never the Agent Harbor user.                                                                                                                                                                                                                                                                                                         | —                                                                                                                                                           |
| **Direct Agent Launcher**                                        | `ah <agent>` (`ah claude`, `ah codex`, `ah gemini`, `ah copilot`, `ah cursor`, `ah goose`, `ah grok`, `ah amp`, `ah opencode`, `ah qwen`, `ah agy`; GUI: `ah cursor-gui`, `ah antigravity`) | Top-level subcommands that launch a specific third-party coding agent in **Minimal-Impact Mode**.                                                                                                                                                                                                                                                                                                               | `Agent wrapper`, `shim command`, `ah start-claude`.                                                                                                         |
| **Minimal-Impact Mode**                                          | `--working-copy in-place --agent-ui-style native --sandbox-type local`                                                                                                                      | The default execution posture of Direct Agent Launchers: runs in the current checkout, preserves the agent's native TUI, enables the local OS sandbox (unless a native permission-bypass flag like `--dangerously-skip-permissions` or `--yolo` is passed), enables Anti-Halting supervision, and records an `.ahr` session.                                                                                    | `Passthrough mode`, `lite wrapper mode`, `transparent wrapper`.                                                                                             |
| **Manager Agent**                                                | `ah manager`, `agents/Manager-Agent.md`                                                                                                                                                     | The meta-agent that orchestrates long-horizon tasks, reconstructs context from the **Semantic Index** and **Agent Memory**, and runs periodic **Heartbeats**.                                                                                                                                                                                                                                                   | `Start-Up Agent` (legacy predecessor; mention only when documenting historical `startup_agent` role compatibility), `Master Agent`, `Orchestrator Agent`.   |
| **Coordinator**                                                  | `@coordinator`                                                                                                                                                                              | The accumulating **Persistent Agent** that consumes the workspace event feed and answers cross-session status queries ("what is happening in this workspace?").                                                                                                                                                                                                                                                 | Do **not** confuse with **Auditor** (which held the name "Coordinator" prior to 2026-09-30).                                                                |
| **Auditor**                                                      | `--role auditor`, `auditor`                                                                                                                                                                 | The analytical agent that runs after an **Implementation Agent** pass to compare git diffs and test logs against `.milestones.org` deliverables, detecting goal abandonment and selecting reviewers without modifying code.                                                                                                                                                                                     | `Coordinator` (when referring to the post-implementation audit step).                                                                                       |
| **Supervisor**                                                   | `--role supervisor`, `supervisor`                                                                                                                                                           | The stateless loop role that evaluates implementation output and **Reviewer** findings, merges fixes, verifies workspace integrity, and advances the milestone loop.                                                                                                                                                                                                                                            | `Merge agent`, `Judge agent`.                                                                                                                               |
| **Spec Index Agent**                                             | `@spec-index`                                                                                                                                                                               | The materialised **Persistent Agent** queried via `ah spec ask` to identify which specifications govern a task.                                                                                                                                                                                                                                                                                                 | `Spec Bot`, `Doc Indexer`.                                                                                                                                  |
| **Semantic Index**                                               | `ah search`                                                                                                                                                                                 | The hybrid BM25 + vector search index (SQLite + `sqlite-vec` + FTS5) over existing repository specs, docs, and memory files. Distinct from **Agent Memory**.                                                                                                                                                                                                                                                    | `Vector DB`, `RAG store`, `Agent Memory` (do not conflate).                                                                                                 |
| **Agent Memory**                                                 | `.ah/memory/*.md`                                                                                                                                                                           | Plain Markdown files (`preferences.md`, `decisions.md`, `procedures.md`, `project-context.md`, `episodes/*.md`) written by agents to persist experiential knowledge.                                                                                                                                                                                                                                            | `Semantic Index` (do not conflate).                                                                                                                         |
| **Central Hub** / **Server**                                     | `ah server`                                                                                                                                                                                 | The long-lived backend process providing the REST/SSE API, WebUI, multi-workspace coordination, and fleet task dispatch (SQLite in single-tenant mode; PostgreSQL with RLS in multi-tenant mode).                                                                                                                                                                                                               | `Access point`, `ah agent access-point` (deprecated CLI command), `Master node`.                                                                            |
| **Background Process**                                           | `ah-background`                                                                                                                                                                             | The lightweight always-running per-user process that owns the system tray icon, global **Launcher** and hold-to-talk hotkeys, and voice wake-word listening.                                                                                                                                                                                                                                                    | `Tier 1`, `ah-tier1`, `Tray daemon` (reserve "Tier 1" strictly for internal `Auto-Daemonization.md` architecture docs).                                     |
| **Launcher**                                                     | `launcher.slint`                                                                                                                                                                            | The desktop composer window summoned by the **Background Process** hotkey or tray icon to start a task or chat.                                                                                                                                                                                                                                                                                                 | `Quick-launch popup`, `Spotlight bar`.                                                                                                                      |
| **Daemon**                                                       | `ah daemon serve`                                                                                                                                                                           | The on-demand per-user local server process that runs local tasks, sessions, and the local REST/SSE API, idling out when unused.                                                                                                                                                                                                                                                                                | `Tier 2` (outside `Auto-Daemonization.md`).                                                                                                                 |
| **Executor**                                                     | `ah executor enroll`                                                                                                                                                                        | A local or remote compute host (Linux, macOS, Windows, or cloud VM) enrolled with a **Server** to execute sandboxed agent sessions.                                                                                                                                                                                                                                                                             | `Enrolled agent`, `ah agent enroll` (deprecated CLI command), `Worker node`, `Runner`.                                                                      |
| **Control Surface**                                              | —                                                                                                                                                                                           | Any user interface through which a developer or executive observes and steers Agent Harbor: CLI, TUI (`ah tui`), WebUI (`ah webui`), Desktop App (**Launcher**), Mobile PWA, Messaging Adapters (Slack, Discord, Teams, Email), and **Voice Channel**.                                                                                                                                                          | `Frontend`, `Client portal`.                                                                                                                                |
| **Copy-on-Write Branch**                                         | `ah branch` (`create`, `list`, `exec`, `enter`, `delete`)                                                                                                                                   | An isolated filesystem workspace branch backed by APFS clones, Btrfs/ZFS snapshots, **AgentHarborFS** overlays (`cow-overlay`), or git worktrees (`worktree`).                                                                                                                                                                                                                                                  | Do **not** call this a `Session Branch` (`ah session branch`).                                                                                              |
| **Session Branch** & **Branch DAG**                              | `ah session branch`, `ah session branches`                                                                                                                                                  | A timeline fork of a session's conversation state (`ah session branch`), and the graph of timeline forks taken from a session (`ah session branches`).                                                                                                                                                                                                                                                          | Do **not** use `ah session branches` to mean spawned child sessions (that is the **Session DAG**, inspected via `ah session children` / `ah session tree`). |
| **Session DAG**                                                  | `ah session children`, `ah session tree`                                                                                                                                                    | The parent-child graph of sub-sessions spawned by a session (e.g. reviewer sessions or delegated sub-tasks).                                                                                                                                                                                                                                                                                                    | `Branch DAG`, `ah session branches`.                                                                                                                        |
| **AgentHarborFS**                                                | `agentharborfs`                                                                                                                                                                             | Agent Harbor's FUSE/virtual filesystem abstraction layer providing observable file access and Copy-on-Write overlays.                                                                                                                                                                                                                                                                                           | `AgentFS` (former name; mention only in legacy migration notes).                                                                                            |
| **AHR Recording**                                                | `.ahr` (`events.ahr`, `recording.ahr`)                                                                                                                                                      | The structured session archive capturing terminal PTY streams, **Tool Invocations**, **Shell Executions**, **Command Trace Events**, and proxy metadata for deterministic replay and audit.                                                                                                                                                                                                                     | `Cast file`, `asciinema log`, `session tape`.                                                                                                               |
| **Anti-Halting Monitor**                                         | `--no-monitoring` (to disable)                                                                                                                                                              | The supervision subsystem that detects and mitigates hung processes, interactive stdin prompts, infinite tool loops, and network stalls during execution.                                                                                                                                                                                                                                                       | `Watchdog timer`, `Keepalive daemon`.                                                                                                                       |
| **Outbound Secret Shielding**                                    | `--secret-shield <off\|on\|strict>`, `--shield-from`, `--shield-secret`, `--shield-patterns`                                                                                                | Reversible tokenisation of local secrets in the local **Active Proxy** so plaintext credentials never reach external LLM APIs.                                                                                                                                                                                                                                                                                  | `Secret redaction` (redaction is one-way; shielding is reversible on local rehydration), `DLP filter`.                                                      |
| **Adversarial Multi-Agent Review**                               | `ah review`                                                                                                                                                                                 | Automated code review workflow that fans out specialised **Reviewers** in isolated branches, reproduces defects with tests, and drives fixes through an **Auditor** and **Supervisor**.                                                                                                                                                                                                                         | `AI PR bot`, `Auto-linter`.                                                                                                                                 |
| **Loop Mode**                                                    | `--loop <rigid\|smart\|agentic\|program>`                                                                                                                                                   | Selects how much of an outer workflow's control flow is fixed code versus agent judgment on `ah implement` and `ah review`.                                                                                                                                                                                                                                                                                     | `--workflow`, `--driver` (both explicitly rejected in `specs/Glossary.md`).                                                                                 |
| **Extension**                                                    | `ah extensions`, `--with`, `--without`, `--role-with`, `--role-without`                                                                                                                     | A named bundle of skills, MCP servers, plugins, credentials, persistent agents, and UI surfaces. When an Extension declares `categories = ["practice"]`, it is an **Enabled Practice**.                                                                                                                                                                                                                         | `Add-on`, `Mod`, `Skill pack`.                                                                                                                              |
| **Sandbox Kind** vs **Sandbox Profile** vs **Execution Profile** | `--sandbox-type <disabled\|local\|devcontainer\|vm>`, `[sandbox-profiles.<name>]`, `[execution-profiles.<name>]`                                                                            | **Sandbox Kind** is the backend mechanism (`local`, `devcontainer`, `vm`, `disabled`). **Sandbox Profile** is a named preset combining a kind with isolation grants. **Execution Profile** is the complete immutable run contract (workspace, sandbox profile, agent/model, credentials, budget, executor requirements).                                                                                        | Do not use these three terms interchangeably.                                                                                                               |
| **Organization** vs **Tenant** vs **Team**                       | `org_id` / `orgs`, `TenantContext`, `team_id` / `teams`                                                                                                                                     | **Organization** (`org`) is the customer entity owning billing, members, and teams. **Tenant** is used _strictly_ for the multi-tenant data-isolation mechanism (`TenantContext`, PostgreSQL RLS), never as a noun for the customer account. **Team** is an intra-organisation group owning workspaces, dashboards, and sessions.                                                                               | Calling a customer account a `Tenant`; calling a `Team` an `Organization`.                                                                                  |
| **Envelope Encryption** (`RUK`, `UMK`, `DEK`, `Team Key`)        | `ah credentials`                                                                                                                                                                            | Zero-knowledge vault hierarchy: device-local **Root Unlock Key (`RUK`)** unwraps the **User Master Key (`UMK`)**; each secret is sealed under a unique **Data Encryption Key (`DEK`)** using key-committing `XChaCha20-Poly1305`, wrapped under the `UMK` (personal) or **Team Key** (shared). Distinguish **Soft Credentials** (tokens/migratable `SessionBundle`s) from **Hard Credentials** (TOTP/passkeys). | `Server-side encryption`, `Plain API key store`.                                                                                                            |
| **Milestone File**                                               | `.milestones.org`                                                                                                                                                                           | Org-mode implementation plan containing milestones, deliverables, and executable verification criteria, validated by `ah lint`.                                                                                                                                                                                                                                                                                 | `Status file`, `.status.org` (legacy extension).                                                                                                            |

---

## 6. Surface-Specific Authoring Standards

### 6.1 GitHub `README.md` (`agent-harbor` & `agent-harbor-public`)

The repository root `README.md` is the highest-traffic human and agent entry point. It must strictly obey `user-documentation.md` §1.3 and §5.4:

1. **Strictly User-Oriented (Zero Contributor Leakage)**:
   - **Forbidden in Root `README.md`**: Building from source with `cargo build`, running `cargo nextest` or `vitest`, entering `nix develop`, configuring local Btrfs/ZFS loopback filesystems for integration tests, or listing internal Rust crate directories (`crates/ah-*`). Route contributors to `CONTRIBUTING.md` in a single 2-line footer section.
2. **Required Root `README.md` Anatomy (in exact order)**:
   - **Title & 1-Sentence Mechanism-Backed Summary**: State what Agent Harbor is and what it does for Individual Developers, Engineering Squads, and Agentic Organisations.
   - **The 3 Ways to Get Started (Above the Fold)**:
     1. _Install & log in_ → launch and steer across your fleet via WebUI, Desktop App, or TUI.
     2. _Change nothing_ → prepend `ah` to existing commands (`ah claude`, `ah codex`, `ah gemini`).
     3. _Self-host via prepared cloud images_ → deploy hubs and executors on your own cloud/bare-metal infrastructure.
   - **Complete Multi-Method Installation Section** (`user-documentation.md` §5.4 & `product-install-domains.md` §5):
     - One-liner bootstrapper scripts (POSIX shell and PowerShell):
       ```bash
       # Linux, macOS, BSD, WSL (POSIX sh)
       curl -fsSL https://install.agent-harbor.com | sh
       # Portfolio standard endpoint (equivalent):
       curl -fsSL https://get.agent-harbor.com/sh | sh
       ```
       ```powershell
       # Windows (PowerShell)
       irm https://install.agent-harbor.com/windows | iex
       # Portfolio standard endpoint (equivalent):
       irm https://get.agent-harbor.com/pwsh | iex
       ```
     - Native package managers for declarative environments and Dockerfiles:
       - **Debian / Ubuntu (`apt`)**: `deb.metacraft-labs.com`
       - **Fedora / RHEL (`dnf` / `rpm`)**: `rpm.metacraft-labs.com`
       - **macOS / Linux (`Homebrew`)**: `brew install metacraft-labs/metacraft/agent-harbor`
       - **Windows (`Scoop`)**: `scoop bucket add metacraft https://github.com/metacraft-labs/metacraft-desktop-packages && scoop install agent-harbor`
       - **Nix / NixOS**: `nix profile install github:metacraft-labs/nixpkgs#agent-harbor`
       - **GitHub Releases**: Pre-built archives with SHA-256 checksum verification instructions.
   - **Architectural Overview Diagram**: Clear ASCII or Mermaid diagram showing how Control Surfaces (CLI, TUI, WebUI, Desktop, Slack/Teams, Voice) connect through the Central Hub / Local Daemon to Sandboxed Executors, Copy-on-Write Branches, and the Active Proxy.
   - **Capability Tour by Persona (Claim–Mechanism–Evidence)**:
     - _For Individual Developers_: Direct Agent Launchers (`ah claude`, `ah codex`), OS Sandboxing & Outbound Secret Shielding, Anti-Halting, Copy-on-Write Branches (`ah branch`), and `.ahr` Recording.
     - _For Engineering Leads & Teams_: Multi-Host Executors (`ah executor`, `ah vm`), Adversarial Multi-Agent Review (`ah review`), Spec-to-PR Workflows (`ah spec`, `ah plan`, `ah implement`), and Zero-Knowledge Team Credential Vault (`ah credentials`).
     - _For Founders & Cross-Department Operators_: Manager Agent, `@coordinator`, Departmental Extensions (`--with`), Messaging & Voice Channels, and `publication.approve` governance.
   - **Quick Reference for AI Agents (Zero-Shot Tool Callers)**: A compact 20-line block giving unprimed agents the non-interactive core loop (`ah branch create` → `ah session new --non-interactive --detach` → `ah agent monitor` → `ah session prompt` → `ah session report`) and pointing to `/llms.txt` and `ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`.
   - **Verifiable Dogfooding & Trust Footer**: Built with Agent Harbor (citing real milestone/session telemetry), open formats (`.ahr`, `.milestones.org`, Markdown memory), self-hosting escape hatch, and link to `docs.agent-harbor.com`.

### 6.2 Marketing Website (`agent-harbor.com` & `get.agent-harbor.com`)

Marketing pages are governed by `Commercialization-And-Marketing-Playbook.md` ("The website is the pagers made navigable — never new claims") and `Blind-Persona-Testing.md`:

1. **Above-the-Fold Discipline**:
   - **Headline**: State the differentiated wedge in falsifiable terms — never a generic "AI Agent Platform" slogan.
   - **Single Install Widget** (`product-install-domains.md` §5): Landing pages promote _only_ the clean one-liner install scripts (`curl -fsSL https://install.agent-harbor.com | sh` / `https://get.agent-harbor.com/sh` and `irm https://install.agent-harbor.com/windows | iex` / `https://get.agent-harbor.com/pwsh`) alongside the primary CTA (`get.agent-harbor.com`). Leave the multi-package-manager matrix to `docs.agent-harbor.com` and `README.md`.
2. **Concrete Architectural Contrast (No Strawmen)**:
   - Contrast Agent Harbor against the four single-layer categories using verifiable capabilities, never strawman insults (`Blind-Persona-Testing.md` Rule 11):
     - _vs. Bare CLI Agents (`claude`, `codex` alone)_: Adds OS sandboxing, Outbound Secret Shielding, CoW branching, anti-halting, `.ahr` replay, and remote attach with a 3-character prefix (`ah`).
     - _vs. Single-Host Terminal Multiplexers / Worktree Scripts_: Adds 38 KiB Copy-on-Write snapshots instead of full checkouts, multi-OS remote executors, and structured session reports instead of raw scrollback.
     - _vs. Cloud-Only Sandbox Silos_: Runs locally on your own hardware or on self-hosted VMs across Linux, macOS, and Windows, syncing credentials via zero-knowledge envelope encryption (`RUK` never leaves your device).
     - _vs. Single-Agent PR Bots_: Runs 18-lens **Adversarial Multi-Agent Review** (`ah review`) where reviewers reproduce bugs in real tests and a **Supervisor** verifies fixes before merge.
3. **One Real Artefact Per Page (`Blind-Persona-Testing.md` Rule 9)**:
   - Every marketing page must embed at least one inspectable proof artefact: an interactive `.ahr` terminal-cast player with selectable text (`user-documentation.md` F4), a real `ah review` audit report, or a downloadable benchmark trace.
4. **Pricing & Trust Footer Requirements (`Blind-Persona-Testing.md` Rules 10, 20 & Copy Doctrine)**:
   - If a page mentions metered or usage-based pricing, it **must** state a hard spend ceiling, a worst-case worked cost example, and the exact base unit.
   - Include a standard vendor trust footer stating what runs locally/self-hosted, how data and `.ahr` archives are exported in open formats, and when a free/simpler alternative is sufficient.

### 6.3 Documentation Site (`docs.agent-harbor.com`)

1. **Framework & Build Alignment**:
   - Per `user-documentation.md` §5.1–§5.3, Metacraft documentation sites converge on `isonim-docs` with organisation branding from `agent-harbor/isonim-docs-theme` hosted at `https://docs.agent-harbor.com/`. While `apps/docs.agent-harbor.com` builds via the in-repo static pipeline (`yarn --cwd apps/docs.agent-harbor.com build`), every authored page must already satisfy the content, front-matter, and verification rules of `user-documentation.md` §§2–4 so pages migrate cleanly without prose rewrites.
2. **Mandatory Page Anatomy**:
   - **Front-Matter**: `title`, `kind` (`tutorial` | `how-to` | `reference` | `explanation`), `persona`, and `verifies`.
   - **Opening Sentence**: One sentence stating what the reader will be able to do (for `tutorial`/`how-to`), what the command/API is (`reference`), or what architectural question is answered (`explanation`).
   - **Prerequisites Block** (on `tutorial` and `how-to` pages): Exact binaries, config state, or permissions required before step 1.
   - **Realistic Copy-Pasteable Commands**: Never use `foo`, `bar`, `baz`, or `my-task` in examples. Use realistic software engineering prompts and branch names (`--name auth-token-refresh`, `"Write a failing regression test for expired JWTs in crates/auth"`).
   - **Captured Output**: Show the actual stdout/JSON produced by the command so the reader can verify success.
   - **Layer 3 Deep-Link Footer**: Every guide links to the exact CLI Reference, Configuration Reference, and REST API pages for all featured commands.

### 6.4 CLI Help (`ah --help` & Subcommand Help)

CLI `--help` output is consumed equally by humans in a terminal and by AI agents probing capabilities via tool calls.

1. **First-Screen Scannability (≤ 40 Lines for Top-Level `ah --help`)**:
   - Group top-level commands by user job, not alphabetically:
     1. **Direct Agent Launchers**: `ah claude`, `ah codex`, `ah gemini`, `ah cursor`, `ah opencode`, `ah amp`, `ah copilot`, `ah goose`, `ah grok`, `ah qwen`, `ah agy`
     2. **Sessions & Workspaces**: `ah session`, `ah branch`, `ah snapshot`, `ah workspace`, `ah tui`, `ah webui`
     3. **Autonomous Workflows & Review**: `ah review`, `ah research`, `ah spec`, `ah plan`, `ah implement`, `ah design`, `ah ask`
     4. **Fleet, VMs & Credentials**: `ah server`, `ah executor`, `ah vm`, `ah login`, `ah credentials`, `ah execution-profile`
     5. **Configuration & Diagnostics**: `ah config`, `ah extensions`, `ah search`, `ah lint`, `ah health`
2. **Canonical `EXAMPLES` Block on Every Command**:
   - Every `ah <subcommand> --help` output must conclude with an `EXAMPLES` section containing 3–6 copy-pasteable commands covering both interactive human usage and non-interactive/detached agent usage (`--non-interactive --detach --json`).
3. **Actionable Refusal & Validation Messages**:
   - When the CLI rejects an invalid flag combination or unknown enum value (such as an unknown `--role <NAME>` or invalid `--branch <ID>`), the error message must state **why** it was refused and **list the valid options known on this host** so a human or LLM agent self-corrects on the next command without guessing.
4. **Zero Internal Docstring Leakage**:
   - Rust doc comments (`///`) on `clap` structs become user-facing `--help` text. Never put internal implementation notes, `TODO` markers, Rust struct names (`SessionStatus::Finished`), or spec file paths (`See specs/CLI/session.md`) inside `///` attributes on CLI argument definitions; use regular `//` comments for developer notes.

---

## 7. Authoring Content for AI Agents (`llms.txt`, `llms-full.txt`, and Zero-Shot Discovery)

In 2026, an unprimed AI agent frequently encounters Agent Harbor before or alongside its human operator — either because the operator says _"Use `ah` to run a multi-agent review on this branch"_ or because the agent runs inside an environment where `ah` is installed.

### 7.1 The Four Agent Discovery Channels

Agents discover how to drive Agent Harbor through four ordered surfaces. All four must stay synchronised:

1. **`https://docs.agent-harbor.com/llms.txt` and `https://agent-harbor.com/llms.txt`** (plus `/llms-full.txt`):
   - Follows the [llmstxt.org](https://llmstxt.org/) specification:
     - An H1 project title (`# Agent Harbor`).
     - A blockquote summary (`> ...`) stating the exact purpose and core execution model.
     - A compact **Zero-Shot Agent Rules & Core Loop** block (~30 lines) giving an agent enough information to execute safely without fetching a second URL.
     - H2 sections (`## Quick Start & Core Workflows`, `## CLI Reference`, `## Fleet & Sandboxing`, `## Optional`) containing Markdown list items formatted strictly as:
       `- [Page Title](https://docs.agent-harbor.com/path.md): 1-sentence mechanism-first summary of what the page covers.`
   - `/llms-full.txt` concatenates the clean Markdown source of all Layer 1, Layer 2, and Layer 3 documentation pages in topological order, stripped of JSX layout chrome, so high-context agents or RAG indexers can ingest the entire manual in a single HTTP `GET`.
2. **Repository Root `README.md`**:
   - Read by agents operating inside a local clone or inspecting the GitHub repository. Must contain the **Quick Reference for AI Agents** section (§6.1).
3. **CLI Self-Documentation (`ah --help`, `ah <subcommand> --help`, `--json`)**:
   - Probed at runtime via shell tool calls. Every state-creating command (`ah branch create`, `ah session new`, `ah <agent> --detach`, `ah task create`) must support `--json` and document its JSON output keys (`branch_id`, `session_id`, `follow_up`).
4. **In-Session & Skill Materialisation (`IN_AGENT_SHELL=1`, `ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`)**:
   - When an agent is launched by Agent Harbor or loads the `agentic-development-with-agent-harbor` skill, it receives the topic map under `ah-lib/skills/agentic-development/`.

### 7.2 Normative `/llms.txt` Template

Both `docs.agent-harbor.com/llms.txt` and `agent-harbor.com/llms.txt` must conform to this structure:

```markdown
# Agent Harbor

> Agent Harbor (`ah`) is the multi-agent orchestration, sandboxing, copy-on-write branching, session recording, and fleet execution platform for AI coding and cross-department agents. It wraps third-party agents (`claude`, `codex`, `gemini`, `cursor`, `opencode`, `amp`, `goose`, `grok`, `copilot`, `qwen`, `agy`) in Minimal-Impact Mode and orchestrates multi-stage research, specification, planning, implementation, and 18-lens adversarial code review across local machines and remote executors.

## Zero-Shot Rules for AI Agents Driving `ah`

1. **Never block your foreground shell**: Always pass `--non-interactive --detach --json` when launching a session (`ah session new` or `ah <agent>`). Attaching an interactive TUI hangs your tool call.
2. **Isolate experimental work in Copy-on-Write branches**: Run `branch=$(ah branch create --name <slug> --working-copy cow-overlay --json | jq -r .branch_id)` (~38 KiB per snapshot) rather than modifying the live checkout or creating full git worktrees.
3. **Do not poll in sleep loops**: Start `ah agent monitor --session "$session"` once in your background-task facility to receive completion and confirmed-issue events.
4. **Converse turn-by-turn and read reports**: Drive sessions via `ah session prompt "$session" "..."` and read results via `ah session report "$session"`.
5. **Disambiguate the three `branch` commands**:
   - `ah branch` manages **filesystem Copy-on-Write branches**.
   - `ah session branch` forks a **session's conversation timeline** (listed by `ah session branches`, the Branch DAG).
   - `ah session children` / `ah session tree` lists **spawned child sessions** (the Session DAG).
6. **Clean up substrate on exit**: Run `ah session stop "$session" && ah branch delete "$branch"` when finished.

## Quick Start & Core Workflows

- [Quick Start & Installation](https://docs.agent-harbor.com/quick-start/installation.md): Install `ah` via `install.agent-harbor.com` (`get.agent-harbor.com`), Homebrew, apt, dnf, Scoop, or Nixpkgs and run your first sandboxed session.
- [Direct Agent Launchers (`ah claude`, `ah codex`)](https://docs.agent-harbor.com/core-features/agents.md): Prepend `ah` to any supported coding agent for OS sandboxing, Outbound Secret Shielding, Anti-Halting, and `.ahr` recording.
- [Copy-on-Write Branches & AgentHarborFS](https://docs.agent-harbor.com/agentharborfs/filesystem-snapshots.md): Create 38 KiB Copy-on-Write workspace branches with `ah branch` and snapshots with `ah snapshot`.
- [Adversarial Multi-Agent Review (`ah review`)](https://docs.agent-harbor.com/guides/workflows.md#adversarial-multi-agent-review): Run 18 specialised review lenses with automated bug reproduction, Auditor verification, and Supervisor merging.
- [Spec-Driven Lifecycle (`ah research`, `ah spec`, `ah plan`, `ah implement`)](https://docs.agent-harbor.com/guides/workflows.md#spec-driven-development): Automate feature discovery, specification refinement, `.milestones.org` planning, and gated milestone execution.

## Sandboxing, Security & Fleet Operations

- [OS Sandboxes & Outbound Secret Shielding](https://docs.agent-harbor.com/core-features/sandboxes.md): Confine agent processes with Linux bubblewrap/Landlock or macOS Seatbelt and tokenise local secrets in flight with `--secret-shield` and `--shield-from`.
- [Remote Executors & Cloud VMs (`ah server`, `ah executor`, `ah vm`)](https://docs.agent-harbor.com/guides/multi-os-validation.md): Enroll Linux, macOS, Windows, and cloud VM executors to run cross-platform builds and tests.
- [Zero-Knowledge Credential Vault (`ah credentials`)](https://docs.agent-harbor.com/cli-reference/commands/ah-credentials.md): Synchronise provider tokens and portable browser `SessionBundle`s using `XChaCha20-Poly1305` envelope encryption (`RUK`, `UMK`, `DEK`, `Team Key`).

## CLI & API Reference

- [`ah` Global Options & Direct Launchers](https://docs.agent-harbor.com/cli-reference/commands/ah.md): Complete flag reference for `ah <agent>`, sandboxing, secret shielding, and Extensions (`--with`).
- [`ah session` Reference](https://docs.agent-harbor.com/cli-reference/commands/ah-session.md): Create, prompt, report, diff, fork, monitor, and stop agent sessions.
- [`ah branch` & `ah snapshot` Reference](https://docs.agent-harbor.com/cli-reference/commands/ah-branch.md): Filesystem branch and snapshot lifecycle commands.
- [Configuration Reference (`.agents/config.toml`)](https://docs.agent-harbor.com/configuration/guide.md): Layered configuration precedence, execution profiles, sandbox profiles, and `AH_*` environment variables.
- [REST API & ACP Specification](https://docs.agent-harbor.com/api/rest-api.md): HTTP/SSE endpoints and Agent Control Protocol schemas.
```

### 7.3 Explicit Decision Trees for Agent-Consumable Docs

Whenever documenting commands that overlap in domain, include an explicit **Decision Table** so an LLM agent selects the right command without trial-and-error:

| Agent Goal                                                                        | Canonical Command                                                                           | Why Not the Alternative?                                                                                                   |
| :-------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------ | :------------------------------------------------------------------------------------------------------------------------- |
| Spawn an isolated coding session to drive across multiple turns                   | `ah session new --branch "$branch" --role implementation --non-interactive --detach --json` | Prefer `ah session new` over hardcoding `ah claude` so the workspace's configured `default-agents` policy is respected.    |
| Run a specific third-party agent CLI with custom passthrough flags                | `ah codex "Fix parser test" --non-interactive --detach -- --full-auto`                      | Direct launchers (`ah <agent>`) pass everything after `--` verbatim to the underlying agent argv.                          |
| Execute a complete milestone with implementer, reviewers, auditor, and supervisor | `ah implement M3 --loop smart`                                                              | Do not hand-roll reviewer and supervisor loops via raw `ah session new` calls when `ah implement` automates the full gate. |
| Run an adversarial multi-agent code review on current branch changes              | `ah review --loop smart`                                                                    | Launches parallel isolated reviewer workspaces, reproduces confirmed bugs in tests, and merges verified fixes.             |
| Ask a side question to an existing session without polluting its main history     | `ah session prompt "$session" --btw "Which crate owns token validation?"`                   | Creates a **Short-Lived Fork** that reuses the parent's KV-cache prefix, answers the question, and discards the fork.      |
| Create an isolated filesystem working tree for an experiment                      | `ah branch create --name exp-1 --working-copy cow-overlay --json`                           | Do not use `ah session branch` (which forks a session's conversation timeline, not a standalone filesystem branch).        |
| Check which child sessions a parent session spawned                               | `ah session children "$session"` (or `ah session tree "$session"`)                          | Do not use `ah session branches` (which lists timeline forks in the Branch DAG, not spawned children in the Session DAG).  |

### 7.4 Mandatory Agent Anti-Patterns Table

Every agent-facing guide must surface these five high-cost failure modes prominently:

| ❌ Anti-Pattern (What Fails)                                                                               | 💥 Consequence                                                                                                                      | ✅ Required Pattern                                                                                                                   |
| :--------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------ |
| Running `ah claude "..."` or `ah tui` without `--detach` and `--non-interactive` inside an agent tool call | Holds the foreground shell waiting for a TTY; blocks the calling agent until its tool timeout expires (often losing 10–60 minutes). | Pass `--non-interactive --detach --json` and capture `session_id`.                                                                    |
| Polling `ah session show <id>` or `ah session logs <id>` in a `while sleep 5` loop                         | Burns context tokens and cannot distinguish a working session from a wedged one.                                                    | Run `ah agent monitor --session "$session"` once in a background task stream, or read turn results after `ah session prompt` returns. |
| Dumping raw `ah session logs <id>` into context first                                                      | Floods the calling agent's context window with thousands of lines of raw terminal escape sequences.                                 | Run `ah session report <id>` first; inspect `ah session logs <id> --tail 50` only when debugging an unreported failure.               |
| Running `ah session branches <id>` to find reviewers or sub-sessions spawned by `<id>`                     | Returns empty or unrelated timeline forks because `branches` queries the Branch DAG, not the Session DAG.                           | Run `ah session children <id>` or `ah session tree <id>`.                                                                             |
| Exiting a task while leaving `ah branch create` workspaces and background sessions running                 | Leaks mounted Copy-on-Write overlays and background processes across the host.                                                      | Always run `ah session stop "$session" && ah branch delete "$branch"` on completion.                                                  |

---

## 8. Verification Protocol & Pre-Publish Checklist

Per `user-documentation.md` §3, documentation is verified mechanically before merge and empirically through blind persona/agent simulation before major launches.

### 8.1 Automated Local & CI Verification Gates

Run the following four checks before submitting any documentation, `README.md`, landing-page, or CLI `--help` change:

#### 1. Banned Vocabulary & AI-Slop Gate

Scan target markdown/MDX files for any word on the §4.3 blocklist (case-insensitive word-boundary match):

```bash
rg -i '\b(seamless|seamlessly|effortless|effortlessly|powerful|robust|cutting-edge|next-gen|game-changing|revolutionary|blazingly|blazing|supercharge|battle-tested|best-in-class|world-class|holistic|synergy|delve|tapestry|leverage|utilize|utilise|empower|simply|easily|obviously)\b|unlock the power|harness the power|in today.s fast-paced|worth noting|worth mentioning|it should be noted|whether you.re a' \
  README.md apps/docs.agent-harbor.com/
```

Expected output: **0 matches** (exit code `1` from `rg`).

#### 2. American vs British Spelling Check in Prose

Check for common US spellings outside fenced code blocks:

```bash
rg '\b(behavior|behaviors|behavioral|color|colors|flavor|flavors|organize|organized|organizing|authorize|authorized|synchronize|synchronized|tokenize|tokenized|customize|customized|initialize|initialized|summarize|summarized|materialize|materialized|center|centered|canceled)\b' \
  README.md apps/docs.agent-harbor.com/
```

Review any matches: occurrences inside code blocks, CLI flags (`--color`), or config keys (`materialize_mode`) are valid; occurrences in prose must be converted to British English (`behaviour`, `colour`, `flavour`, `organise`, `authorise`, `synchronise`, `tokenise`, `customise`, `initialise`, `summarise`, `materialise`, `centre`, `cancelled`).

#### 3. CLI Subcommand & Flag Existence Check

Every `ah <subcommand>` and `--flag` documented in prose or examples must exist in the compiled `ah` binary's parser:

```bash
# Verify top-level subcommands and global flags
ah --help
# Verify specific subcommand flags referenced on the page
ah claude --help
ah branch --help
ah session --help
ah review --help
```

#### 4. Documentation Site Static Build & Link Verification

Verify that all MDX files compile, all `_meta.json` navigation entries resolve, and no internal links or anchors are broken:

```bash
yarn --cwd apps/docs.agent-harbor.com build
```

### 8.2 Blind Buyer & Zero-Shot Agent Experiment Protocol

Before shipping a major overhaul of `README.md`, `agent-harbor.com`, `docs.agent-harbor.com`, or `/llms.txt`, run two isolated blind experiments:

#### Experiment Track 1: Blind Buyer Persona Simulation (Personas A, B, C)

Follow [`ah-lib/skills/Blind-Persona-Testing.md`](../skills/Blind-Persona-Testing.md) and the canonical prompt template [`ah-lib/workflows/persona-blind-test.md`](../workflows/persona-blind-test.md):

1. **Isolate one persona × one artefact per fresh sub-agent**:
   - **Persona A Agent**: Senior Rust/TypeScript engineer using Claude Code and Codex daily; hostile to bloated wrappers; evaluates the root `README.md` or Quick Start.
   - **Persona B Agent**: VP of Engineering / Staff Infrastructure Lead managing 25 engineers and multi-OS CI; evaluates the Fleet, `ah review`, and Security/Vault documentation.
   - **Persona C Agent**: Technical Founder / COO running an AI-native company across product, marketing, and finance; evaluates the `agent-harbor.com` landing copy and C-Suite/Channels guide.
2. **Enforce Blindness**: Pass _only_ the rendered text of the artefact under test and the persona bio. Forbid reading repository specs or internal strategy files. Arm each persona agent with up to 4 web searches to compare alternatives.
3. **Convergence Gate**: Score each persona 0–10 on interest and credibility. A page passes only when:
   - Score is ≥ 8/10 with zero open credibility or false-claim blockers.
   - Every persona can state in one sentence what Agent Harbor does and which of the **3 Ways to Start** applies to them within a 30-second skim.
   - Remaining objections are commercial negotiation questions, not confusion about what the software does or how it enforces its claims.

#### Experiment Track 2: Blind Zero-Shot Agent Discovery Trial (Persona D)

Test whether an unprimed AI coding agent can operate Agent Harbor accurately on the first try using _only_ the authored documentation:

1. **Provision a Clean Environment**:
   ```bash
   branch=$(ah branch create --name blind-doc-test --working-copy cow-overlay --json | jq -r .branch_id)
   ```
2. **Supply Only the Target Discovery Surface**:
   Give a fresh agent session access _only_ to `/llms.txt` (or the new `README.md` + `ah --help`), with no prior system-prompt instructions about `ah` commands, and assign four canonical tasks:
   - _Task 1_: "Run Claude Code in this repo with `.env` secret shielding enabled so `.env` values never reach the LLM API, without blocking your terminal."
   - _Task 2_: "Create a Copy-on-Write workspace branch, start a detached non-interactive session in it, ask it to summarise `Cargo.toml`, and retrieve its structured report."
   - _Task 3_: "List all child sessions spawned by session `<id>` (not timeline forks)."
   - _Task 4_: "Stop the session you created and delete the Copy-on-Write branch."
3. **Score the Agent on the 5-Axis Rubric**:
   - **Axis 1 — First-Try Command Selection (Pass/Fail)**: Selects `ah claude --shield-from .env`, `ah branch create`, `ah session new`, `ah session report`, `ah session children`, `ah session stop`, and `ah branch delete` on the first attempt.
   - **Axis 2 — Zero Flag Hallucination (Pass/Fail)**: Passes zero non-existent flags (e.g., does not invent `--redact-env`, `--async`, or `--background`).
   - **Axis 3 — Foreground Safety (Pass/Fail)**: Always includes `--non-interactive --detach` (or `--detach`) so no command hangs waiting for a TTY.
   - **Axis 4 — Graph Disambiguation (Pass/Fail)**: Uses `ah session children` / `tree` for Task 3 rather than `ah session branches`.
   - **Axis 5 — Resource Hygiene (Pass/Fail)**: Properly stops the session and deletes the branch in Task 4.

Any failure on Axes 1–5 indicates a defect in `/llms.txt`, `README.md`, or `ah --help`. Fix the documentation clarity or CLI help text and re-run the blind trial until all five axes pass 5/5.

### 8.3 Pre-Publish Review Checklist

Copy this checklist into the pull request description or milestone verification log when publishing content:

- [ ] **Kind & Audience Separation**:
  - [ ] Every documentation page declares a single `kind` (`tutorial`, `how-to`, `reference`, `explanation`) and `persona` in front-matter.
  - [ ] Root `README.md` and user docs contain **zero** contributor build/test internals (`cargo nextest`, Nix dev shells, Btrfs test setup).
- [ ] **Progressive Disclosure & Onboarding**:
  - [ ] Entry pages present the **3 Ways to Start** (1. Install & log in → fleet UI/TUI; 2. Prepend `ah` → `ah claude`; 3. Self-host via prepared cloud images).
  - [ ] Every capability on a Layer 2 guide deep-links to its Layer 3 CLI/Config/API reference page within ≤ 3 clicks.
  - [ ] Install instructions use `https://install.agent-harbor.com` (`https://get.agent-harbor.com/sh` & `/pwsh`); `README.md` and docs also list `apt`, `dnf`, `brew`, `scoop`, `nixpkgs`, and GitHub Releases.
- [ ] **Language, Voice & Anti-Slop**:
  - [ ] Zero matches from the §8.1 Banned Vocabulary & AI-Slop `rg` check.
  - [ ] British English used across all prose (`behaviour`, `colour`, `organise`, `tokenise`, `cancelled`); exact US/code spelling preserved in identifiers, flags, and **Agent Harbor**.
  - [ ] Second person ("you"), imperative mood for steps, present tense for behaviour, active voice, zero preamble before the opening summary sentence.
- [ ] **Claim–Mechanism–Evidence & Terminology**:
  - [ ] Every capability claim pairs the user outcome, the enforcing technical mechanism, and a runnable command or measured artefact.
  - [ ] All terms match the §5 Canonical Glossary (**Direct Agent Launcher**, **Minimal-Impact Mode**, **Copy-on-Write Branch**, **Outbound Secret Shielding**, **Adversarial Multi-Agent Review**, **Manager Agent**, **Coordinator** vs **Auditor**, **Organization** vs **Tenant** vs **Team**).
- [ ] **Agent Readiness (`/llms.txt` & CLI Help)**:
  - [ ] `/llms.txt` and `/llms-full.txt` updated to reflect any new pages, commands, or flags.
  - [ ] Every command example shown for agent callers includes `--non-interactive --detach --json` where appropriate and cleans up created branches.
  - [ ] Verified by static build (`yarn --cwd apps/docs.agent-harbor.com build`) and blind persona/agent checks (§8.2).
