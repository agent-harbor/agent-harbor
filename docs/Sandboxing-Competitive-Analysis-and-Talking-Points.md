# Agent Harbor Sandboxing: Competitive Analysis & Marketing Talking Points

**Audience**: Product Marketing, Developer Relations, Sales Engineering, and Solutions Architecture  
**Target Purpose**: Positioning Agent Harbor against generic OS sandboxes (Bubblewrap, Firejail, Docker containers, and raw host execution) for autonomous AI coding agents.

> **What may be claimed today.** Interactive approval of file accesses is planned and not available yet. On Linux, the default `dynamic` mode hides credential directories but lets an agent write wherever the user may write. On Linux, only `static` mode confines writes to the workspace. On macOS, `/tmp`, `/var/folders` and `~/Library/Logs` stay writable in both modes. Do not present the default mode as protection of the host's files.

---

## 1. Executive Summary

Autonomous AI coding agents (such as Claude Code, OpenAI Codex, Goose, Gemini Code Assist, and Cursor) represent a fundamental shift in software development: they write code, execute shell commands, install packages, and invoke background tools autonomously.

Today, development teams face a severe dilemma:

- **Option A (Unrestricted Local Execution)**: The agent has ambient access to the developer's workstation. A single prompt injection, hallucinated `rm -rf`, or rogue curl command can exfiltrate SSH keys, wipe local databases, or compromise company credentials. Developers are forced to manually review every single tool call—destroying flow state and negating the productivity gains of delegation.
- **Option B (Generic Sandbox Tools like Bubblewrap, Firejail, or Docker)**: Generic sandbox tools were designed for single desktop apps (like Flatpak sandboxing a PDF viewer) or immutable cloud microservices. When applied to AI coding agents, they break essential developer workflows: package installations fail due to missing setuid/privilege escalation, snapshot rollbacks don't exist, and network isolation is a blunt instrument that breaks dependency fetches (`npm install`, `cargo fetch`).

**The Agent Harbor Advantage**: Agent Harbor is the first execution environment engineered specifically for autonomous AI agents. Rather than treating sandboxing as a static barrier, Agent Harbor provides **Secure-Dynamic Autonomy**—combining microsecond copy-on-write filesystem snapshots (AgentHarborFS), interactive syscall permission gating (planned), cgroups v2 resource ceilings, in-namespace dynamic DNS egress filtering, and scoped elevation brokers. With `static` mode, writes stay in the workspace. Network access can be switched off or, on Linux, limited to named domains.

---

## 2. The Problem with Generic Sandboxes (Bubblewrap, Firejail, Docker)

When evaluating alternatives, technical evaluators often ask: _"Why can't we just run our agent inside Bubblewrap (`bwrap`) or a Docker container?"_

Here is why conventional tools fail modern agentic development:

### 1. The "All-or-Nothing" Static Wall vs. Interactive Dynamic Approvals

- **The Generic Sandbox Limitation**: Tools like Bubblewrap only accept static, compiled cBPF rulesets up-front. If an agent attempts to inspect a file outside its pre-declared paths (e.g., reading project documentation or a global system header), the syscall is immediately killed (`EPERM` / `SIGKILL`). The agent fails, crashes, or halts.
- **Agent Harbor Solution**: Planned: **Secure-Dynamic Mode** backed by kernel `SECCOMP_RET_USER_NOTIF`. When an agent accesses an unapproved path, the access waits while the supervisor asks the developer, and after an approval the agent continues without restarting.

### 2. The Setup Tax & Slow Spin-up vs. Microsecond Instant Snapshots

- **The Generic Sandbox Limitation**: Docker containers and VM-based sandboxes require full container boots and initial setup runs. When an agent pollutes its environment or goes down a hallucinated rabbit hole, reverting requires destroying the container and re-running expensive setup scripts from scratch (5–15 minutes).
- **Agent Harbor Solution**: Agent Harbor integrates natively with Copy-on-Write (CoW) filesystem snapshot backends (AgentHarborFS, ZFS, Btrfs). Creating a fresh, isolated workspace snapshot takes **less than 10 milliseconds**. If an agent makes a mistake, developers use **Agent Time-Travel** to instantly rewind the workspace filesystem to its state before the command ran, branching off a new attempt in milliseconds.

### 3. Binary Network Isolation vs. Dynamic DNS & Brokered Egress

- **The Generic Sandbox Limitation**: Bubblewrap's network isolation is binary: either `--unshare-net` (complete disconnection from the internet) or ambient host networking. If disconnected, basic package downloads (`pip install`, `npm install`, `cargo fetch`) fail immediately. In practice, operators leave networking wide open, allowing prompt injections to exfiltrate company source code or API keys.
- **Agent Harbor Solution**: Agent Harbor deploys an **in-netns filtering DNS resolver** and dynamic nftables firewall sets (`toFQDN`). On Linux, egress can be put behind an allowlist: only the listed names resolve, and connections go only to the addresses they resolve to. With the network off, only the services the session itself needs are reachable, such as its model endpoint. As CDNs rotate IP addresses, the firewall dynamically tracks them. Runtime domain requests can be granted on-the-fly via the Egress Broker.

### 4. Broken Developer Tooling: Nested Tooling Wired by Hand

- **The Generic Sandbox Limitation**: Like every hardened sandbox, Agent Harbor's included, Bubblewrap runs the workload with `PR_SET_NO_NEW_PRIVS` and without capabilities, so setuid helpers such as `sudo` or `newuidmap` cannot gain privileges inside it. That is the right default, but Bubblewrap stops there. Whatever a nested container engine or VM needs (`/dev/fuse` for `fuse-overlayfs`, `/dev/kvm`, an identity that tools resolving `getpwuid` accept) must be assembled from individual flags for each tool, and a hand-written `--tmpfs /tmp` hides any socket or mount the caller placed under the host's `/tmp`.
- **Agent Harbor Solution**: Agent Harbor keeps the same hardening, because it is what stops a setuid binary from regaining privileges inside the sandbox, and turns what nested tooling needs into explicit, tested opt-ins. `--allow-containers` exposes `/dev/fuse`, and rootless Podman runs containers inside the sandbox (with `--cgroups=disabled` in a static-mode sandbox, whose cgroupfs stays read-only). `--allow-kvm` exposes `/dev/kvm`. The launcher maps the user's real UID and GID from outside the sandbox, plus a subordinate ID for the namespace root when `/etc/subuid` and `/etc/subgid` assign one. The private `/tmp` carries the sandbox's own mounts across it. Agents can run containerized integration tests, compilation toolchains and nested microVMs without root on the host, and a privileged command goes through the audited Sudo Broker instead of a setuid binary.

### 5. Lack of Host Resource Ceilings (Fork-Bombs & Memory Exhaustion)

- **The Generic Sandbox Limitation**: Bubblewrap provides **no cgroup management**. If an agent generates code with an infinite recursive fork (`:(){ :|:& };:`) or a build process that consumes 64GB of RAM, the host kernel locks up or triggers random OOM kills against the developer's IDE or desktop applications.
- **Agent Harbor Solution**: Agent Harbor dynamically provisions systemd cgroups v2 scopes (`pids.max`, `memory.max`, `memory.high`, `cpu.max`). Runaway processes are proactively throttled or killed within their isolated cgroup leaf without impacting the host OS. Clean teardowns utilize atomic `cgroup.kill`.

---

## 3. Head-to-Head Comparison Matrix

| Capability / Requirement                          | Unsandboxed Host                                        | Generic Bubblewrap (`bwrap`)      | Standard Docker Container               | **Agent Harbor Sandbox**                                                               |
| :------------------------------------------------ | :------------------------------------------------------ | :-------------------------------- | :-------------------------------------- | :------------------------------------------------------------------------------------- |
| **Primary Architecture**                          | Ambient Host Execution                                  | User Namespace CLI Wrapper        | OCI Container Engine                    | **In-House Native Kernel Architecture (`sandbox-core`)**                               |
| **Workspace Startup Overhead**                    | 0 ms (raw host)                                         | 50–200 ms (static mounts)         | 2–10 seconds (daemon spawn)             | **< 10 ms (CoW Snapshot)**                                                             |
| **Interactive Dynamic Permission Gating**         | ❌ None                                                 | ❌ Unsupported (Static cBPF only) | ❌ Unsupported                          | 🚧 Planned (`SECCOMP_RET_USER_NOTIF`)                                                  |
| **Time-Travel & Instant Rollback**                | ❌ Git reset only (loses uncommitted files & processes) | ❌ None                           | ⚠️ Slow (`docker commit` / rebuild)     | ✅ **Yes (CoW Snapshots + Session Recording Branching)**                               |
| **Network Egress Control**                        | ❌ Full ambient network                                 | ❌ Binary (all or loopback only)  | ⚠️ Static IP/port rules via bridge      | ✅ **In-Netns DNS Filtering + Dynamic nftables (`toFQDN`) + Egress Broker**            |
| **Cloud Metadata Protection (`169.254.169.254`)** | ❌ Exposed to prompt injection                          | ❌ Exposed if network is on       | ⚠️ Requires custom iptables on host     | ✅ Blocked with the network off; on Linux, an allowlist limits egress to named domains |
| **Cgroups v2 Resource Ceilings**                  | ❌ None                                                 | ❌ None (zero cgroup integration) | ✅ Available via Docker flags           | ✅ **Native cgroups v2 (pids, memory, cpu, swap throttling)**                          |
| **Rootless Nested Containers (`podman`)**         | ✅ Allowed                                              | ⚠️ Hand-wired (`/dev/fuse`, ...)  | ⚠️ Requires privileged Docker-in-Docker | ✅ **Supported (`--allow-containers`, `/dev/fuse`, subuid mapping)**                   |
| **Audited Scoped Privilege Escalation**           | ❌ Ambient `sudo` (high risk)                           | ❌ Broken (capabilities dropped)  | ❌ Container root != host root          | ✅ **Supported via Sudo Broker (on-the-fly human approval + audit log)**               |
| **Cross-Platform Parity**                         | Local OS                                                | Linux only                        | Heavy on macOS/Win (VM overhead)        | ✅ **Unified CLI & Engine across Linux, macOS, and Windows**                           |

---

## 4. Elevator Pitches for Key Audiences

### For the VP of Engineering / CTO (Security + Velocity Pitch)

> _"Engineering teams want to unleash autonomous AI agents, but security teams are terrified of giving LLMs root access to developer laptops and corporate source code. Traditional sandboxes like Docker or Bubblewrap force developers to choose between crippled tools that can't build software or loose permissions that expose sensitive secrets. Agent Harbor solves this by providing copy-on-write workspaces in a sandbox that hides credential directories and can switch the network off or limit it to approved domains. In static mode, agents work autonomously and cannot write outside their workspace."_

### For Developer Productivity / Platform Leads (Workflow Pitch)

> _"Stop forcing developers to manually review every single command an AI agent wants to run. With Agent Harbor, the agent runs in an isolated, high-performance sandbox that starts in milliseconds. If an agent takes a wrong turn, developers time-travel and branch the session back to a working state. It turns AI coding agents into true 'fire-and-forget' teammates."_

### For Enterprise Security & Compliance Officers (Threat Model Pitch)

> _"Agent Harbor enforces defense-in-depth against prompt injection and malicious package dependencies. Our sandbox architecture uses cgroups v2 resource ceilings to limit what a runaway process can take from the host, can keep cloud metadata endpoints (169.254.169.254) and the local network out of reach by switching egress off or limiting it to approved destinations, isolates sensitive directories like `~/.ssh` and `~/.aws`, and routes all privileged commands through an audited human-in-the-loop Sudo Broker. Sessions can be recorded, so a reviewer can replay what the agent did in the terminal."_

---

## 5. Objection Handling & FAQs

### Q1: "Can't we just run our agent inside a Docker container or devcontainer?"

**Answer**: Containers are great for deployment, but they make terrible interactive developer sandboxes for agents:

1. **Startup & Setup Tax**: Spinning up and configuring a container for each small agent task takes 10 to 60 seconds, and installing heavy language toolchains can take minutes. Agent Harbor snapshots an existing pre-warmed workspace in under 10 milliseconds.
2. **Missing Interactive Gating**: If an agent inside Docker needs access to a file outside the container, the operation fails outright. Agent Harbor plans a dynamic mode that pauses the agent and lets the user grant access without restarting.
3. **No Rollback for Tool Mistakes**: If an agent corrupts its workspace inside a container, you have to recreate the container from scratch. Agent Harbor provides instant CoW rewinds.

### Q2: "Why did Agent Harbor build an in-house sandbox engine instead of standardizing on Bubblewrap?"

**Answer**: Bubblewrap was designed as a lightweight sandbox for desktop applications (like sandboxing Evince or Flatpak apps), not for interactive AI developer agents.

- Bubblewrap lacks **cgroups v2** (making fork-bombs and memory exhaustion impossible to prevent natively).
- Bubblewrap leaves nested container builds (like `podman` or `docker-rootless`) to flags wired by hand: it sets `PR_SET_NO_NEW_PRIVS`, as Agent Harbor does, so nothing inside can elevate, and exposes no `/dev/fuse` unless asked. Agent Harbor's `--allow-containers` is a tested setup for them.
- Bubblewrap has **no syscall notification mechanism** (`SECCOMP_RET_USER_NOTIF`), making interactive on-demand path approval impossible.
  Agent Harbor's custom engine directly orchestrates Linux namespaces, seccomp notify loops, and cgroups v2 to give agents developer autonomy; on Linux in static mode the host's files outside the workspace stay read-only.

### Q3: "Does Agent Harbor work on macOS and Windows as well as Linux?"

**Answer**: Yes. While generic Linux tools like Bubblewrap and Firejail are strictly Linux-only, Agent Harbor delivers a consistent CLI ([`ah sandbox`](../specs/CLI/sandbox.md)) and isolation abstraction across all major platforms:

- **Linux**: Linux namespaces, cgroups v2, dynamic seccomp-bpf, and nftables DNS filtering.
- **macOS**: Apple Seatbelt SBPL profiles, EndpointSecurity monitoring, and FSKit/AgentHarborFS integration.
- **Windows**: Windows Job Objects, restricted tokens, and WinFsp filesystem virtualization.
