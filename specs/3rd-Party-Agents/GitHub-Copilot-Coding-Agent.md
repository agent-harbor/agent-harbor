# GitHub Copilot Coding Agent (Cloud Agent) — Integration Notes

<!-- cspell:words CENV -->

> **Last verified**: 2026-12-14
> **Evidence basis**: Official GitHub documentation (`docs.github.com/en/copilot/...` — Copilot coding/cloud agent, `copilot-setup-steps.yml`, firewall, MCP, GitHub-hosted and ARC runners).
>
> This document describes GitHub's **cloud-based asynchronous coding agent** (also called **Copilot cloud agent**), which runs inside ephemeral GitHub Actions environments (or managed cloud sandboxes) and opens pull requests on GitHub. For the local CLI tool, see [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md).

## Overview

- **Web UI**: <https://github.com/features/copilot/agents> (plus Issues, Pull Requests, and Actions tabs on `github.com`)
- **Documentation**: <https://docs.github.com/en/copilot/concepts/agents/coding-agent/about-coding-agent>
- **CLI / API triggers**: GitHub REST/GraphQL APIs (assigning issues to `@copilot`), GitHub CLI (`gh`), Copilot CLI `/delegate`
- **Eligible subscriptions**: **GitHub Copilot Pro** ($10/mo), **Pro+** ($19/mo), **Business** ($19/user/mo), and **Enterprise** ($39/user/mo), with GitHub Actions enabled on the target repository.

---

## Virtualized Hardware Specs

Because Copilot coding agent executes on **GitHub Actions runners**, it is the **only major subscription cloud agent where hardware specs are explicitly documented and fully customizable** — including larger hosted runners, Windows runners, and self-hosted ARC clusters:

| Runner Type                                                               | vCPUs           | RAM                        | Disk (SSD)       | Notes                                                               |
| ------------------------------------------------------------------------- | --------------- | -------------------------- | ---------------- | ------------------------------------------------------------------- |
| **Default `ubuntu-latest` (public repos)**                                | **4 vCPUs**     | **16 GB**                  | **14 GB**        | Free/unlimited Actions minutes on public repos                      |
| **Default `ubuntu-latest` (private repos)**                               | **2 vCPUs**     | **8 GB** _(formerly 7 GB)_ | **14 GB**        | Consumes private repo Actions minutes                               |
| **Larger GitHub-hosted runners** (e.g., `ubuntu-4-core`, 8/16/32/64-core) | **4–64+ vCPUs** | **16–256+ GB**             | **Expanded SSD** | Selected via `runs-on:` in `copilot-setup-steps.yml` or org default |
| **Windows runners** (`windows-latest`)                                    | **2–4+ vCPUs**  | **8–16+ GB**               | **14+ GB**       | Supported via `runs-on: windows-latest`                             |
| **Self-hosted / ARC scale sets**                                          | User-defined    | User-defined               | User-defined     | Full access to private networks/registries/GPUs                     |

- **Lifecycle:** Ephemeral per-task runner environment; torn down after the task pushes its branch and updates/opens its draft PR.

---

## Limits & Quota Mechanics

Copilot coding agent draws from **two separate meters**:

1. **AI / Copilot billing (GitHub AI Credits / Premium Requests):**
   - GitHub meters Copilot coding agent sessions against your plan's **Copilot AI Credits / premium request allowance** (with pay-as-you-go overages where enabled; 1 GitHub AI Credit = $0.01 USD).
   - **Does cloud draw down faster than local?** Each autonomous cloud agent session consumes credits/requests per session turn and model multiplier (similar to local Copilot agent mode, not a hidden cloud surcharge, though autonomous multi-turn loops consume more than single-turn chat).
2. **Compute billing (GitHub Actions minutes):**
   - Because tasks run on GitHub Actions runners, setup and execution time consume your **GitHub Actions minutes** pool (free on public repos; metered on private repos, with larger-runner per-minute multipliers when using `ubuntu-4-core` or bigger).
   - Self-hosted / ARC runners avoid GitHub-hosted Actions minute consumption.

---

## Repository Adaptation & Environment Setup

GitHub offers the most CI-native, version-controlled adaptation pipeline:

- **Setup workflow (`.github/workflows/copilot-setup-steps.yml`):**
  - Must define a job explicitly named `copilot-setup-steps`.
  - Runs automatically before the agent starts: selects `runs-on:` (standard, larger, Windows, or self-hosted/ARC runner), checks out the repo, installs language runtimes/packages/databases, and seeds the workspace the agent inherits.
  - Organization owners can set default runners under **Org Settings > Code, planning, and automation > Copilot > Cloud** and control whether repos may override `runs-on`.
- **Custom instructions & agent profiles (version-controlled):**
  - `.github/copilot-instructions.md` and path-scoped `.github/instructions/*.instructions.md`.
  - Custom agent profiles (`.github/agents/*.agent.md`).
- **Outbound firewall & allowlist:**
  - Enabled by default to block arbitrary egress from agent shell commands and built-in tools; blocked requests are reported as warnings on the PR.
  - Configured in **Repository Settings > Code, planning, and automation > Copilot > Internet access** (toggle firewall, keep/drop GitHub's recommended allowlist, add custom hosts) or by appending domains via the Actions variable `COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS`.
- **MCP servers:**
  - Built-in **GitHub MCP** and **Playwright MCP** are enabled by default.
  - Additional custom MCP servers are configured as JSON in **Repository Settings > Copilot > Coding agent / MCP settings** (Web UI), and can be governed enterprise-wide via `managed-settings.json` (`allowedMcpServers` / `deniedMcpServers` in `.github-private`).
- **Secrets:** Supplied through GitHub Actions repository/environment secrets (e.g., `copilot` environment secrets).

---

## Multi-Repository Support

- **Single primary repository per task/PR, with cross-repo workarounds:**
  - Each Copilot coding agent run is anchored to **one GitHub repository** (where the issue/PR and Actions workflow execute).
  - **Cross-repository workarounds:**
    - Use **git submodules** or checkout/fetch secondary private repos inside `copilot-setup-steps.yml` using scoped tokens.
    - Supply cross-repo context via custom **MCP servers** (e.g., GitHub MCP with access to peer repos) or organization-level instructions/agent profiles.
    - Note that native PR creation still targets the single anchored repository per run.

---

## Launch & Management Surfaces

| Surface                                               | Capabilities                                                                                                                                                                             | Gaps / Limitations                                                                                                                                      |
| ----------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **GitHub REST / GraphQL API & `gh` CLI**              | Create/assign issues to `@copilot`, list/inspect Actions workflow runs & logs, read issue/PR comments, manage Actions variables/secrets (`COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS`). | Repository-level Copilot **MCP JSON config** and **Internet access / firewall UI toggles** are primarily Web Settings (limited/evolving REST coverage). |
| **Copilot CLI (`/delegate`) & VS Code / GitHub Chat** | Hand off local task to cloud agent (`/delegate <task>`), track status.                                                                                                                   | Hand-off surface; environment/firewall/MCP admin stays in repo files + GitHub Settings.                                                                 |
| **GitHub Web UI (`github.com`)**                      | Issue assignment, PR review/iteration (`@copilot` comments on PR), Actions log viewer, Repo/Org Copilot settings (MCP JSON, firewall allowlist, default runner policy).                  | Manual unless automated.                                                                                                                                |

---

## Configuration Management & Version Control

| Setting / Artifact                                                                                     | Version-Controlled in Git?              | Where Stored / Managed                           |
| ------------------------------------------------------------------------------------------------------ | --------------------------------------- | ------------------------------------------------ |
| Environment setup & runner selection (`.github/workflows/copilot-setup-steps.yml`)                     | **Yes**                                 | Committed in repository                          |
| Repo & path instructions (`.github/copilot-instructions.md`, `.github/instructions/*.instructions.md`) | **Yes**                                 | Committed in repository                          |
| Custom agent profiles (`.github/agents/*.agent.md`)                                                    | **Yes**                                 | Committed in repository                          |
| Enterprise MCP allow/deny policy (`managed-settings.json` in `.github-private`)                        | **Yes** (Enterprise)                    | Committed in org's `.github-private` repository  |
| Firewall domain additions (`COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS`)                              | **Scriptable** (via `gh variable set`)  | GitHub Actions repository variable               |
| Repo MCP JSON config & firewall on/off / recommended-list toggles                                      | **No**                                  | GitHub Repository Settings Web UI                |
| Org default runner policy & Copilot seat/enablement toggles                                            | **No**                                  | GitHub Organization / Enterprise Settings Web UI |
| Actions secrets (`copilot` environment)                                                                | **No** (write-only via `gh secret set`) | GitHub encrypted Actions secrets                 |

---

## Agent Harbor Integration & WebUI Gap-Closing

- **The shipped route** is `ah_cloud_sessions::copilot::CopilotService` (CENV-M6), described in
  [Cloud-Environments.md](../Cloud-Environments.md) § The Copilot cloud agent route: `ah cloud env
apply` commits the rendered `copilot-setup-steps.yml`, writes the Agents secret and the firewall
  variable through `gh`; `ah cloud --service copilot launch|status|land` runs `gh agent-task
create`, follows the session and lands its pull request's branch. The adapter below is retired by
  CENV-M10.
- **GitHub API / `gh` CLI primary path** (`crates/cloud-providers/src/copilot.rs`, `CopilotAdapter`):
  - Full task lifecycle works cleanly without browser automation: create/assign issues to `@copilot`, poll issue comments and Actions workflow runs, manage `COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS` and secrets via `gh` / GitHub API, and manage `.github/workflows/copilot-setup-steps.yml` directly in git.
- **WebUI automation layer for remaining gaps** (`crates/cloud-automation-core`, `specs/Browser-Automation/`, `ah browser` targeting `https://github.com`):
  - Configuring **Repository Copilot Settings** that lack stable REST endpoints (editing repo-level **MCP server JSON**, toggling the **Internet access / firewall** controls, or flipping **Org-level default runner / Copilot cloud agent enablement** policies).
  - Driving interactive GitHub Copilot web chat task delegation when issue creation is not desired.

---

## References

- [About GitHub Copilot coding agent](https://docs.github.com/en/copilot/concepts/agents/coding-agent/about-coding-agent)
- [Customizing the development environment (`copilot-setup-steps.yml`)](https://docs.github.com/en/copilot/how-tos/use-copilot-agents/coding-agent/customize-the-agent-environment)
- [GitHub-hosted runner specifications](https://docs.github.com/en/actions/reference/runners/github-hosted-runners)
- [GitHub-Copilot-CLI.md](GitHub-Copilot-CLI.md) — local CLI integration notes
- [crates/cloud-providers/src/copilot.rs](../../crates/cloud-providers/src/copilot.rs) — `CopilotAdapter`
