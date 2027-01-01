# Agent Harbor

<p>
  <a href="https://github.com/agent-harbor/agent-harbor/actions/workflows/ci.yml?query=event%3Amerge_group"><img src="https://img.shields.io/github/actions/workflow/status/agent-harbor/agent-harbor/ci-badge.yml?branch=main&style=for-the-badge" alt="CI Status" /></a>
  <a href="https://docs.agent-harbor.com"><img src="https://img.shields.io/badge/Docs-Nextra-blue?style=for-the-badge&logo=nextra" alt="Docs" /></a>
  <a href="https://agent-harbor.com"><img src="https://img.shields.io/badge/Platform-agent--harbor.com-38BDF8?style=for-the-badge" alt="Hosted Platform" /></a>
  <a href="https://opensource.org/license/agpl-v3"><img src="https://img.shields.io/badge/License-AGPL_v3-blue.svg?style=for-the-badge" alt="License" /></a>
</p>

**Efficiently manage hundreds of concurrent agents on tasks across development, marketing, finance, and legal. A one-stop solution for building fully agentic companies.**

## What is Agent Harbor?

Agent Harbor is a **sandboxed execution environment and orchestration layer for AI coding and specialist agents** — engineered from the ground up so you can:

### Run multi-day autonomous campaigns and drive hundreds of agents at once

Without long-running tasks, a human operator quickly drowns in dozens of concurrent agent sessions constantly stopping to demand input.

We have been systematically addressing all the reasons agents stop, deploying a combination of technical measures and prompt engineering to create a solution that keeps agents going productively for days. Beyond standard command timeouts, this includes **dynamic and static binary command interception** that rewrites interactive CLI invocations in flight to disable pagers, inject non-interactive flags, and prevent REPL or editor traps before they ever block a PTY; **automated stack-trace and process-tree inspection** that diagnoses deadlocks, hung network waits, and infinite loops in stuck test suites and feeds root-cause diagnostics back into the agent's next turn; **output and tool-trajectory repetition-loop detection**; and an **Active Proxy** that automatically corrects malformed commands and fixes lint issues on produced files in flight.

Combined with **our system for collecting user feedback asynchronously**, **built-in credential management** (automatic account rotation and quota failover), and **multi-milestone execution workflows**, our **supervisor agent** can drive well-planned campaigns for days — taking the place of the developer in demanding quality, running adversarial multi-vendor code reviews, overcoming obstacles through targeted web research, and providing simple "Please continue" prompts when needed.

This multi-day autonomy — paired with a **Smart Inbox** that routes and prioritizes only the questions and approvals that genuinely require your judgment — is what enables a single user to effectively steer **hundreds of concurrent agents**.

### Synthesize feature maps, accurate specs, and comprehensive plans via online web LLMs

Multi-day autonomous execution is only as good as the specification driving it. Agent Harbor interfaces directly with the highest-capability online web LLM modes — including **ChatGPT** (**Pro** and **Deep Research**) and **Gemini** (**Deep Think** and **Deep Research**) — via automated browser sessions and API bridges (`ah ask`, `ah ask --deep-research`, `ah ask --deep-think`).

Building on these online frontier models, Agent Harbor provides specialized phase workflows (`ah research`, `ah spec`, `ah plan`, `ah implement`) that use multi-provider deep research to produce exhaustive **feature maps** (`ah research`), apply Pro / Deep-Think level refinement to author sound **specifications** (`ah spec`) and milestone **plans** (`ah plan`), and execute the resulting multi-milestone campaign with parallel agents working across multiple computers (`ah implement`) — making it possible to **plan and implement entire software products from a single prompt**.

### Replace git worktrees with sub-second copy-on-write workspaces

Instead of slow, disk-heavy `git worktree` checkouts, Agent Harbor creates isolated workspaces in **milliseconds** using **copy-on-write filesystem snapshots** (**ZFS**, **Btrfs**, **APFS**, **ReFS**, or our own cross-platform **AgentHarborFS**).

Even in the largest monorepos, tasks start sub-second while **saving substantial disk space**, **preserving warm cached builds** (`target/`, `node_modules/`), and eliminating configuration hassles caused by path differences in git worktrees.

### Build agentic companies with Executive Agents, scheduled tasks, email, and chat presence

Talking to Agent Harbor is like talking to a **C-suite of executives**. Instead of micromanaging individual terminal tabs, you brief a **Two-Tier Persistent Manager Hierarchy** — one **`@fleet-manager`** overseeing cross-campaign priorities, conflicts, and fleet health across your entire workspace, and dedicated **`@<plan-slug>` Campaign Managers** driving individual milestone plans (`Specify → Approve → Plan → Assign`) alongside specialist roles across development, marketing, finance, and legal.

Manager Agents automatically **self-adjust their autonomy** to match your live bandwidth (asking for collaborative input when you are actively watching 1–3 sessions and responding in minutes, and shifting to high-autonomy fleet-shepherd mode when you step away or run 50–100+ concurrent sessions), and **distill every durable statement you make** into project requirements or workspace behavior files so you never repeat yourself twice.

Agent Harbor supports **scheduled recurring tasks** (including periodic **Executive / CEO Trajectory Reviews** that weigh external market, issue, and telemetry inflows against internal campaign velocity), equips agents with their own **email addresses**, and gives them native presence in your communication systems (**Slack**, **Telegram**, **WhatsApp**, **Matrix**, **Zulip**, **IRC**, and **real-time voice**). One human can own what previously required an entire department, collaborating asynchronously through durable textual artifacts that agents summarize and report on demand.

### Isolate concurrent sessions across all OSes with a custom sandbox

We asked ourselves _"What would be the properties of the ideal sandbox for parallel agents?"_ and built a **custom sandbox from scratch**, tailored specifically to the needs of agentic development across **macOS, Linux, and Windows** using advanced system programming techniques and modern kernel APIs.

Its most compelling property is that it **isolates concurrent sessions in a way similar to Linux user and network namespaces across all major operating systems** — ensuring that concurrent agents don't run into **port conflicts** or **cross-session process killing**. At the same time, it ensures agents **cannot harm your computer or access your sensitive files** (with optional **Outbound Secret Shielding** that swaps declared secrets for placeholders in LLM traffic; see [its limits](https://docs.agent-harbor.com/features/secret-shielding)), while keeping all normal developer activities possible inside the worldview of the agent: installing dependencies, launching containers and VMs, and working with low-level diagnostic tools and debuggers.

### Scale horizontally and test across every operating system

You cannot run hundreds of concurrent agents on a single computer, and cross-platform software needs to be tested on every target OS. You can run Agent Harbor locally or connect your workstations, on-prem build servers, and cloud VMs into a unified execution cluster — letting agents run project test suites across **Linux, macOS, and Windows** in parallel.

### Keep everything auditable

Every task, command, and `.ahr` session transcript is recorded for later review, debugging, and compliance. This forms the backbone of a text-driven workflow and enables everyone in your organization to learn from the tricks and practices of your best engineers.

---

## The Big Architectural Picture

Agent Harbor separates coordination, sandboxed execution, and human control surfaces into three decoupled tiers connected over mutually authenticated channels:

<p align="center">
  <img src="./docs/assets/architecture.svg" alt="Agent Harbor Three-Pillar Architecture" width="100%" />
</p>

1. **The Central Hub (`agent-harbor.com` or Self-Hosted)**: Coordinates multi-milestone campaigns, runs the Two-Tier Persistent Manager Hierarchy (`@fleet-manager` and `@<plan-slug>` Campaign Managers) and scheduled tasks, bridges online web LLM services (ChatGPT Pro & Deep Research, Gemini Deep Think & Deep Research), routes async input requests to the Smart Inbox, synchronizes the zero-knowledge encrypted credential vault, and indexes `.ahr` session recordings.
2. **Enlisted Executors (Workstations, Bare-Metal Servers & Cloud VMs)**: Any machine where you run `ah login` dials outbound to the hub over mutually authenticated **SPIFFE/SVID QUIC**. Executors run specialist agents inside Agent Harbor's **custom cross-platform sandbox** (providing Linux-namespace-like session isolation across Linux, macOS, and Windows), **sub-second copy-on-write filesystem snapshots** (`AgentHarborFS`, `ZFS`, `Btrfs`, `APFS`, `ReFS`), **live anti-halting diagnostics**, and **Outbound Secret Shielding**.
3. **Personal Devices as Control Surfaces**: Every enlisted executor and running session is controllable in real time from the **Web UI (`agent-harbor.com`)**, **Native Desktop App** (macOS, Linux, Windows), **Terminal TUI (`ah` / `ah tui`)**, **Editor Plugins** (CodeTracer, Neovim/Vim, VS Code, Emacs, JetBrains), **Mobile PWA**, **Chat & Email Bridges**, and **Real-Time Voice (`ah voice`)**.

### How the Manager Scales to 100+ Concurrent Agents (Warm-Cache Fork-to-Act)

A single stateless supervisor or a long-lived chat session that relies on lossy `/compact` summarization quickly loses track when coordinating dozens of repositories and concurrent campaigns. Agent Harbor's **Manager Architecture** separates breadth from depth and pairs a **persistent warm-cache receiver** with **ephemeral action forks**:

<p align="center">
  <img src="./docs/assets/manager-architecture.svg" alt="Agent Harbor Two-Tier Manager and Warm-Cache Fork Architecture" width="100%" />
</p>

- **Two-Tier Persistent Hierarchy (`@fleet-manager` + `@<plan-slug>` Campaign Managers)**: One **`@fleet-manager`** per operator oversees the initiative pipeline (`Specify → Approve → Plan → Assign`), detects cross-campaign conflicts across repositories, remediates fleet capacity or account-quota issues, and guards your Smart Inbox. Dedicated **`@<plan-slug>` Campaign Managers** own individual milestone plans (`ah implement --loop smart`), driving deliverables, multi-vendor code reviews, and verification gates to completion.
- **Three-Part Warm Prefix & Zero-Compaction Rollover**: Each canonical Manager session holds a byte-stable cached prefix composed of (1) the **Workspace Index** (`.ah/workspace-index.md` — repository boundaries plus a 1-line-per-spec discovery map), (2) **Manager Behavior & Autonomy Files** (`AGENTS.md`, `.ah/manager/*.md`, `.ah/autonomy.md`), and (3) a windowed **Org-Mode Manager Journal** (`.ah/manager-journal/`), kept continuously up to date in-context via `ah agent notifications` live deltas. When the session reaches its token budget, it performs a **Zero-Compaction Rolling Restart** over the newest journal window — never spending tokens on or losing ground-truth facts to `/compact`.
- **Ephemeral Warm-Cache Forks (`Fork-to-Act` & `Fork-to-Distill`)**: Every wake-up evaluation, stalled-worker diagnosis, `ah session rewind` intervention, or post-message **`Fork-to-Distill`** turn **forks the canonical Manager's warm prefix** (achieving a **~90% cheaper cached input read**). Heavy intermediate tool calls (`ah session transcript`, `ah session diff`, spec reads) stay inside the disposable fork and are discarded on exit after writing a 2–6 line pointer-rich `.org` entry back to `.ah/manager-journal/`. Every operator message is also evaluated in a background fork that distills durable requirements into **Project requirements**, **Manager Behavior Files**, or **Host Memory** — highlighted at a glance in the Review Sidebar with **1-click `[Undo / Revert]`**.

---

## Getting Started: Three Ways to Adopt Agent Harbor

### Way 1: Install, Launch & Follow the Guided Onboarding

#### 1. Install Agent Harbor

**macOS & Linux**

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

**Windows**

A PowerShell installer for Windows is coming; it is not published yet.

<details>
<summary><strong>Alternative Installation Channels (Homebrew, NixOS, APT, DNF/YUM, Arch, Alpine, Docker)</strong></summary>

```bash
# macOS on Apple Silicon (Homebrew): the cask, the same app as the DMG, with `ah`
brew install --cask agent-harbor/tap/agent-harbor

# NixOS: the services.agent-harbor module of github:agent-harbor/nixpkgs
# (see https://github.com/agent-harbor/nixpkgs#installing)

# Debian / Ubuntu (APT), Fedora / RHEL (DNF/YUM), Arch (pacman), Alpine (apk):
# the install script adds the repository (apt, yum, arch or apk.agent-harbor.com)
# and installs the package. --dry-run prints the commands without running them.
curl -fsSL https://install.agent-harbor.com | sh -s -- --dry-run
```

To upgrade, run the install script again (it offers the upgrade when Agent Harbor is already installed), or use your package manager (`apt upgrade`, `dnf upgrade`, `pacman -Syu`, `apk upgrade`, `brew upgrade`). See [Installation](https://docs.agent-harbor.com/getting-started/installation) for the manual repository setup and the signing key.

</details>

#### 2. Launch Agent Harbor & Complete Onboarding

Launch `ah` in your terminal (or open the **Agent Harbor Desktop App**). On first use, Agent Harbor automatically walks you through an interactive onboarding wizard:

```bash
ah
```

Signing in to your [agent-harbor.com](https://agent-harbor.com) account (or self-hosted server) is one of the first steps in onboarding. As soon as you sign in, Agent Harbor syncs your existing account data and encrypted credential vault so the remaining onboarding steps automatically skip importing credentials that are already in your account.

Once logged in, your machine is automatically enlisted as an executor in your account, and you can launch and monitor tasks on it from anywhere — the TUI (`ah`), the [Agent Harbor Web UI](https://agent-harbor.com), the **Agent Harbor Desktop App**, or directly from the CLI:

```bash
# Launch an isolated task from the CLI
ah task --agent claude --prompt "Create a new file 'hello.py' that prints 'Hello, Agent Harbor!'"
```

#### Optional: Install Editor Plugins (CodeTracer, Neovim/Vim, VS Code, Emacs)

Agent Harbor integrates with **CodeTracer** and ships native editor plugins under [`ide-plugins/`](./ide-plugins) for **Neovim/Vim**, **VS Code**, and **Emacs**. For Vim/Neovim, `ah editor install vim` auto-detects `lazy.nvim`, `packer.nvim`, or `vim-plug` (or installs as a native package):

```bash
ah editor install vim
```

---

### Way 2: Change Nothing About Your Workflow — Prepend `ah`

You do not need to learn a new UI or reorganize your repositories to start using Agent Harbor. Keep running the exact third-party agent commands and native flags you already use in your terminal — simply prepend `ah`:

```bash
ah claude --resume
ah codex --model o3 --full-auto "Add property-based tests for the parser"
ah agy "Explain the migration plan"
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

The hosted service at [agent-harbor.com](https://agent-harbor.com) employs **Trusted Execution Environments (TEEs)** to provide hardware-level guarantees that customer data is not accessible to our team, and includes all standard enterprise features out of the box.

If you prefer to run your own infrastructure, we also provide ready-to-use cloud images for the **self-hosted Agent Harbor OSS edition**, which is well suited for a single organization:

- **Prepared Cloud Images** on **AWS (AMI)**, **Google Cloud (GCP)**, **Microsoft Azure**, **Hetzner Cloud**, **DigitalOcean**, and **Oracle Cloud Infrastructure (OCI)**.
- **1-Click launchers** (the images and release artifacts behind the _(provisional)_ links are not published yet; the templates are in [`packaging/cloud-launchers/`](./packaging/cloud-launchers/)). Full guide and per-cloud Terraform quickstarts: [`docs/guides/self-hosted-cloud-launchers.md`](./docs/guides/self-hosted-cloud-launchers.md).

  | Cloud           | Launch _(provisional)_                                                                                                                                                                                                                                             | Template                                                                                 |
  | --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------- |
  | AWS             | [Launch Stack](https://us-east-1.console.aws.amazon.com/cloudformation/home?region=us-east-1#/stacks/create/review?templateURL=https%3A%2F%2Fagent-harbor-releases.s3.us-east-1.amazonaws.com%2Flatest%2Fcloudformation.yaml&stackName=agent-harbor-hub)           | [`aws/cloudformation.yaml`](./packaging/cloud-launchers/aws/cloudformation.yaml)         |
  | Google Cloud    | [Open in Cloud Shell](https://shell.cloud.google.com/cloudshell/editor?cloudshell_git_repo=https://github.com/agent-harbor/agent-harbor&cloudshell_git_branch=stable&cloudshell_workspace=packaging/cloud-launchers/terraform/gcp&cloudshell_tutorial=tutorial.md) | [`terraform/gcp/tutorial.md`](./packaging/cloud-launchers/terraform/gcp/tutorial.md)     |
  | Microsoft Azure | [Deploy to Azure](https://portal.azure.com/#create/Microsoft.Template/uri/https%3A%2F%2Fgithub.com%2Fagent-harbor%2Fagent-harbor%2Freleases%2Flatest%2Fdownload%2Fazuredeploy.json)                                                                                | [`azure/azuredeploy.json`](./packaging/cloud-launchers/azure/azuredeploy.json)           |
  | Oracle Cloud    | [Deploy to Oracle Cloud](https://cloud.oracle.com/resourcemanager/stacks/create?zipUrl=https://github.com/agent-harbor/agent-harbor/releases/latest/download/stack.zip)                                                                                            | [`oci/main.tf`](./packaging/cloud-launchers/oci/main.tf)                                 |
  | Hetzner Cloud   | `launch-hcloud.sh` or Terraform                                                                                                                                                                                                                                    | [`hetzner/launch-hcloud.sh`](./packaging/cloud-launchers/hetzner/launch-hcloud.sh)       |
  | DigitalOcean    | Marketplace listing not submitted yet; Terraform                                                                                                                                                                                                                   | [`digitalocean/packer.pkr.hcl`](./packaging/cloud-launchers/digitalocean/packer.pkr.hcl) |

  Terraform quickstart (every cloud has a module under [`packaging/cloud-launchers/terraform/`](./packaging/cloud-launchers/terraform/); AWS shown):

  ```bash
  cd packaging/cloud-launchers/terraform/aws
  terraform init && terraform apply -var vpc_id=vpc-0123456789abcdef0 -var subnet_id=subnet-0123456789abcdef0 \
    -var ssh_cidr=203.0.113.7/32 -var "ssh_public_key=$(cat ~/.ssh/id_ed25519.pub)"
  ```

  Every launcher also takes a database parameter (`database_backend` in Terraform, `DatabaseBackend` in CloudFormation, `databaseBackend` in ARM/Bicep; `sqlite` by default, or `postgresql`). PostgreSQL needs an instance with at least 8 GiB of RAM (the default settings); on a smaller instance PostgreSQL and the hub fail to start. See [the guide](./docs/guides/self-hosted-cloud-launchers.md#choosing-the-database).

- **Docker Compose, Kubernetes, or NixOS / ReproOS modules**.
- **Direct CLI Server**:

```bash
# 1. On the server: create an API key in a file that only you can read
(umask 077 && head -c 32 /dev/urandom | base64 > ~/ah-api-key)

# 2. Start the server with sign-in. It listens on 127.0.0.1:8080; an HTTPS
#    proxy on the same machine serves harbor.example.com and forwards to it.
#    It needs an ACP agent: goose on the PATH, or one you name with, for
#    example, --acp-agent-cmd "opencode acp"
AH_API_KEY_FILE=~/ah-api-key AH_DAEMON_ALLOWED_HOSTS=harbor.example.com \
  ah server start --rest-port 8080

# 3. On each workstation: copy the key file there, keep it private, and sign in
ah login --server https://harbor.example.com --api-key-file ~/ah-api-key
```

---

## Documentation

- **[User Documentation (`docs.agent-harbor.com`)](https://docs.agent-harbor.com)**: Comprehensive guides and CLI reference for every feature of Agent Harbor.
- **[Extending Agent Harbor (`docs.agent-harbor.com/extending`)](https://docs.agent-harbor.com/extending)**: Authoring guides for both humans and AI agents covering portable `--with` extensions (`extension.toml`), customizable workspace and task UI plugins (`plugin.toml`), the Task Orchestration & Embed SDKs, and custom agent, chat, and cloud adapters.
- **[Project Specifications](./specs)**: Agent Harbor follows a rigorous **spec-driven development** process. You can read the engineering specifications for every component in the [`specs/`](./specs) directory.

### Some Unique Things Agent Harbor Can Do

Beyond the headline features, it is the combination of many thoughtful engineering enhancements that makes Agent Harbor delightful to use every day:

- **[Consult web-only frontier models from the CLI (`ah ask`)](https://docs.agent-harbor.com/cli/commands/spec-and-implement)** — query authenticated browser sessions for **ChatGPT** (**Pro** and **Deep Research**) and **Gemini** (**Deep Think** and **Deep Research**) via `ah ask`, `--deep-research`, `--deep-think`, `--all`, and `--attach-bundle` directly from your terminal.
- **[Plan and implement entire software products from a single prompt (`ah research` → `ah spec` → `ah plan` → `ah implement`)](https://docs.agent-harbor.com/cli/commands/spec-and-implement)** — fan out across deep-research services to build and refine comprehensive **feature maps** (`ah research`), drive specifications and milestone plans to convergence with Pro / Deep-Think models (`ah spec`, `ah plan`), and execute the resulting multi-milestone campaign (`ah implement`) with parallel agents working on multiple computers.
- **[Run parallel adversarial cross-vendor code reviews (`ah review`)](https://docs.agent-harbor.com/cli/commands/review)** — cheap copy-on-write workspace isolation makes it practical to fan out multiple parallel review sessions across different vendors and models (e.g., Codex, Claude, Grok) and synthesize their findings.
- **[Automate desktop GUIs and browsers with live WebUI streaming and interaction](https://docs.agent-harbor.com/features/desktop-and-browser-automation)** — let agents drive full desktop environments and browsers while you watch recordings or interactively take over the agent's desktop GUI, browser, or native TUI directly through the Agent Harbor WebUI.
- **[Convert sessions from any agent to any other agent](https://docs.agent-harbor.com/cli/commands/session)** — hand off an active or recorded session between Claude Code, Codex, Grok, AntiGravity, or any other supported client while preserving conversation history and workspace state.
- **[Time-travel and fork sessions at any point — including mid-turn](https://docs.agent-harbor.com/features/time-travel)** — rewind an agent's timeline to any moment (even in the middle of a turn) and branch off while restoring both the exact agent session state and the on-disk filesystem state at that time.
- **[Cheaply fork sessions to fix discovered issues and migrate sessions across computers](https://docs.agent-harbor.com/cli/commands/session)** — agents can cheaply fork their own session to fix any discovered side issue in a prompt-cache-efficient way (reusing the warm conversation prefix and CoW workspace snapshot), and can migrate a running session to another computer with a single command (`ah agent command switch-os`) that transports both the session files and the filesystem state.
- **[Invoke Agent Harbor via a global shortcut or voice trigger words](https://docs.agent-harbor.com/features/voice-and-shortcuts)** — summon Agent Harbor from anywhere on your computer with a system-wide hotkey or listen for trigger words to rapidly launch new chats or tasks.
- **[Securely archive and search all your online chats across multiple accounts](https://docs.agent-harbor.com/features/online-chat-archive)** — continuously back up your web LLM chats across multiple accounts into an encrypted archive so your conversations remain yours to search forever.
- **[Automatically correct executed commands and auto-fix lint issues via the Active Proxy](https://docs.agent-harbor.com/features/active-proxy)** — intercept tool executions to fix mistyped commands and run linters/formatters automatically on produced files, sparing fix cycles for the LLM brain.
- **[Spawn cross-client, fleet-wide subagents with cross-host messaging](https://docs.agent-harbor.com/guides/workflows/delegated-tasking)** — abstract the notion of subagents so they are interoperable across different agent clients, can be spawned on remote computers, and can exchange messages across your entire fleet.
- **[Peek under the hood by inspecting all aspects of LLM traffic](https://docs.agent-harbor.com/features/active-proxy)** — examine exact prompts, system instructions, tool schemas, context window growth, cache hits, and per-turn token breakdowns to build a deeper understanding of how LLM agents work and what drives your costs.
- **[Customize the UI of every workspace or individual task](https://docs.agent-harbor.com/features/workspace-and-task-ui)** — leverage rich extensibility points (`--with` extensions, custom workspace panels, and task UI adapters) that allow the UI of every workspace or even an individual task to be customized by the agents themselves.
- **[Automatically pool and rotate LLM credentials](https://docs.agent-harbor.com/cli/commands/credentials)** — seamlessly fail over across multiple accounts and providers when an account hits a rate limit or token quota.
- **[Intercept and scrub secrets in flight (Outbound Secret Shielding)](https://docs.agent-harbor.com/features/secret-shielding)** — replace the `.env` values, private keys, and cloud tokens you declare with neutral placeholders in LLM requests and restore them on tool execution. Secret shielding is a help against accidental disclosure. It doesn't cover every launch or every request, so don't rely on it to keep a secret from a model provider.
- **[Let parallel agents bind the same localhost ports](https://docs.agent-harbor.com/features/sandboxing)** — e.g., ten concurrent agents all starting a dev server on `localhost:3000` without colliding, on Linux, macOS, and Windows alike.
- **[Automatically diagnose hung test suites and child processes](https://docs.agent-harbor.com/guides/workflows/long-horizon-tasks)** — inspect process trees and stack traces of stuck child processes and inject actionable diagnostics directly into the agent's next turn.
- **[Grant scoped, auditable `sudo` capabilities and dynamic domain egress rules](https://docs.agent-harbor.com/features/sandboxing)** — permit specific privileged commands or network domains without giving the agent unrestricted root or internet access.
- **[Steer agents directly from your editor or terminal multiplexer](https://docs.agent-harbor.com/editor-support)** — use native integrations for **CodeTracer**, **Neovim/Vim** (`ah editor install vim`), **VS Code**, **Emacs**, and **JetBrains**, or arrange multi-agent panes automatically in **tmux**, **zellij**, **iTerm2**, **Kitty**, **WezTerm**, **Ghostty**, and **Tilix**.

## Supported Agents, Protocols, and Trait-Based Integrations

Agent Harbor is architected around modular, trait-based interfaces in Rust, making it straightforward to swap or combine implementations across agents, filesystems, communication protocols, terminals, and clouds:

| Interface / Category                        | Supported Implementations                                                                                                                                                                |
| :------------------------------------------ | :--------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **CLI & IDE Coding Agents**                 | **Claude Code**, **OpenAI Codex**, **xAI Grok**, **GitHub Copilot**, **Cursor**, **Amp**, **OpenCode**, **Qwen Code**, **Goose**, **AntiGravity (`agy`)**                                |
| **Online Web LLMs & Cloud Coding Services** | **ChatGPT** (**Pro** & **Deep Research**), **Gemini** (**Deep Think** & **Deep Research**), **Claude Web**, **Grok Web**, **Codex Cloud**, **Cursor Cloud**, **GitHub Copilot Cloud**    |
| **Copy-on-Write Filesystems**               | **AgentHarborFS** (cross-platform FUSE, macOS FSKit & Windows WinFsp), **ZFS**, **Btrfs**, **APFS**, **ReFS**, **Git worktree** (fallback)                                               |
| **Sandbox & VM Isolation Backends**         | **Custom Cross-Platform OS Sandbox** (Linux, macOS, Windows), **QEMU/KVM**, **libvirt**, **Apple Virtualization / Tart / Lima / UTM**, **Hyper-V / WSL2**, **Docker**                    |
| **Conversational & Notification Channels**  | **Slack** (Socket Mode & Webhooks), **Telegram**, **WhatsApp**, **Matrix**, **Zulip**, **IRC**, **Email** (IMAP/SMTP & Maildir), **Real-Time Voice** (`ah voice`)                        |
| **Voice ASR / TTS / VAD Backends**          | **Whisper (local)**, **Sherpa-ONNX (streaming & offline ASR / TTS)**, local VAD & cloud voice pipelines                                                                                  |
| **Git Forges & Issue Trackers**             | **GitHub**, **GitLab**, **Linear**, local Markdown (`issues/*.md`) & Org-mode (`milestones/*.org`)                                                                                       |
| **Cloud VM & Cluster Provisioners**         | **AWS EC2**, **Google Cloud (GCE)**, **Microsoft Azure**, **Hetzner Cloud**, **DigitalOcean**, **Oracle Cloud (OCI)**, **OVHcloud**, **OpenStack**, **Kubernetes / KubeVirt**, **Nomad** |
| **Terminal Multiplexers & Emulators**       | **tmux**, **zellij**, **GNU Screen**, **iTerm2**, **Kitty**, **WezTerm**, **Ghostty**, **Tilix**, **Windows Terminal**                                                                   |
| **Editor & IDE Integrations**               | **CodeTracer**, **Neovim**, **Vim** (`ah editor install vim`), **VS Code**, **Emacs**, **JetBrains** ([`ide-plugins/`](./ide-plugins))                                                   |
| **Control Plane & Agent Protocols**         | **ACP** (Agent Client Protocol), **MCP** (Model Context Protocol with egress policing), **SPIFFE/SVID mTLS over QUIC**, **REST / SSE / WebSocket**                                       |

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

## 🤝 Contributing & License

We welcome contributions! Please see our `CONTRIBUTING.md` guide, [`docs/contributors/`](./docs/contributors/), and [How to Run the Test Suites](./docs/contributors/how-to-run-all-test-suites-to-fix-issues.md) for details on running tests, submitting issues, and opening pull requests.

This project is licensed under the **AGPL-3.0-only** license. You can find the full license text in the [`LICENSE`](./LICENSE) file.
