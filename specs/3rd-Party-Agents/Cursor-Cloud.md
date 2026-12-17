# Cursor Cloud Agents — Integration Notes

<!-- cspell:words CENV -->

> **Last verified**: 2026-12-14. Virtualized hardware was live-measured on **2026-12-15**.
> **Evidence basis**: Official Cursor documentation (`cursor.com/docs`, Cloud Agents API / Environments API, `.cursor/environment.json`), CLI documentation (`agent` / `cursor-agent`), and a live hardware probe on **2026-12-15** (`grok cloud send --model grok-4.7` from unified `grok 2.0.21`, launched from `m4`; account display SuperGrok Heavy with unified billing; private repo `github.com/zah/grok-cloud-hw-probe`; agent `bc-caeb5905-553e-4dbd-995b-f2df9a483a70`, status `FINISHED`, no pull request). Figures carried forward from 2026-12-14 are labeled as prior documentation.
>
> This document describes Cursor's **Cloud Agents** (formerly _Background Agents_), running in isolated cloud microVMs accessible via <https://cursor.com/agents>, the Cursor IDE, the Cursor CLI (`-c` / `--cloud` / `&`), the unified Grok CLI (`grok cloud send`), and the Cloud Agents & Environments REST APIs. Grok Build cloud agents use this same managed VM. For the local Cursor CLI, see [Cursor-CLI.md](Cursor-CLI.md). For the local Grok Build CLI, see [Grok-Build.md](Grok-Build.md).

## Overview

- **Web UI**: <https://cursor.com/agents> (dashboard: <https://cursor.com/dashboard/cloud-agents>)
- **Documentation**: <https://cursor.com/docs/agent/overview>
- **CLI**: `agent` / `cursor-agent` (`-c` / `--cloud`, `& <prompt>` handoff). Unified Grok CLI: `grok cloud send --model <model>` (verified on `grok 2.0.21`, whose `--version` line also reports public `1.0.112`).
- **REST APIs**: Cloud Agents API (`https://api.cursor.com/v0/agents`; a public beta also documents `/v1/agents`) and **Environments API** (Beta). The 2026-12-15 probe used `grok cloud send`, not this HTTP API.
- **Eligible subscriptions**: Paid Cursor plans (**Pro**, **Pro+**, **Ultra**, **Teams**, **Enterprise**); excluded from Free/Hobby plans. The unified X Subscription includes this VM once the account is signed in to the Grok Build / Cursor product. The 2026-12-15 probe account displays **SuperGrok Heavy** with unified billing and was signed in through cursor.com.

---

## Virtualized Hardware Specs

Cursor's published environment page describes an isolated Linux microVM and does not publish exact CPU, memory, or disk numbers. Standard tiers do not expose a VM-size picker (2026-12-14 documentation; the picker was not remeasured on 2026-12-15). Published docs call the VM Firecracker-class. The table below is **live-measured on 2026-12-15** by one managed cloud agent, `grok cloud send --model grok-4.7`, agent `bc-caeb5905-553e-4dbd-995b-f2df9a483a70` (`https://cursor.com/agents/bc-caeb5905-553e-4dbd-995b-f2df9a483a70`). The run's `get` record says source `CLI`, model `grok-4.7`, status `FINISHED`, repo `github.com/zah/grok-cloud-hw-probe`, branch `main`, `prUrl` null. Grok Build cloud agents and Cursor Cloud Agents are this VM.

| Resource                        | Live-Measured Value (2026-12-15)                                                                                                                                                                                                                                                                                                                   |
| ------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Hypervisor / VM**             | Full KVM. `systemd-detect-virt` printed `kvm`. `lscpu` reports hypervisor vendor `KVM` and virtualization type `full`. Hostname `cursor`. `/sys/class/dmi/id/sys_vendor`, `product_name`, and `product_version`, and `/sys/hypervisor/type`, are absent, so the guest supplied no DMI product name.                                                |
| **OS & Kernel**                 | `Linux cursor 6.12.115+ #1 SMP PREEMPT_DYNAMIC Mon Dec 14 20:34:02 UTC 2026 x86_64 GNU/Linux`. `/etc/os-release` was not read, so this probe does not name a distro. The Ubuntu base remains the 2026-12-14 documentation.                                                                                                                         |
| **CPU**                         | **4 vCPUs** (`nproc` 4, online 0–3). `Intel(R) Xeon(R) Processor`, GenuineIntel, family 6, model 143, stepping 8, 1 thread per core, 4 cores per socket, 1 socket. `lscpu` printed no CPU MHz line. The only speed figure it printed was 4800.00. Caches: L1d 192 KiB (4 instances), L1i 128 KiB (4), L2 8 MiB (4), L3 105 MiB (1). One NUMA node. |
| **RAM**                         | **MemTotal 16,387,312 kB** (15.6 GiB). `free -h` prints `15Gi` total. At probe time MemAvailable was 5,065,228 kB (`free -h`: 10Gi used, 4.2Gi free, 4.8Gi available). That available figure is occupancy during the probe.                                                                                                                        |
| **Swap**                        | **0** (`SwapTotal` 0 kB; `free -h` swap `0B`)                                                                                                                                                                                                                                                                                                      |
| **Root disk (`/`, `/dev/vdc`)** | **254G** ext4 (`df -h`: 7.0G used, 247G available, 3% at probe time)                                                                                                                                                                                                                                                                               |
| **Other mounts**                | `shm` tmpfs **1.0G** at `/dev/shm` (0 used)                                                                                                                                                                                                                                                                                                        |
| **GPU**                         | Not probed                                                                                                                                                                                                                                                                                                                                         |
| **Selectable specs**            | Not remeasured. Prior documentation (2026-12-14): standard tiers have no VM-size picker.                                                                                                                                                                                                                                                           |
| **Lifecycle**                   | Snapshot retention was not remeasured. Prior documentation (2026-12-14): saved environment snapshots are purged after **30 days** without a start or resume.                                                                                                                                                                                       |

The 2026-12-14 row recorded ~4 vCPUs, ~16 GB with ~14 GB described as usable, and ~126 GB of ephemeral disk. This probe measures 4 vCPUs, MemTotal 15.6 GiB, and a 254G ext4 root.

---

## Limits & Quota Mechanics

- **Does cloud draw down limits faster?**
  - **No separate VM, memory, or build compute fee.** Cursor includes the cloud VM runtime and environment pre-warm "Builds" at **no extra infrastructure cost**. The 2026-12-15 probe was one `grok-4.7` turn on the included weekly pool. The probe recorded no separate VM-hour charge. Published docs still describe no VM-hour price.
  - **Model-rate billing:** Cloud Agents consume your **plan's included usage pool first**, then bill on-demand at the **API token rate of the selected model** (governed by a dashboard spend cap that Cursor requires you to configure so unattended runs cannot run away). On the unified plan, a first-party model such as `grok-4.7` draws that shared pool the same way a local turn on that model does. Longer runs, parallel agents, and larger contexts spend the pool faster because they spend more tokens.
  - **Indirect drawdown factor:** Autonomous multi-turn tool calls, test loops, and parallel Cloud Agents burn tokens faster than single-threaded interactive editing.
- **Concurrency limits:** Bounded by plan-level concurrent active cloud agent limits (e.g., ~8 concurrent cloud agents on Pro, scaling higher on Teams/Enterprise). These caps were not remeasured on 2026-12-15.

---

## Repository Adaptation & Environment Setup

Cursor has the **strongest version-controlled environment configuration** among subscription cloud agents via **`.cursor/environment.json`** plus snapshot/Dockerfile builds:

- **Base image strategies (configured in `.cursor/environment.json` or Dashboard/Environments API):**
  1. **Default Ubuntu image + `install` script** (e.g., `"install": "npm install"`).
  2. **Custom `Dockerfile` (`build`):** Specifies `build.dockerfile` and `build.context` (paths relative to `.cursor/`; Cursor advises **not** using `COPY . .` because it mounts the live repo checkout separately). Uses Docker layer caching.
  3. **Prebuilt container image (`image`):** Pulls a maintained external image.
  4. **Saved disk snapshot (`snapshot`):** Boots from a pre-warmed snapshot (`"agentCanUpdateSnapshot": true` allows the agent to refresh snapshots; snapshots expire after 30 days idle).
- **Resolution precedence:** Saved personal/team dashboard environments are checked first, falling back to the repository's `.cursor/environment.json` for single-repo runs.
- **Rules, skills & MCP:** Loads repository `.cursor/rules/` (`.mdc`), `AGENTS.md`, and configured MCP servers (with scoped MCP permissions).
- **Network & security:** Configurable network egress restrictions, proxied git remote access (GitHub/GitLab app), and automatic secret redaction.
- **Secrets:** Intentionally omitted from `.cursor/environment.json` for safety; configured via the **Cursor Dashboard Secrets tab** or the **Environments API** (up to 1,000 secrets per environment; reserved keys like `CURSOR_SANDBOX` cannot be overridden) and injected as runtime env vars.

---

## Multi-Repository Support

- **Yes — first-class large-scale multi-repo environments.**
  - Cursor's multi-repo environments (building on multi-root workspaces) can bundle **up to 300 repositories** into a single unified Cloud Agent environment.
  - A single Cloud Agent session can check out, edit, and run tests across multiple dependent repositories simultaneously, with secrets scoped to specific repositories inside the environment.

---

## Launch & Management Surfaces

| Surface                                                | Capabilities                                                                                                                                                                                                                                                                                                   | Gaps / Limitations                                                                                                                                                                                                                                |
| ------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Cloud Agents REST API (`api.cursor.com/v0/agents`)** | Programmatically spawn cloud agents with prompts, post follow-ups, check status, fetch logs/PRs (authenticated via Cursor API key from `cursor.com/settings`).                                                                                                                                                 | API key must be created in Web Dashboard; some interactive review/snapshot recovery flows remain Web-only.                                                                                                                                        |
| **Environments API (Beta)**                            | Programmatic `CREATE`, `LIST`, `READ`, `UPDATE`, `DELETE` of cloud environments, trigger builds, and manage scoped secrets.                                                                                                                                                                                    | Beta surface; stale snapshot resets occasionally require Web Dashboard intervention.                                                                                                                                                              |
| **Cursor CLI (`agent` / `cursor-agent`)**              | Launch cloud runs (`agent -p --cloud "..."`, `-c`, or `& <prompt>` prefix in interactive sessions).                                                                                                                                                                                                            | Full task/environment management and rich diff inspection still rely on API or Web UI.                                                                                                                                                            |
| **Unified Grok CLI (`grok cloud`)**                    | `grok cloud send --model <model> -m "..."`, plus `list`, `get`, and `transcript`. Verified on unified `grok 2.0.21` on 2026-12-15. `send` needs a git repo whose branch is on the remote and a trusted folder (`grok --trust`). Omitting `--model` on 2.0.21 returned 404 `Model name is not valid: "custom"`. | The stable Nix CLI line (`grok 1.0.112`) has no `cloud` subcommand. The OIDC bearer from `grok login` is not a dashboard user API key: `GET https://api.cursor.com/v1/models` with that bearer returned 401 `Invalid User API Key` on 2026-12-15. |
| **Web UI (`cursor.com/agents`) & Cursor IDE / Mobile** | Full visual management: launch/monitor agents, inspect diffs, create PRs, manage dashboard environments, secrets, spend limits, force-rebuild stale snapshots.                                                                                                                                                 | Manual unless driven by Agent Harbor browser automation.                                                                                                                                                                                          |

---

## Configuration Management & Version Control

| Setting / Artifact                                              | Version-Controlled in Git?   | Where Stored / Managed                                                                               |
| --------------------------------------------------------------- | ---------------------------- | ---------------------------------------------------------------------------------------------------- |
| Environment definition (`.cursor/environment.json`)             | **Yes**                      | Committed in repository (install command, snapshot ID, custom image/Dockerfile reference, terminals) |
| Custom `Dockerfile` (`.cursor/Dockerfile` or referenced path)   | **Yes**                      | Committed in repository                                                                              |
| Rules & agent instructions (`.cursor/rules/*.mdc`, `AGENTS.md`) | **Yes**                      | Committed in repository                                                                              |
| Multi-repo dashboard environments & pre-warmed snapshots        | **Partial** (API-scriptable) | Managed via Web Dashboard or Environments API (snapshot state is cloud-side, 30-day TTL)             |
| Secrets & environment variables                                 | **No**                       | Cursor Dashboard Secrets tab or Environments API                                                     |
| Spend limits, API keys, GitHub/GitLab app linkage               | **No**                       | Cursor Web Dashboard (`cursor.com/settings`, `cursor.com/dashboard/cloud-agents`)                    |

---

## Agent Harbor Integration & WebUI Gap-Closing

- **`ah cloud --service cursor` (CENV-M5):** environments are applied, and agents launched,
  followed, messaged and landed, through the Cloud Agents API v1 (`/v1/environments`,
  `/v1/agents`), with `grok cloud send` as the launch route without an API key. The routes, the
  status mapping and the error codes are in [Cloud-Environments.md § Cursor](../Cloud-Environments.md#cursor).
- **API + CLI primary path:**
  - Unlike early 2026 (when Cursor Cloud was browser-only), Agent Harbor can now use the **Cloud Agents API (`api.cursor.com/v0/agents`)**, **Environments API**, and CLI `--cloud` / `&` flags for most launch, follow-up, status polling, and environment CRUD workflows.
- **WebUI automation layer for remaining gaps** (`crates/cloud-automation-core`, `crates/cloud-providers/src/cursor.rs` (`CursorClaudeAdapter`), `specs/Browser-Automation/`, `ah browser` targeting `https://cursor.com/agents` and `https://cursor.com/dashboard/cloud-agents`):
  - **Initial Cursor API key generation** (`cursor.com/settings`) and **GitHub/GitLab App OAuth authorization**.
  - **Billing / hard spend-limit configuration** (required before Cloud Agents can run).
  - **Forcing fresh environment rebuilds / clearing stale snapshots** when `.cursor/environment.json` or Dockerfile changes are shadowed by cached dashboard snapshots.
  - **Fallback task launch/monitoring** when a user's subscription relies on browser session cookies rather than a minted `CURSOR_API_KEY`.

---

## References

- [Cursor Agent Overview](https://cursor.com/docs/agent/overview)
- [Cursor Cloud Agents Web UI](https://cursor.com/agents)
- [Cursor-CLI.md](Cursor-CLI.md) — local CLI integration notes
- [Grok-Build.md](Grok-Build.md) — local Grok Build CLI; cloud agents share the VM measured above
- [crates/cloud-providers/src/cursor.rs](../../crates/cloud-providers/src/cursor.rs) — `CursorClaudeAdapter`
