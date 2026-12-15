# Google Jules Cloud — Integration Notes (Sunset / Superseded)

> **Last verified**: 2026-12-14
> **Status**: **READ-ONLY / WINDING DOWN.** Google announced the **Jules Turndown** on **2026-10-29**:
>
> - **2026-11-11**: Stopped accepting new work; transitioned to **read-only**.
> - **2026-12-31**: Permanent service shutdown (all Jules-internal settings, setup scripts, env vars, memories, scheduled tasks, and session logs disappear unless exported beforehand via `@google/jules` CLI).
> - **Replacement**: **Google Antigravity Remote Agents** — see [AntiGravity-Cloud.md](AntiGravity-Cloud.md) (whose cloud VMs mount `julesfs` under the hood).
>
> This document preserves the historical technical record for Agent Harbor's `GoogleJulesAdapter` (`crates/cloud-providers/src/jules.rs`).

## Overview

- **Website**: <https://jules.google.com> (read-only until 2026-12-31)
- **CLI**: `jules` (`npm install -g @google/jules`, `jules remote new/list/status/pull`)
- **REST API**: `https://jules.googleapis.com/v1alpha` (`X-Goog-Api-Key`, up to 3 API keys per account; `Sources`, `Sessions`, `Activities`)
- **Eligible subscriptions (prior to turndown)**: Google AI Free, **Google AI Pro** ($19.99/mo), and **Google AI Ultra** (Google One).

---

## Virtualized Hardware Specs (Historical)

| Resource                    | Documented / Observed Value                                                                                                  |
| --------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| **Environment type**        | Ephemeral Google-managed **Ubuntu Linux** cloud VM per task                                                                  |
| **Preinstalled toolchains** | Node.js, Bun, Python (`pip`, `poetry`, `uv`, `pyenv`), Go, Java, Rust                                                        |
| **CPU & RAM**               | Not publicly fixed (dynamically provisioned by Google Cloud)                                                                 |
| **Disk**                    | **20 GB** per task VM                                                                                                        |
| **GPU**                     | None                                                                                                                         |
| **Network**                 | Outbound internet access enabled for dependencies and integration tests                                                      |
| **Lifecycle**               | Ephemeral per task; validated custom setup scripts produced reusable **environment snapshots** to accelerate subsequent runs |

---

## Limits & Quota Mechanics (Historical)

Unlike Antigravity Remote Agents (which share 5-hour/weekly model quota plus a daily environment-time cap), Jules used a **separate daily task-count and concurrency pool** on a rolling 24-hour window:

| Plan Tier                            | Daily Tasks (Rolling 24h) | Concurrent Tasks |
| ------------------------------------ | ------------------------- | ---------------- |
| **Free / Base**                      | 15 tasks / day            | 3 concurrent     |
| **Jules in Pro** (Google AI Pro)     | 100 tasks / day           | 15 concurrent    |
| **Jules in Ultra** (Google AI Ultra) | 300 tasks / day           | 60 concurrent    |

- **Did cloud draw down local Gemini limits faster?** No — Jules tasks counted against their own separate daily task bucket rather than draining Gemini CLI or local quotas.

---

## Repository Adaptation, Multi-Repo & Version Control (Historical)

- **Repository adaptation:**
  - Automatically inferred simple setups or ran user-supplied **Bash setup scripts** after cloning, then saved a validated **environment snapshot** for reuse.
  - Loaded version-controlled **`AGENTS.md`** and `README.md` from the repository root.
- **Multi-repository support:**
  - **No native multi-repo sessions** — each Jules session/VM operated on **one GitHub repository** at a time. Workarounds required monorepos or cloning secondary repos inside the custom setup script.
- **Configuration management & version control:**
  - **In git:** `AGENTS.md` / `README.md`.
  - **Web UI / account-only (deleted at 2026-12-31 shutdown unless exported):** Custom Bash setup scripts, environment variables, environment snapshots, scheduled tasks, memories, and API keys.
- **Launch & management surfaces:**
  - Web UI (`jules.google.com`), `jules` CLI (`jules remote new --repo ... --session ... --parallel N`, `list`, `status`, `pull`), `v1alpha` REST API, and GitHub issue label (`jules`).

---

## Agent Harbor Integration Notes (Historical)

- **Parallel attempts** (`ah task cloud submit --agent jules-cloud --parallel N`):
  - With `parallel: N` (at most 5), Jules starts N sessions for the same task. `submitTask` returns all of them: `TaskSubmitResult.sessionIds` lists every session id (one entry when N is 1), and `sessionId` stays as the first for compatibility.
  - ☐ Not implemented (superseded by turndown): [the adapter returns one session id](../../issues/2026-12-04-jules-parallel-submission-returns-one-session-id-of-the-n-sessions-it-starts.org).
- **Migration:** Do **not** build new Agent Harbor workflows on `GoogleJulesAdapter` ([crates/cloud-providers/src/jules.rs](../../crates/cloud-providers/src/jules.rs)) or `cloud-jules`; target **Google Antigravity Remote Agents** ([AntiGravity-Cloud.md](AntiGravity-Cloud.md)) instead. Export any remaining Jules scripts/logs via `@google/jules` before **2026-12-31**.

---

## References

- [Jules docs & turndown notice](https://jules.google/)
- [AntiGravity-Cloud.md](AntiGravity-Cloud.md) — Google's successor cloud coding agent
- [crates/cloud-providers/src/jules.rs](../../crates/cloud-providers/src/jules.rs) — legacy `GoogleJulesAdapter`
