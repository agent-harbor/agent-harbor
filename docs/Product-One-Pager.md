# Agent Harbor — Technical & Executive One-Pager

Agent Harbor is an AGPL-licensed **sandboxed execution environment and orchestration layer** for the AI coding and specialist agents teams already use (`Claude Code`, `OpenAI Codex`, `xAI Grok`, `AntiGravity (agy)`, `GitHub Copilot`, `Cursor`, `Amp`, `OpenCode`, `Goose`).

It scales from a zero-ceremony local CLI wrapper for a single engineer up to a multi-host, cross-department control plane driving hundreds of concurrent agents across **Development, Marketing, Finance, and Legal**.

---

## Who It Is For

- **Individual Engineers & Terminal Power Users:** Prepend `ah` to any existing agent command (`ah claude`, `ah codex`, `ah agy`) to keep your native TUI, flags, and working directory while gaining OS kernel sandboxing, sub-second Copy-on-Write (CoW) workspaces, anti-halting supervision, and mid-turn time travel — locally, offline, and free.
- **Engineering Teams:** Let terminal power users stay in `tmux` while the rest of the team assigns work from Slack, GitHub, Linear, or email, answers prioritized blockers in the **Smart Inbox**, pools team subscriptions for automatic quota failover, and runs parallel adversarial multi-vendor code reviews (`ah review`) before human review.
- **Agentic Organizations & Regulated Enterprises:** Brief persistent **Manager and Executive Agents** with durable memory, scheduled tasks, deny-by-default inbound channel policies, per-department hard spend circuit breakers, wire-level **Outbound Secret Shielding**, and SOC 2 / ISO 27001 / OpenTelemetry audit trails — running either on **TEE hardware-isolated `agent-harbor.com`** or **100% self-hosted inside your perimeter**.

---

## Why Existing Setups Break at 5+ Agents (and How Agent Harbor Solves Each Bottleneck)

Running one interactive agent in an IDE or terminal is already solved by stock tools. The bottlenecks appear when you try to run **5 to 100+ concurrent sessions** across real repositories and multi-day horizons.

### 1. Why Agents Stop → Concrete Anti-Halting Engineering

Left unattended, standard CLI agents stall within minutes on interactive prompts, hung test suites, lint loops, or 5-hour subscription rate limits. Agent Harbor replaces manual babysitting with four concrete systems layers:

- **Dynamic & Static Binary Command Interception:** Rewrites CLI invocations in flight to disable pagers (`git`, `less`, `systemctl`), inject non-interactive flags, and prevent REPL or editor traps before they ever block a PTY.
- **Automated Stack-Trace & Process-Tree Inspection:** Detects deadlocks, hung network waits, and infinite loops in stuck child processes or test suites, captures stack traces and open socket states, and injects root-cause diagnostics directly into the agent's next turn.
- **Active Proxy Auto-Fixing & Loop Detection:** Intercepts tool calls to correct malformed commands and runs linters/formatters automatically on produced files in flight, sparing LLM turns.
- **Asynchronous Smart Inbox & Credential Rotation:** Pools multiple accounts and providers (`ah vault`) to fail over transparently when a subscription hits a quota wall, while routing only genuine architectural or policy questions to the human operator's **Smart Inbox** (web, desktop, mobile, Slack, email, or voice).

### 2. Why Agents Build the Wrong Thing → Spec-Driven Synthesis & Adversarial Multi-Vendor Review

Autonomous execution is only as good as the specification driving it and the verification gating it:

- **Direct Bridge to Web-Only Frontier Models (`ah ask`):** Queries authenticated browser sessions and API bridges for **ChatGPT (`Pro` and `Deep Research`)** and **Gemini (`Deep Think` and `Deep Research`)** directly from the CLI (`ah ask --deep-research`, `ah ask --deep-think`).
- **End-to-End Spec & Campaign Pipeline (`ah research` → `ah spec` → `ah plan` → `ah implement`):** Uses multi-provider deep research to synthesize exhaustive feature maps (`ah research`), refines specifications and milestone plans to convergence with Pro / Deep-Think reasoning (`ah spec`, `ah plan`), and executes multi-milestone campaigns across parallel computers (`ah implement`).
- **Parallel Cross-Vendor Code Review (`ah review`):** Because CoW snapshots take milliseconds, Agent Harbor fans out parallel adversarial reviews across different model families (e.g., Codex, Claude, and Grok) across 18 specialized review lenses (`Security-Execution-Boundaries`, `Test-Integrity`, `Concurrency`, `Goal-Adherence`) and synthesizes their findings before a human reviews the PR.

### 3. Why `git worktree` and Unsandboxed Local Runs Don't Scale → Sub-Second CoW Snapshots & Custom Cross-OS Sandboxing

Checking out five `git worktree` copies of a large Rust, C++, or TypeScript monorepo duplicates tens of gigabytes and forces five cold rebuilds — while two agents running `npm test` or `pkill` in parallel collide on ports and processes.

- **Sub-Second Copy-on-Write Workspaces (`AgentHarborFS`, `ZFS`, `Btrfs`, `APFS`, `ReFS`):** Creates isolated workspaces in milliseconds using native CoW filesystems or **AgentHarborFS** (our cross-platform CoW filesystem built on FUSE, macOS FSKit, and Windows WinFsp). Every parallel branch reuses warm `target/` and `node_modules/` caches without duplicating disk blocks or breaking relative paths.
- **Linux-Namespace-Like Session Isolation Across Linux, macOS, and Windows:** Built on Linux namespaces + Landlock + seccomp, macOS `AgentHarborFS` overlay + chroot + Seatbelt deny-by-default profiles, and Windows job objects + filesystem virtualization. Ten concurrent agents on the same workstation can bind `localhost:3000` and run integration suites simultaneously without port collisions or cross-session process killing — while still installing packages, running containers, and attaching debuggers inside the boundary.
- **Wire-Level Outbound Secret Shielding:** Credentials live in the proxy layer or are replaced in flight with synthetic placeholders before outbound HTTPS/TLS requests ever leave the sandbox; the agent process never needs raw production secrets in its context, and LLM providers never receive `.env` keys or tokens.
- **Published Sandbox Boundary:** We document what the sandbox stops and **what it doesn't stop** (explicitly mounted host paths, allowed egress domains, and authorized external service side channels), with human-readable policy files and a public benchmark repository so every performance and isolation claim is reproducible on your hardware.

### 4. Why Single-Machine vs. Cloud-Only Is a False Choice → Hybrid Fleet, Time Travel & Live Session Mobility

A single laptop thermal-throttles at 5–10 parallel builds, while cloud-only sandboxes charge a heavy markup and force slow cold-boot setup scripts on every task.

- **Enlist Any Machine in One Command (`ah login`):** Connect workstations, bare-metal build servers, Kubernetes nodes, and cloud VMs (AWS, GCP, Azure, Hetzner, DigitalOcean, OCI) over outbound-only **SPIFFE/SVID mTLS over QUIC** — no inbound firewall ports or VPNs required.
- **Mid-Turn Time Travel & Cache-Efficient Session Forking:** Rewind any agent's timeline to any tool boundary — restoring the agent conversation at that boundary and the workspace's CoW disk snapshot (files, not running processes or effects outside the workspace) — or cheaply fork a running session (reusing its warm prompt cache and disk snapshot) to fix a discovered side bug without derailing the main task.
- **Single-Command Cross-OS Session Migration (`ah agent command switch-os`):** Start an agent on your laptop or a $0.06/hr Linux runner while it reads code and edits files, then migrate the session and its version-controlled workspace state to a Windows or macOS M4 executor with one command only when it needs to run OS-specific builds and tests.
- **Cross-Agent Session Conversion (`ah session migrate`):** Hand off an active or recorded session between Claude Code, Codex, Grok, AntiGravity (`agy`), or OpenCode while preserving conversation history and workspace state whenever a provider rate-limits or goes down.

---

## Enterprise Governance, Security & Commercial Transparency

| Capability                                                | How Agent Harbor Implements It                                                                                                                                                                                                                                                                                     |
| :-------------------------------------------------------- | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Cryptographic Attribution & `.ahr` Evidence**           | Every command, terminal byte, and LLM request is recorded in the open `.ahr` format and bound to the authorizing SSO human principal and `[org]` role grant.                                                                                                                                                       |
| **Auditor Bundles & OTel / SIEM Streaming**               | Export SOC 2 / ISO 27001 control-mapped evidence packs, configure up to 7-year WORM retention, and stream native **OpenTelemetry (OTel)** and SIEM spans to Langfuse, Datadog, Splunk, or Grafana Tempo.                                                                                                           |
| **Deny-by-Default Inbound Channel Policies**              | Per-source quarantine, sandbox, and credential policies ensure an untrusted Slack message or prompt-injected email cannot trigger an unattended task with production credentials.                                                                                                                                  |
| **Hard Spend Circuit Breakers & Reconstructible Billing** | Declarative per-department and per-campaign caps admit no new turn of metered compute or tokens once a cap is reached (an admitted turn finishes, so spend can exceed a cap by at most the turns in flight); 30-minute idle auto-stop; every invoice reconstructs line-by-line from a versioned public price book. |
| **TEE Cloud or Full Self-Hosted Exit Hatch**              | `agent-harbor.com` runs inside **Trusted Execution Environments (TEEs)** so customer data and migrated credentials remain inaccessible to our team — and the single-server control plane ships in the open AGPL core so you can export your sessions, memory, and settings and self-host anytime.                  |

---

## Three Ways to Adopt Agent Harbor

1. **Change Nothing — Prepend `ah` (`ah claude`, `ah codex`, `ah agy`):** Keep your existing CLI workflow and native TUI; immediately gain local OS sandboxing, anti-halting supervision, and `.ahr` recording.
2. **Install & Enlist Your Fleet (`ah` / `ah login`):** Connect your laptop, build servers, and cloud VMs into a unified mesh controllable from the Terminal TUI (`ah tui`), Desktop App, WebUI (`agent-harbor.com`), Editor Plugins (CodeTracer, Neovim/Vim, VS Code, Emacs, JetBrains), Mobile PWA, Chat bridges, or Voice (`ah voice`).
3. **Self-Host inside Your Perimeter (`ah server start`):** Deploy via pre-baked cloud images (AWS AMI, GCP, Azure, Hetzner, DigitalOcean, OCI), Docker Compose, Kubernetes DaemonSets, or NixOS modules — routing all LLM egress through your existing security-approved internal proxy.
