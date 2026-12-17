# Google Antigravity Remote Agents (Cloud) — Integration Notes

> **Last verified**: 2026-12-17 (pty observations); 2026-12-14 (hardware)
> **Evidence basis**: Live hardware probe on `agy 1.5.30` (Google AI Ultra, `m4`, 2026-12-14), official Antigravity docs (`antigravity.google/docs/remote-agents.md`, `plans.md`, `models.md`), and Agent Harbor source audit (`crates/ah-domain-types`, `crates/llm-api-proxy`).

## Overview

- **Web UI**: <https://antigravity.google.com>
- **Documentation**: <https://antigravity.google/docs/remote-agents>
- **CLI**: `agy --remote-agent` (requires Antigravity CLI `1.4.12+`; verified on `1.5.30`)
- **Eligible subscriptions**: Personal Google Accounts (`@gmail.com`) on **Google AI Pro** ($19.99/mo) or **Google AI Ultra** (rolling out gradually). **Not available** on Free, Google AI Plus, or business accounts (Google Workspace / Google Cloud / Gemini Enterprise).
- **Important distinction**: Remote Agents run in Google's cloud VMs; **Remote Control** (`agy --remote-control`) drives a session running on _your own_ local machine from a browser; **Connect over SSH** connects the Antigravity App to your own Linux host.

---

## Virtualized Hardware Specs

Google does **not** publish fixed VM specs and does **not** offer user-selectable machine tiers. The table below is **live-measured on 2026-12-14** via `agy --remote-agent` on a **Google AI Ultra** personal account:

| Resource                        | Live-Measured Value (2026-12-14)                                                                                                                                                                                      |
| ------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Hypervisor / VM**             | Full KVM microVM via **`cloud-hypervisor`** (hostname `devbox`)                                                                                                                                                       |
| **OS & Kernel**                 | **Ubuntu 24.04.5 LTS (Noble Numbat)** · `Linux 6.18.65 #1-DevBox SMP PREEMPT_DYNAMIC x86_64`                                                                                                                          |
| **CPU**                         | **2 vCPUs** (`Intel(R) Xeon(R) CPU @ 2.30GHz`, family 6 model 63, 2 cores × 1 thread, AVX2/FMA/AES; no additional cgroup CPU cap)                                                                                     |
| **RAM**                         | **8 GiB** (`7.8 GiB` visible, `7.3 GiB` available at idle; no additional cgroup memory cap)                                                                                                                           |
| **Swap**                        | **8.0 GiB** (`0 B` used at idle)                                                                                                                                                                                      |
| **Root disk (`/`, `/dev/vda`)** | **98 GB total · 85 GB free** (`8.1 GB` used, overlayfs)                                                                                                                                                               |
| **Ephemeral / shared mounts**   | `3.9 GB` `tmpfs` each on `/dev/shm`, `/run`, `/.vm`; `2.0 TB` `julesfs` virtiofs pool mounted at `/.vm/virtiofs`; read-only tool mounts at `/mnt/disks/antigravity_plugins` (219 MB) and `/mnt/disks/gcloud` (386 MB) |
| **GPU**                         | None (`no-gpu`)                                                                                                                                                                                                       |
| **Built-in browser**            | Cloud browser agent runs inside the VM (live view on desktop web/App)                                                                                                                                                 |
| **Uploaded file limits**        | `8 MiB` per file, `50` files / `100 MiB` per project, `2 GiB` account-wide (mounted at `/home/antigravity/upload`)                                                                                                    |
| **Lifecycle**                   | Fresh VM environment per new conversation; continues running while the user's machine is asleep or offline                                                                                                            |

**Remeasured 2026-12-16** (bundle pilot, same Ultra account, conversations on `agent-harbor/GuiAssert`
and `agent-harbor/isonim-gpui`): **4 vCPUs, 15 GiB RAM + 7 GiB swap**, the same 98 GB root overlay
(8.0 GiB used at start, so about 90 GiB free). The 2 vCPU / 8 GiB + 8 GiB swap figures above are
out of date; the fit tier `antigravity-ultra` (`ah cloud fit`, the Cloud-Fit Monitor) is 4 vCPU,
15 GiB RAM + 7 GiB swap and 90 GiB of free disk.

> Note the `julesfs` virtiofs mount — Antigravity Remote Agents run on the same evolved Google cloud sandbox infrastructure that previously powered Jules.

---

## Limits & Quota Mechanics

- **Model quota (does cloud draw down faster?):**
  - **No documented surcharge or multiplier** for Remote Agents vs. local sessions. Cloud conversations draw from the **same shared Antigravity plan quota** (5-hour rolling window + weekly cap, separated by model group: Gemini models vs. third-party Claude/GPT models), weighted by actual agent work (tokens, tool loops, model, and thinking effort).
  - **Indirect drawdown factor:** Remote Agents default to **Always proceed (Turbo)** permissions and support unattended `/swarm` parallel agent teams and scheduled cloud automations, so unattended loops can consume model quota faster per wall-clock hour than human-paced local sessions.
  - **Overages:** Paid Pro/Ultra users can enable **AI Credit Overages** (Google One AI credits billed at Gemini Enterprise consumption pricing).
  - **BYOK restriction:** Personal Gemini API keys (BYOK) apply to **local conversations only**; Remote Agents **always** draw from your Antigravity plan quota and plan model catalog.
- **Separate cloud compute quota ("Remote Agent Environment Time"):**
  - In addition to model quota, Google enforces a **separate daily cloud VM runtime allowance** (error when exceeded: _"You've used today's allowance of remote agent environment time"_).
  - Resets **daily at midnight Pacific Time (PT)**.
  - Exact hour caps are undocumented and scale dynamically by plan and backend capacity.
  - Exhausting environment time blocks new cloud VMs until midnight PT, but leaves your model quota intact for local sessions or Remote Control.

---

## Repository Adaptation & Environment Setup

Each new remote conversation starts in a fresh Linux environment (`/home/antigravity`) and adapts to attached resources as follows:

- **Attached resources:** GitHub repositories (via OAuth), Google Drive files/folders, and uploaded files (`/home/antigravity/upload`). No local workstation filesystem access.
- **Setup automation (two layers, run in order):**
  1. **Repository setup (`.agents/environment.json`)** — version-controlled in the GitHub repo:
     - `{"install": "<command>"}` plus optional `"terminals": [{"name": "<tab>", "command": "<command>"}]` for background dev servers/watchers.
  2. **Project setup script (`/home/antigravity/env-setup.sh`)** — bash script stored in project settings (Web/App **Project Settings > Environment > Setup script** or CLI `/projects` → Edit), run after `.agents/environment.json`.
  - Interactive `/env-setup` in any remote chat inspects attached repos/files, verifies install commands, and either opens a PR adding `.agents/environment.json` or saves the project setup script.
- **Secrets & credentials (global or per-project):**
  - **Network secrets** (preferred): never exposed inside the VM; the outbound proxy injects them only on HTTPS requests to allowlisted hosts (Bearer, custom header, Basic auth, cookie, or query param).
  - **Environment variables:** injected directly into the VM shell (`KEY=VALUE`).
  - Managed via Web/App **Settings > Environment** / **Project Settings > Environment** or CLI `/credentials` (masked panel; `/credentials list`, `/credentials delete <id>`).
- **Rules, skills, and plugins:**
  - Automatically loads `AGENTS.md`, `GEMINI.md`, and `.agents/skills/` from attached repos plus persistent `~/.gemini` rules and uploaded personal skills (up to 2 MiB / 100 files per skill).
  - Cloud Marketplace plugins (GitHub, Google Workspace, partner integrations) managed via Web/App **Customizations > Marketplace** or CLI `/plugin` (`/plugin list`, `/plugin disconnect`).
  - Local-only MCP servers, local plugins, and local-only skills are **not** available in remote sessions.
- **Permissions:** Separate from local settings; presets are `proceed-in-sandbox` (Request Review / Default) and `always-proceed` (Turbo, default for Remote Agents). `auto` execution mode is not yet supported on Remote Agents.

---

## Multi-Repository Support

- **Yes — native multi-repository projects.** A single Remote Agents project can attach **multiple GitHub repositories** (plus Google Drive files and uploaded files), and every conversation in that project clones and mounts all connected repositories into the same cloud workspace.
- **Owner restriction:** All **private** repositories attached to a single project must belong to the **same GitHub user or organization owner**. Working across private repositories owned by different GitHub users/orgs requires separate projects.

---

## Launch & Management Surfaces

| Surface                                    | Capabilities                                                                                                                                                                                                                                                                                                                                                                                                            | Gaps / Limitations                                                                                                                                                                                                       |
| ------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Antigravity CLI (`agy --remote-agent`)** | Start (`agy --remote-agent`, `--project`, `--new-project`), resume (`-c`, `--conversation=<id>`, `/resume`), manage projects/resources/setup script (`/projects`), manage secrets (`/credentials`), manage cloud plugins (`/plugin`), configure remote mode/permissions (`/config`, `/permissions`), run remote shell commands (`!` bash mode), monitor `/swarm board`, reference past remote chats (`@conversation:`). | **No headless print mode (`--print` unsupported)**; no `--conversation-path`; no `GEMINI_API_KEY`; no `/diff`, `/fork`, `/rewind`, `/btw`, or `/voice live`; no live app preview, Git review UI, or live browser viewer. |
| **Web UI (`antigravity.google.com`)**      | Full management: create/edit projects, attach repos/Drive/files, edit setup scripts & secrets, Marketplace plugins, interactive terminal tabs, Git Review Changes UI (stage/commit/push), live localhost web previews, live remote browser view, scheduled cloud automations, Swarm UI, archive view.                                                                                                                   | No public REST API for automation.                                                                                                                                                                                       |
| **Antigravity Desktop App**                | Switch composer runtime between **This Computer** and **Remote**; clone GitHub project setup between local and remote; interactive terminal, Git review, browser view, automations, Swarm UI.                                                                                                                                                                                                                           | No headless automation surface.                                                                                                                                                                                          |
| **Public REST API**                        | **None documented.** Internally `agy` speaks gRPC to `aicode.googleapis.com` (`google.gca.aicode.v1main.JetskiRemoteAgentProxyService`).                                                                                                                                                                                                                                                                                | Requires CLI (interactive PTY) or WebUI automation.                                                                                                                                                                      |

---

## Configuration Management & Version Control

| Setting / Artifact                                               | Version-Controlled in Git? | Where Stored / Managed                                                                      |
| ---------------------------------------------------------------- | -------------------------- | ------------------------------------------------------------------------------------------- |
| Repo install & background terminals (`.agents/environment.json`) | **Yes**                    | Committed in repository (recommended for teams; `/env-setup` can open a PR)                 |
| Instructions (`AGENTS.md`, `GEMINI.md`)                          | **Yes**                    | Committed in repository                                                                     |
| Repository skills (`.agents/skills/`)                            | **Yes**                    | Committed in repository                                                                     |
| Project setup script (`env-setup.sh`)                            | **No**                     | Account/project-scoped in Antigravity cloud (editable via Web, App, or CLI `/projects`)     |
| Project resource bindings (attached repos, Drive links, uploads) | **No**                     | Account/project-scoped (Web, App, or CLI `/projects`)                                       |
| Network secrets & env vars                                       | **No**                     | Account/project-scoped encrypted store (Web, App, or CLI `/credentials`)                    |
| Personal uploaded skills & cloud Marketplace plugins             | **No**                     | Account-scoped (Web, App, or CLI `/plugin`)                                                 |
| Scheduled cloud automations & remote permission presets          | **No**                     | Account/project-scoped (Web, App; remote permissions also in CLI `/config`, `/permissions`) |

---

## Agent Harbor Integration & WebUI Gap-Closing

### Through the Remote LLM Proxy (`RLP-AREQ9`)

`agy --remote-agent` and Antigravity Remote Control work under Agent Harbor's remote LLM proxy / held-login mode (`[llm-proxy] url = ...`) as specified by [RLP-AREQ9](../Remote-LLM-Proxy.md#rlp-areq9-agys-cloud-remote-agents-aicodegoogleapiscom-and-remote-control-rpcs-are-served-by-the-remote-proxy) and delivered by [2026-12-14-Agy-Remote-Proxy-Aicode.milestones.org](../../milestones/2026-12-14-Agy-Remote-Proxy-Aicode.milestones.org):

1. In held-login mode, `ah` places a placeholder OAuth token in `held-login-<id>` ([held_placeholder.rs](../../crates/ah-credentials/src/held_placeholder.rs)) and starts a loopback device relay ([relay.rs](../../crates/llm-api-proxy/src/remote/relay.rs)).
2. `aicode.googleapis.com`, where `agy --remote-agent` speaks gRPC over HTTP/2 (`google.gca.aicode.v1main.JetskiRemoteAgentProxyService`, `ManagementService`, `PredictionService`), is one of agy's provider hosts in `ANTIGRAVITY` ([agent.rs](../../crates/ah-domain-types/src/agent.rs)), so the relay forwards it to the proxy, which presents the login's refreshed Google access token in place of the placeholder. The admitted and refused methods are listed in [LLM-Request-Capture.md § Remote proxy service](../LLM-Request-Capture.md#remote-proxy-service-llm-api-proxy-serve-remote), "Path allowlist"; the proxy passes gRPC trailers (`grpc-status`, `grpc-message`) through and forwards `te: trailers`.
3. Remote Control's `/v1internal:listInstances`, `:connectInstance` and `:proxyCommand` are admitted on the Cloud Code hosts; credential-minting, device-revocation, web-push and settings-write methods stay refused.
4. **CA rotation.** `aicode.googleapis.com` joined the proxy CA's name constraints with RLP-AREQ9. A proxy whose CA predates it keeps serving agy's Cloud Code hosts and answers a `CONNECT` to `aicode.googleapis.com` with `remote_proxy_ca_rotation_required` until the operator runs `llm-api-proxy serve-remote rotate-ca` on the proxy host and updates each device's pinned `caSha256` (in the fleet, dotfiles `config/llm-proxy.json`).
5. **Scope.** A login Google never granted `https://www.googleapis.com/auth/aicode` (signed in with an agy older than the Remote Agents feature) is refused on `aicode.googleapis.com` with `remote_proxy_google_login_scope_missing`; sign in again with a current agy and re-import it on the proxy host ([Remote-LLM-Proxy-Google-Logins.md](../Remote-LLM-Proxy-Google-Logins.md), "Scopes").
6. **Voice.** agy's bidirectional voice and live-input RPCs (`StreamVoice`, `StreamAudioTranscription`, `PredictionService/BidiGenerateContent`) are served full duplex: the proxy streams a gRPC request's HTTP/2 DATA frames upstream as they arrive, so each answer reaches agy while it is still sending (M3 of [2026-12-14-Agy-Remote-Proxy-Aicode.milestones.org](../../milestones/2026-12-14-Agy-Remote-Proxy-Aicode.milestones.org)). Until a proxy's CA is rotated, `"agy"` in `[llm-proxy] direct-agents`, or `ai --no-ah agy --remote-agent`, still bypasses the proxy.

<!-- cspell:words CENV -->

### `agy --remote-agent` as a pty (CENV-M8)

Agent Harbor applies environments, launches, follows and lands Antigravity tasks by driving the
interactive CLI in a pty ([Cloud-Environments.md § Antigravity's `CloudService`](../Cloud-Environments.md#antigravitys-cloudservice)).
What Track G (`arch:cloud-e2e-pilot`, agy 1.5.30 to 1.5.32 on m4, 2026-12-16) observed and the
driver relies on:

- The footer reads `? for shortcuts … remote · <project> · <model> · <effort> · N task(s) · /tasks`;
  `esc to cancel` shows while a turn runs, but disappears while a background task runs.
- `/projects` lists `+ New project...` and each project (`● <name>`, the current one tagged
  `current`). Enter on a project offers _Switch to project_ and _Edit_; a switch asks
  `y Switch  n Cancel`. The project form has the tabs Name (prefilled from the working
  directory), Connections (`[ ]`/`[x] owner/repo` rows, only for owners with the
  `antigravity-for-github` App installed) and Setup Script (`Open in editor...`, which runs
  `$EDITOR`); ctrl+s saves.
- **Two agy CLIs of one login share one current project**: switching in one moves the other's
  view; the remote run continues and pushes.
- Without the App on a repository's owner, agy prompts with an `AccountChooser` URL carrying
  `connect=github` and cannot attach that owner's repositories.
- A message typed during a running turn is queued (`▸ <text>... (alt+m to send immediately)`).
- On agy 1.5.18 without a login (bare-002, 2026-12-17), `--remote-agent` opens "Welcome to the
  Antigravity CLI. You are currently not signed in." and a login-method menu.

Not yet captured, and assumed by the driver until a live canary run: how the CLI shows a remote
conversation's id, whether a remote conversation leaves a local `conversations/<id>.pb`, the
Escape/backspace handling of the project form's name field, and that ctrl+c twice leaves the CLI.

### Closing CLI Gaps via Agent Harbor WebUI Automation

- **What CLI covers today:** Interactive session launch (`--remote-agent -i`), project creation/editing (`/projects`), credentials (`/credentials`), cloud plugins (`/plugin`), permissions (`/permissions`), remote bash (`!`), and conversation resume (`--conversation`). Because `--print` is unsupported, CLI orchestration requires PTY/tmux driving.
- **Gaps best closed via Agent Harbor's browser-automation modules** (the Electron automation host (`electron-app/src/main/browser-automation/`), `specs/Browser-Automation/`, `ah browser` targeting `https://antigravity.google.com`):
  - **GitHub OAuth / Marketplace OAuth plugin linking** (browser OAuth flow)
  - **Scheduled cloud automations** management and authorization
  - **Git Review Changes UI** (inspecting/staging/pushing diffs without pulling locally) and **live app / browser previews**
  - **Personal skill folder uploads** (**Customizations > Skills**) and **archived conversation management**
  - **Account-level quota / environment-time diagnostics** when the CLI only exposes model quota percentages (`agy usage`)

---

## References

- [Antigravity Remote Agents docs](https://antigravity.google/docs/remote-agents)
- [Antigravity Working Remotely guide](https://antigravity.google/docs/learn/working-remotely)
- [Antigravity Plans & Quotas](https://antigravity.google/docs/plans)
- [Antigravity Models & BYOK](https://antigravity.google/docs/models)
- [AntiGravity.md](AntiGravity.md) — local GUI/CLI integration notes
