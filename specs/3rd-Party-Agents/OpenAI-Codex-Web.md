# OpenAI Codex Cloud (`chatgpt.com/codex`) — Integration Notes

<!-- cspell:words asenvcfg oaiproto CENV ASan libvterm cebp -->

> **Last verified**: 2026-12-14; the CLI surface re-read from the Codex source on **2026-12-15** (openai/codex `74d685f14c`)
> **Evidence basis**: Official OpenAI Codex documentation (`developers.openai.com/codex`, `chatgpt.com/codex`), `@openai/codex` CLI command surface, and 2026 published environment specs.
>
> This document describes OpenAI's **cloud-hosted asynchronous coding agent** (**Codex Cloud**), accessible at <https://chatgpt.com/codex>, the Codex desktop app, GitHub PR comments (`@codex`), and the `codex cloud` CLI subcommands. For the local CLI tool, see [OpenAI-Codex-CLI.md](OpenAI-Codex-CLI.md) and [Codex.md](Codex.md).

## Overview

- **Web UI**: <https://chatgpt.com/codex>
- **Documentation**: <https://developers.openai.com/codex/>
- **CLI**: `codex --cloud [--env <ENV_ID>]` and `codex exec --cloud [--env <ENV_ID>] "<prompt>"`. The `codex cloud` subcommands (`exec`, `list`, `status`, `diff`) and `codex apply` were **removed on 2026-12-02** (openai/codex `21e643d32e`, PR #65173); the CLI now refuses `cloud` and `apply` as root commands.
- **Eligible subscriptions**: **ChatGPT Plus** ($20/mo), **Pro** ($200/mo), **Business / Team**, **Enterprise**, **Edu**, and **Healthcare** (subject to workspace admin enablement). **Not included** on Free or Go plans.

---

## Virtualized Hardware Specs

Codex Cloud runs each task in an isolated, OpenAI-managed Linux sandbox VM (historically built on OpenAI's `universal` reference container image with common language toolchains preinstalled). Resources scale by ChatGPT plan tier:

| Plan Tier                                         | vCPUs       | RAM        | Disk       | Notes                               |
| ------------------------------------------------- | ----------- | ---------- | ---------- | ----------------------------------- |
| **ChatGPT Plus / Edu Plus**                       | **2 vCPUs** | **8 GiB**  | **8 GiB**  | Standard per-task cloud VM          |
| **ChatGPT Pro / Business / Enterprise / Edu Pro** | **4 vCPUs** | **16 GiB** | **32 GiB** | Higher compute/storage headroom     |
| **ChatGPT Enterprise (custom)**                   | Custom      | Custom     | Custom     | Custom high-spec profiles available |

- **GPU:** None.
- **Lifecycle & state recovery:** Each new task boots an ephemeral workspace cloned from the **published environment snapshot**. Saved VM states remain recoverable for up to **7 days** after the last turn or task resume (legacy container caches used a 12-hour TTL).
- **Typical task duration:** 1–30 minutes (subject to plan execution timeouts).

---

## Limits & Quota Mechanics

- **Does cloud draw down limits faster?**
  - **No separate VM compute surcharge.** Codex Cloud is bundled into eligible ChatGPT subscriptions and draws from your **shared Codex / ChatGPT plan usage allowance** (rolling 5-hour & weekly rate limits, plus optional purchased credits on eligible plans).
  - **Indirect drawdown factor:** Autonomous multi-step cloud loops (especially parallel tasks or best-of-N attempts) consume significantly more tokens/work units than single-turn chat, drawing down your shared Codex budget faster if run heavily.
  - **Auxiliary automations:** Automated PR auto-review safety checks do not deduct from standard active coding limits; active coding tasks (`Code` / `Ask` / `codex cloud exec`) do.

---

## Repository Adaptation & Environment Setup

Codex Cloud organizes setup around **published Cloud Environments** rather than cold-installing from scratch on every task:

- **Assisted Environment Creation & Snapshotting:**
  - When creating an environment in the Web UI (or desktop app), Codex inspects your selected repositories, identifies toolchains/lockfiles, proposes install/setup commands (e.g., `npm ci`, `pip install`, `cargo fetch`), verifies the build, and lets you **publish** the environment.
  - Publishing saves a prepared filesystem snapshot; subsequent tasks clone from that baseline for fast startup.
  - _(Legacy environments separated a `setup` script run on cold build from a `maintenance` script run on cached containers up to 12 h; modern environments use Codex-assisted setup + published snapshots.)_
- **Measured on 2026-12-16 (CODEX-M1 notes; Track G's live run on `cebp-nim-libvterm`):**
  - A configuration's `install_script` is stored but does not run in threads started with
    `codex exec --cloud --env <ENV_ID>`: six threads on two configurations, with and without an
    attached repository, showed no trace of it. Publishing through `POST
/v1/environment-configs/{id}/draft/approve` builds no container; `approve/begin` answers
    "asynchronous approval requires an onboarding environment", so setup runs only in the web
    app's onboarding thread, whose container snapshot the approval promotes. Whether that thread
    runs privileged is not yet measured.
  - The thread's agent user (`agent`, home `/home/agent`) has no root and no `sudo`. It cannot
    create `/nix` or any other root-owned path, so a Nix store under `/nix/store` exists only if
    the image or a privileged setup phase made it.
  - The published network policy and working directory do apply: `disabled` arrives as
    `/etc/codex/network-policy.json` with no egress rules (requests get 403 from the proxy), a
    restricted allowlist admits its hosts (Codex adds `www.<host>`), and `cwd` holds.
- **Network access & private connectivity:**
  - Configurable outbound proxy with toggleable internet access during agent execution (defaulting to restricted execution after setup to reduce prompt-injection / exfiltration risk).
  - Built-in package-registry presets (PyPI, npm, crates.io, Go proxies) plus custom domain allowlists.
  - Supports connecting to private internal resources via **Tailscale VPN**.
- **Secrets & vaults:**
  - **Network secrets:** Placeholder values are exposed in the VM; OpenAI's outbound proxy substitutes the real secret only on HTTPS requests to allowlisted endpoints.
  - **Personal Vaults:** Team environments can pull per-user credentials from each member's Personal Vault without embedding secrets in shared templates.
- **Custom instructions (`AGENTS.md`):**
  - Hierarchical Markdown instructions loaded automatically: global (`~/.codex/AGENTS.md`), repo root (`AGENTS.md`), and nested subdirectories (`AGENTS.md` / `AGENTS.override.md`), concatenated up to `32 KiB` (`project_doc_max_bytes`) with closer files overriding higher ones.

---

## Multi-Repository Support

- **Yes — supported at the Cloud Environment level.**
  - A Codex Cloud environment can link and check out **multiple repositories** (via connected GitHub or GitLab accounts), placing primary and secondary repositories together inside the same isolated task workspace so the agent can coordinate cross-repo changes.

---

## Launch & Management Surfaces

| Surface                                               | Capabilities                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                      | Gaps / Limitations                                                                                                           |
| ----------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| **Codex CLI (`codex --cloud`, `codex exec --cloud`)** | Starts a thread on Codex Cloud (interactive, `exec`, resume) in a saved environment (`--env <ENV_ID>`) or in the base environment `asenvcfg_base` with the working directory's repositories as overrides. Talks to `https://codex-cloud-backend.chatgpt.com` (`oaiproto.codex_app_server_backend.ThreadService`: `Prewarm`, `AddUserMessage`, `ListThreads`, `ReadThread`, `ListTurns`, `ListItems`, `InterruptTurn`, `ArchiveThread`, `Attach`) with the ChatGPT login. Lists saved environments through `GET /v2/environment-configs?scope=user | workspace&omitDraft=true`(versioned configs:`versionRevision`, `latestReadyVersionId`, `status` `ready`/`pending`/`failed`). | No environment create, edit or publish; no diff or apply (removed 2026-12-02). |
| **Web UI (`chatgpt.com/codex`)**                      | Full management: create/publish/edit Cloud Environments, link GitHub/GitLab repos, configure network proxy/allowlists/Tailscale/secrets, submit `Code` or `Ask` tasks, stream live logs, review diffs, click **Create Pull Request**.                                                                                                                                                                                                                                                                                                             | No public REST API for environment CRUD or task submission.                                                                  |
| **GitHub PR comments (`@codex`)**                     | Mention `@codex <instruction>` in a GitHub PR thread to trigger follow-up analysis or commits.                                                                                                                                                                                                                                                                                                                                                                                                                                                    | GitHub PR context only; not suitable for greenfield tasks or environment management.                                         |
| **Codex Desktop App**                                 | Create/manage cloud environments and dispatch/monitor cloud tasks alongside local threads.                                                                                                                                                                                                                                                                                                                                                                                                                                                        | GUI only.                                                                                                                    |

---

## Configuration Management & Version Control

| Setting / Artifact                                                                                                 | Version-Controlled in Git? | Where Stored / Managed                                            |
| ------------------------------------------------------------------------------------------------------------------ | -------------------------- | ----------------------------------------------------------------- |
| Agent instructions (`AGENTS.md`, `AGENTS.override.md`)                                                             | **Yes**                    | Committed in repository (root and nested directories)             |
| Repo skills / build scripts referenced by setup                                                                    | **Yes**                    | Committed in repository (if setup script calls an in-repo script) |
| Cloud Environment definitions (`ENV_ID`, linked repos, base image, setup/maintenance scripts, published snapshots) | **No**                     | Account/workspace-scoped in `chatgpt.com/codex` Web UI / App      |
| Outbound network policy, domain allowlists, Tailscale config                                                       | **No**                     | Account/workspace-scoped in Web UI                                |
| Network secrets & Personal Vault entries                                                                           | **No**                     | Account/workspace-scoped encrypted store in Web UI                |

> **Best practice for version control:** Check a reproducible bootstrap script (e.g., `scripts/codex-setup.sh`) into git and configure the Web UI environment setup to invoke it, keeping only environment IDs, repo bindings, network rules, and secrets in the Web UI.

---

## Agent Harbor Integration & WebUI Gap-Closing

- **Thread API for task execution:** the CLI's cloud threads run over the ThreadService above, so a launch is `codex exec --cloud --env <ENV_ID>` or, without the CLI, the same RPCs with the ChatGPT login (as `ah-claude-cloud` does for Claude Code). A thread's activation reports the branch, origin and commit it works on (`GitInfo`); how its changes reach GitHub since `apply` was removed is to be measured (CENV-M0).
- **Tasks through Agent Harbor (CENV-M7):** `ah cloud codex launch <env>` runs `codex exec --cloud --json --env <ENV_ID>` and returns once the turn is admitted; `ah cloud status|send|land --service codex <thread>` read the thread through the ThreadService's native gRPC (`ReadThread`, `ListTurns`, `ListItems` on `codex-cloud-backend.chatgpt.com`, envelopes as in `codex-rs/cloud-client`, read at openai/codex `f7105da`), resume it through the CLI, and land its completed file changes as a patch bundle ([Cloud-Environments.md](../Cloud-Environments.md) § The `CloudService` trait and the registry). `codex exec --json` prints `thread.started` before it submits the prompt and `turn.started` once the turn is admitted, so a launcher waits for the latter.
- **Environment writes over HTTPS:** create, edit and publish run against `codex-cloud-backend.chatgpt.com` with the Codex CLI login, without the page ([Browser-Automation/Codex.md](../Browser-Automation/Codex.md) § Environment operations; `ah cloud codex env`).
- **Safety filter on readback:** a thread whose text discussed memory faults (`SIGSEGV`, `ASan`) was blocked by Codex's safety filter, and the CLI could not read back the completed thread or its diff (Track G, 2026-12-16). A follower must report such a block as its own state, not as a missing or failed thread. The status of such a refused read was not captured; Agent Harbor classifies a `permission_denied` or `failed_precondition` read, or a turn failed with Codex's `cyber_policy` error, as blocked by its safety wording until CENV-M0 records it.
- **WebUI automation layer for remaining gaps** (`crates/cloud-automation-core`, `crates/cloud-providers/src/codex.rs` (`CodexAdapter`), `specs/Browser-Automation/Codex.md`, `ah browser` targeting `https://chatgpt.com/codex`):
  - **Driving the onboarding thread** that runs setup and snapshots its container (not yet mapped).
  - **Configuring network allowlists, Tailscale, and Network Secrets / Personal Vault entries.**
  - **Clicking "Create Pull Request"** directly from the cloud diff view , and inspecting full real-time container setup logs when a snapshot build fails.

---

## References

- [OpenAI Codex documentation](https://developers.openai.com/codex/)
- [Codex Cloud Web UI](https://chatgpt.com/codex)
- [OpenAI-Codex-CLI.md](OpenAI-Codex-CLI.md) — local CLI integration notes
- [specs/Browser-Automation/Codex.md](../Browser-Automation/Codex.md) — Agent Harbor browser automation spec
- [crates/cloud-providers/src/codex.rs](../../crates/cloud-providers/src/codex.rs) — `CodexAdapter`
