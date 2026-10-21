# Agent Harbor

<p>
  <a href="https://github.com/agent-harbor/agent-harbor/actions/workflows/ci.yml?query=event%3Amerge_group"><img src="https://img.shields.io/github/actions/workflow/status/agent-harbor/agent-harbor/ci-badge.yml?branch=main&style=for-the-badge" alt="CI Status" /></a>
  <a href="https://docs.agent-harbor.com"><img src="https://img.shields.io/badge/Docs-Nextra-blue?style=for-the-badge&logo=nextra" alt="Docs" /></a>
  <a href="https://agent-harbor.com"><img src="https://img.shields.io/badge/Platform-agent--harbor.com-38BDF8?style=for-the-badge" alt="Hosted Platform" /></a>
  <a href="https://opensource.org/license/agpl-v3"><img src="https://img.shields.io/badge/License-AGPL_v3-blue.svg?style=for-the-badge" alt="License" /></a>
</p>

**Efficiently manage hundreds of concurrent agents on tasks across development, marketing, finance, and legal. A one-stop solution for building fully agentic companies.**

Agent Harbor is a **sandboxed execution environment and orchestration layer for AI coding and specialist agents**.

## What is Agent Harbor?

### Run multi-day autonomous campaigns and drive hundreds of agents at once

Without long-running tasks, a human operator quickly drowns in dozens of concurrent agent sessions constantly stopping to demand input. And without anti-halting, reliable long-running tasks are impossible.

Agent Harbor introduces a novel **anti-halting and process-diagnostics system**. We detect common agent halting patterns — such as launching child processes that never return or block waiting for interactive user input — and mitigate them by delivering precise feedback to the agent so it does not repeat the same mistake. This extends to **automatic analysis and diagnosis of stuck processes**, helping the agent overcome deadlocks, infinite loops, and connection failures in test suites.

Combined with **built-in credential management** (automatic account rotation, quota failover, and browser session acquisition), an **asynchronous input request system**, and **multi-milestone execution workflows**, our **supervisor agent** can drive well-planned campaigns for days — taking the place of the developer in demanding quality, running adversarial multi-vendor code reviews, overcoming obstacles through targeted web research, and providing simple "Please continue" prompts when needed.

This multi-day autonomy — paired with a **Smart Inbox** that routes and prioritizes only the questions and approvals that genuinely require your judgment — is what enables a single user to effectively steer **hundreds of concurrent agents**.

### Synthesize comprehensive plans and accurate specs via online web LLMs

Multi-day autonomous execution is only as good as the specification driving it. Agent Harbor interfaces directly with online web LLM services — including **OpenAI Deep Research**, **ChatGPT Pro**, **Gemini Deep Research**, **Claude Web**, and **Grok** — via automated browser sessions and API bridges (`ah research`, `ah agent ask-expert`, `ah spec`).

Before a coding campaign starts (or whenever a worker hits an architectural roadblock), Agent Harbor can dispatch deep research briefs to frontier web models, cross-verify designs across vendors, and synthesize **comprehensive plans and accurate specifications**.

### Replace git worktrees with sub-second copy-on-write workspaces

Instead of slow, disk-heavy `git worktree` checkouts, Agent Harbor creates isolated workspaces in **milliseconds** using **copy-on-write filesystem snapshots** (**ZFS**, **Btrfs**, **APFS**, **ReFS**, or our own cross-platform **AgentHarborFS**).

Even in the largest monorepos, tasks start sub-second while **saving substantial disk space**, **preserving warm cached builds** (`target/`, `node_modules/`), and eliminating configuration hassles caused by path differences in git worktrees.

### Build agentic companies with Executive Agents, scheduled tasks, email, and chat presence

Talking to Agent Harbor is like talking to a **C-suite of executives**. Instead of micromanaging individual terminal tabs, you brief the **Manager Agent** — or specialized executive roles across development, marketing, finance, and legal — on high-level objectives.

Agent Harbor supports **scheduled recurring tasks**, equips agents with their own **email addresses**, and gives them native presence in your communication systems (**Slack**, **Telegram**, **WhatsApp**, **Matrix**, **Zulip**, **IRC**, and **real-time voice**). One human can own what previously required an entire department, collaborating asynchronously through durable textual artifacts that agents summarize and report on demand.

### Isolate concurrent sessions across all OSes with a custom sandbox

We asked ourselves _"What would be the properties of the ideal sandbox for parallel agents?"_ and built a **custom sandbox from scratch**, tailored specifically to the needs of agentic development across **macOS, Linux, and Windows** using advanced system programming techniques and modern kernel APIs.

Its most compelling property is that it **isolates concurrent sessions in a way similar to Linux user and network namespaces across all major operating systems** — ensuring that concurrent agents don't run into **port conflicts** or **cross-session process killing**. At the same time, it ensures agents **cannot harm your computer or access your sensitive files** (backed by **Outbound Secret Shielding** that swaps secrets for placeholders in LLM traffic), while keeping all normal developer activities possible inside the worldview of the agent: installing dependencies, launching containers and VMs, and working with low-level diagnostic tools and debuggers.

### Scale horizontally and test across every operating system

You cannot run hundreds of concurrent agents on a single computer, and cross-platform software needs to be tested on every target OS. You can run Agent Harbor locally or connect your workstations, on-prem build servers, and cloud VMs into a unified execution cluster — letting agents run project test suites across **Linux, macOS, and Windows** in parallel through leader/follower orchestration.

### Keep everything auditable

Every task, command, and `.ahr` session transcript is recorded for later review, debugging, and compliance. This forms the backbone of a text-driven workflow and enables everyone in your organization to learn from the tricks and practices of your best engineers.

---

## Things You Can Do with Agent Harbor

Beyond the core pillars above, it is the combination of many focused engineering enhancements that makes Agent Harbor delightful to use every day:

- **Prepend `ah` to any CLI agent** (`ah claude`, `ah codex`, `ah gemini`, `ah grok`, `ah copilot`, `ah amp`, `ah cursor`, `ah opencode`, `ah qwen`, `ah agy`) to keep its native TUI while gaining our custom cross-platform sandbox, anti-halting supervision, and remote session access.
- **Run adversarial cross-vendor code reviews (`ah review`)** where one vendor's model (e.g., Codex or Gemini) audits and challenges patches produced by another (e.g., Claude Code) until all findings are resolved.
- **Consult web-only frontier models from the CLI (`ah agent ask-expert` / `ah research`)** by automating authenticated browser profiles for ChatGPT Pro, Deep Research, Gemini Deep Research, and Claude Web.
- **Automatically pool and rotate LLM credentials** across multiple accounts and providers so multi-day campaigns seamlessly fail over when an account hits a rate limit or token quota.
- **Intercept and scrub secrets in flight (Outbound Secret Shielding)** so `.env` values, private keys, and cloud tokens are replaced with neutral placeholders before reaching LLM APIs and restored transparently on tool execution.
- **Let parallel agents bind the same localhost ports** (e.g., ten concurrent agents all starting a dev server on `localhost:3000`) without colliding, on Linux, macOS, and Windows alike.
- **Automatically diagnose hung test suites and child processes** via stack/process inspection (`ah-hang-diag`) and inject actionable diagnostics directly into the agent's next turn.
- **Grant scoped, auditable `sudo` capabilities (`ah-sudo-broker`)** and dynamic domain egress rules (`ah-egress-broker`) without giving the agent unrestricted root or network access.
- **Answer agent questions asynchronously from a Smart Inbox** across the Web UI, Desktop App, TUI, mobile PWA, or chat bridges instead of babysitting blocked terminal tabs.
- **Give agents their own email inbox and chat handles** on Slack, Telegram, WhatsApp, Matrix, Zulip, or IRC so teammates and external stakeholders can message them directly.
- **Talk to your Manager Agent by voice (`ah voice`)** using low-latency local or cloud ASR/TTS pipelines for hands-free status briefings and task dispatch.
- **Schedule cron and event-driven agent jobs** (nightly cross-OS release QA, continuous documentation sync, dependency audits, financial reconciliation) that run unattended and post reports to your channels.
- **Steer agents directly from your editor** using native plugins for **Neovim/Vim** (`ah editor install vim`), **VS Code**, and **Emacs**, or arrange multi-agent panes automatically in **tmux**, **zellij**, **iTerm2**, **Kitty**, **WezTerm**, **Ghostty**, and **Tilix**.
- **Provision burst cloud executors on demand** across AWS, GCP, Azure, Hetzner, DigitalOcean, OCI, Proxmox, and Kubernetes with zero inbound firewall ports via outbound SPIFFE/SVID mTLS over QUIC.
- **Initialize complete organizational workflows (`ah workspace init --template`)** with ready-made templates for solo department ownership or fully autonomous maintenance.

---

## The Big Architectural Picture

Agent Harbor separates coordination, sandboxed execution, and human control surfaces into three decoupled tiers connected over mutually authenticated channels:

<p align="center">
  <img src="./docs/assets/architecture.svg" alt="Agent Harbor Three-Pillar Architecture" width="100%" />
</p>

1. **The Central Hub (`agent-harbor.com` or Self-Hosted)**: Coordinates multi-milestone campaigns, runs the Executive Manager Agent and scheduled tasks, bridges online web LLM services (Deep Research, ChatGPT Pro), routes async input requests to the Smart Inbox, synchronizes the zero-knowledge encrypted credential vault, and indexes `.ahr` session recordings.
2. **Enlisted Executors (Workstations, Bare-Metal Servers & Cloud VMs)**: Any machine where you run `ah login` or `ah enroll` dials outbound to the hub over mutually authenticated **SPIFFE/SVID QUIC**. Executors run specialist agents inside Agent Harbor's **custom cross-platform sandbox** (providing Linux-namespace-like session isolation across Linux, macOS, and Windows), **sub-second copy-on-write filesystem snapshots** (`AgentHarborFS`, `ZFS`, `Btrfs`, `APFS`, `ReFS`), **live anti-halting diagnostics**, and **Outbound Secret Shielding**.
3. **Personal Devices as Control Surfaces**: Every enlisted executor and running session is controllable in real time from the **Web UI (`agent-harbor.com`)**, **Native Desktop App** (macOS, Linux, Windows), **Terminal TUI (`ah` / `ah tui`)**, **Editor Plugins** (Neovim/Vim, VS Code, Emacs), **Mobile PWA**, **Chat & Email Bridges**, and **Real-Time Voice (`ah voice`)**.

---

## Getting Started: Three Ways to Adopt Agent Harbor

### Way 1: Install, Log In & Launch Tasks Across Your Fleet

#### 1. Install Agent Harbor

**macOS & Linux**

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

**Windows (PowerShell)**

```powershell
irm https://install.agent-harbor.com/windows | iex
```

<details>
<summary><strong>Alternative Installation Channels (Homebrew, Nix, APT, DNF, Scoop, Docker)</strong></summary>

```bash
# macOS / Linux (Homebrew)
brew install metacraft-labs/metacraft/agent-harbor

# Nix / NixOS (with flake support enabled)
nix profile install github:agent-harbor/agent-harbor

# Debian / Ubuntu (APT)
curl -fsSL https://get.agent-harbor.com/sh | sh

# Fedora / RHEL (DNF)
sudo dnf install agent-harbor

# Windows Scoop
scoop bucket add metacraft https://github.com/metacraft-labs/metacraft-desktop-packages
scoop install metacraft/agent-harbor

# Docker (supports amd64 and arm64)
docker pull ghcr.io/agent-harbor/agent-harbor:latest
docker run -d -p 3000:3000 ghcr.io/agent-harbor/agent-harbor webui --host 0.0.0.0
```

For Home Manager upgrades, docker-compose (`packaging/docker/docker-compose.yml`), and installed-version activation notes, see [Installing and Upgrading](./docs/Installing-And-Upgrading.md).

</details>

#### 2. Log In & Launch the Dashboard

Authenticate with `ah login` to connect your machine to [agent-harbor.com](https://agent-harbor.com) (or your self-hosted hub) and launch the interactive TUI:

```bash
ah login
ah
```

Once logged in, you can launch and monitor tasks across all of your machines from the TUI (`ah`), the [Agent Harbor Web UI](https://agent-harbor.com), the **Agent Harbor Desktop App**, or directly from the CLI:

```bash
# Launch an isolated task from the CLI
ah task --agent claude --prompt "Create a new file 'hello.py' that prints 'Hello, Agent Harbor!'"
```

#### Optional: Install Editor Plugins (Neovim/Vim, VS Code, Emacs)

Agent Harbor ships native editor plugins under [`ide-plugins/`](./ide-plugins) for **Neovim/Vim**, **VS Code**, and **Emacs**. For Vim/Neovim, `ah editor install vim` auto-detects `lazy.nvim`, `packer.nvim`, or `vim-plug` (or installs as a native package):

```bash
ah editor install vim
```

#### Optional: Cloud Coding Agents

Agent Harbor also drives asynchronous cloud coding agents such as **Jules Cloud**, **Codex Cloud**, and **Cursor Cloud**:

```bash
ah task cloud submit --agent jules-cloud --repo zah/dotfiles "Add vim-plug plugin manager"
ah agent follow-cloud-task ses_abc123
ah task cloud pull --agent jules-cloud ses_abc123
```

See [Cloud Coding CLI Documentation](./docs/Cloud-Coding-CLI.md) for the complete guide.

---

### Way 2: Change Nothing About Your Workflow — Prepend `ah`

You do not need to learn a new UI or reorganize your repositories to start using Agent Harbor. Keep running the exact third-party agent commands you already use in your terminal — simply prepend `ah`:

```bash
ah claude "Fix the race condition in the payment webhook"
ah codex "Add property-based tests for the parser"
ah gemini -- "Explain the migration plan"
ah grok "Refactor the retry middleware"
```

Prepending `ah` has minimal impact on how you work while upgrading the agent under the hood:

1. **Preserves the native TUI**: You interact with the third-party agent's native terminal interface just as if you had invoked it directly.
2. **Replaces the client sandbox with our cross-platform enhanced sandbox**: Instead of the client's basic built-in sandbox, the session runs inside Agent Harbor's custom cross-platform sandbox with secret shielding and namespace-like session isolation. If you request no sandbox through the native parameters of the third-party client (for example, passing `--dangerously-skip-permissions` or `--yolo`), Agent Harbor honors that request and runs without a sandbox.
3. **Works in-place on your current directory**: The agent operates directly on your current working copy without moving paths or creating branches unless you ask it to.
4. **Enables anti-halting supervision**: Agent Harbor monitors the session in real time to detect stuck child processes, deadlocks, and interactive prompt traps and helps the agent recover automatically.
5. **Enables remote control and session persistence**: When you are logged in to an Agent Harbor server, your local session is recorded and can be viewed, answered, or controlled remotely from the Web UI, Desktop App, or your phone.

---

### Way 3: Self-Host the Agent Harbor Server via Prepared Cloud Images

For teams that want dedicated infrastructure or strict data residency, you can self-host the Agent Harbor server using:

- **Prepared Cloud Images** on **AWS (AMI)**, **Google Cloud (GCP)**, **Microsoft Azure**, **Hetzner Cloud**, **DigitalOcean**, and **Oracle Cloud Infrastructure (OCI)**.
- **Docker Compose, Kubernetes, or NixOS / ReproOS modules**.
- **Direct CLI Server**:

```bash
# Start a self-hosted Agent Harbor server
ah server start --host 0.0.0.0 --port 8080

# Connect any workstation or executor to your self-hosted server
ah login --server https://harbor.yourcompany.com
```

---

## Built with Agent Harbor

I ([@zah](https://github.com/zah)) use Agent Harbor every day to develop and maintain my projects across 90 repositories: [Agent Harbor](https://github.com/agent-harbor/agent-harbor), [CodeTracer](https://github.com/metacraft-labs/codetracer), [Reprobuild](https://github.com/metacraft-labs/reprobuild), [IsoNim](https://github.com/metacraft-labs/isonim), [Vivafolio](https://github.com/metacraft-labs/vivafolio), and [GRIP](https://github.com/metacraft-labs/grip).

<p align="center">
  <a href="https://agent-harbor.com/badges/users/zah/telemetry.svg?window=7d">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="./docs/assets/zah-telemetry.svg" />
      <img src="./docs/assets/zah-telemetry.svg" alt="Agent Harbor Live Telemetry — @zah" width="880" />
    </picture>
  </a>
</p>

---

## Running tests

> [!WARNING]
> **Do not use `just test-all` as the default host-side diagnostic.** It
> chains Rust, WebUI, Electron, and benchmark validation and is much more
> expensive than the usual first signal. Start Rust triage with
> `just test-rust`, then narrow with focused `just test-*` targets.

The recommended path:

```bash
# Establish the Rust workspace baseline. JUnit XML lands at
# target/nextest/default/junit.xml, so `just test-results` works.
just test-rust

# Run the full heavy suite inside a guest VM. On Linux, select the local
# QEMU VM recipe backend; JUnit XML lands at target/nextest/test-in-vm/junit.xml.
AH_TEST_IN_VM_BACKEND=libvirt just test-in-vm

# Iterate on focused failures.
just test-rust-package ah-rest-server
just test-rust-single some_test_name

# Or scope to a single crate. Same isolation, fast feedback.
AH_TEST_IN_VM_BACKEND=libvirt just test-in-vm agentharborfs
AH_TEST_IN_VM_BACKEND=libvirt just test-in-vm electron-app

# Use VM execution only when validating the VM isolation harness or
# reproducing VM-specific behavior.
just test-in-vm-dry-run
```

How it works:

1. The `just test-in-vm` recipe wraps the `ah-harness-vm-test` binary,
   which implements the M35 test-isolation harness: build/start a VM
   recipe → boot it → copy your working copy into the guest over SSH
   without a writable host mount → exec `cargo nextest run` inside the
   guest → pull the JUnit XML back to the host → tear the guest down.
2. The harness refuses to proceed if the host's filesystem would be
   mounted writable in the guest. This is the campaign-central safety
   contract — see `crates/ah-harness-vm/src/test_isolation.rs`.
3. The harness respects the M34 resource caps (8 vCPU / 16 GiB RAM /
   bounded 320 GiB sparse runtime disk by default, backed by a reusable
   160 GiB image layer), holds one capacity lease per writable host
   filesystem, and applies the M37 per-host-class tightenings;
   see `specs/AH-Test-Resource-Profile.md` for the per-host
   knobs.
4. The full-suite `just test-in-vm` recipe fails closed unless a real
   backend is selected. On Linux, `AH_TEST_IN_VM_BACKEND=libvirt` uses
   the local QEMU `bin/run-vm` recipe path. The default package is
   `ah-test-guest` on aarch64 Linux and `ubuntu-2404-vm-with-nix-ci`
   on x86_64 Linux; override with `AH_TEST_IN_VM_PACKAGE` or the
   binary's `--vm-package` flag. The unprimed
   `ubuntu-2404-vm-with-nix` package remains available for explicit
   debugging. See
   `nix/vm-recipes/ah-test-guest/README.md` for operator notes. The
   harness never falls back to mock and never writes mock results to
   `target/nextest/test-in-vm/junit.xml`.

Mock mode is only for harness smoke testing. Use
`just test-in-vm-smoke` when you need the in-memory backend; it writes
to `target/nextest/test-in-vm-smoke/junit.xml` so the result cannot be
mistaken for full-suite verification. Harness developers can also run
the binary directly with `--backend mock --allow-mock-smoke`.

For finer-grained iteration on a single crate that you've already
proven safe on the host (e.g. a small library crate with no FUSE /
heavy parallel cargo behavior), `just test-rust-package <name>` runs
directly on the host inside the Nix devshell — that's the right tool
for unit-level work. For anything workspace-wide or involving AgentHarborFS,
electron, the sandbox helpers, or the loop driver, stay in
`just test-in-vm`.

`just test-all` is preserved for CI runners that already isolate the
test invocation in their own container/VM/sandbox; on a developer
machine it prints a five-second warning before invoking
`just test-rust`. Set `AH_TEST_ALL_ACK=1` in CI environments to skip
the prompt.

---

## Documentation

- **[User Documentation (`docs.agent-harbor.com`)](https://docs.agent-harbor.com)**: Comprehensive guides on every feature of Agent Harbor.
- **[Installing and Upgrading](./docs/Installing-And-Upgrading.md)**: User-facing install and upgrade notes for installed-version activation, including the Nix/Home Manager smooth-upgrade workflow.
- **[Project Specifications](./specs)**: Agent Harbor follows a rigorous **spec-driven development** process. You can read the engineering specifications for every component in the [`specs/`](./specs) directory.

## Supported Agents, Protocols, and Trait-Based Integrations

Agent Harbor is architected around modular, trait-based interfaces in Rust, making it straightforward to swap or combine implementations across agents, filesystems, communication protocols, terminals, and clouds:

| Interface / Category                        | Supported Implementations                                                                                                                                                                |
| :------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **CLI & IDE Coding Agents**                 | **Claude Code**, **OpenAI Codex**, **Google Gemini**, **xAI Grok**, **GitHub Copilot**, **Cursor**, **Amp**, **OpenCode**, **Qwen Code**, **Goose**, **AntiGravity (`agy`)**             |
| **Online Web LLMs & Cloud Coding Services** | **ChatGPT Pro**, **OpenAI Deep Research**, **Gemini Deep Research**, **Claude Web**, **Grok Web**, **Jules Cloud**, **Codex Cloud**, **Cursor Cloud**, **GitHub Copilot Cloud**          |
| **Copy-on-Write Filesystems**               | **AgentHarborFS** (cross-platform FUSE, macOS FSKit & Windows WinFsp), **ZFS**, **Btrfs**, **APFS**, **ReFS**, **Git worktree** (fallback)                                               |
| **Sandbox & VM Isolation Backends**         | **Custom Cross-Platform OS Sandbox** (Linux, macOS, Windows), **QEMU/KVM**, **libvirt**, **Apple Virtualization / Tart / Lima / UTM**, **Hyper-V / WSL2**, **Docker**                    |
| **Conversational & Notification Channels**  | **Slack** (Socket Mode & Webhooks), **Telegram**, **WhatsApp**, **Matrix**, **Zulip**, **IRC**, **Email** (IMAP/SMTP & Maildir), **Real-Time Voice** (`ah voice`)                        |
| **Voice ASR / TTS / VAD Backends**          | **Whisper (local)**, **Sherpa-ONNX (streaming & offline ASR / TTS)**, local VAD & cloud voice pipelines                                                                                  |
| **Git Forges & Issue Trackers**             | **GitHub**, **GitLab**, **Linear**, local Markdown (`issues/*.md`) & Org-mode (`milestones/*.org`)                                                                                       |
| **Cloud VM & Cluster Provisioners**         | **AWS EC2**, **Google Cloud (GCE)**, **Microsoft Azure**, **Hetzner Cloud**, **DigitalOcean**, **Oracle Cloud (OCI)**, **OVHcloud**, **OpenStack**, **Kubernetes / KubeVirt**, **Nomad** |
| **Terminal Multiplexers & Emulators**       | **tmux**, **zellij**, **GNU Screen**, **iTerm2**, **Kitty**, **WezTerm**, **Ghostty**, **Tilix**, **Windows Terminal**                                                                   |
| **Editor & IDE Integrations**               | **Neovim**, **Vim** (`ah editor install vim`), **VS Code**, **Emacs** ([`ide-plugins/`](./ide-plugins))                                                                                  |
| **Control Plane & Agent Protocols**         | **ACP** (Agent Client Protocol), **MCP** (Model Context Protocol with egress policing), **SPIFFE/SVID mTLS over QUIC**, **REST / SSE / WebSocket**                                       |

## 🤝 Contributing & License

We welcome contributions! Please see our `CONTRIBUTING.md` guide and [`docs/contributors/`](./docs/contributors/) for details on how to submit issues, features, and pull requests.

This project is licensed under the **AGPL-3.0-only** license. You can find the full license text in the [`LICENSE`](./LICENSE) file.
