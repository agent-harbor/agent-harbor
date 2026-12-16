# Cloud Environments, Tasks and Monitoring Across Services

<!-- cspell:words CENV CPAF environmens devshell Antigravity agy Grok -->

**Status:** ☐ Proposed 2026-12-15, **not approved**. Every requirement below waits for the
operator's approval; nothing is implemented. Drafted by
`nixos-ci-bare-002:cloud-env-orchestration@agy-cloud-mgr` for operator request R74
([ledger](../milestones/2026-11-05-Operator-Requests-Ledger.milestones.org)). The plan is
[2026-12-15-Cloud-Environments.milestones.org](../milestones/2026-12-15-Cloud-Environments.milestones.org).

## Overview

Agent Harbor runs coding tasks in the managed cloud VMs that come with the subscriptions it
drives. Five services are in scope on 2026-12-15:

| Service                               | Subscription                             | Detailed notes                                                                    |
| ------------------------------------- | ---------------------------------------- | --------------------------------------------------------------------------------- |
| Claude Code cloud                     | Claude Pro, Max, Ultra, Team, Enterprise | [Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md)                         |
| Codex cloud                           | ChatGPT Plus, Pro, Business, Enterprise  | [OpenAI-Codex-Web.md](3rd-Party-Agents/OpenAI-Codex-Web.md)                       |
| Cursor cloud agents (also Grok Build) | Cursor paid plans; X unified             | [Cursor-Cloud.md](3rd-Party-Agents/Cursor-Cloud.md)                               |
| GitHub Copilot cloud agent            | Copilot Pro, Pro+, Business, Enterprise  | [GitHub-Copilot-Coding-Agent.md](3rd-Party-Agents/GitHub-Copilot-Coding-Agent.md) |
| Antigravity remote agents             | Google AI Pro, Ultra                     | [AntiGravity-Cloud.md](3rd-Party-Agents/AntiGravity-Cloud.md)                     |

This spec defines one model for all five: an **environment** is declared once in the user's
workspace and rendered into each service's own configuration; its software comes from a
**Reprobuild workspace bundle**; a **task** is launched, followed and landed through one surface
whatever service runs it. Claude Code is the service that exists today
([Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md), CLD-AREQ1 to CLD-AREQ23); this spec
generalizes what CLD built instead of building four more silos beside it. Private artifacts in
setup are [Cloud-Private-Artifact-Fetch.md](Cloud-Private-Artifact-Fetch.md) (CPAF-AREQ1 to
CPAF-AREQ3); this spec uses it and does not restate it.

## Authoritative Requirements

### CENV-AREQ1: Environments are configured on every service from one declaration `[status:proposed]`

_Source: operator, 2026-12-15 (R74):_ "Agent Harbor needs to gain the ability to configure
environments, launch and monitor cloud tasks as specified in its specs."

A workspace declares each cloud environment once. Agent Harbor creates the environment on each
service and account the declaration names, and updates it when the declaration changes, with no
manual step in a service's UI except a sign-in or consent that the service reserves for a person.

_Why:_ five services keep their environment settings in five different places (a web form, a
committed file, a workflow, a project setting); kept by hand they drift apart.

_Observed by:_ for each service, an environment applied from a declaration is used by a new task,
which reports the declared setting from inside the VM; after one declared value changes and is
applied again, a new task reports the new value and every other value unchanged; `ah cloud env
status` reports no drift for either.

### CENV-AREQ2: The environment's software comes from a Reprobuild bundle `[status:proposed]`

_Source: operator, 2026-12-15 (R74):_ "Our intended model of setting up cloud environmens is
through the developed bundle mechanism of reprobuild." A **non-negotiable constraint**: the
means is named.

A declared environment names a Reprobuild bundle selection (a project, variant, repo-set or
repository). The service's setup step restores that bundle, fetching it as CPAF specifies, and a
task then starts inside the selection's dev shell without evaluating, building or cloning
anything the bundle carries.

_Why:_ the bundle is the measured route that fits a setup step's few minutes (reprobuild-pm
`spec/Workspace-Bundles.md` §12); per-service install scripts duplicate it and drift.

_Observed by:_ on each service, a fresh task in the environment runs a command from the
selection's primary dev shell and a `repro build` of a selected project that runs no producer.

### CENV-AREQ3: One surface launches, follows and lands a task on any service `[status:proposed]`

_Source: operator, 2026-12-15 (R74)._

One launcher starts a task on any service in a configured environment, records it in one
registry (CLD-AREQ1's, extended with the service), and one lander brings its result to the
repository's landing branch under the repository's rules (CLD-AREQ9's, extended to pull requests
and patches). Each service's sessions are also ACP agents (CLD-AREQ20).

_Why:_ an operator managing hundreds of sessions (CLD-AREQ21) cannot use a different tool per
service.

_Observed by:_ the same `ah cloud launch` invocation, differing only in `--service`, starts a task
in the canary repository on each service; `ah cloud list --json` lists all of them; `ah cloud
land` lands each one's result.

### CENV-AREQ4: One state model and one attention list across services `[status:proposed]`

_Source: operator, 2026-12-15 (R74), "monitor cloud tasks"; extends CLD-AREQ2, CLD-AREQ4 and
CLD-AREQ21 to every service._

Every service's task is mapped onto CLD-AREQ2's fixed states, from what the service reports, and
unresolved work from every service appears in `ah cloud attention`. A state a service cannot
report is shown as unknown, never guessed.

_Why:_ level-triggered attention works only if no service's sessions are invisible to it.

_Observed by:_ a fixture of each service's status answers maps to the expected states; a task
waiting for input on any service is listed by `ah cloud attention --json` until answered.

### CENV-AREQ5: A launch is refused where the selection does not fit `[status:proposed]`

_Source: operator, 2026-12-15 (R74):_ "We also need to know which of our repos/projects actually
fit in the limited hardware specs of the cloud environments."

Before an environment is applied or a task launched, Agent Harbor compares the selection's
measured needs (bundle size unpacked, and peak disk and memory of a clean build, an incremental
build and the tests) with the hardware of the service and plan tier. A selection that does not fit
is refused naming the resource and both figures; one with no measurement is allowed with a
warning.

_Why:_ a 21 GiB Nix half on a 14 GB Copilot runner or an 8 GiB Codex Plus VM fails late and
silently (Workspace-Bundles §11).

_Observed by:_ with the fit baseline of Track B (reprobuild-pm
`Measurements/2026-12-15-Workspace-Cloud-Fit-Baseline.json`), applying a selection the baseline
marks too large for a service refuses with the figures; one that fits is applied.

### CENV-AREQ6: Non-goal: Jules and Devin `[status:proposed]`

Google Jules (read-only since 2026-11-11, shut down on 2026-12-31) and Devin (no subscription in
use) are not supported. Their adapters, setup scripts and agent types are removed.

_Why:_ code for a service that is gone or unused is cost with no user.

_Observed by:_ no `jules` or `devin` service, agent type or setup script exists in the tree.

## Design

### Layers

Serves: CENV-AREQ1, CENV-AREQ2, CENV-AREQ3.

```
.agents/cloud-environments.toml        declaration (workspace, committed, no secrets)
        │ render (per service)
        ▼
rendered environment                   setup text, committed files, secret names, network hosts
        │ provision (per service: API, CLI, commit, or browser automation)
        ▼
binding (registry)                     service, account, environment id, rendered digest
        │ launch / follow / land  (CloudService trait; ACP agent per service)
        ▼
task records (registry)                CLD-AREQ1 record + service
```

- **The declaration** is provider-neutral: what to restore, what to attach, what the task may
  reach, which secrets exist by name.
- **render** is a pure function from the declaration (plus the CPAF access fragment) to a
  service's artifacts. It writes no service state, so it is tested hermetically with golden
  files per service.
- **provision** is CPAF's provision operation, extended from "setup script and secret" to the
  whole environment. It is the only layer that touches a service.
- **The binding** records which rendered digest each service environment carries, so `ah cloud
env status` reports drift without opening a browser, and `apply` changes nothing when the
  digest is unchanged. Unchanged digests matter: on Claude Code and Codex any change to the setup
  text rebuilds the environment's cache.

### The declaration

Serves: CENV-AREQ1, CENV-AREQ2, CENV-AREQ5.

`.agents/cloud-environments.toml` in the workspace (or repository) that owns the environment:

```toml
[environment.reprobuild]
bundle    = { selector = "reprobuild", family = "devshell-reprobuild" }   # CPAF family
repos     = ["metacraft-labs/reprobuild", "metacraft-labs/reprobuild-pm"]  # attached to tasks
network   = { level = "limited", hosts = ["devshells.example.com"] }       # beyond package registries
secrets   = ["ARTIFACT_READER"]                                            # names only
on-start  = ["repro hooks ensure --vcs"]                                   # per session, after restore

[environment.reprobuild.services]
claude  = { accounts = "all", name = "ah-reprobuild" }
codex   = { accounts = ["pro-1"] }
cursor  = {}
copilot = { repo = "metacraft-labs/reprobuild", runs-on = "ubuntu-latest" }
antigravity = { project = "reprobuild" }
```

CPAF's artifact families (create, upload, access) are declared in the same file, under
`[family.<name>]` exactly as CPAF's `.agents/cloud-artifacts.toml` shows (decision CENV-D5). The
file never holds a credential.

### One setup fragment for every service

Serves: CENV-AREQ2; CPAF-AREQ1.

Every service runs the same three steps; only where they are written differs:

1. **credential**: CPAF's access fragment for the service's tier (mint an installation token from
   the App key, or read the token the service holds). Tracing is off around it.
2. **restore**: `restore.sh` of the family's current bundle, piped to `bash` with `--activate`;
   the token reaches it through the environment or a file descriptor, never a command line
   (reprobuild-pm change U1 below).
3. **on-start**: the declared per-session commands, from the service's per-session hook where one
   exists (Claude Code's SessionStart hook, Antigravity's `terminals`, a Copilot setup step).

Steps 1 and 2 run in the cached setup phase where the service has one, so a cached environment
starts with the bundle in place.

### Per-service routes

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4.

What each service offers for each layer, as documented or measured on 2026-12-15. A cell marked
**probe** is checked live by CENV-M0 before any code depends on it.

| Layer             | Claude Code cloud                                                                         | Codex cloud                                                                                                                                                                                                                        | Cursor / Grok Build                                                                                                                                                                       | Copilot cloud agent                                                                                                                                | Antigravity remote                                                                      |
| ----------------- | ----------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Environment write | browser (CLD-M15 page route); no documented API; list via `GET /v1/environment_providers` | `POST /v1/environment-configs`, `PATCH …/{id}/draft`, `POST …/draft/approve` on `codex-cloud-backend.chatgpt.com` with the Codex login (verified 2026-12-16, CODEX-M1)                                                             | Environments API (public OpenAPI, read 2026-12-15): `POST`/`PATCH /v1/environments` with `environmentJson`, `POST …/builds` and build logs; or committed `.cursor/environment.json`       | committed `copilot-setup-steps.yml`                                                                                                                | committed `.agents/environment.json` + project setup script via `agy` `/projects` (pty) |
| Setup phase       | setup script, cached ~2 days, ~5 min budget                                               | none for an API-published config: its `install_script` did not run in five threads, with or without a repository (2026-12-16); the web app runs setup in an onboarding thread whose snapshot it promotes. Restore route: **probe** | `install`, snapshot (30 days)                                                                                                                                                             | the workflow job, every task                                                                                                                       | `environment.json` `install`, then `env-setup.sh`, every conversation                   |
| Credential slot   | embedded in setup text (CPAF); GitHub proxy serves only attached repositories             | `secrets` (`environment_variable` or `http_header` targets) with values through `/v1/environment-values`: **probe**                                                                                                                | `PUT /v1/environments/{id}/secrets/{name}` (`runtime_secret` or `environment_variable`, ≤ 4096 bytes); Build Secrets not settable by API; whether `install` sees the API types: **probe** | Agents secret, written by `PUT /repos/{o}/{r}/agents/secrets/{name}` or the org endpoint (both answered on 2026-12-15); env var in setup and agent | env var or network secret; which reaches setup: **probe**                               |
| Launch            | `claude --cloud` in a pty (CLD-AREQ7)                                                     | `codex exec --cloud --env` (the `codex cloud` subcommands were removed on 2026-12-02), or ThreadService `Prewarm` + `AddUserMessage`                                                                                               | Cloud Agents API `POST /v1/agents` or `grok cloud send`                                                                                                                                   | `gh agent-task create` (gh ≥ 2.80, preview) or issue assignment                                                                                    | `agy --remote-agent` in a pty                                                           |
| Follow            | `/v1/code/sessions` events (CLD-M4)                                                       | ThreadService `ReadThread` / `ListTurns` / `ListItems`                                                                                                                                                                             | Agents API status and conversation (poll)                                                                                                                                                 | `gh agent-task view --log --follow`, PR timeline                                                                                                   | pty transcript; the RPCs once RLP-AREQ9 lands                                           |
| Result            | `claude/*` branch or patch bundle (CLD-AREQ8)                                             | the thread's branch (`GitInfo`); route to GitHub: **probe**                                                                                                                                                                        | branch and pull request                                                                                                                                                                   | draft pull request                                                                                                                                 | branch pushed from the VM                                                               |
| Hardware          | ~4 vCPU, ~16 GB, ~30 GB                                                                   | 2/8/8 GiB (Plus), 4/16/32 GiB (Pro+)                                                                                                                                                                                               | 4 vCPU, 15.6 GiB, 254 GB                                                                                                                                                                  | 2/8/14 GB private, 4/16/14 GB public, larger runners                                                                                               | 2 vCPU, 8 GiB + 8 swap, 98 GB                                                           |

### The `CloudService` trait and the registry

Serves: CENV-AREQ3, CENV-AREQ4.

The registry, states, watcher, attention list, depletion policy and lander in
`crates/ah-claude-cloud` and `ah-cli/src/cloud/` are service-neutral in substance but Claude-typed
in code. They move to a service-neutral core crate, `ah-cloud-sessions`, keyed by
`(service, account, session id)`; `ah-claude-cloud` becomes the Claude implementation of one
trait:

```rust
/// One managed cloud coding service. Implementations live beside their transport
/// (HTTP client, CLI wrapper, pty driver, browser route) and are tested against fixtures
/// of the service's real answers.
pub trait CloudService {
    fn id(&self) -> ServiceId;
    fn capabilities(&self) -> ServiceCapabilities;            // routes of the table above
    // environments (CENV-AREQ1)
    fn render(&self, env: &DeclaredEnvironment, access: &AccessFragment) -> Result<RenderedEnvironment>;
    async fn list_environments(&self, acct: &Account) -> Result<Vec<EnvironmentRef>>;
    async fn apply_environment(&self, acct: &Account, r: &RenderedEnvironment) -> Result<Binding>;
    // tasks (CENV-AREQ3, CENV-AREQ4)
    async fn launch(&self, acct: &Account, env: &Binding, task: &TaskSpec) -> Result<SessionRef>;
    async fn poll(&self, s: &SessionRef, since: Cursor) -> Result<(Vec<ServiceEvent>, Cursor)>;
    async fn send(&self, s: &SessionRef, msg: &UserMessage) -> Result<()>;
    async fn answer(&self, s: &SessionRef, req: &PendingRequest, a: &Answer) -> Result<()>;
    async fn result(&self, s: &SessionRef) -> Result<TaskResult>;   // branch | pull request | patch
}
```

`ServiceEvent` maps onto CLD-AREQ2's states by one shared function per service, tested with
fixtures. A capability a service lacks (`answer` on Codex) returns a named
`unsupported` error, which the attention list shows as "needs the service's UI".
`ah-provider-acp` (CLD-M13) wraps any `CloudService` as an ACP agent:
`ah acp agent cloud --service <id>`; `ah acp agent claude-web` stays as its alias.

### Commands

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4.

Existing `ah cloud` commands gain `--service <claude|codex|cursor|copilot|antigravity>`
(default `claude`, so every current invocation keeps its meaning). New:

```
ah cloud env render <env> --service <s> [--out DIR]   # golden-testable, writes nothing remote
ah cloud env apply  <env> [--service <s>] [--account <a>] [--dry-run]
ah cloud env status [<env>] [--json]                  # binding, digest drift, fit verdict
ah cloud fit <env|selector> [--service <s>] [--json]  # CENV-AREQ5 verdict and figures
```

`ah agent start --cloud` and `ah task`'s `cloud-*` agent types route into `ah cloud launch`
instead of the browser-automation stubs of `ah-cli/src/cloud_coding.rs`
([specs/CLI/task.md](CLI/task.md) § Cloud Agent Support is replaced by a pointer here).

### Fit

Serves: CENV-AREQ5.

The verdict reads Track B's baseline (reprobuild-pm `Measurements/*-Workspace-Cloud-Fit-Baseline.json`)
and the hardware column above, kept as data in `ah-cloud-sessions`, not prose. A selection fits a
service tier when, with 10% headroom: unpacked bundle plus the clean build's peak disk is at most
the free disk, and the peak RSS of the clean build, incremental build and tests is at most the RAM
(swap not counted). The JSON fields the verdict reads are agreed with Track B before CENV-M9.

### Reprobuild changes this needs (upstream, reprobuild-pm)

Serves: CENV-AREQ2; CPAF-AREQ1.

- **U1, authenticated restore.** `repro bundle restore` and `restore.sh` read a private source:
  a bearer token from an environment variable or file descriptor, sent only to the API host it was
  issued for and never across a redirect to the asset host. Today neither reads anything but a
  public source (Workspace-Bundles §6.1: "only a public repository can be restored from at setup
  time").
- **U2, the GitHub-release layout** if CENV-D2 keeps release assets: `repro bundle publish
--to=github-release:OWNER/REPO`, the counterpart of `--to=github:`.
- **U3, a selection per service tier** (Workspace-Bundles §11, "a bundle whose Nix half exceeds
  the session's disk"), informed by Track B.

### What this replaces

Serves: CENV-AREQ6.

- `specs/Cloud-Setup-Mixins.md` (the Ruby `EXTRAS` installer for `nix`, `direnv`, `cachix`) and the
  per-service `*-setup` scripts at the repository root: the bundle's Nix half provides those tools.
- `crates/cloud-providers` and `crates/cloud-automation-core`: unused (no crate depends on them),
  start-URL stubs only. Browser steps go through `ah browser` and the Electron automation host, as
  CLD-M15 and CODEX-M1 already do.
- The `cloud-jules` agent type, `jules-setup`, `GoogleJulesAdapter`, and every Devin reference.

## Decisions awaiting the operator

Each lists the options and the recommendation; none is decided.

- **CENV-D1, where the bundle transport lives.** (A) Reprobuild: U1 above, and Agent Harbor
  only renders the one-line restore and the credential step. (B) Agent Harbor fetches the parts
  itself. _Recommended: A._ B duplicates `restore.sh`'s verification, which reprobuild hardened
  over a dozen landings.
- **CENV-D2, the GitHub layout of the shipped upload.** (A) Reprobuild's existing `github:` orphan
  branches, read through the contents API with the token: no new uploader, but git history grows
  and every push is capped at 2 GB. (B) Release assets as CPAF-D1 says, via U2: assets up to 2 GiB,
  pruning by deleting a release. (C) A private R2 bucket with a read-only token: no GitHub proxy
  in the way on Claude Code. _Recommended: B_ as the shipped default (the operator's stated
  shape), C as the second shipped access implementation if CENV-M0 shows that Claude Code's setup
  phase cannot read the release through its GitHub proxy.
- **CENV-D3, which bundle a cached environment restores.** CPAF's design pins the manifest digest
  in the setup text. (A) Keep the pin: integrity anchored in the service's configuration, but every
  publish rewrites every environment's setup text (on Claude Code through the operator's browser)
  and rebuilds its cache. (B) The setup reads the family's `latest` pointer, verified part by
  part as `restore.sh` does, and the per-session step tops up halves that changed since the cache
  was built. The cost of B: until `latest.json` and `restore.sh` are signed, whoever can write the
  artifact repository can run code in every environment's setup, which the pin prevents.
  _Recommended: B,_ with signing (Workspace-Bundles §11) moved up to a prerequisite of CENV-M2.
- **CENV-D4, one service-neutral core.** (A) Extract `ah-cloud-sessions` from `ah-claude-cloud`
  and add services behind `CloudService`. (B) A crate per service beside `ah-claude-cloud`.
  _Recommended: A,_ coordinated with `@cloud-mgr`, whose CLD milestones keep their code paths.
- **CENV-D5, one workspace file.** (A) Fold CPAF's `.agents/cloud-artifacts.toml` into
  `.agents/cloud-environments.toml`. (B) Keep two files. _Recommended: A;_ CPAF is unimplemented,
  so no user has the old file.
- **CENV-D6, drop Jules and Devin now** (CENV-AREQ6). _Recommended: yes;_ CPAF's tables lose
  their two rows and gain Antigravity.
- **CENV-D7, fit refusal.** (A) Refuse a selection that does not fit (CENV-AREQ5). (B) Warn only.
  _Recommended: A,_ with `--allow-unfit` for a deliberate experiment.

## Related documents

- [Cloud-Private-Artifact-Fetch.md](Cloud-Private-Artifact-Fetch.md): the four artifact operations.
- [3rd-Party-Agents/Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md): the services.
- [3rd-Party-Agents/Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md): CLD, the first service.
- [Browser-Automation/Codex.md](Browser-Automation/Codex.md): CODEX-AREQ1, CODEX-AREQ2.
- [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md): RLP-AREQ9, Antigravity's remote RPCs.
- reprobuild-pm `spec/Workspace-Bundles.md`, `spec/Store-Bundles.md`: the bundle.
