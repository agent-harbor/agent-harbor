# Cloud Environments, Tasks and Monitoring Across Services

<!-- cspell:words CENV CPAF environmens devshell Antigravity agy Grok optimised optimise byoc flock -->

**Status:** ✓ Approved 2026-12-16 by Zahary Karadjov (operator), with decisions CENV-D1 to
CENV-D7 below, through FastHTML question `q-20261216T115144-1601d9` relayed by `@agy-cloud-mgr`.
Implemented: the Codex environment writes of CODEX-M1; the declaration, the renderers and
`ah cloud env render` (CENV-M3); the `CloudService` core, `--service`, the registry's `service`
and `ah cloud env apply|status` with device bindings (CENV-M4); the Copilot cloud agent's
`CloudService`, apply, launch, follow and land (CENV-M6); the Codex `CloudService` (CENV-M7);
Antigravity's `CloudService` over `agy --remote-agent` in a pty (CENV-M8). Drafted by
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

### CENV-AREQ1: Environments are configured on every service from one declaration `[status:approved]`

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

### CENV-AREQ2: The environment's software comes from a Reprobuild bundle `[status:approved]`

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

### CENV-AREQ3: One surface launches, follows and lands a task on any service `[status:approved]`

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

### CENV-AREQ4: One state model and one attention list across services `[status:approved]`

_Source: operator, 2026-12-15 (R74), "monitor cloud tasks"; extends CLD-AREQ2, CLD-AREQ4 and
CLD-AREQ21 to every service._

Every service's task is mapped onto CLD-AREQ2's fixed states, from what the service reports, and
unresolved work from every service appears in `ah cloud attention`. A state a service cannot
report is shown as unknown, never guessed.

_Why:_ level-triggered attention works only if no service's sessions are invisible to it.

_Observed by:_ a fixture of each service's status answers maps to the expected states; a task
waiting for input on any service is listed by `ah cloud attention --json` until answered.

### CENV-AREQ5: A launch is refused where the selection does not fit `[status:approved]`

_Source: operator, 2026-12-15 (R74):_ "We also need to know which of our repos/projects actually
fit in the limited hardware specs of the cloud environments."

Before an environment is applied or a task launched, Agent Harbor compares the selection's
measured needs (bundle size unpacked, and peak disk and memory of a clean build, an incremental
build and the tests) with the hardware of the service and plan tier. A selection that does not fit
is refused naming the resource and both figures, unless `--allow-unfit` is given (CENV-D7); one
with no measurement is allowed with a warning.

_Why:_ a 21 GiB Nix half on a 14 GB Copilot runner or an 8 GiB Codex Plus VM fails late and
silently (Workspace-Bundles §11).

_Observed by:_ with the fit baseline of Track B (reprobuild-pm
`Measurements/2026-12-15-Workspace-Cloud-Fit-Baseline.json`), applying a selection the baseline
marks too large for a service refuses with the figures; one that fits is applied.

### CENV-AREQ6: Non-goal: Jules and Devin `[status:approved]`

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
`[family.<name>]` tables CPAF's § Declaring the operations in a workspace defines (CENV-D5). The file never
holds a credential.

Keys and defaults (crate `ah-cloud-sessions`, module `declaration`):

- `bundle.family` names a declared `[family.<name>]`; environment and family names are 1 to 64
  letters, digits, `-`, `_` and `.`.
- `repos` are `owner/name`. `network.level` is `none`, `limited` (default) or `full`; `hosts` are
  bare host names (a leading `*.` allows subdomains) and only `limited` takes them.
- `secrets` are environment-variable names. `on-start` entries are single lines.
- `services.claude|codex|cursor` take `accounts` (`"all"`, the default, or a list of labels) and
  `name` (default `ah-<environment>`); `services.copilot` takes `repo` (default the first of
  `repos`; one is required) and `runs-on` (default `ubuntu-latest`); `services.antigravity` takes
  `project` (default the environment's name). An unknown key is refused.
- The shipped `github-release` access reads `repository` from `access` or `upload`, and takes
  `secret` (the variable holding the artifact-reader credential; default the environment's one
  declared secret, none for a public artifact repository) and, together, `app-id` and
  `installation-id`: with them, a long-lived tier mints an installation token from the App key
  the secret holds; without them the secret is used as a token (the refreshed tier, or the
  fine-grained fallback).
- **Refused, naming the key, before anything else is read:** a value under any key equal to a
  declared secret name, a `secrets` entry that is not a name (a `{ NAME = "value" }` table), a key
  named after a credential (`token`, `password`, `secret`, `private-key`, `api-key`) holding
  anything but a number or a boolean, and a string shaped like a credential (the shared detector
  set of `ah_domain_types::secret_patterns`, plus GitHub's `ghp_`/`ghs_`/`github_pat_` forms).

### Rendered artifacts per service

Serves: CENV-AREQ1.

`ah cloud env render <env> --service <s> --out DIR` writes the artifacts below and `render.json`,
the manifest: each artifact's destination and SHA-256, the secret names, the network, the
repositories, the credential tier, and the **rendered digest** over all of them, which a binding
records. Every rendered JSON text, and the manifest the digest is computed over, has its object
keys sorted, so a rendering and its digest are the same whichever binary made them. A _commit_
artifact sits at its repository path; a _setting_ is written by provision into
the service and sits under `settings/`. No artifact holds a credential: the setup reads it by name
from the service's secret store, and on Claude Code provision writes its assignment above the
setup's first command.

| Service     | Setup (credential, restore)                           | on-start                                | Environment settings                                                                 |
| ----------- | ----------------------------------------------------- | --------------------------------------- | ------------------------------------------------------------------------------------ |
| Claude Code | `settings/setup.sh`                                   | `settings/session-start.sh` (hook body) | `settings/environment.json` (create body without `init_script`)                      |
| Codex       | `settings/install-script.sh`                          | appended to the install script          | `settings/environment-config.json` (repositories as slugs; apply resolves their ids) |
| Cursor      | `.cursor/ah-setup.sh`                                 | `start` of `.cursor/environment.json`   | `.cursor/environment.json` (`install` runs the setup)                                |
| Copilot     | a step of `.github/workflows/copilot-setup-steps.yml` | a later step, in a login shell          | `settings/COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS` (the hosts)                   |
| Antigravity | `settings/env-setup.sh`                               | appended to `env-setup.sh`              | `settings/project.json` (repositories, variable names, network)                      |

A declared value changes only the artifacts that carry it: hosts only the environment settings,
the selection only the setup, on-start only its column. The restore step reads the release
`latest-<family>` of the family's repository through the GitHub API, runs its `restore.sh` with
`REPRO_BUNDLE_STRICT=1` and `--activate`, and fails the setup when it exits non-zero.

### One setup fragment for every service

Serves: CENV-AREQ2; CPAF-AREQ1.

Every service runs the same three steps; only where they are written differs:

1. **credential**: CPAF's access fragment for the service's tier (mint an installation token from
   the App key, or read the token the service holds). Tracing is off around it.
2. **restore**: the family's signed `latest` pointer is read and verified, then its
   `restore.sh` runs with `--activate` (CENV-D3); the token reaches it through the environment or
   a file descriptor, never a command line (U1 below). The fragment then checks that the bundle
   was restored and fails the setup when it was not: `restore.sh` exits 0 by design after
   refusing a half, so a service would otherwise start a task without its software (reprobuild-pm
   `Measurements/2026-12-16-Cloud-E2E-Bundle-Pilot.md` §2.4).
3. **on-start**: the declared per-session commands, from the service's per-session hook where one
   exists (Claude Code's SessionStart hook, Antigravity's `terminals`, a Copilot setup step).

Steps 1 and 2 run in the cached setup phase where the service has one, so a cached environment
starts with the bundle in place. The fragment cannot assume root: on Codex the agent user has no
root and no `sudo`, and its API-published configurations run no setup at all, so how a bundle's
Nix half reaches a Codex task is settled by CENV-M0. Until then a Codex task starts without the
bundle, and `ah cloud env apply` and `ah cloud codex launch` say so, naming both causes.

### Bundles made for cloud environments

Serves: CENV-AREQ2.

A bundle a cloud environment restores is created so its build records hold on another host:

- **Portable records.** `repro bundle create` and the runs that warm its native half use
  `--tool-provisioning=nix` with `REPRO_PORTABLE_CACHE=1`. Under `--tool-provisioning=path`
  every record is `cachePortability: local-only` and no cache hit crosses hosts, even at identical
  paths with identical toolchains: the cloud E2E pilot's fresh VM launched 265 actions and hit
  none (reprobuild-pm `Measurements/2026-12-16-Cloud-E2E-Bundle-Pilot.md`, `f6b2e14a`).
- **Warmed in the bundle's own shell.** The native half is warmed inside the selection's dev
  shell from the bundle's Nix half, never the creating host's profile, so its records name the
  tools the task will run.
- **No dead native half.** When a selection's records would be local-only, or it has no action
  graph, the bundle is created with `--no-native` and carries the Nix half alone, which already
  gives a task its toolchain and dev shell (about 44 s on a fresh VM). Creation reports which
  case applied. A native half is published only when its records are portable.

Today that is every selection measured: nim-libvterm, isonim-gpui and nim-shm-queue default to
`--tool-provisioning=path`, and switching nim-libvterm to `nix` is refused because two
contributors offer `bash` and `gcc`, with no project-level way to choose one (U7).

The Nix half itself carries across hosts: on a fresh GitHub-hosted VM the pilot restored 1.1 GB
in 32 to 41 s and all 132 tests of the selection built and passed.

### Per-service routes

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4.

What each service offers for each layer, as documented or measured on 2026-12-15. A cell marked
**probe** is checked live by CENV-M0 before any code depends on it.

| Layer             | Claude Code cloud                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         | Codex cloud                                                                                                                                                                                                                                                                                                                                                                              | Cursor / Grok Build                                                                                                                                                                       | Copilot cloud agent                                                                                                                                | Antigravity remote                                                                      |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| Environment write | create: `POST /v1/environment_providers/cloud/create` (`anthropic-beta: ccr-byoc-2025-07-29`, `x-organization-uuid`; body `name`, `kind: anthropic_cloud`, `config` with `cwd`, `init_script`, `languages`, `network_config`), the Claude CLI's own `teleport_default_environment_create` (claude 2.1.322); the CLI sends only `init_script: null`, so a non-null setup script and host list through it: **probe**. No update call: an edit is a new environment and a new binding, or the browser route (CLD-M15). List: `GET /v1/environment_providers` | `POST /v1/environment-configs`, `PATCH …/{id}/draft`, `POST …/draft/approve` on `codex-cloud-backend.chatgpt.com` with the Codex login (verified 2026-12-16, CODEX-M1)                                                                                                                                                                                                                   | Environments API (public OpenAPI, read 2026-12-15): `POST`/`PATCH /v1/environments` with `environmentJson`, `POST …/builds` and build logs; or committed `.cursor/environment.json`       | committed `copilot-setup-steps.yml`                                                                                                                | committed `.agents/environment.json` + project setup script via `agy` `/projects` (pty) |
| Setup phase       | setup script, cached ~2 days, ~5 min budget                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                               | none for an API-published config: its `install_script` ran in none of six threads on two configurations (CODEX-M1; Track G); the web app runs setup in an onboarding thread whose snapshot it promotes. The agent user has no root or `sudo`, so it cannot create `/nix`. Restore route (privileged onboarding phase, rootless Nix in a user namespace, or a relocated store): **probe** | `install`, snapshot (30 days)                                                                                                                                                             | the workflow job, every task                                                                                                                       | `environment.json` `install`, then `env-setup.sh`, every conversation                   |
| Credential slot   | embedded in setup text (CPAF); GitHub proxy serves only attached repositories                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | `secrets` (`environment_variable` or `http_header` targets) with values through `/v1/environment-values`: **probe**                                                                                                                                                                                                                                                                      | `PUT /v1/environments/{id}/secrets/{name}` (`runtime_secret` or `environment_variable`, ≤ 4096 bytes); Build Secrets not settable by API; whether `install` sees the API types: **probe** | Agents secret, written by `PUT /repos/{o}/{r}/agents/secrets/{name}` or the org endpoint (both answered on 2026-12-15); env var in setup and agent | env var or network secret; which reaches setup: **probe**                               |
| Launch            | `claude --cloud` in a pty (CLD-AREQ7)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                     | `codex exec --cloud --env` (the `codex cloud` subcommands were removed on 2026-12-02), or ThreadService `Prewarm` + `AddUserMessage`                                                                                                                                                                                                                                                     | Cloud Agents API `POST /v1/agents` or `grok cloud send`                                                                                                                                   | `gh agent-task create` (gh ≥ 2.80, preview) or issue assignment                                                                                    | `agy --remote-agent` in a pty                                                           |
| Follow            | `/v1/code/sessions` events (CLD-M4)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       | ThreadService `ReadThread` / `ListTurns` / `ListItems`; a thread blocked by Codex's safety filter cannot be read back and is shown as such                                                                                                                                                                                                                                               | Agents API status and conversation (poll)                                                                                                                                                 | `gh agent-task view --log --follow`, PR timeline                                                                                                   | pty transcript; the RPCs once RLP-AREQ9 lands                                           |
| Result            | `claude/*` branch or patch bundle (CLD-AREQ8)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             | the thread's completed file changes (`ListItems`) as a patch bundle; a branch on GitHub: **probe**                                                                                                                                                                                                                                                                                       | branch and pull request                                                                                                                                                                   | draft pull request                                                                                                                                 | branch pushed from the VM                                                               |
| Hardware          | ~4 vCPU, ~16 GB, ~30 GB                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | 2/8/8 GiB (Plus), 4/16/32 GiB (Pro+)                                                                                                                                                                                                                                                                                                                                                     | 4 vCPU, 15.6 GiB, 254 GB                                                                                                                                                                  | 2/8/14 GB private, 4/16/14 GB public, larger runners                                                                                               | 4 vCPU, 15 GiB + 7 swap, 98 GB                                                          |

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

The trait and its types are in `ah_cloud_sessions::cloud_service`. Claude Code's implementation
is `ah_claude_cloud::ClaudeService`, over the CLD client: it follows (`poll` maps the session and
its events with CLD's `derive_state`), sends, answers approvals and reads the pushed branch; it
answers `unsupported` for `apply_environment` (whether the environment API takes a setup script is
a CENV-M0 probe, and editing is CLD-M15's browser route) and for `launch` (`claude --cloud` runs
in a pty through `ah cloud launch`). Codex's is `ah_codex_cloud::CodexService` (CENV-M7):

- **apply** writes the rendered configuration through the CODEX-M1 environment API: the first apply
  creates and publishes it (or adopts the one configuration of that name the account owns, so a
  binding lost on this device does not create a duplicate), a later one updates and republishes
  the bound one, and one deleted on the service is created again. The rendered `owner/name`
  repositories resolve to `github-<id>` at their default branch through the operator's `gh`
  login, before anything is written. Every apply says that Codex will not run the rendered install
  script and that its agent user cannot create `/nix` (§ One setup fragment for every service).
- **launch** runs `codex exec --cloud --json --env <id> -- <prompt>` detached (its own process
  group, output to a log under the state directory) and answers once the CLI reports the turn
  admitted (`turn.started` after `thread.started`), not when the turn ends. A CLI that ends
  first, or reports `turn.failed` or `error`, fails the launch naming the thread it created;
  so does a 150-second wait without admission. **send** is `codex exec --cloud --json resume --
<thread> <message>`, the same way.
- **poll** reads the thread through the ThreadService (`ReadThread`, then every page of
  `ListTurns`) over native gRPC with the Codex login, the envelopes hand-written from the Codex
  CLI's own client (`codex-rs/cloud-client`). An active thread is `running`, or
  `waiting-approval` while it waits on an approval, or `idle` while it waits on the user's
  answer; at rest, the last turn decides: completed is `finished`, failed `failed`, interrupted
  `idle`. A thread the safety filter blocked (a refused read, or a turn failed with the
  `cyber_policy` error) is `unknown` with the detail `safety-blocked: …`, never missing or failed.
- **result** is the thread's completed file changes as one `git format-patch` message with the
  thread's base commit (`GitInfo.sha`) as `base-commit:`, named `codex-<thread>.<repo>.patch` for
  the repository of `GitInfo.origin_url`. `ah cloud land` applies it with `git am --3way` like any
  patch bundle. A changed path outside the repository refuses the patch.
- **answer** is `unsupported`: approvals are answered in the Codex app.

Cursor's (and Grok Build's) is `ah_cloud_sessions::cursor_cloud::CursorService`, over
Cursor's Cloud Agents API v1 (§ Cursor below), and Antigravity's is
`ah_cloud_sessions::antigravity::AntigravityService` (§ Antigravity's `CloudService` below).
Copilot's is described next. The task
states (`CloudState`, `DerivedState`, `PendingAction`) and the watcher's pure half (`watch`:
events, attention routing, batch completion, the limit follow-up) moved to `ah-cloud-sessions`;
`ah-claude-cloud` re-exports them under their old paths. Its usage windows and depletion policy
stay with it: they are Claude's own limits.

GitHub Copilot's implementation is `ah_cloud_sessions::copilot::CopilotService` (CENV-M6). It
drives the `gh` CLI (2.80 or newer; every call through one `GhRunner`, so tests substitute a
scripted runner or a mock `gh` on `PATH`) and is described in § The Copilot cloud agent route.

### The Copilot cloud agent route

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4; CPAF-AREQ3.

A Copilot environment is a repository (`services.copilot.repo`); its binding's environment id is
`owner/name` and its account is `default`.

- **apply** (only when the rendered digest changed, as for every service) first reads every
  value the rendering's secrets need from the operator's environment, `AH_CLOUD_SECRET_<NAME>`
  for the secret `<NAME>`, and refuses with `secret_missing`, naming the variable and writing
  nothing, when one is unset. It then writes, in this order, so the workflow never runs without its
  secret:
  1. each secret as an **Agents** secret, `gh secret set <NAME> --app agents --repo owner/name`,
     the value on standard input (never an argument, an environment variable of `gh`, a log line
     or an error message: any echo of it in `gh`'s output is replaced by `[secret]`);
  2. the repository variable `COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS` with `gh variable
set`, or its deletion with `gh variable delete` when the rendering has no hosts (a variable
     already absent is not an error);
  3. each _commit_ artifact (`.github/workflows/copilot-setup-steps.yml`) through the contents
     API on the default branch, `PUT /repos/{o}/{r}/contents/{path}` with the current blob's
     `sha`, and no write when the file already holds the rendered text. The commit message is
     `chore(copilot): apply cloud environment <env> (<digest prefix>)`. A refusal names the
     scopes the `gh` login needs (`repo` and `workflow`).
- **launch** runs `gh agent-task create -F - --repo owner/name [--base <revision>]`, the prompt
  on standard input; the revision rides on the task's one repository, `owner/name@<branch>`, as
  `TaskSpec::repos` carries it. The session id is the agent session's id (a UUID), read from the
  `…/pull/<n>/agent-sessions/<id>` URL `gh` prints, else from the first UUID in its output; output
  with neither is `launch_refused`. A task has one repository.
- **Errors.** HTTP 403 on launch is `copilot_agent_disabled` (exit 13), saying that the Copilot
  coding agent is off for the account or the repository and where it is enabled (the personal
  Copilot settings, or the organization's Copilot policies and its repository access); Track G
  measured 403 from `copilot-swe-agent` with that policy off. HTTP 403 on apply is `forbidden`,
  naming the scopes. HTTP 401 or no `gh` login is `login_missing` (exit 3); HTTP 404 is
  `not_found` (exit 4); any other failure is `gh_failed` with the last lines of `gh`'s error
  output, credential-shaped text blanked.
- **follow** reads `gh agent-task view <id> --json …`. Its `state` maps: `queued` and
  `in_progress` to `running`; `completed` to `finished`; `idle` and `waiting_for_user` to `idle`;
  `failed`, `timed_out` and `cancelled` to `failed`; anything else to `unknown`, with the
  service's word kept as the detail. The poll cursor is the task's `updatedAt`; an unchanged task
  yields no event.
- **send** comments `@copilot <message>` on the task's pull request (`gh pr comment
--body-file -`). **answer** is `unsupported`: Copilot asks for no approvals.
- **result** is the task's pull request; **land** reads its head branch and head repository
  (`gh pr view`, `gh repo view … --json url`) and runs CLD-AREQ9's lander on that branch, with the
  same refusals: a session that is not finished, idle or archived is not landed.
- **Commands.** `ah cloud --service copilot` runs `launch` (one `--repo`; `--revision` is the
  base branch), `status <id>` and `land <id>`; each writes the registry record with `service =
copilot`. Every other command answers `unsupported` (exit 18).

`ServiceEvent` maps onto CLD-AREQ2's states by one shared function per service, tested with
fixtures. A capability a service lacks (`answer` on Codex) returns a named
`unsupported` error, which the attention list shows as "needs the service's UI".
`ah-provider-acp` (CLD-M13) wraps any `CloudService` as an ACP agent:
`ah acp agent cloud --service <id>`; `ah acp agent claude-web` stays as its alias.

### Antigravity's `CloudService`

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4.

agy has no headless mode for remote agents and no public API, so every call drives
`agy --remote-agent` in a pty (200 × 50). Every fact about agy's screens and keys is in one module,
`ah_cloud_sessions::antigravity::screen`, each marked _observed_ (with the agy version, host and
date: Track G's pilots on 1.5.30 to 1.5.32) or _assumed_; the canary run live
(`AH_ANTIGRAVITY_LIVE=1`) confirms or corrects the assumed ones. A start screen is dismissed with
Enter, then Escape; Escape is followed by a pause, so the next key is not read as an alt chord.

- **One call at a time per login.** agy CLIs of one login share one _current project_: switching it
  in one instance moves every other instance's view (Track G, 2026-12-16). Every call holds an
  exclusive `flock` on `~/.gemini/ah-agy-current-project.lock`, holding a line naming the holder, from
  agy's start until it has exited; a call that waits longer than its limit fails `project_busy`,
  naming the holder. Because an agy started by hand does not take the lock, a launch reads agy's footer
  (`remote · <project> · …`) after the switch and again after the prompt: another project there
  fails `project_switched`, naming both projects.
- **apply** writes the remote project named `services.antigravity.project`, through `/projects`. It
  creates the project when the list lacks it (`+ New project...`, name typed over the prefilled one),
  else opens it through _Edit_. On the Connections tab it ticks every declared repository. agy lists
  only repositories of owners where the `antigravity-for-github` GitHub App is installed, so a declared
  repository it does not list fails `github_app_missing`. The error names the repositories, their
  owners and the App's install page; nothing is saved and no binding is recorded. GitHub not connected
  fails `github_not_connected`. On the Setup Script tab, agy runs `$EDITOR` on the setup script. The
  editor is a stand-in Agent Harbor writes into its state directory: it copies the rendered
  `settings/env-setup.sh` over the file and records that it ran. The text is never typed (typing into
  vim through a pty corrupted it, Track G). ctrl+s saves. The binding's environment id is the
  project's name. `settings/project.json`'s variable names and network are not written: agy's
  `/credentials` takes values, which the declaration never holds.
- **launch** switches to the bound project (_Switch to project_, `y`), sends the prompt as one
  bracketed paste and Enter. The prompt ends by naming the branch to push, `ah/antigravity/<task key>`,
  in the task's first repository. The conversation id comes from the screen (a `--conversation=<id>`
  hint or a `/conversations/<id>` link, _assumed_), else from the one `<id>.pb` agy's
  `conversations/` directory gained during the launch (_assumed_). Leaving agy (ctrl+c twice) does
  not stop the remote run. The launch is recorded in `antigravity-sessions.json` in Agent Harbor's
  state directory (project, repository, branch, batch and task keys).
- **poll** opens `--conversation=<id>`, waits until the screen is still, and maps it: sign-in screen:
  an error `login_required`; "today's allowance of remote agent environment time": `waiting-limit`;
  a GitHub connection prompt (an `AccountChooser` URL with `connect=github`): `waiting-github`;
  `esc to cancel` or a background task in the footer (`N task(s)`, N > 0): `running`; the idle composer
  (`? for shortcuts`): `finished` when `git ls-remote` finds the branch, else `idle`; anything else
  `unknown`. An event is reported only when the state or its detail changed since the cursor.
- **result** is the pushed branch (`TaskResult::Branch`), or nothing yet; `ah cloud land`'s lander
  lands it like any session branch. **send** pastes the message into the conversation and, when agy
  queues it behind a running turn ("alt+m to send immediately"), sends it at once. **answer** and
  **list_environments** are `unsupported`: remote agents run "always proceed", and agy lists projects
  only in its view.
- The CLI's Antigravity service uses `AH_ANTIGRAVITY_AGY` (default `agy` on `PATH`), the login under
  `$HOME`, and `AH_ANTIGRAVITY_GIT_BASE` (default `https://github.com/`) for reading pushed branches.

### Commands

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4.

Existing `ah cloud` commands gain `--service <claude|codex|cursor|copilot|antigravity>`
(default `claude`, so every current invocation keeps its meaning). New:

```
ah cloud env render <env> --service <s> [--out DIR]   # golden-testable, writes nothing remote
ah cloud env apply  <env> [--service <s>] [--account <a>] [--dry-run] [--allow-unfit]
                    [--baseline <file>] [--tier <id>]
ah cloud env status [<env>] [--baseline <file>] [--tier <id>] [--json]   # binding, digest drift, fit verdict
ah cloud fit <env|selector> [--service <s>] [--baseline <file>] [--tier <id>] [--json]  # CENV-AREQ5 verdict and figures
```

`--service` is a global flag of `ah cloud`. A command a service cannot run yet is refused before
anything is read, with code `unsupported` (exit 18), naming the milestone that implements that
service's `CloudService`. The session commands run on Claude Code and Cursor, `launch`,
`status` and `land` also on Copilot (§ The Copilot cloud agent route), and `status`, `send`
and `land` also on Codex (`--service codex <thread>`); a Codex task is started by `ah cloud
codex launch <env> --prompt <text> [--account <a>]` in the environment's Codex binding on this
device, and `launch`, `log`, `watch` and `approve` with `--service codex` are refused (exit 18) naming what to use instead. Each Codex command records the thread in the registry with
service `codex`. `launch`, `status` and `land` also run on Antigravity (§ Antigravity's
`CloudService`): `ah cloud --service antigravity launch --environment <env> --repo owner/name
--prompt <text> --batch <id> --task-key <key> [--account <a>]` launches in the remote project of
`<env>`'s Antigravity binding on this device (no `--environment`: `usage`; no binding:
`not_applied`; one `--repo`; `--issue` and `--revision` are refused), `status <conversation>`
follows it once, and `land <conversation>` lands the branch it pushed
(`ah/antigravity/<task key>`, read from `AH_ANTIGRAVITY_GIT_BASE`) through the same lander; a
conversation that pushed none is refused `no_branch`. The other session commands with
`--service antigravity` are refused (exit 18), naming the three that run. Each records the
conversation in the registry with service `antigravity`. `list --registry` filters the
service-neutral registry by service; `env`
takes any service; `aws` refuses the flag, and `codex` accepts only `--service codex`.

- **`env apply`** renders each named service (all declared ones without `--service`) and, for
  each account, calls the service's write path only when the rendered digest differs from the
  binding's; an unchanged digest and `--dry-run` never contact the service. The accounts are
  `--account`, else the declared labels; `"all"`, and the services whose environment belongs to a
  repository or project (Copilot, Antigravity), use the account `default` until each service
  lists its accounts. A failed service does not stop the others; the command exits with the
  first failure's code. Before a service is rendered or contacted, its selection passes the
  fit gate (§ Fit): a refused one fails with code `unfit` (exit 19) naming the resource and both
  figures, and binds nothing, `--dry-run` included. `--allow-unfit` applies it with a warning and
  is recorded on the binding (CENV-D7).
- **Bindings** (service, account, environment, the service's environment id, the rendered
  digest, when, whether `--allow-unfit` was given) are kept on the device in
  `cloud-env-bindings.json` in Agent Harbor's state directory, written atomically; sharing them
  through the hub, as session records are, follows.
- **`env status`** compares every binding of the declared environments with a fresh rendering:
  `in-sync`, `drifted` or `not-applied`. It contacts no service.
- **Registry records** carry `service` (a launch fact; empty, the value of every record written
  before CENV-M4, means Claude Code). Another service's session id is 5 to 128 letters, digits,
  `-`, `_`, `.` and `:`; Claude Code's keep their `session_…`/`cse_…` form.

`ah agent start --cloud` and `ah task`'s `cloud-*` agent types route into `ah cloud launch`
instead of the browser-automation stubs of `ah-cli/src/cloud_coding.rs`
([specs/CLI/task.md](CLI/task.md) § Cloud Agent Support is replaced by a pointer here).

### Cursor

Serves: CENV-AREQ1, CENV-AREQ3, CENV-AREQ4.

`CursorService` uses Cursor's Cloud Agents API v1 (public OpenAPI,
`https://cursor.com/docs-static/cloud-agents-openapi.yaml`, read 2026-12-17) with a dashboard API
key (`CURSOR_API_KEY`, sent as `Authorization: Bearer`; `AH_CURSOR_API_BASE_URL` overrides the
host, `https` or loopback `http` only, and no redirect is followed). Grok Build cloud agents are
Cursor agents: `AH_CURSOR_MODEL` (for example `grok-4.7`) is the model of every launch, Cursor's
configured default when unset.

- **`env apply --service cursor`**: the rendered `.cursor/environment.json` is the environment's
  `environmentJson`. Apply replaces it on the bound environment (`PATCH /v1/environments/{id}`);
  without a binding, or when the bound environment is gone (404), it adopts the account's
  environment of the same name, else creates one (`POST /v1/environments`, owner
  `AH_CURSOR_ENV_OWNER`, default `personal`, with the declared repositories); a name taken meanwhile
  (`409 environment_name_conflict`) adopts the id Cursor answers. It then starts a build
  (`POST /v1/environments/{id}/builds`), so agents start from an image whose `install` (the
  committed `.cursor/ah-setup.sh`, which restores the bundle) already ran. A failed write or build
  records no binding. Secrets are not written (CENV-M0 probe).
- **`launch --service cursor`**: `POST /v1/agents` with `autoCreatePR`, in the environment
  `--environment <env>` names (by its bound environment's name; an environment not applied to the
  account is refused, code `not_applied`), else on `--repo` (`--revision` is the first
  repository's `startingRef`). The agent id (`bc-<uuid>`) is the session id; the launch facts are
  recorded under service `cursor`. Without an API key, `grok cloud send --model <model> -m
<prompt>` launches from the current checkout (unified `grok` 2.0.21 or newer; an older `grok`
  answers `unsupported`, naming that version); following still needs the key.
- **Follow** (`status`, `log [--follow]`, `watch [--batch]`): the agent's newest run. Its status
  maps onto the fixed states: `CREATING`, `RUNNING`, `WAITING_FOR_BACKGROUND_WORK` are `running`;
  `FINISHED` `finished`; `CANCELLED` `idle` (the agent takes follow-ups); `ERROR` and `EXPIRED`
  `failed`; an `ARCHIVED` agent is `archived`; any other status, or no run, `unknown`.
- **`send`**: a follow-up run; while a run is active (`409 agent_busy`) the prompt is steered into
  it (`delivery: steer`).
- **`land`**: the branch the agent pushed (`git.branches`, the pull request's head) in the
  repository it pushed to, landed by `ah cloud land`'s git route once the agent stopped.
- `approve` (Cursor's API has no approvals), `preflight` and `resets` (Claude Code's) answer
  `unsupported`. Errors keep the stable codes: no key `login_missing` and a refused key
  `login_expired` (exit 3), `not_found` (4), `session_archived` (7), a malformed id
  `invalid_session_id` (2).

### Fit

Serves: CENV-AREQ5.

The verdict reads Track B's baseline (reprobuild-pm `Measurements/*-Workspace-Cloud-Fit-Baseline.json`)
and the hardware column above, kept as data in `ah-cloud-sessions` (module `fit`), not prose. A
selection fits a service tier when, with 10% headroom: unpacked bundle plus the clean build's peak
disk is at most the free disk, and the peak RSS of the clean build, incremental build and tests is
at most the RAM (swap not counted).

The gate and the cloud-fit monitor share one rule and one tier table (CFM-M7): the baseline's
fields map to figures as [Workspace-Cloud-Fit-Monitor.md](Workspace-Cloud-Fit-Monitor.md) §
Record format (item 3) maps them, and the verdict is that spec's § Fit verdicts, whose `fit.mjs`
the Rust module ports; a test compares both on the same fixtures. The tiers are that spec's
default tiers, each belonging to one service; a service is checked against its smallest plan
(Codex Plus for Codex) unless `--tier` names another of its tiers (`codex-pro`).

- **Baseline:** `--baseline`, else `$AH_CLOUD_FIT_BASELINE`, else the newest
  `*-Workspace-Cloud-Fit-Baseline.json` of `Measurements/` in the workspace root, in
  `<root>/reprobuild-pm`, or in a `reprobuild-pm` beside the root. A named or found file that is
  not a `reprobuild-pm.cloud-fit-baseline.v1` document fails with `invalid_baseline` (exit 2).
- **Selection:** `bundle.selector` names the baseline's repositories of that name, else those
  listed under a project of that name; the worst of their verdicts decides.
- **Gate:** `does-not-fit` (a need over the capacity) and `fits-with-tuning` (within it, but inside
  the 10% headroom) are refused, naming each short resource (`disk`, `RAM`), the measured need and
  the tier's figure (the capacity, or the capacity less the headroom). `incomplete` (a need not
  measured yet) and `unmeasured` (no baseline, or no repository matched) are applied with a warning
  on stderr. Every `apply` and `status` row carries the verdict and figures under `fit`.
- **`ah cloud fit`** prints the verdict and figures of an environment's selection on its declared
  services, or of a bare selector on every service (one with `--service`, the tier's with
  `--tier`); it exits 0 whatever the verdict.

### Reprobuild changes this needs (upstream, reprobuild-pm)

Serves: CENV-AREQ2; CPAF-AREQ1.

- **U1, authenticated restore.** `repro bundle restore` and `restore.sh` read a private source:
  a bearer token from an environment variable or file descriptor, sent only to the API host it was
  issued for and never across a redirect to the asset host. Today neither reads anything but a
  public source (Workspace-Bundles §6.1: "only a public repository can be restored from at setup
  time").
- **U2, the GitHub-release layout** (CENV-D2): `repro bundle publish
--to=github-release:OWNER/REPO`, the counterpart of `--to=github:`.
- **U3, a selection per service tier** (Workspace-Bundles §11, "a bundle whose Nix half exceeds
  the session's disk"), informed by Track B.
- **U4, restore of a Nix half from an optimised store.** Nix store optimisation hard-links
  identical symlinks; `tar` archives the second name as a hard link, and `restore.sh` accepts hard
  links only to regular files, so every restore of such a half is refused (reprobuild-pm
  `issues/2026-12-16-bundle-restore-refuses-a-nix-half-created-on-an-optimised-store-because-symlinks-are-hard-linked.md`,
  `6a6768b1`). Every bundle made on a host with `auto-optimise-store` is affected, so U4 gates
  CENV-M2 on every service.
- **U5, signed `latest.json` and `restore.sh`** (Workspace-Bundles §11), required by CENV-D3.
- **U6, restore and activation without root.** `restore.sh --activate` writes
  `/etc/profile.d/zz-repro-bundle.sh` and fails the whole restore for a non-root user after every
  half was restored (the pilot's GitHub `runner`; Codex's agent user has no root or `sudo` at
  all). Activation goes to a profile the user can write, and a restore that cannot create `/nix`
  reports that before downloading anything.
- **U7, project-level contributor selection.** A project can name which contributor provides
  a tool under `--tool-provisioning=nix` when several qualify, so repositories can adopt `nix`
  provisioning and ship a portable native half (asked in isonim-pm `52c52488`). Until then
  bundles are Nix-only (§ Bundles made for cloud environments); U7 gates no milestone.

### What this replaces

Serves: CENV-AREQ6.

- `specs/Cloud-Setup-Mixins.md` (the Ruby `EXTRAS` installer for `nix`, `direnv`, `cachix`) and the
  per-service `*-setup` scripts at the repository root with the `common-*` helpers only they
  sourced: the bundle's Nix half provides those tools, and each service's setup is rendered from
  the declaration. `common-materialize-extensions`, the remote extension-delivery step, stays.
- `crates/cloud-providers` and `crates/cloud-automation-core`: start-URL stubs whose only consumer
  was `bins/cloud-worker`, which nothing ran; all three go. Browser steps go through `ah browser`
  and the Electron automation host, as CLD-M15 and CODEX-M1 already do; the site adapter designs
  that lived in `crates/cloud-providers/docs` sit beside those adapters.
- The Jules agent type, its setup script, its cloud adapters and every Devin reference. `--cloud`
  on Gemini is refused like on any agent without a cloud variant. A retired agent name in
  `llm-proxy.direct-agents` is dropped, not refused, so a generated configuration that still lists
  it keeps loading.

## Decisions

Decided by the operator on 2026-12-16 (see the status line). Each states what the design does.

- **CENV-D1, the bundle transport lives in Reprobuild.** Reprobuild restores from a private
  source (U1); Agent Harbor renders the one-line restore and the credential step and never fetches
  bundle parts itself, so `restore.sh` stays the one verifier.
- **CENV-D2, GitHub release assets carry the shipped upload.** Bundles are published as release
  assets (U2): up to 2 GiB per asset, pruned by deleting a release. When CENV-M0 shows that Claude
  Code's setup phase cannot read a release through its GitHub proxy, a private R2 bucket with a
  read-only token is the second shipped access implementation, for Claude Code.
- **CENV-D3, a cached environment restores the family's signed `latest` pointer.** The setup
  text names the family, not a manifest digest, so a publish does not rewrite any service's
  environment or rebuild its cache; the per-session step tops up halves that changed since the
  cache was built. Because whoever can write the artifact repository would otherwise run code in
  every environment's setup, `latest.json` and `restore.sh` are signed and verified first (U5), a
  prerequisite of CENV-M2.
- **CENV-D4, one service-neutral core.** `ah-cloud-sessions` is extracted from `ah-claude-cloud`
  and every service implements `CloudService`, coordinated with `@cloud-mgr` so the CLD milestones
  keep their code paths.
- **CENV-D5, one workspace file.** CPAF's artifact families are declared in
  `.agents/cloud-environments.toml`, the only file a workspace writes for cloud environments.
- **CENV-D6, Jules and Devin are gone** (CENV-AREQ6): the specs no longer describe them, CPAF's
  tables carry Antigravity instead, and CENV-M10 removes their code.
- **CENV-D7, an unfit selection is refused** (CENV-AREQ5); `--allow-unfit` applies it anyway for a
  deliberate experiment and records that it was given.

## Related documents

- [Cloud-Private-Artifact-Fetch.md](Cloud-Private-Artifact-Fetch.md): the four artifact operations.
- [Cloud-Session-Event-Capture.md](Cloud-Session-Event-Capture.md): live structured event capture, attach (`session/load`), and AHR/SSE parity across cloud providers (`CACP-AREQ1..6`).
- [3rd-Party-Agents/Cloud-Coding-Agents-Summary.md](3rd-Party-Agents/Cloud-Coding-Agents-Summary.md): the services.
- [3rd-Party-Agents/Claude-Code-Web.md](3rd-Party-Agents/Claude-Code-Web.md): CLD, the first service.
- [Browser-Automation/Codex.md](Browser-Automation/Codex.md): CODEX-AREQ1, CODEX-AREQ2.
- [Remote-LLM-Proxy.md](Remote-LLM-Proxy.md): RLP-AREQ9, Antigravity's remote RPCs.
- reprobuild-pm `spec/Workspace-Bundles.md`, `spec/Store-Bundles.md`: the bundle.
