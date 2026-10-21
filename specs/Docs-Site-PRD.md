# Product Requirements Document: Agent Harbor Documentation Site (`docs.agent-harbor.com`)

## 1. Purpose & Vision

`docs.agent-harbor.com` is the official user-facing documentation site for **Agent Harbor** (`ah`). It serves two primary audiences simultaneously:

1. **Human Developers, Operators & Executives**: Engineers adopting `ah` in their local terminal, platform teams deploying self-hosted hubs and multi-host executor fleets, and leaders coordinating cross-functional campaigns via the C-suite Manager Agent.
2. **AI Coding Agents & Orchestrators**: Autonomous agents reading the documentation (particularly `/guides/agent-supervision` and `/cli/*`) to spawn, supervise, branch, and review child Agent Harbor sessions.

---

## 2. Core Narrative & Progressive Disclosure

The documentation is structured around progressive disclosure so developers can adopt Agent Harbor in 30 seconds and scale to multi-host fleet orchestration without friction:

### 2.1 Three Ways to Get Started

1. **Path 1: Install, Log In & Dispatch Across Your Fleet**:
   - Install via `curl -fsSL https://install.agent-harbor.com | sh` (macOS/Linux) or `irm https://install.agent-harbor.com/windows | iex` (Windows), or native package managers (`brew`, `apt`, `dnf`, `scoop`, `winget`, `nix`).
   - Run `ah login` to link machines and dispatch tasks from `agent-harbor.com`, the Desktop App (`ah desktop`), `ah tui`, Mobile PWA, or chat bots.
2. **Path 2: Change Nothing — Just Prepend `ah` (Minimal-Impact Mode)**:
   - Run `ah claude`, `ah codex`, `ah gemini`, `ah grok`, `ah copilot`, `ah amp`, `ah cursor`, `ah opencode`, `ah qwen`, `ah goose`, or `ah agy`.
   - Keeps the native interactive TUI (`--agent-ui-style native`) and in-place edits (`--working-copy in-place`) while automatically enabling local OS sandboxing (`--sandbox-type local`), live anti-halting supervision, automatic sandbox bypass mirroring (`--dangerously-skip-permissions`, `--yolo`), and live remote control / `events.ahr` streaming when logged in.
3. **Path 3: Self-Host the Agent Harbor Hub**:
   - Run `ah server start` on your own infrastructure or deploy prepared cloud base images (`agent-harbor-base-<arch>-<version>`) on AWS, GCP, Azure, Hetzner, DigitalOcean, OCI, Docker, or NixOS.

### 2.2 C-Suite Manager Agent Framing

- The **Manager Agent** is presented as a coordinated C-suite of executive personas:
  - **VP of Engineering**: Architecture, specifications (`ah spec`), plans (`ah plan`), parallel implementation (`ah implement`), and code/security reviews (`ah review`).
  - **Chief Marketing Officer (CMO)**: Technical documentation sync, launch announcements, SEO, and market research (`ah research`).
  - **Chief Financial Officer (CFO)**: Cloud infrastructure spend, AI token/subscription budgets, and cost attribution.
  - **General Counsel (Legal)**: Open-source licence compliance, privacy/GDPR audits, and security broker policy enforcement.

### 2.3 Three-Tier Fleet Architecture

1. **Central Hub (`agent-harbor.com` or `ah server start`)**: Identity, semantic project memory, encrypted `.ahr` event routing, and chat bridges.
2. **Enlisted Executors (`ah login` / `ah enroll`)**: Workstations, headless servers, and auto-scaled cloud VMs (`ah-cloud-*`) connected over outbound mTLS 1.3 QUIC.
3. **Personal Control Surfaces**: Web UI, Desktop App (`ah desktop`), Terminal Dashboard (`ah tui`), Mobile PWA, Chat Bridges (`ah manager join` for Slack, Discord, Teams, Telegram, Email), and Voice Mode (`ah voice`).

---

## 3. Information Architecture (Nextra 4 App Router)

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
  - `fleet-and-cloud/page.mdx`: `ah login`, `ah enroll install`, `ah executors mint-token`, `--executor`, `--requires`, cloud VM adapters (`ah-cloud-*`), prepared base images (`agent-harbor-base-*`), and self-hosting (`ah server start`, `ah servers`).
- **`/guides` (`app/guides/`)**:
  - `agent-supervision/page.mdx`: Authoritative guide for AI agents supervising child agents (`IN_AGENT_SHELL`, `--detach`, `--non-interactive` empty starts + `ah session prompt`, `ah session branch` vs `ah session children`, `ah review`).
  - `workflows/*`: Fleet Quick Start, Enrolling Executors, Parallel Agents & CoW Branches, Long-Horizon Tasks, Multi-OS Testing, and Delegated Tasking & Chat Ops.
  - `best-practices/page.mdx` & `troubleshooting/page.mdx`.
- **`/cli` (`app/cli/`)**:
  - `page.mdx`: Command group index.
  - `global-flags/page.mdx`: Complete flag reference.
  - `commands/*`: Detailed reference pages for `ah claude` & direct launchers, `ah codex`, `ah agent`, `ah branch` & `ah snapshot`, `ah session`, `ah spec/plan/implement/review`, and `ah login/enroll/executors/server`.

---

## 4. Editorial & Style Standards

1. **British English in Prose**: Use British English spelling across all documentation prose (`behaviour`, `colour`, `organise`, `authorise`, `synchronise`, `tokenise`, `minimise`, `licence` as noun, `enrolment` in prose). Retain exact US/code spelling in CLI commands, flags, config keys, and the proper noun **Agent Harbor** (`ah enroll`, `--color`, `behavior` in JSON keys).
2. **Zero AI-Slop Vocabulary**: The following words and phrases are strictly prohibited across all pages and metadata:
   - `seamless`, `seamlessly`, `effortless`, `effortlessly`, `powerful`, `robust`, `cutting-edge`, `next-gen`, `game-changing`, `revolutionary`, `blazingly fast`, `supercharge`, `delve`, `tapestry`, `leverage`, `utilize`, `empower`, `unlock the power of`, `harness the power of`.
3. **Authoritative CLI Accuracy**: Every documented command and flag must match the canonical specifications in `specs/CLI/*.md`.
