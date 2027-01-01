<!-- cspell:words CISO devboxes runquota GPIP gpip cheatsheet disambiguations banlist -->

# Product Requirements Document: Agent Harbor Documentation, Marketing & Agent Discovery (`docs.agent-harbor.com`, `README.md`, `agent-harbor.com`, `llms.txt`)

> **Relationship to Universal Standards:**
> Universal content authoring methodology (Diátaxis + 3-Tier Progressive Disclosure, Executable Documentation & Provenance, Technical Copywriting & Claim–Mechanism–Proof Triad, Anti-AI-Slop Rules, `/llms.txt` & `/llms-full.txt` Agent Discovery, and 3-Tier Verification Loops) lives in [`ah-lib/guides/Content-Authoring-Guide.md`](../ah-lib/guides/Content-Authoring-Guide.md). This specification defines the **Agent Harbor–specific fuel** required by `Content-Authoring-Guide.md` §1.2 and organization policy `user-documentation.md` §1.2: Agent Harbor reader personas, canonical glossary, positioning claims, surface requirements, and orthography rules.

---

## 1. Purpose, Vision & Reader Personas

Agent Harbor (`ah`) user-facing content serves two primary audiences simultaneously across four surfaces (`docs.agent-harbor.com`, `README.md`, `agent-harbor.com`, and `/llms.txt` + `/llms-full.txt`):

1. **Human Developers, Operators & Executives**: Engineers adopting `ah` in their local terminal, platform teams deploying self-hosted hubs and multi-host executor fleets, and leaders coordinating cross-functional campaigns via the C-suite Manager Agent.
2. **AI Coding Agents & Orchestrators**: Autonomous agents reading `/llms.txt`, `/llms-full.txt`, `/guides/agent-supervision`, and `ah --help` to spawn, supervise, branch, and review child Agent Harbor sessions.

### 1.1 Agent Harbor Reader & Buyer Personas (P1–P8)

Every documentation page, README section, and website landing block must serve one or more of these explicit personas:

| ID     | Persona                                                         | Starting Point & Primary Question                                                                                                                       | Entry Surface & Target Path                                                               |
| :----- | :-------------------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------ | :---------------------------------------------------------------------------------------- |
| **P1** | **Hands-On CLI Developer**                                      | Already runs `claude`, `codex`, or `gemini` locally; wants sandboxing, secret shielding, and anti-halting without changing workflow.                    | `README.md` Path 2 (`ah claude`) → `/features/minimal-impact-mode`                        |
| **P2** | **Multi-Machine Solo Builder / Founder**                        | Drives agents across a MacBook, Linux workstation, and cloud VMs from phone/desktop; wants one control plane and C-suite delegation.                    | `agent-harbor.com` Hero → `README.md` Path 1 (`ah login`) → `/getting-started/quickstart` |
| **P3** | **Platform / DevOps / Infrastructure Engineer**                 | Evaluates self-hosting (`ah server start`), cloud base images (`agent-harbor-base-*`), executor enrolment (`ah login`), and mTLS QUIC topology.         | `README.md` Path 3 → `/features/fleet-and-cloud` → `/cli/commands/fleet`                  |
| **P4** | **Security / CISO / Compliance Reviewer**                       | Audits OS sandboxing, `<AH_SECRET:NAME>` outbound proxy re-hydration, egress/sudo brokers, and `.ahr` tamper-evident session logs.                      | `/features/sandboxing` → `/features/secret-shielding` → `/features/session-recording`     |
| **P5** | **Engineering Leader / VP of Engineering**                      | Wants spec-driven multi-agent campaigns (`ah spec`, `ah plan`, `ah implement`, `ah review`) and parallel CoW branching (`ah branch`).                   | `/features/manager-agent` → `/features/time-travel` → `/guides/workflows/parallel-agents` |
| **P6** | **Non-Engineering Department Lead (Marketing, Finance, Legal)** | Delegates cross-functional tasks (docs sync, competitive research, cloud/token cost audits, licence/GDPR reviews) via Slack/Teams/Web/Voice.            | `agent-harbor.com` Hero → `/features/manager-agent` → `/guides/workflows/chat-ops`        |
| **P7** | **Autonomous Supervising Agent (`IN_AGENT_SHELL=1`)**           | An AI agent running inside or outside `ah` that needs to spawn child sessions (`--detach`), branch sessions (`ah session branch`), and run `ah review`. | `/llms.txt` → `/llms-full.txt` → `/guides/agent-supervision` → `ah --help`                |
| **P8** | **Open-Source Contributor / Evaluator**                         | Compares Agent Harbor against single-agent wrappers, cloud devboxes, and orchestration frameworks; checks dogfooding proof.                             | `README.md` Architecture & Dogfooding sections → `/project`                               |

---

## 2. Core Narrative, Positioning & Progressive Disclosure

The documentation, GitHub `README.md`, and `agent-harbor.com` website are structured around progressive disclosure so developers can adopt Agent Harbor in 30 seconds and scale to multi-host fleet orchestration without friction.

### 2.1 Website Hero Positioning (`agent-harbor.com`)

- **Hero Tagline**:
  > _"Efficiently manage hundreds of concurrent agents on tasks across development, marketing, finance and legal. A one-stop solution for building fully agentic companies."_
- **Dual-Persona Value Proposition**: Speak to both the **Executive / Founder** (running an agentic company across engineering, marketing, finance, and legal) and the **Principal Engineer** (CoW filesystem branching, OS-native sandboxing, outbound secret shielding, and zero-port-forwarding mTLS QUIC fleet control).

### 2.2 Three Ways to Get Started

1. **Path 1: Install, Log In & Dispatch Across Your Fleet**:
   - Install via the install script, `curl -fsSL https://install.agent-harbor.com | sh` (macOS and Linux; on Linux it adds the Agent Harbor repository and installs the native package with APT, DNF/YUM, Pacman on Arch or APK on Alpine), the Homebrew tap `agent-harbor/tap` (`brew install agent-harbor/tap/agent-harbor`), or the `services.agent-harbor` NixOS module of `github:agent-harbor/nixpkgs`. A Windows installer is planned and not yet published.
     <!-- Amended for the end-user Docker image discontinuation (D4), approved by Zahary Karadjov, 2026-11-21. -->
   - Run `ah login` to link machines and dispatch tasks from `agent-harbor.com`, the Desktop App (`ah desktop`), `ah tui`, Mobile PWA, or chat bots.
2. **Path 2: Change Nothing — Just Prepend `ah` (Minimal-Impact Mode)**:
   - Run `ah claude`, `ah codex`, `ah gemini`, `ah grok`, `ah copilot`, `ah amp`, `ah cursor`, `ah opencode`, `ah qwen`, `ah goose`, or `ah agy`.
   - Applies the **6 Minimal-Impact Mode Defaults**:
     1. **Native Agent TUI** (`--agent-ui-style native`): Preserves the agent's unmodified interactive terminal interface.
     2. **In-Place Working Copy** (`--working-copy in-place`): Operates directly on the current directory without forcing worktree/branch setup unless `--branch` is requested.
     3. **Default Local OS Sandbox** (`--sandbox-type local`): Confines filesystem writes to the workspace and blocks unauthorized access via Seatbelt (macOS), Landlock + Bubblewrap (Linux), or AppContainer (Windows).
     4. **Automatic Native Bypass Mirroring**: If the user passes a native sandbox-disable flag to the underlying agent on the command line (`--dangerously-skip-permissions` for Claude/Amp, `--dangerously-bypass-approvals-and-sandbox` or `--yolo` for Codex, `--yolo` for Gemini), Agent Harbor automatically mirrors that intent by setting its own sandbox to `--sandbox-type disabled` while still forwarding the native flag to the child agent so the agent runs non-interactively without double-prompting. (If the user explicitly passes `--sandbox-type local|devcontainer|vm`, the explicit `ah` flag wins and the native bypass flag is still forwarded.)
     5. **Enabled Anti-Halting Supervision**: Detects premature agent stops, rate-limit pauses, and mid-plan stalls and nudges the session to completion.
     6. **Enabled Remote Control & Session Persistence**: Automatically streams tamper-evident `events.ahr` recordings and enables live handoff across Web, Desktop, Mobile, and `ah tui` whenever a remote hub is configured and the user is logged in.
3. **Path 3: Self-Host the Agent Harbor Hub**:
   - Run `ah server start` on your own infrastructure or deploy prepared cloud base images (`agent-harbor-base-<arch>-<version>`) on AWS, GCP, Azure, Hetzner, DigitalOcean, OCI, Docker, or NixOS.

### 2.3 C-Suite Manager Agent Framing

Talking to Agent Harbor's **Manager Agent** is framed as **talking to a coordinated C-suite of executives** backed by persistent semantic project memory:

- **VP of Engineering**: Owns architecture, living specifications (`ah spec`), milestone decomposition (`ah plan`), parallel multi-agent implementation (`ah implement`), and 18-lens adversarial code/security reviews (`ah review`).
- **Chief Marketing Officer (CMO)**: Owns technical documentation sync, launch announcements, competitive market research (`ah research`), SEO/discoverability (`llms.txt`), and human-gated outward campaigns.
- **Chief Financial Officer (CFO)**: Tracks cloud infrastructure spend, AI token/subscription budgets (`runquota`), and per-campaign cost attribution.
- **General Counsel (Legal)**: Enforces open-source SPDX/licence compliance, privacy/GDPR boundaries, and security broker policies.

### 2.4 Three-Tier Fleet Architecture

1. **Central Hub (`agent-harbor.com` or self-hosted `ah server start`)**: Identity, semantic project memory, encrypted `.ahr` event routing, and chat bridges.
2. **Enlisted Executors (`ah login`)**: Workstations, headless Linux/macOS/Windows servers, and auto-scaled cloud VMs (`ah-cloud-*`) connected over outbound mTLS 1.3 QUIC (zero inbound firewall ports).
3. **Personal Control Surfaces**: Web UI (`agent-harbor.com`), Desktop App (`ah desktop`), Terminal Dashboard (`ah tui`), Mobile PWA, Chat Bridges (`ah manager join` for Slack, Discord, Teams, Telegram, Email), and Voice Mode (`ah voice`).

### 2.5 Dogfooding & Evidence-Based Claims

All productivity and scale claims must be anchored in verifiable dogfooding evidence:

- Agent Harbor is used daily in production by its creator (`zahary`) to develop and maintain **6 complex systems across ~90 repositories**:
  1. **Agent Harbor (`agent-harbor`)** — Rust/TypeScript/Next.js distributed agent fleet platform
  2. **CodeTracer (`codetracer`)** — Time-travel omniscient debugger
  3. **Reprobuild (`reprobuild`)** — Cross-platform deterministic build & system provisioning engine
  4. **Isonim (`isonim`)** — High-assurance systems programming toolchain and documentation engine (`isonim-docs`)
  5. **Vivafolio (`vivafolio`)** — Live executable document and computational notebook environment
  6. **GPIP (`gpip`)** — Cross-ecosystem package and dependency intelligence platform
- **Live Telemetry Badge**: Backed by the live SVG telemetry card (`/badges/users/zahary/telemetry.svg` on `agent-harbor.com`, with static snapshot fallback `docs/assets/zahary-telemetry.svg` in GitHub `README.md`) displaying rolling 7-day token burn, active agent hours, commits landed, and lines changed across the fleet.

---

## 3. Canonical Terminology & Glossary

Use the exact canonical term across all documentation, README, website copy, and `/llms.txt`. Do not invent synonyms:

| Canonical Term                                       | Definition                                                                                                                                                                                                     | Forbidden Synonyms / Disambiguation                                                                                                                                                 |
| :--------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | :---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Agent Harbor** (`ah`)                              | The platform and CLI binary. Always spelled `Agent Harbor` (US proper noun even in British English prose).                                                                                                     | Never `AgentHarbor` (except in `AgentHarborFS` or `AgentHarbor.app`), never `Agent Harbour`.                                                                                        |
| **Central Hub**                                      | The coordination server (`agent-harbor.com` or self-hosted `ah server start`).                                                                                                                                 | Avoid "master node" or "control server".                                                                                                                                            |
| **Enlisted Executor**                                | A workstation, server, or cloud VM enrolled via `ah login` (signed in or unattended) to execute agent sessions.                                                                                                | Avoid "worker slave" or "runner node".                                                                                                                                              |
| **Personal Control Surface**                         | Any client used to monitor or steer sessions (Web UI, `ah desktop`, `ah tui`, Mobile PWA, Slack/Discord/Teams/Telegram/Email bridges, `ah voice`).                                                             | —                                                                                                                                                                                   |
| **Minimal-Impact Mode**                              | The default execution profile when invoking `ah <agent>` directly (native TUI, in-place working copy, local OS sandbox, native bypass mirroring, anti-halting, and remote session persistence when logged in). | Do not confuse with `--agent-ui-style wrapped` or `ah implement`.                                                                                                                   |
| **Manager Agent**                                    | The project-level executive orchestrator (`ah spec`, `ah plan`, `ah implement`, `ah review`, `ah research`, `ah ask`, `ah manager`).                                                                           | Framed as a C-suite of executive personas (VP of Engineering, CMO, CFO, General Counsel).                                                                                           |
| **CoW Workspace Branch** (`ah branch`)               | Instant Copy-on-Write filesystem clone of the entire working directory (including `target/`, `node_modules/`, untracked files) via APFS, Btrfs, ZFS, ReFS, or `AgentHarborFS`.                                 | Always disambiguate from `git branch` (Git metadata only) and `ah session branch` (forking an agent conversation + filesystem state at a past event index).                         |
| **Session Time-Travel Branch** (`ah session branch`) | Forking both the filesystem snapshot and the agent conversation transcript from a specific historical event index (`--at <index>`).                                                                            | Disambiguate from `ah branch create`.                                                                                                                                               |
| **Outbound Secret Shielding** (`<AH_SECRET:NAME>`)   | Placeholder tokenisation of credentials inside the agent environment with transparent re-hydration at the outbound TLS proxy and inbound scrubbing.                                                            | Always add: "Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider." |
| **Session Recording** (`events.ahr`)                 | Tamper-evident, structured event stream recording terminal I/O, tool calls, filesystem snapshots, and broker decisions.                                                                                        | —                                                                                                                                                                                   |

---

## 4. Information Architecture (`apps/docs.agent-harbor.com`)

The site lives in `apps/docs.agent-harbor.com/app/` (mirrored to `agent-harbor-public/docs/app/`):

- **`/` (`app/page.mdx`)**: Overview, 3 Ways to Get Started, C-Suite Manager Agent summary, 3-Tier Architecture, and Documentation Map.
- **`/project` (`app/project/page.mdx`)**: Deep architectural overview (3-tier mTLS QUIC topology, CoW filesystem drivers, defence-in-depth sandboxing, C-suite Manager Agent, supported agents and terminals).
- **`/getting-started` (`app/getting-started/`)**:
  - `quickstart/page.mdx`: 60-second progressive disclosure guide covering all 3 onboarding paths.
  - `installation/page.mdx`: `install.agent-harbor.com`, package managers, GPG verification, `ah health`, `ah login`, and `ah credentials`.
  - `first-task/page.mdx`: Running your first task with `ah claude`, `--branch`, `--secret-shield`, `--allow-dynamic-domains`, `--allowed-sudo-commands`, and `ah session`.
- **`/features` (`app/features/`)**:
  - `page.mdx`: Core features overview.
  - `minimal-impact-mode/page.mdx`: Direct launchers (`ah <agent>`, `ah cursor-gui`, `ah antigravity`), Minimal-Impact Mode defaults, native bypass mirroring, `--detach`, `--non-interactive`, `--role`, `--with`.
  - `sandboxing/page.mdx`: `--sandbox-type local|devcontainer|vm`, `--working-copy`, Egress Broker (`--allow-dynamic-domains`, `ah agent request-domain`), and Sudo Broker (`--allowed-sudo-commands`, `--allow-dynamic-sudo`, `ah agent request-sudo`).
  - `secret-shielding/page.mdx`: `<AH_SECRET:NAME>` tokenisation, outbound proxy re-hydration, inbound scrubbing, `--secret-shield`, `--shield-secret`, `--shield-from`, and `ah credentials`.
  - `time-travel/page.mdx`: APFS/Btrfs/ZFS/ReFS/AgentHarborFS CoW branches (`ah branch`), snapshots (`ah snapshot`), session time travel (`ah session timeline|seek|branch`), and disambiguating `ah branch` vs `ah session branch` vs `git branch`.
  - `session-recording/page.mdx`: `events.ahr` recording format, `ah session view|attach|logs`, and `ah agent record|replay`.
  - `manager-agent/page.mdx`: C-suite personas, semantic project memory, `ah spec|plan|implement|review|research|ask`, `--role`, `--with` extensions (`ah extensions`), chat bridges (`ah manager join`), `ah desktop`, and `ah voice`.
  - `fleet-and-cloud/page.mdx`: `ah login` (signing in and the unattended form), `ah executors mint-token`, `--executor`, `--requires`, cloud VM adapters (`ah-cloud-*`), prepared base images (`agent-harbor-base-*`), and self-hosting (`ah server start`, `ah servers`).
- **`/guides` (`app/guides/`)**:
  - `agent-supervision/page.mdx`: Authoritative guide for AI agents supervising child agents (`IN_AGENT_SHELL`, `--detach`, `--non-interactive` empty starts + `ah session prompt`, `ah session branch` vs `ah session children`, `ah review`).
  - `workflows/*`: Fleet Quick Start, Enrolling Executors, Parallel Agents & CoW Branches, Long-Horizon Tasks, Multi-OS Testing, and Delegated Tasking & Chat Ops.
  - `best-practices/page.mdx` & `troubleshooting/page.mdx`.
- **`/cli` (`app/cli/`)**:
  - `page.mdx`: Command group index.
  - `global-flags/page.mdx`: Complete flag reference.
  - `commands/*`: Detailed reference pages for `ah claude` & direct launchers, `ah codex`, `ah agent`, `ah branch` & `ah snapshot`, `ah session`, `ah spec/plan/implement/review`, and `ah login/enroll/executors/server`.

---

## 5. Agent Discovery Surfaces (`llms.txt`, `llms-full.txt`, `ah --help`)

To ensure unprimed third-party LLM agents can discover and operate Agent Harbor on first contact without hallucinating flags:

1. **`/llms.txt`** (root `llms.txt` and `apps/docs.agent-harbor.com/public/llms.txt`): Concise (< 2,500 tokens) `llmstxt.org`-compliant index containing the blockquote summary, the 3 ways to start, Minimal-Impact Mode's 6 defaults, top-level CLI cheatsheet, critical disambiguations (`ah branch` vs `ah session branch` vs `git branch`), and annotated links to every documentation page.
2. **`/llms-full.txt`** (root `llms-full.txt` and `apps/docs.agent-harbor.com/public/llms-full.txt`): Complete single-file technical reference containing full command signatures, flag tables, supervision playbooks (`IN_AGENT_SHELL=1`, `--detach`, `ah session wait`, `ah session prompt`), security broker protocols, and architectural invariants.
3. **100% Agreement with `ah --help`**: Every command and flag in `llms.txt`, `llms-full.txt`, `README.md`, and `apps/docs.agent-harbor.com` must match the compiled `ah --help` output and be verified via Blind Unprimed Agent Discovery Experiments (`ah-lib/guides/Content-Authoring-Guide.md` §10.3).

---

## 6. Editorial & Orthography Standards

All Agent Harbor prose must follow the universal rules in [`ah-lib/guides/Content-Authoring-Guide.md`](../ah-lib/guides/Content-Authoring-Guide.md) plus these project-specific conventions:

1. **British English in Prose, Exact US/Code Spelling in Identifiers**:
   - Use British English spelling across all Agent Harbor documentation prose (`behaviour`, `colour`, `organise`, `authorise`, `synchronise`, `tokenise`, `minimise`, `licence` as noun, `enrolment` in prose, `defence` in prose).
   - Retain exact US/code spelling in CLI commands, flags, config keys, environment variables, and the proper noun **Agent Harbor** (`ah login --enrollment`, `--color`, `--behavior`, `authorize` in API routes).
2. **Zero AI-Slop Vocabulary & Structural Tells**: Enforce the lexical banlist and structural rules defined in [`ah-lib/guides/Content-Authoring-Guide.md` §7](../ah-lib/guides/Content-Authoring-Guide.md).
3. **Authoritative CLI Accuracy**: Every documented command and flag must match the canonical specifications in `specs/CLI/*.md` and live `ah --help` output.
