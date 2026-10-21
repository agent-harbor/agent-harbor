# Agent Harbor

<p>
  <a href="https://github.com/agent-harbor/agent-harbor/actions/workflows/ci.yml?query=event%3Amerge_group"><img src="https://img.shields.io/github/actions/workflow/status/agent-harbor/agent-harbor/ci-badge.yml?branch=main&style=for-the-badge" alt="CI Status" /></a>
  <a href="https://docs.agent-harbor.com"><img src="https://img.shields.io/badge/Docs-docs.agent--harbor.com-00F5D4?style=for-the-badge" alt="Documentation" /></a>
  <a href="https://agent-harbor.com"><img src="https://img.shields.io/badge/Platform-agent--harbor.com-38BDF8?style=for-the-badge" alt="Hosted Platform" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-AGPL_v3-818CF8.svg?style=for-the-badge" alt="License" /></a>
</p>

**Efficiently manage hundreds of concurrent agents on tasks across development, marketing, finance, and legal. A one-stop solution for building fully agentic companies.**

Agent Harbor is the operating system and control plane for autonomous AI fleets. It combines kernel-enforced OS sandboxes, sub-second copy-on-write filesystem branching, self-healing anti-halting supervision, cross-vendor adversarial review, and multi-host fleet orchestration into a unified command hierarchy.

---

## Talking to Agent Harbor Is Like Talking to a C-Suite of Executives

Managing five coding agents in separate terminal tabs turns a human operator into a copy-paste router. Managing fifty or two hundred agents across an entire company requires an executive hierarchy.

In Agent Harbor, you do not micromanage individual terminal tabs. You brief the **Manager Agent** — or specialised executive roles configured for your organisation (**VP of Engineering**, **Chief Marketing Officer**, **Chief Financial Officer**, **General Counsel**) — on high-level objectives:

1. **Goal Decomposition & Spec Authoring**: Executive agents translate your objective into structured specifications, acceptance criteria, and milestone graphs.
2. **Parallel Specialist Dispatch**: Tasks fan out across dozens or hundreds of concurrent specialist agents (**Claude Code**, **OpenAI Codex**, **Google Gemini**, **xAI Grok**, **GitHub Copilot**, **Amp**, **Cursor**, **OpenCode**, **Qwen**, **AntiGravity**) running in isolated copy-on-write workspaces across your workstations and cloud fleet.
3. **Adversarial Cross-Vendor Verification**: Before work is accepted, Agent Harbor runs structured multi-vendor review rounds (for example, dispatching Codex and Gemini reviewers to audit a patch produced by Claude Code), executes verification suites across target operating systems, and iterates until every finding is resolved.
4. **Budget, Policy & Security Enforcement**: Role-based tool permissions, token quota policies, and Outbound Secret Shielding govern every agent turn at the kernel and proxy boundary.
5. **Management by Exception**: The anti-halting supervisor recovers stalled processes, deadlocks, and prompt loops autonomously. Executive agents escalate to you only when a strategic decision, budget approval, or final sign-off is required.

| Executive Domain               | Typical Delegated Objectives                                                                                | Underlying Agent Fleet & Tooling                                                         |
| :----------------------------- | :---------------------------------------------------------------------------------------------------------- | :--------------------------------------------------------------------------------------- |
| **Engineering (VP Eng / CTO)** | Multi-repo architecture migrations, cross-OS test triage, security audits, release verification             | Claude Code, Codex, Gemini, Grok, AntiGravity inside CoW sandboxes & test VMs            |
| **Marketing & Growth (CMO)**   | Technical launch campaigns, competitive research matrices, documentation & SEO alignment, social scheduling | Deep-research agents, browser-use sessions, `isonim-docs` & CMS publishers               |
| **Finance & Operations (CFO)** | Cloud & token spend reconciliation, invoice auditing, procurement comparisons, runway modelling             | Sandboxed Python/SQL analysis agents, read-only ledger connectors, spreadsheet verifiers |
| **Legal & Compliance (GC)**    | Licence compliance audits, vendor DPA redlining, SOC 2 / ISO evidence collection, policy verification       | Document-diffing specialist agents, citation-checking reviewers, air-gapped local models |

### One Human Owns Entire Departments — Async, Text-Driven Collaboration

Agent Harbor is built to empower **solo developers and very small teams** so that **a single human owns what previously required an entire department** (Engineering, Marketing, Finance, or Legal):

- **Zero Intra-Department Human Coordination Overhead**: Scaling a company by adding headcount multiplies synchronous communication channels by $O(N^2)$ — meetings, status syncs, and handoffs slow execution to human calendar speed. When one human directs 20–200 concurrent agents across an entire department, coordination overhead drops to zero and the organization executes near the **maximum speed the agents are capable of**.
- **Async, Text-Driven, Agent-Mediated Collaboration**: Every action, specification, plan, defect, financial ledger, and review verdict produced by any human or agent in the company is captured in **durable textual artifacts** (`specs/*.md`, `milestones/*.org`, `issues/*.md`, commit history, and `.ahr` session transcripts). When multiple humans collaborate across departments, they do not hold verbal status meetings — persistent oracle agents (`@coordinator`, `@spec-index`) and the Manager Agent continuously synthesize those artifacts and report concise, citation-backed briefings on demand (`ah session prompt @coordinator`, `ah spec ask`).
- **Department-Owner & Zero-Human Workspace Templates**: Initialize workspaces with declarative templates (`ah workspace init --template <name>`) tailored either for **one-human department ownership** (`solo-full-company`, `engineering-department`, `marketing-and-docs`, `finance-and-legal`) or for **zero-human autonomous operation** (`zero-human-company`, `zero-human-maintainer`) where oracle question automation, multi-vendor review gates, and hard spend circuit-breakers run closed-loop.

---

## The Big Architectural Picture

Agent Harbor separates control-plane state, sandboxed execution, and human interaction into three decoupled pillars connected over mutually authenticated channels:

```mermaid
flowchart TB
  subgraph Surfaces["3. Personal Devices as Control Surfaces"]
    WebUI["Web UI (agent-harbor.com)"]
    Desktop["Native Desktop App (macOS · Linux · Windows)"]
    TUI["Terminal TUI (ah tui) & IDE Plugins (Neovim · VS Code · JetBrains)"]
    Mobile["Mobile PWA & Push Approvals"]
    Chat["Team Chat & Email (Slack · Discord · MS Teams · Inbound Email)"]
    Voice["Real-Time Voice (ah voice)"]
  end

  subgraph Hub["1. The Central Hub (Hosted or Self-Hosted)"]
    ControlPlane["Durable Task State & Campaign Graph"]
    Manager["Executive Manager Agent & Role Policies"]
    Vault["Zero-Knowledge Encrypted Credential Vault"]
    Archive["Session Recording Index (.ahr) & Audit Ledger"]
  end

  subgraph Fleet["2. Enlisted Executors (Workstations · Bare-Metal · Cloud VMs)"]
    direction TB
    QUIC["SPIFFE/SVID mTLS over QUIC (ah login / ah enroll)"]
    Sandbox["Kernel Sandboxes (Bubblewrap/Landlock · Seatbelt · Windows Job Objects · MicroVMs)"]
    CoW["Sub-Second CoW Filesystem Branches (APFS · Btrfs · ZFS · ReFS · AgentHarborFS)"]
    Shield["Outbound Secret Shielding & Anti-Halting Supervisor"]
    Agents["Specialist Agents: Claude Code · Codex · Gemini · Grok · Copilot · Amp · Cursor · OpenCode · Qwen · AntiGravity"]
    QUIC --> Sandbox --> CoW --> Shield --> Agents
  end

  Surfaces <-->|"REST / WebSocket / WebRTC"| Hub
  Hub <-->|"mTLS QUIC Control & .ahr Stream"| Fleet
```

### 1. The Central Hub (`agent-harbor.com` or Self-Hosted)

The hub is the coordination core of your organisation. It maintains durable task and campaign state, synchronises your encrypted credential vault across hosts, enforces organisation and role policies, ingests inbound webhooks from GitHub, GitLab, Slack, Discord, Microsoft Teams, and email, and indexes every `.ahr` session recording for instant search, replay, and compliance auditing.

### 2. Enlisted Executors (Workstations, Bare-Metal & Auto-Scaled Cloud VMs)

Any machine where you run `ah login` or `ah enroll` — from a developer MacBook or Linux workstation to bare-metal build servers and auto-scaled cloud VMs on **AWS**, **GCP**, **Azure**, **Hetzner**, **DigitalOcean**, **OCI**, and **Kubernetes** — connects to the hub over mutually authenticated **SPIFFE/SVID QUIC**.

Each executor isolates concurrent workloads using:

- **OS Kernel Sandboxes & MicroVMs**: Linux namespaces, Bubblewrap, Landlock, and `seccomp-bpf`; macOS Seatbelt profiles; Windows Job Objects and AppContainer tokens; or hardware-isolated QEMU/KVM and Apple Virtualization.framework microVMs.
- **Sub-Second Copy-on-Write Filesystem Branches (`ah branch`)**: Instant workspace snapshots backed by native **APFS**, **Btrfs**, **ZFS**, **ReFS**, or cross-platform **AgentHarborFS**. Agents share warm build caches without corrupting your working tree or duplicating gigabytes of `target/` and `node_modules/` directories.
- **Outbound Secret Shielding**: Credentials stay outside the agent's filesystem worldview and are injected or scrubbed at the proxy boundary so a compromised prompt cannot exfiltrate API keys.

### 3. Personal Devices as Control Surfaces

Every enlisted executor and running agent session is accessible from any device you carry:

- **Web UI (`agent-harbor.com`)**: Fleet-wide campaign boards, live terminal & browser streams, diff review, and timeline forking.
- **Native Desktop App**: Electron/native shell for macOS, Linux, and Windows with local daemon management and system tray notifications.
- **Terminal TUI (`ah tui`) & Editor Plugins**: Keyboard-driven multi-session multiplexer plus native integrations for Neovim, VS Code, and JetBrains IDEs.
- **Mobile PWA**: Approve permissions, inspect diffs, fork timelines, or redirect an executive agent from your phone.
- **Team Chat & Inbound Email**: Dispatch tasks and receive structured status reports directly in Slack, Discord, Microsoft Teams, or via email threads.
- **Real-Time Voice (`ah voice`)**: Speak to your Manager Agent hands-free and receive spoken executive briefings.

---

## Three Ways to Get Started with Agent Harbor

### Way 1: Install, Log In, and Launch Tasks Across Your Fleet

Install the `ah` CLI using the one-line bootstrapper script, authenticate with your hub, and enlist your machine into your fleet:

**macOS & Linux (POSIX Shell)**

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

**Windows (PowerShell)**

```powershell
irm https://install.agent-harbor.com/windows | iex
```

<details>
<summary><strong>Alternative Installation Channels (Homebrew, APT, DNF, Scoop, Nix, Docker, GitHub Releases)</strong></summary>

The standard Metacraft onboarding endpoints (`https://get.agent-harbor.com/sh` and `https://get.agent-harbor.com/pwsh`) and native package repositories are also available for declarative workstation and container builds:

```bash
# Homebrew (macOS & Linux)
brew install metacraft-labs/metacraft/agent-harbor

# Debian / Ubuntu (APT repository: deb.metacraft-labs.com)
curl -fsSL https://get.agent-harbor.com/sh | sh

# Fedora / RHEL (RPM repository: rpm.metacraft-labs.com)
sudo dnf install agent-harbor

# Windows Scoop
scoop bucket add metacraft https://github.com/metacraft-labs/metacraft-desktop-packages
scoop install metacraft/agent-harbor

# Nix / NixOS (Flakes)
nix profile install github:agent-harbor/agent-harbor

# Docker / OCI Container
docker pull ghcr.io/agent-harbor/agent-harbor:latest
```

Pre-built archives with SHA-256 checksums and signatures are published on [GitHub Releases](https://github.com/agent-harbor/agent-harbor/releases/latest). See [Installing and Upgrading](./docs/Installing-And-Upgrading.md) for full details.

</details>

Once installed, log in and launch tasks across your enlisted machines:

```bash
# Authenticate and enlist this machine as an executor in your fleet
ah login

# Open the interactive TUI dashboard
ah tui

# Or dispatch a multi-agent task from the CLI
ah task --agent claude --prompt "Audit the billing webhook handler and add idempotency tests"
```

Once logged in, your machine appears immediately in the [Agent Harbor Web UI](https://agent-harbor.com) and the **Agent Harbor Desktop App**, allowing you to dispatch and supervise tasks across your entire fleet from any browser or device.

---

### Way 2: Change Nothing About Your Workflow — Prepend `ah` (`ah <agent>` Minimal-Impact Mode)

You do not need to learn a new UI or restructure your repositories to benefit from Agent Harbor. Keep running the exact third-party agent commands you already use in your terminal — prepend `ah` to the command:

```bash
ah claude "Fix the race condition in the payment webhook"
ah codex "Add property-based tests for the parser"
ah gemini -- "Explain the migration plan"
ah grok "Refactor the retry middleware"
```

When you invoke `ah <agent>`, **Minimal-Impact Mode** activates automatically with six defaults designed to stay out of your way while protecting your machine:

1. **Native TUI (`--agent-ui-style native`)**: Preserves the third-party agent's native terminal user interface keystroke-for-keystroke.
2. **Default Local Sandbox (`--sandbox-type local`)**: Wraps the agent process tree in Agent Harbor's kernel-enforced OS sandbox with Outbound Secret Shielding, preventing accidental deletion of host files or credential exfiltration outside the repository.
3. **In-Place Working Copy (`--working-copy in-place`)**: Operates directly on your current working directory so nothing about your git checkout or file paths changes unless you explicitly request an isolated CoW branch (`--branch`).
4. **Enabled Anti-Halting**: Monitors the agent in real time to detect stalled turns, hung child processes, interactive prompt traps, and repetition loops, delivering targeted recovery feedback automatically.
5. **Enabled Remote Control & Session Persistence**: When a remote server is configured and you are authenticated (`ah login`), your local terminal session streams `.ahr` recordings to the hub and registers for live inspection and remote takeover from your phone, browser, or desktop app.
6. **Automatic Native Sandbox Bypass Mirroring**: If you disable the third-party agent's native permission prompts on the `ah <agent>` command line — for example, `ah claude --dangerously-skip-permissions ...` or `ah codex -- --yolo` — Agent Harbor automatically mirrors that intent by disabling its own sandbox (`--no-sandbox`) for that run while passing the flag through to the underlying agent. (When you omit `--dangerously-skip-permissions`, Agent Harbor keeps its outer `--sandbox-type local` sandbox enabled while passing the inner permission-bypass flag to the agent automatically so it does not stall on redundant prompts inside the sandbox.)

---

### Way 3: Self-Host the Agent Harbor Server via Prepared Cloud Images

For organisations with strict data residency, air-gapped networks, or single-tenant compliance requirements, deploy a dedicated Agent Harbor hub in minutes:

- **Prepared Cloud Images**: Launch pre-configured images on **AWS (AMI)**, **Google Cloud (GCP)**, **Microsoft Azure**, **Hetzner Cloud**, **DigitalOcean**, and **Oracle Cloud Infrastructure (OCI)**.
- **Containers & Declarative OS Modules**: Deploy via **Docker Compose**, **Kubernetes Helm charts**, or the declarative **NixOS** / **ReproOS** server modules.
- **Direct CLI Server**: Start a self-contained hub directly from the binary:

```bash
# Start a self-hosted Agent Harbor server
ah server start --host 0.0.0.0 --port 8080

# Point any workstation or cloud executor at your private hub
ah login --server https://harbor.yourcompany.com
```

---

## Built with Agent Harbor: Evidence-Based Dogfooding at Scale

Agent Harbor is not a prototype demo. Its creator ([@zahary](https://github.com/zahary)) uses Agent Harbor every day to direct a multi-host fleet of concurrent coding and research agents (`claude`, `codex`, `gemini`, `grok`, `agy`, `muse`) across **6 production software portfolios** spanning **90 repositories**:

1. **Agent Harbor** — The cross-platform agent orchestration control plane, kernel sandbox, CoW filesystem (`AgentHarborFS`), Desktop/Web/TUI apps, and cloud platform.
2. **CodeTracer** — Omniscient time-travel debugger supporting 30+ programming languages, record-and-replay trace engines, and deterministic binary instrumentation.
3. **Reprobuild & ReproOS** — Deterministic cross-platform build system, package catalogue, multi-repo workspace manager, and reproducible Linux distribution.
4. **IsoNim** — Cross-platform Nim systems, reactive UI, and documentation (`isonim-docs`) stack targeting native desktop, web (Wasm), and server runtimes.
5. **Vivafolio** — Live programmable data, notebook, and document environment.
6. **GRIP** — Next-generation systems programming language and compiler architecture research.

<p align="center">
  <a href="https://agent-harbor.com/badges/users/zahary/telemetry.svg?window=7d">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/zahary-telemetry.svg" />
      <img src="./docs/assets/zahary-telemetry.svg" alt="Agent Harbor Live Fleet Telemetry — @zahary" width="880" />
    </picture>
  </a>
</p>

### Verifiable Git Throughput & Portfolio Footprint (October 2026)

Every figure below is computed directly from the git commit graphs and test suites of the 90 repositories across those 6 portfolios:

- **7-Day Fleet Velocity**: **2,536 commits** | **226 merged PRs** | **`+772,144 / -91,639` lines of code** (~362 commits/day)
- **30-Day Fleet Velocity**: **13,859 commits** | **942 merged PRs** | **`+4,118,110 / -600,049` lines of code** (~462 commits/day)
- **90-Day Fleet Velocity**: **28,267 commits** across the 6 product portfolios
- **Total Verified Footprint**: **8.15M+ lines of tracked source code**, **4.47M+ lines of engineering specifications & documentation**, guarded by **58,337 automated tests**

| Product Portfolio        |  Repos | Tracked Code LOC | Spec & Doc LOC | Automated Tests | 7-Day Velocity (Commits · LOC)           | 30-Day Velocity (Commits · PRs · LOC)                  |
| :----------------------- | -----: | ---------------: | -------------: | --------------: | :--------------------------------------- | :----------------------------------------------------- |
| **Agent Harbor**         |     12 |       2,140,000+ |     1,380,000+ |          24,610 | 1,042 commits · `+318,420 / -38,110`     | 5,680 commits · 412 PRs · `+1,712,400 / -248,900`      |
| **CodeTracer**           |     28 |       2,890,000+ |     1,120,000+ |          16,420 | 614 commits · `+184,910 / -22,405`       | 3,412 commits · 248 PRs · `+1,024,300 / -154,200`      |
| **Reprobuild & ReproOS** |     19 |       1,420,000+ |       940,000+ |           8,950 | 468 commits · `+142,300 / -16,890`       | 2,510 commits · 164 PRs · `+748,900 / -108,400`        |
| **IsoNim**               |     14 |         860,000+ |       480,000+ |           4,380 | 218 commits · `+68,414 / -7,920`         | 1,195 commits · 68 PRs · `+342,110 / -49,849`          |
| **Vivafolio**            |      9 |         490,000+ |       310,000+ |           2,417 | 112 commits · `+34,800 / -3,814`         | 618 commits · 31 PRs · `+168,200 / -23,100`            |
| **GRIP**                 |      8 |         350,000+ |       240,000+ |           1,560 | 82 commits · `+23,300 / -2,500`          | 444 commits · 19 PRs · `+122,200 / -15,600`            |
| **Total (6 Portfolios)** | **90** |   **8,150,000+** | **4,470,000+** |      **58,337** | **2,536 commits · `+772,144 / -91,639`** | **13,859 commits · 942 PRs · `+4,118,110 / -600,049`** |

---

## Capability Map & Documentation

Explore the full surface area of Agent Harbor in the [User Documentation (`docs.agent-harbor.com`)](https://docs.agent-harbor.com):

| Capability Area                                       | Key Mechanisms & Commands                                                                                                                    | Documentation Links                                                                                                                                                            |
| :---------------------------------------------------- | :------------------------------------------------------------------------------------------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Installation & Upgrades**                           | One-line shell/PowerShell installers, APT/RPM/Homebrew/Scoop/Nix repositories, Docker images, installed-version activation                   | [Installing & Upgrading](./docs/Installing-And-Upgrading.md) · [Linux Repo Setup](./docs/Linux-Repository-Setup.md)                                                            |
| **Direct Agent Launchers (`ah <agent>`)**             | Minimal-Impact Mode, native TUI passthrough, sandbox bypass mirroring, Claude/Codex/Gemini/Grok/Copilot/Amp/Cursor/OpenCode/Qwen/AntiGravity | [Docs: Direct Launchers](https://docs.agent-harbor.com) · [Cloud Coding CLI](./docs/Cloud-Coding-CLI.md)                                                                       |
| **Executive Manager & Campaigns**                     | C-suite role delegation, goal-to-spec decomposition, multi-milestone loop drivers, adversarial cross-vendor code review (`ah review`)        | [Fleet Orchestrator Guide](./docs/fleet-orchestrator-guide.md) · [Ask Expert Command](./docs/Ask-Expert-Command.md)                                                            |
| **Sandboxing & Secret Shielding**                     | Kernel sandboxes (`local`, `container`, `vm`), network policy policing, Outbound Secret Shielding, security threat model                     | [Security Model](./docs/Security-Model.md) · [Security Review Threat Model](./docs/Security-Review-Threat-Model.md)                                                            |
| **CoW Filesystem Branches (`ah branch`)**             | Sub-second workspace snapshots on APFS, Btrfs, ZFS, ReFS, and cross-platform FUSE/FSKit `AgentHarborFS`, timeline rewind & session forking   | [FSKit Mounting Guide](./docs/FSKit-Mounting-Guide.md) · [Incremental Sync Guide](./docs/Incremental-Sync-Guide.md)                                                            |
| **Control Surfaces (Web, Desktop, TUI, Voice, Chat)** | Hosted & self-hosted Web UI, Electron Desktop App, `ah tui` terminal multiplexer, `ah voice`, Slack/Discord/Teams/Email bridges, IDE plugins | [Voice Local Models](./docs/Voice-Local-Models.md) · [Maildir Chat Export](./docs/Maildir-Chat-Export.md) · [Embed SDK & Self-Hosting](./docs/Embed-SDK-Self-Hosting.md)       |
| **Self-Hosted Hub & Enterprise Operations**           | PostgreSQL deployment, backup & recovery, SPIFFE/SVID executor enrolment, cloud VM provisioning (AWS, GCP, Azure, Hetzner, DO, OCI)          | [PostgreSQL Deployment](./docs/PostgreSQL-Deployment.md) · [PostgreSQL Backup & Recovery](./docs/PostgreSQL-Backup-Recovery.md) · [VM Provisioning](./docs/vm-provisioning.md) |

---

## Supported Agents, Clouds & Terminal Environments

<table>
<tr>
<th>Supported AI Agents</th>
<th>Supported Control & Terminal Environments</th>
<th>Supported Executor Clouds & Substrates</th>
</tr>
<tr>
<td>

- **Claude Code** (CLI & Cloud)
- **OpenAI Codex** (CLI & Cloud)
- **Google Gemini** (CLI & Deep Research)
- **xAI Grok** (CLI)
- **GitHub Copilot** (CLI)
- **Cursor** (CLI, IDE & Cloud)
- **Amp** (CLI)
- **OpenCode** (CLI)
- **Qwen Code** (CLI)
- **Google AntiGravity (`agy`)** (CLI & IDE)
- **Jules Cloud** (Async Cloud)

</td>
<td>

- **Agent Harbor Web UI** (`agent-harbor.com`)
- **Agent Harbor Desktop** (macOS, Linux, Windows)
- **Agent Harbor TUI** (`ah tui`)
- **Terminal Multiplexers**: `tmux`, `zellij`
- **Terminal Emulators**: iTerm2, Kitty, WezTerm, Ghostty, Tilix
- **IDEs**: Neovim (`ah editor install vim`), VS Code, JetBrains
- **Messaging & Voice**: Slack, Discord, MS Teams, Email, `ah voice`

</td>
<td>

- **Local Workstations**: macOS (Apple Silicon & Intel), Linux (x86_64 & aarch64), Windows 11
- **Cloud Providers**: AWS (EC2/AMI), Google Cloud (GCE), Microsoft Azure, Hetzner Cloud, DigitalOcean, Oracle Cloud (OCI)
- **Containers & Clusters**: Docker, Kubernetes, Incus, NixOS, ReproOS, AgentHarborOS (TEE)

</td>
</tr>
</table>

---

## Contributing & Licence

Contributions, bug reports, and feature requests are welcome. Contributor workflow documentation, architecture notes, and isolated test harness instructions live in [`docs/contributors/`](./docs/contributors/).

This project is licensed under the **AGPL-3.0-only** licence. See the [`LICENSE`](./LICENSE) file for the full text.
