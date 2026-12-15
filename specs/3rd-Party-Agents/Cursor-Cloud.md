# Cursor Cloud Agents — Integration Notes

> **Last verified**: 2026-12-14
> **Evidence basis**: Official Cursor documentation (`cursor.com/docs`, Cloud Agents API / Environments API, `.cursor/environment.json`), CLI documentation (`agent` / `cursor-agent`), and observed VM benchmarks (clearly noted where not formally SLA-pinned).
>
> This document describes Cursor's **Cloud Agents** (formerly _Background Agents_), running in isolated cloud microVMs accessible via <https://cursor.com/agents>, the Cursor IDE, the Cursor CLI (`-c` / `--cloud` / `&`), and the Cloud Agents & Environments REST APIs. For the local CLI tool, see [Cursor-CLI.md](Cursor-CLI.md).

## Overview

- **Web UI**: <https://cursor.com/agents> (dashboard: <https://cursor.com/dashboard/cloud-agents>)
- **Documentation**: <https://cursor.com/docs/agent/overview>
- **CLI**: `agent` / `cursor-agent` (`-c` / `--cloud`, `& <prompt>` handoff)
- **REST APIs**: Cloud Agents API (`https://api.cursor.com/v0/agents`) and **Environments API** (Beta)
- **Eligible subscriptions**: Paid Cursor plans (**Pro**, **Pro+**, **Ultra**, **Teams**, **Enterprise**); excluded from Free/Hobby plans.

---

## Virtualized Hardware Specs

Cursor runs each Cloud Agent inside an isolated **Firecracker-class Linux microVM** (Ubuntu base). Cursor does not guarantee fixed public hardware numbers via an SLA, and standard tiers do not expose arbitrary VM-size pickers, though community VM probes report:

| Resource               | Typical / Observed Allocation (as of 2026-12-14)                                                 |
| ---------------------- | ------------------------------------------------------------------------------------------------ |
| **Virtualization**     | Isolated cloud microVM (Firecracker-based, Ubuntu Linux)                                         |
| **CPU**                | **~4 vCPUs** _(observed; not SLA-pinned)_                                                        |
| **RAM**                | **~16 GB** (~14 GB available to user space) _(observed; not SLA-pinned)_                         |
| **Disk**               | **Up to ~126 GB ephemeral storage** _(observed; not SLA-pinned)_                                 |
| **GPU**                | None                                                                                             |
| **Snapshot retention** | Saved environment snapshots are automatically purged after **30 days** without a start or resume |

---

## Limits & Quota Mechanics

- **Does cloud draw down limits faster?**
  - **No separate VM, memory, or build compute fee.** Cursor includes the cloud VM runtime and environment pre-warm "Builds" at **no extra infrastructure cost**.
  - **Model-rate billing:** Cloud Agents consume your **plan's included usage pool first**, then bill on-demand at the **API token rate of the selected model** (governed by a dashboard spend cap that Cursor requires you to configure so unattended runs cannot run away).
  - **Indirect drawdown factor:** Autonomous multi-turn tool calls, test loops, and parallel Cloud Agents burn tokens faster than single-threaded interactive editing.
- **Concurrency limits:** Bounded by plan-level concurrent active cloud agent limits (e.g., ~8 concurrent cloud agents on Pro, scaling higher on Teams/Enterprise).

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

| Surface                                                | Capabilities                                                                                                                                                   | Gaps / Limitations                                                                                         |
| ------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------- |
| **Cloud Agents REST API (`api.cursor.com/v0/agents`)** | Programmatically spawn cloud agents with prompts, post follow-ups, check status, fetch logs/PRs (authenticated via Cursor API key from `cursor.com/settings`). | API key must be created in Web Dashboard; some interactive review/snapshot recovery flows remain Web-only. |
| **Environments API (Beta)**                            | Programmatic `CREATE`, `LIST`, `READ`, `UPDATE`, `DELETE` of cloud environments, trigger builds, and manage scoped secrets.                                    | Beta surface; stale snapshot resets occasionally require Web Dashboard intervention.                       |
| **Cursor CLI (`agent` / `cursor-agent`)**              | Launch cloud runs (`agent -p --cloud "..."`, `-c`, or `& <prompt>` prefix in interactive sessions).                                                            | Full task/environment management and rich diff inspection still rely on API or Web UI.                     |
| **Web UI (`cursor.com/agents`) & Cursor IDE / Mobile** | Full visual management: launch/monitor agents, inspect diffs, create PRs, manage dashboard environments, secrets, spend limits, force-rebuild stale snapshots. | Manual unless driven by Agent Harbor browser automation.                                                   |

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
- [crates/cloud-providers/src/cursor.rs](../../crates/cloud-providers/src/cursor.rs) — `CursorClaudeAdapter`
