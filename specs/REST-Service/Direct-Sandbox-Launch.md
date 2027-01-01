---
title: Direct (no-agent) Sandbox Launch — REST API
status: Draft
last_updated: 2026-12-01
---

<!-- cspell:words GARM GOSTI JIT pgid starttime buildx Buildah buildkit initramfs vsock vhost runquota runquotad RUNQUOTA overcommitting -->
<!-- cspell:ignore conmon -->
<!-- JJZCI is not a word: it is a fragment the tokenizer finds inside the
     base64 `cleanupToken` example below, so it is ignored here rather than
     added to the shared dictionary. -->
<!-- cspell:ignore JJZCI -->

# Direct (no-agent) Sandbox Launch — REST API

## Summary

This document specifies the **sandbox-job** endpoints of the existing Agent Harbor
REST service ([API.md](API.md)): launch, track, and destroy an arbitrary process
inside an isolated **substrate** — a local sandbox, a local VM, or a cloud VM —
with **no agent session** attached. It is the execution surface that CI runtimes
(first consumer: the GARM provider `garm-provider-agentharbor`) use to run
ephemeral jobs on Agent Harbor, as motivated in
[Using Agent Harbor for CI Purposes](../Using-Agent-Harbor-for-CI-Purposes.md).

The endpoints live in the **same** REST service that the per-user daemon (`ah
daemon serve`) and `ah server` already host. No new daemon is introduced. The
`ah sandbox` CLI shares this code path: with `--via-daemon` it
auto-starts the local daemon (per [Auto-Daemonization](../Auto-Daemonization.md))
and launches through these endpoints; the daemon's `local-sandbox` substrate in
turn runs the job through the very same `ah sandbox` launcher. The two
entry points therefore produce the same sandbox (see
[CLI ≡ REST equivalence](#cli--rest-equivalence)).

Campaign context: `reprobuild-specs: Sovereign-CI-Fleet-And-GOSTI-Substrate`,
Phase AH — this is **AH2**. AH3 (the GARM provider) is the primary client; AH6
(leak-safe cloud VMs) relies on the lifecycle, `cleanupToken`, TTL, and
reconcile semantics defined here. AH1 (GOSTI-backed VM creation) supplies the
`vm` and `cloud-vm` substrates.

## Goals and non-goals

Goals:

- Launch / get / list / destroy a process in a sandbox parameterized by
  `substrate` (`local-sandbox` | `vm` | `cloud-vm`).
- A lifecycle that is **leak-safe by construction**: record-before-create,
  mandatory TTL, idempotent destroy, a self-sufficient `cleanupToken`, and
  resume-or-free on restart — i.e. rules R1–R7 of
  [Using Agent Harbor for CI Purposes § Normative cleanup policies](../Using-Agent-Harbor-for-CI-Purposes.md#normative-cleanup-policies).
- A **signed capability manifest** from which the host's runner **labels** are
  derived, so a control plane can trust what a host claims to offer.
- Exactly the operations a stateless GARM external provider needs
  (`CreateInstance`, `DeleteInstance`, `GetInstance`, `ListInstances`) plus the
  ability to run the GitHub JIT runner-install script as the job's payload.

Non-goals:

- Interactive terminals (PTY attach) and dynamic-mode read-approval prompts for
  sandbox jobs. Jobs are non-interactive: they always run in `static` sandbox
  mode with the supervisor escape hatch disabled.
- Re-implementing GARM's job/webhook/JIT model. The caller supplies the command.
- Artifact storage. Logs are retained only for the tombstone window.

## Concepts

- **Sandbox job** — one process tree launched in one substrate instance. A job is
  **ephemeral**: the substrate instance (sandbox, VM, cloud VM) is created for
  the job and destroyed with it; it is never reused across jobs (R2).
- **Substrate** — where the job runs:
  - `local-sandbox` — an `ah sandbox` on the serving host (Linux: user/PID/
    mount/network namespaces + a delegated cgroup scope; macOS/Windows: the
    platform sandbox of [Sandbox Profiles](../Sandbox-Profiles.md)).
  - `vm` — a local VM created through GOSTI (AH1).
  - `cloud-vm` — a cloud instance created through GOSTI's cloud backends (AH1),
    with the extra leak-safety of AH6.
- **Ledger** — the durable, per-server record of every job. An entry is written
  _before_ its substrate resource is created (R1) and is the input of the
  startup reconcile (R4) and of the orphan reaper (R5).
- **Tombstone** — the record of a destroyed job, retained for
  `tombstoneRetentionSeconds` (default 3600) so that repeated `GET`/`DELETE`
  calls and reconcilers observe a stable final state.

## Conventions

All general conventions of [API.md § API Conventions](API.md#api-conventions)
apply: base URL `/api/v1`, JSON bodies in `camelCase`, Problem+JSON errors, the
`Idempotency-Key` header on `POST`.

### Authentication and authorization

- The endpoints sit behind the service's standard authentication middleware
  (`Authorization: ApiKey …` or `Authorization: Bearer <jwt>`). A per-user local
  daemon without configured auth binds loopback only, exactly like the rest of
  its API.
- Launching a job is equivalent to running arbitrary code on the host as the
  service user. Launch, destroy and cleanup require the resolved principal
  role `owner`, `operator`, `admin` or `platform_admin` (single-user/local
  requests resolve to `owner`); any other role may only `GET`/list. A deployment that exposes
  these endpoints beyond loopback MUST configure authentication.
- **Tenancy**: every job is owned by the tenant resolved for the request
  (`TenantContext`). List/get/destroy only ever see the caller's tenant's jobs; a
  job id from another tenant answers `404`, never `403`, so ids do not leak.

### Identifiers

- `id` — server-assigned, `sbj_` + 32 lowercase hex chars (a random 128-bit
  value). It is the GARM `provider_id`.
- `name` — caller-assigned, 1–128 chars of `[A-Za-z0-9._-]`, not starting with
  `sbj_`. Unique among the tenant's **non-tombstoned** jobs. GARM uses its
  instance name here.
- Path parameters named `{job}` accept either the `id` or the `name`. A value
  starting with `sbj_` is always treated as an id.

## Lifecycle

```
          POST                substrate       process
 (none) ───────► pending ───► starting ─────► running ───────────► exited
                   │  record      │  create       │  exits by itself    │
                   │  written     │  failed       │                     │
                   │              ▼               │ DELETE / TTL / idle │
                   │            failed ◄──────────┼─────────────────────┤
                   │              │               ▼                     │
                   └─────────────►└──────────► destroying ─────────────►└──► destroyed
                                                  (free resources)          (tombstone)
```

| state        | meaning                                                                                                                               | GARM `InstanceStatus` |
| ------------ | ------------------------------------------------------------------------------------------------------------------------------------- | --------------------- |
| `pending`    | Ledger entry written (R1); substrate resource not created yet.                                                                        | `pending_create`      |
| `starting`   | Substrate resource being created / process being spawned.                                                                             | `creating`            |
| `running`    | Process alive in the substrate.                                                                                                       | `running`             |
| `exited`     | Process exited on its own; `exitCode` (and, when observable, `commandExitCode`/`commandSignal`) is set. Substrate already freed (R2). | `stopped`             |
| `failed`     | Launch failed (substrate error, spawn error); `error` is set. Substrate already freed.                                                | `error`               |
| `destroying` | Teardown in progress (by request, TTL, idle timeout, or reconcile).                                                                   | `deleting`            |
| `destroyed`  | All resources freed; the record is a tombstone until `tombstoneExpiresAt`.                                                            | _(not listed)_        |

`terminationReason` (set once the job leaves `running`): `completed` (process
exited), `destroyed` (DELETE), `ttlExpired`, `idleTimeout`, `launchFailed`,
`serverRestart` (R4 chose FREE), `reaped` (orphan reaper / cleanup-token
teardown).

Free-on-completion (R2): when the process exits, the substrate instance is torn
down immediately; the record stays in `exited` so the caller can read the exit
code and logs, and becomes a tombstone on `DELETE` or when its TTL elapses.

### Exit codes

`exitCode` is the exit status of the job's launcher. For `local-sandbox` that is
`ah sandbox`. On Linux its status is `0` when the command succeeded and `1`
when it failed; the command's own code is also reported on the job's
stderr (`Child process exited with code N`). On macOS it is the command's own
status: its code, or `128 + N` for a command killed by signal `N`
([CLI/sandbox.md § Exit Codes](../CLI/sandbox.md#exit-codes)). A launcher
killed by signal `N` reports `128 + N`. Direct `ah sandbox`, `--via-daemon`
and a raw `POST` therefore all observe the same `exitCode`.

The job command's **own** status is reported separately, so a caller can tell
"the command exited non-zero" from "the command exited cleanly" and from "the
command never ran":

- `commandExitCode` — the command's exit code, or `null`.
- `commandSignal` — the signal that terminated the command, or `null`.

Both are `null` while the job runs, when the command never started (a launch
or sandbox-setup failure after the job reached `running`), when the job was
destroyed before the command ended, and on substrates that cannot observe the
command (today: everything but `local-sandbox` on Linux). The server attaches
no meaning to the values; interpreting them is the caller's business.

The launcher records the status in a file the server names with the hidden
`ah sandbox --command-status-file PATH` flag (`{"exitCode":N}` or
`{"signal":S}`, written atomically after the command ends). The direct CLI
path writes the same record when given the flag, so CLI-path ≡ REST-path holds
for the command's status too. The launcher, which runs outside the sandbox,
writes the record only once every process in the sandbox's cgroup has ended (its
cgroup is emptied; without that it writes none), below a descriptor of the
file's directory, to a temporary file of a new name of its own, which it
renames over whatever is at the final name; it follows no link. A reader takes
the record only from a regular file of at most 4 KiB, which it opens without
following a link and judges as the file it opened, and believes it only where it agrees
with the launcher's own exit status, which is 0 only when the command
succeeded: the record says how a command ended, never that a failed one
succeeded. So the command cannot turn the record onto another file, and where
it can reach the record's folder, the most it can do is keep the launcher from
writing one, or misstate the code of a failure. Only the Linux launcher writes a record, and a server reads none
on another platform.

A job whose request environment declares an Agent Harbor session
(`AH_SANDBOX_SESSION_ID`, the environment form of `ah sandbox --session-id`) gets
that session's notification drain endpoint, hosted by the launcher outside the
sandbox ([Agent-Notification-Channel.md](../Agent-Notification-Channel.md)
§ "The drain endpoint"). The request environment is the caller's, so the
endpoint's organization and database are never taken from it. The server writes
the declared session as the launcher's `--session-id=<id>` (one argument), and the job's
authenticated tenant and its own database with the hidden
`--notification-drain-org` and `--notification-drain-database` flags. The
endpoint resolves the declared session within that tenant only.

### The launcher's environment

The request's `env` belongs to the workload, never to the launcher. The
`local-sandbox` launcher is an `ah` process on the host, running as the
daemon's account, and it runs with the daemon's settings: its configuration
layers and the sensitive-data set its sandbox hides (the daemon's state, the
credential key stores, the browser and mail stores) are located from its own
environment, so that environment is the daemon's.

- The launcher's environment is the allow-listed base (§ Request body, `env`),
  the job identification variables and the daemon-identity variables. No
  request variable is in it.
- The server writes the request's variables to a file of its own in the job's
  directory: mode `0600`, created new. The daemon-identity names are left out,
  because their daemon values win for the workload as well. The server names
  the file with the hidden `ah sandbox --workload-env-file PATH`, and removes it
  when the launcher exits.
- The launcher reads the file and removes it at once. It refuses to start
  when the file cannot be read or holds an invalid name or a NUL. It lays the
  variables over the workload's environment where that
  environment is first collected from its own, so the workload sees what it
  would see if they had been the launcher's: the same `PATH` with the `ah`
  directory put first, the same values set after them.
- A launch from the CLI without the daemon is unchanged: that environment is
  the person's own.
- The sensitive-data set a sandbox hides is also located from the account's
  own home, its entry in the password database
  (`ah_domain_types::agent_harbor_state::account_home`; one lookup for every
  place that needs it), never only from an environment. The entries under it
  are hidden as well, with `HOME` set to it and `XDG_CONFIG_HOME`,
  `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR` and
  `AH_USER_CONFIG_LOCATION` ignored, whether `HOME` names that home or not
  (`ah_domain_types::agent_harbor_state::env_with_home`). The same
  holds for the `~/.ssh`-style list ([Local-Sandboxing-on-Linux
  §5.4.1](../Sandboxing/Local-Sandboxing-on-Linux.md)), for the state roots
  the Linux sandbox hides whole
  (`linux_state_roots_to_hide_with_account`) and for the configuration it
  seals read-only (`agent_harbor_protected_config_with_account`). Nothing a
  request or the daemon's environment says makes any of these smaller than
  the account's own home gives. No environment, a job's or anyone else's,
  can move the account's own key stores, browser profiles, state or
  configuration out of them.

### TTL and idle timeout (R3)

- `ttlSeconds` is **mandatory in effect**: when omitted the server applies
  `defaultTtlSeconds` (21600 = 6 h, GitHub's job ceiling); values above
  `maxTtlSeconds` (default 86400) are rejected with `422`. `expiresAt =
createdAt + ttl`. At `expiresAt` the job is destroyed with no further grace
  (`terminationReason: ttlExpired`). A `cloud-vm` instance is **terminated**,
  never merely stopped.
- `idleTimeoutSeconds` (optional): destroy the job when it has produced no
  stdout/stderr output for that long (`idleTimeout`).
- TTL enforcement MUST NOT depend on the caller: the server's own sweeper
  enforces it, and for `cloud-vm` the instance additionally carries its
  `expiresAt` in a cloud tag so an external reaper can enforce it with the
  ledger lost (R6).

### Destroy semantics (R7)

- `DELETE` is idempotent. Destroying a job in `destroying`/`destroyed` returns
  the current record with `200`. Destroying an `exited`/`failed` job only
  tombstones it (its substrate is already freed).
- Destroy sends the process tree a graceful termination signal, waits
  `destroyGraceSeconds` (default 10), then force-kills, then frees the
  substrate. The response is returned after the job reached `destroyed`, or
  with `202` and state `destroying` if `?wait=false` was given.
- After the tombstone expires, `DELETE` answers `404 not-found`. Clients MUST
  treat `404` on `DELETE` as success (the resource is gone — the GARM provider
  maps it to a nil error).

### Crash and restart: resume-or-free (R4)

On server startup the ledger is reconciled before the endpoints accept launches.
For each non-terminal entry the server chooses exactly one of:

- **RESUME** — only when the substrate can re-attach the job without data loss.
  No substrate implements resume in v1.
- **FREE** — otherwise, and under any uncertainty: tear the job down via its
  `cleanupToken`, mark it `destroyed` with `terminationReason: serverRestart`.

For `local-sandbox`, jobs are bound to the serving process's lifetime (on Linux
the launcher is spawned with a parent-death signal), so after a crash the
process tree is normally already gone; the reconcile still runs the
`cleanupToken` teardown, which is a no-op if nothing is left. A consequence:
a daemon hot upgrade (successor process) FREEs the `local-sandbox` jobs of the
old process; CI hosts should drain before upgrading.

### Orphans and reconcile (R5, R6)

- Every substrate resource carries owner tags. `local-sandbox`: the job id in
  the environment of every process of the job (`AH_SANDBOX_JOB_ID`), labels in
  the ledger. `vm`/`cloud-vm`: resource tags `ah-job-id`, `ah-server-id`,
  `ah-expires-at`, plus the caller's labels.
- `cloud-vm` (AH6): the server's lease reconciler compares the leases with
  the cloud's list-instances API, which is authoritative for billable
  resources; a sandbox-job lease is live only while the ledger has its job
  live, and an instance with no lease is quarantined and then terminated. `ah
gc cloud-vms` independently terminates any instance past its
  `ah-expires-at`. See [The `cloud-vm` substrate](#the-cloud-vm-substrate-ah6).
- `vm`: the same model once the GOSTI-backed substrate lands (AH1).
- `local-sandbox` (v1): the job's processes die with the server (parent-death
  signal), the startup reconcile FREEs anything the ledger still lists, and the
  cleanup-token teardown also sweeps processes by owner tag. A continuous
  orphan scan by owner tag is part of the AH6 `ah gc` integration.
- GARM additionally reconciles its own DB against `GET /sandbox-jobs` (its
  `ListInstances`), and deletes instances it does not know — the two layers are
  independent backstops.

### The `cloud-vm` substrate (AH6)

A `cloud-vm` job is one cloud instance created for the job and terminated with
it. The substrate adds nothing new to the lifecycle above; it binds each job to
the resource-management chassis the server already runs for cloud sessions
([Task-Resource-Management.md](../Task-Resource-Management.md) § 2, § 4, § 5;
[Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md) § 2,
§ 3): the instance lease, the tag-based reconciler/reaper and its quarantine.
Nothing in it knows what the job's command is for.

**Ownership.** When a CI control plane (GARM) drives these endpoints, the
control plane's own database is the **owner of record** of the runner
instance: it decides when an instance should exist and calls `DELETE`.
Teardown is **delegated** to Agent Harbor. The server guarantees that every
instance it created is terminated, whether or not the caller ever calls
`DELETE`, survives, or remembers the job. The control plane's own orphan sweep
over `GET /sandbox-jobs` stays as an independent second backstop. Agent Harbor
does not read or write the control plane's database.

**Configuration.** The substrate is available only when the server is
configured with:

- `AH_SANDBOX_CLOUD_VM_ORCHESTRATOR` — the cloud orchestrator id (`aws-ec2`, …)
  resolved from the same credential environment as cloud sessions.
- `AH_SANDBOX_CLOUD_VM_IMAGE` — the default image; a launch's `image`
  overrides it. A launch's `flavor` is the provider instance type (default:
  the adapter's).
- `AH_SANDBOX_CLOUD_VM_EXPIRY_REAPER` — a non-empty description of the
  **independent expiry reaper** deployed for this account (normally a timer
  running `ah gc cloud-vms --apply`, see below). The server refuses to enable
  the substrate without it: an instance whose job outlives every Agent Harbor
  process must still be terminated, and the only mechanisms that survive the
  server are the cloud itself and a reaper with its own liveness
  ([Cloud-VM-Adapters.md § Crash-safe lifecycle](../Cloud-VM-Adapters.md#crash-safe-lifecycle)).

Without them the substrate answers `501 substrate-unavailable`, and the reason
names the missing setting. The adapter must support the plain user-data
launch (`CloudOrchestrator::create_vm_with_user_data`); one that does not fails
the launch (`failed`, `launchFailed`) before anything is created.

**Payload.** The job's `command`, `env` and `stdin` are rendered into a
first-boot shell script delivered as the instance's user data. The script, in
order: arms an in-guest power-off at the job's `expiresAt`; runs the command
with `stdin` on its standard input; powers the instance off when the command
ends. Instances are launched with "terminate on guest shutdown", so the power
off terminates the instance. The command's status is not observable
(`commandExitCode`/`commandSignal` stay `null`); a job whose instance has
powered off is `exited` with `exitCode: null`.

**Create (R1, R2).** Before the provider call, the server commits both the
job's ledger record (`pending`) and an instance lease (`creating`,
`desired=running`, lease id = job id, `attributes.sandboxJobId`). The provider
create is idempotent under the job id (EC2 `ClientToken`; deterministic name
and adopt-by-tag elsewhere). The returned instance id is written back to the
lease before the job is reported `running`. Every instance and its root volume
carry the tags:

| tag             | value                                        |
| --------------- | -------------------------------------------- |
| `ah-owner`      | the deployment id (`AH_DEPLOYMENT_ID`)       |
| `ah-lease-id`   | the lease id (= the job id)                  |
| `ah-job-id`     | the job id                                   |
| `ah-server-id`  | the issuing server's id                      |
| `ah-expires-at` | the job's `expiresAt`, Unix seconds          |
| caller `labels` | verbatim, never overriding the reserved keys |

**Exit (R2).** The server polls the provider's tagged inventory for the
instance. When it has powered off, or is absent from two consecutive
inventories, the job is `exited` and its lease is driven to `terminated`.

**Teardown (R3, R7).** `DELETE`, TTL, idle timeout and cleanup-token
redemption first set the lease's `desired=terminated` (durable), then call the
provider's terminate and wait (bounded) for an inventory that no longer lists
the instance before marking the lease `terminated`. If the provider is
unreachable, the job still reaches `destroyed`, and the lease's
`desired=terminated` makes the reconciler finish the terminate later. A
`cleanupToken` (`cloud-vm.v1`) carries `{jobId, leaseId, orchestrator, vmId,
serverId, tenant}`. Without a ledger entry it is redeemed against the lease,
and without a lease it is redeemed by tag (`ah-job-id`, checked against
`ah-server-id`). It never terminates an instance carrying another server's id.

**Restart (R4).** Startup FREEs every non-terminal `cloud-vm` job through its
cleanup payload (above). This includes a job whose create was in flight when
the server died: the pre-spawn payload names the lease, and the lease and the
`ah-job-id` tag find the instance even though its id was never recorded.

**Reconcile (R5).** The server's lease reconciler (startup pass, then every
`AH_RECONCILE_INTERVAL_SECS`) inventories the orchestrator by `ah-owner`:

- a sandbox-job lease is **live** exactly while its job is non-terminal in the
  ledger. A lease whose job the ledger no longer has live (destroyed, or the
  ledger was lost) is reaped like an abandoned session lease;
- an instance tagged `ah-owner` with **no lease** (the lease database was lost
  or restored) is quarantined. It is terminated after it has been seen in at
  least 2 scans and is older than `AH_RECONCILE_QUARANTINE_MIN_AGE_SECS`
  (default 3600), and an operator alert is logged first.

**Independent expiry reaper (R6).** `ah gc cloud-vms` lists the
orchestrator's instances by `ah-owner` and terminates every one whose
`ah-expires-at` lies more than `--grace-seconds` (default 300) in the past. It
uses only cloud credentials (no ledger, no lease database, no running server),
previews by default, terminates with `--apply`, and never touches an instance
without both tags. Run from a timer, it bounds the life of any instance, even
one whose every Agent Harbor record is gone, to `expiresAt` + grace + timer
period. It exits `0` when nothing past its expiry remains, and `3` otherwise.

**Divergence (alerting).** Two conditions mean the reconcile sources disagree:
the reconciler's `leaked` gauge staying above zero longer than one quarantine
window, and `ah gc cloud-vms` finding (or failing to terminate) an expired
instance. Both are logged at WARN under the `ah::sandbox_jobs::cloud_vm`
target. Comparing against the control plane's database is the control plane's
side (GARM's sweep).

### `cleanupToken`

An opaque string returned with every job. Its contract (shared with the
`FsSnapshotProvider` / `PreparedWorkspace` cleanup token):

1. **Self-sufficient** — it carries enough information to tear down the job's
   substrate resources _without_ the ledger entry (a crashed/relocated ledger
   must not strand a resource).
2. **Idempotent** — tearing down an already-freed resource is a no-op success.
3. **Safe against reuse** — it identifies the resource precisely (e.g. PID plus
   process start time, VM/instance id plus owner tag) so a recycled PID or a
   foreign instance is never killed.
4. **Format** — `<substrate>.<version>.<base64url(JSON)>`; clients MUST NOT parse
   it. `local-sandbox.v1` carries `{jobId, pid, startTime, tenant, serverId}`
   where `startTime` is the launcher's kernel start time (Linux
   `/proc/<pid>/stat` field 22). Its teardown kills the recorded launcher's
   process group only if the start time still matches, then kills any
   same-user process whose environment carries `AH_SANDBOX_JOB_ID=<jobId>`
   (this covers the window between spawn and the ledger update). A job started
   from a starting point also carries `workspaceBranch` (the snapshot
   provider's handle on the job's branch), which the teardown drops.

`POST /sandbox-jobs/cleanup` redeems a token (see below). Tokens are only
redeemable on the server that issued them and within the issuing tenant.

## Endpoints

### Capability manifest

`GET /api/v1/sandbox/capabilities` → `200`

Returns a signed statement of what this host offers. Labels are derived **only**
from the signed payload.

```json
{
  "payload": "<base64url of the exact manifest JSON bytes>",
  "signature": "<base64url Ed25519 signature over the payload bytes>",
  "alg": "Ed25519",
  "keyId": "ahcap-3f1c9a0b7d2e4c51",
  "publicKey": "<base64url 32-byte Ed25519 public key>",
  "manifest": { "...": "decoded copy of payload, informational only" }
}
```

Manifest (`schema: "ah.sandbox.capabilities/v1"`):

```json
{
  "schema": "ah.sandbox.capabilities/v1",
  "serverId": "ahsrv-…",
  "issuedAt": "2026-09-24T12:00:00Z",
  "expiresAt": "2026-09-24T12:10:00Z",
  "os": "linux",
  "arch": "x86_64",
  "substrates": [
    {
      "name": "local-sandbox",
      "available": true,
      "isolation": ["pid", "mount", "network", "cgroup"]
    },
    {
      "name": "vm",
      "available": false,
      "reason": "no VM substrate is wired into this server (AH1)"
    },
    {
      "name": "cloud-vm",
      "available": false,
      "reason": "no cloud-VM substrate is wired into this server (AH1/AH6)"
    }
  ],
  "limits": { "maxTtlSeconds": 86400, "defaultTtlSeconds": 21600 },
  "labels": ["ah-sandbox", "ah-substrate-local-sandbox", "linux", "x64"],
  "startingPoints": { "supported": true, "kinds": ["clean-build", "clean-clone"] }
}
```

Signing rules:

- The key is an Ed25519 key held by the server (per-user daemon: generated on
  first use in the daemon state directory, mode `0600`). `keyId` = `ahcap-` + the
  first 16 hex chars of `SHA-256(publicKey)`.
- The signature covers the **exact `payload` bytes**. Verifiers MUST verify
  against the decoded `payload`, never against a re-serialization of `manifest`
  (no JSON canonicalization is required or assumed).
- A verifier MUST pin the expected `keyId`/`publicKey` out of band (GARM provider
  config) and MUST reject an expired manifest (`expiresAt` in the past) — the
  embedded `publicKey` is a convenience for key enrollment, not a trust root.
- Labels: `ah-sandbox` for every manifest; `ah-substrate-<name>` for each
  **available** substrate; the OS (`linux`, `macos`, `windows`) and the GitHub
  architecture spelling (`x64`, `arm64`); plus operator-configured extra labels.
  A consumer MUST NOT advertise a label for a substrate that is not
  `available`.

### Launch

`POST /api/v1/sandbox-jobs` → `201 Created` (body: [SandboxJob](#sandboxjob))

```json
{
  "name": "garm-runner-7f3a",
  "substrate": "local-sandbox",
  "command": ["bash", "-s"],
  "stdin": "#!/bin/bash\n# GitHub JIT runner install script …\n",
  "env": { "RUNNER_JIT_CONFIG": "…" },
  "workingDirectory": null,
  "labels": { "garm-pool-id": "p-123", "garm-controller-id": "c-9" },
  "ttlSeconds": 21600,
  "idleTimeoutSeconds": null,
  "sandbox": {
    "allowNetwork": true,
    "memoryMax": "8G",
    "pidsMax": 4096,
    "cpuMax": "400000 100000",
    "tmpfsSize": "1G"
  },
  "image": null,
  "flavor": null
}
```

- `command` (required, non-empty argv) — executed directly, not through a shell.
- `stdin` (optional) — UTF-8 text written to the process's stdin, then closed.
  This is how a GARM provider delivers the JIT runner-install script without a
  shared filesystem. Max 1 MiB. Without it stdin is `/dev/null`.
- `env` (optional) — **the complete** caller-supplied environment. The server
  does not leak its own environment into the job: the job sees an allow-listed
  base (`PATH`, `HOME`, `USER`, `LOGNAME`, `LANG`, `TMPDIR`, and — needed by the
  Linux launcher for its delegated cgroup scope — `XDG_RUNTIME_DIR`,
  `DBUS_SESSION_BUS_ADDRESS`; Windows: `SystemRoot`, `USERPROFILE`, `TEMP`,
  `TMP`) overlaid with `env`, plus the job identification variables
  `AH_SANDBOX_JOB_ID` (the owner tag) and `AH_SANDBOX_JOB_NAME`.
  Values are treated as secrets: never logged, never echoed back. They reach
  the job's command only, never the launcher that builds its sandbox
  (§ The launcher's environment).
- `workingDirectory` (optional) — a host path that becomes the sandbox
  workspace (copy-on-write where a snapshot provider exists, exactly as with
  `ah sandbox`). The directory where the server keeps its jobs, or one in it, is
  refused (`400`), whatever the substrate. When omitted, the server creates a
  fresh, empty, per-job directory and deletes it on teardown. On the
  `local-sandbox` substrate a named directory is accepted only when the first
  five of these hold; otherwise the answer is `400 invalid-request` naming
  `workingDirectory`, and nothing is recorded:
  - resolved through its links, it is at or below one of the server's
    workspace roots: the `[sandbox-jobs] workspace-roots` key, read from the
    host's own configuration layers only ([Configuration.md](../Configuration.md)),
    else the daemon account's home as its passwd entry gives it (never `HOME`);
  - it, and every directory from that root down to it, is a real directory
    (no component a symbolic link), owned by the daemon's account and not
    writable by its group or by others;
  - it is not, is not inside, and does not contain one of the daemon's own
    directories (its database, the job ledger, the managed state root, the
    configuration directories) or a path of the set a sandbox hides (§ The
    launcher's environment), the credential folders a sandbox hides under
    the home included (`~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.config/gcloud`,
    `~/.kube`, `~/.docker`; one list for both,
    `ah_domain_types::agent_harbor_state::HOME_CREDENTIAL_FOLDERS`), under the
    daemon's `HOME` and under its account's own home, whatever the root. The home
    itself contains that set, so it is refused;
  - the workspace the launcher makes writable for a job started in it, which
    `ah sandbox` takes as the nearest enclosing directory with a workspace
    marker (`.ah-workspace` and the others of
    `ah_core::repository_isolation::workspace_root`), else the Git worktree
    that holds it, else the directory itself, passes the first and third
    checks as well (the second covers it, since it lies between the root and
    the directory). A directory in a Git repository whose worktree is the
    home, or below a marker above every root, is therefore refused. The
    workspace is determined when the request is checked; a marker or
    repository created above the directory after that is not seen;
  - when the root is the default one (the key unset, so the passwd home),
    neither the directory nor that workspace has a part of its path below
    the home that begins with a dot, or is `~/bin` or inside it: what a job
    leaves in `~/.config/systemd/user`, `~/.config/autostart` or
    `~/.local/bin` runs outside every sandbox. Nor may it lie in, or hold,
    the real directory or file behind such a part when that is a link
    (`~/bin` linking to `~/dotfiles/bin` refuses `~/dotfiles/bin` and
    `~/dotfiles`, and a directory whose workspace is `~/dotfiles`;
    `~/.bashrc` linking to `~/dotfiles/bash/.bashrc` refuses
    `~/dotfiles/bash`; likewise `~/.local/bin`, `~/.config/systemd/user`,
    `~/.config/autostart`), unless that directory is the home or holds it.
    Not covered: a link deeper in the home (`~/.config/x` linking
    elsewhere), and a link whose target does not exist yet when the request
    is checked. A root the key names admits them all: whoever needs such a
    directory names it, or a directory above it, in `workspace-roots`;
    naming the home itself admits every such directory and is not advised;
  - The server opens the directory once, component by component without
    following a link, when it checks it, and the job's launcher starts in
    **that** open directory (`fchdir` before `exec`), whatever its path names
    by then. The launcher then works with the directory's path: it resolves
    its working directory to a path and starts only when that path, opened
    from `/` without following a link, is the directory it is in (the same
    device and inode); otherwise the job fails before its command starts. A
    change to the path after that check is not detected. A server that has
    no workspace root policy refuses every `workingDirectory`. A job made
    from a starting point, and a job with no `workingDirectory`, run in a
    directory the server made and are not checked by the gate. A replayed
    `Idempotency-Key` returns its job before any of these checks.
- `labels` — string map, ≤ 64 entries; keys `[a-z0-9._/-]{1,63}`, values ≤ 256
  chars. Used for filtering and as owner tags (R1).
- `sandbox` — the non-interactive subset of the `ah sandbox` options.
  Jobs always run in `static` mode with the escape hatch disabled
  (`--no-escape`); dynamic mode is rejected. `[status:approved]` It gains
  `dockerApi` (`--docker-api`), and an omitted `allowKvm` means `false` for a
  job (see [Docker and KVM in a job](#docker-and-kvm-in-a-job-statusapproved)).
  `[status:proposed]` `allowNestedSandbox` (`--allow-nested-sandbox`, default
  `false`) lets the job's workload start its own `ah sandbox`: the job
  delegates a cgroup subtree below its own limits, which a nested `ah` uses in
  place of the user manager it cannot reach
  ([Local-Sandboxing-on-Linux § 31](../Sandboxing/Local-Sandboxing-on-Linux.md#31-nested-sandboxes-statusproposed)).
  This is what a CI runner that is itself a job needs for CI jobs that use
  Agent Harbor sandboxes.
- `image`, `flavor` — substrate-specific (VM image / instance type); ignored by
  `local-sandbox` and rejected (`422`) when set for it.
- `startingPoint` (optional) — start the job's workspace from an existing
  [starting point](../Session-Starting-Points.md) instead of an empty directory.
  See [Starting a job from a starting point](#starting-a-job-from-a-starting-point).
  Mutually exclusive with `workingDirectory` (`422 invalid-sandbox-option`).

Idempotency and duplicates — the two retry-safety mechanisms a stateless
provider needs:

- An `Idempotency-Key` header replayed within 24 h by the same tenant returns
  the original job (`200`) instead of launching a second one, except while a
  [server setting](#server-settings-that-stop-every-launch) stops every launch.
- A `name` that belongs to a live (non-tombstoned) job of the tenant answers
  `409 name-conflict` with the existing job's id in `existingJobId`. GARM retries
  therefore never double-launch.

The response is returned once the job reached `running`, `exited` or `failed`
(the launch waits for the substrate spawn, not for the process to finish). A
substrate spawn failure is reported as a `201` job in state `failed` with
`error` set — the ledger entry exists and must be observable — not as a 5xx.

### Starting a job from a starting point

**Status: implemented for `local-sandbox`** (Sovereign-CI-Fleet AH5); `vm` and
`cloud-vm` reject the field (see "Substrates").

A launch may name a starting point. The job's workspace is then a **writable
branch** of that starting point's snapshot, created for the job and dropped with
it. That is the same branch-per-session rule `ah task --from-snapshot` follows
([Session Starting Points § CLI Flags](../Session-Starting-Points.md#cli-flags)),
applied to a job. The job never writes to the starting point itself, so R2
(no reuse across jobs) and the no-residue invariant still hold: everything a job
writes is discarded with its branch.

```json
"startingPoint": { "snapshotId": "snap-abc123" }
```

or, resolved by the server at launch:

```json
"startingPoint": {
  "repo": "https://github.com/org/repo",
  "ref": "refs/heads/main",
  "kind": "clean-build",
  "maxAgeSeconds": 604800
}
```

- `snapshotId` — an existing starting point, exactly as `--from-snapshot`.
- `repo` + `ref` + `kind` (`clean-build` | `clean-clone`) — the newest
  starting point of that kind for `ref` that this server holds for the
  execution environment the job runs in. Freshness is the server's
  [Tracked Branch Maintenance](../Session-Starting-Points.md#tracked-branch-maintenance)
  loop's job: a caller that wants `ref` kept warm configures it as a tracked
  ref. That loop does not yet build `local-sandbox` (host filesystem-snapshot)
  starting points; doing so is planned in
  [Session Starting Points § Planned Changes: Filesystem-Snapshot Maintenance for `local-sandbox` Starting Points](../Session-Starting-Points.md#planned-changes-filesystem-snapshot-maintenance-for-local-sandbox-starting-points)
  `[status:approved]`. A launch never builds a starting point inline. It either finds one or
  fails, so launch latency stays bounded.
  A starting point is "for" `ref` when it records `ref` as its source ref, or
  when `ref` is the commit it was made from; it must be stored by this server's
  branching snapshot provider and be valid for the local host's OS and CPU. The
  ref is not fetched at launch.
- `maxAgeSeconds` (optional, either form) — reject a resolved starting point
  older than this.
- **No starting point** (unknown `snapshotId`, no match, or older than
  `maxAgeSeconds`) → `422 starting-point-unavailable` with the resolved key in
  the error detail (and in the `startingPointKey` extension member). Resolution
  happens before the ledger entry is written, so, as for `501`, nothing is
  recorded for such a launch. The server never silently falls back to an empty workspace,
  because a caller that asked for a warm start must be able to tell when it got
  a cold one. A caller that tolerates a cold start retries without the field.
- **Substrates.** `local-sandbox` needs a snapshot provider that can branch
  (AgentHarborFS, ZFS, Btrfs; [FS Snapshots Overview](../FS-Snapshots/FS-Snapshots-Overview.md)).
  On a host without one, the field is rejected with `422 invalid-sandbox-option`
  and the capability manifest does not advertise it. The per-user daemon
  probes its state directory for such a provider at startup and serves the
  starting points of its starting-point store. `vm` and `cloud-vm` will map it
  onto [Image-Backed Starting Point Layers](../Session-Starting-Points.md#image-backed-starting-point-layers);
  until then they reject it: `501 substrate-unavailable` when the substrate
  itself is unavailable, otherwise `422 invalid-sandbox-option`.
- **Capability manifest:** `startingPoints: { supported: bool, kinds: [...] }`,
  plus `reason` when unsupported.
- **The job record** echoes the resolved `startingPoint` as
  `{ "snapshotId", "repo", "ref", "kind", "sourceCommit", "createdAt" }`, so a
  caller can see which state its job started from. `ref` is the requested ref,
  else the ref the starting point records, else `null`; `kind` is `dirty` when
  a `snapshotId` names a dirty starting point.
- **Cleanup.** The per-job branch is an owned resource of the job (R1, R5). It
  is created after the ledger entry and removed on exit (R2), by destroy, the
  TTL sweeper and the startup reconcile, exactly like the empty per-job
  directory. The branch is recorded in the ledger entry and in the job's
  `cleanupToken`, so cleanup-token teardown drops it too. A branch that fails
  to drop stays recorded and the sweeper retries it. Failing to create the
  branch fails the launch like a spawn failure (`201`, `failed`,
  `launchFailed`). Starting points themselves
  are managed by the [cache-management](../Session-Starting-Points.md) rules:
  a starting point that a live job's branch descends from is in use and never
  evicted. The server refuses to delete it (`409`), and `ah gc` reads the
  durable ledger and skips it.

What a starting point should _contain_ for a given kind of job is decided by the
caller (the starting point's project and its `build-command`), not by this API.

### Docker and KVM in a job `[status:approved]`

> Approved, 2026-12-04, by the operator, Zahary Karadjov (relayed by rq-reform-mgr), with per-container resource-governor leasing opt-in (a configured
> admission program; RunQuota through the `runquota` preset). Proposed
> 2026-12-01, for the deliverable that makes every Linux CI runner a sandbox
> job. The mechanics and the operator's four answers (podman, a per-job
> subordinate-id slice, the `docker-container` buildx driver only, a
> container without `--memory` measured rather than capped) are in
> [Local-Sandboxing-on-Linux § 23.1](../Sandboxing/Local-Sandboxing-on-Linux.md#231-a-docker-compatible-api-in-a-static-mode-sandbox-statusapproved)
> and [§ 23.2](../Sandboxing/Local-Sandboxing-on-Linux.md#232-devkvm-in-a-static-mode-sandbox-statusapproved).
> `allowKvm` is not offered until the host-`/dev` exposure is fixed
> ([issue](../../issues/2026-12-01-ah-sandbox-keeps-the-hosts-dev-so-kvm-tun-vsock-gpu-and-the-callers-terminals-are-reachable.org)).

Today's container CI runners serve jobs that call `docker` (`pull`, `run`,
`buildx build`, `compose`, sometimes `--privileged` with `/dev/fuse`) and jobs
that need `/dev/kvm` (NixOS VM tests, QEMU). A `local-sandbox` job on Linux
gets both as follows. The host's own Docker, Podman, containerd, libvirt and
Incus daemons stay unreachable in every case.

**How a job asks for Docker.** It sets `sandbox.dockerApi: true`.

- `dockerApi` requires `allowContainers` not to be `false`. A request with
  `dockerApi: true` and `allowContainers: false` is refused with
  `422 invalid-sandbox-option`.
- A job usually also sets `allowNetwork: true`, because pulling images needs
  egress. Without it, only images the job loads itself (`docker load`) are
  available.
- `allowContainers` alone (the `ah sandbox` default) still starts no service.
  Agent sessions also run with containers allowed by default, and must not
  get a daemon nobody asked for.

**What the job gets.**

- A per‑job `podman system service` serving the Docker‑compatible API at
  `/run/docker.sock`. `/var/run/docker.sock` is the same socket.
- `DOCKER_HOST=unix:///run/docker.sock`, `CONTAINER_HOST` set to the same
  value, and `DOCKER_CONFIG` pointing into the job's container state. These
  are set before the request's `env` is applied, so the request may override
  them; that does not make a host daemon reachable.
- `AH_SANDBOX_DOCKER_API=podman`, so a job can tell which implementation
  answers.
- Container storage only in `<job directory>/containers/`, and a
  subordinate‑id slice of its own (§23.1).

**GitHub runner features.** The runner drives these through the `docker` CLI
([container jobs](https://docs.github.com/en/actions/writing-workflows/choosing-where-your-workflow-runs/running-jobs-in-a-container),
[service containers](https://docs.github.com/en/actions/using-containerized-services/about-service-containers);
the commands are those of the runner's
[`DockerCommandManager`](https://github.com/actions/runner/blob/main/src/Runner.Worker/Container/DockerCommandManager.cs)).

| Feature                                                                    | Supported?                                                                                                                        |
| -------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------- |
| `container:` (job runs in a container; the runner binds the Docker socket) | yes; the bound socket is the job's own                                                                                            |
| `services:` without health options                                         | yes; `ports:` publish inside the job's network namespace only                                                                     |
| `services:` with `--health-cmd` options                                    | **only if** `t_ah_sandbox_job_docker_healthcheck_turns_healthy` passes; otherwise this choice returns to a human (§23.1 reversal) |
| `uses: docker://…` and Dockerfile actions                                  | yes; Dockerfile actions build with `docker build` (Buildah behind the compat API)                                                 |
| `docker buildx build`                                                      | with the `docker-container` driver (what `docker/setup-buildx-action` creates), not with buildx's default `docker` driver         |
| `docker compose`                                                           | yes                                                                                                                               |
| `docker run --privileged`, `--device /dev/fuse`                            | yes, confined to the job (§23.1)                                                                                                  |
| per‑container `--memory`, `--cpus`, `--pids-limit`                         | not enforced; the job's own limits bound every container                                                                          |
| host networking or devices beyond the job's                                | never                                                                                                                             |

**`/dev/kvm`.**

- `allowKvm: true` makes the host's `/dev/kvm` reachable in the job. Nothing
  else is added: no `vhost` or `vsock` device. A VM in the job uses QEMU
  user‑mode networking.
- `allowKvm: false` hides `/dev/kvm`.
- For a job, an omitted `allowKvm` means `false`. This differs from the
  interactive `ah sandbox` default, which grants KVM when the host has it. A
  CI job states what it needs, and the runner pool that serves KVM jobs is
  labelled for it.

**Capability manifest.** The `local-sandbox` substrate entry gains a
`features` object:

```json
"features": {
  "dockerApi": { "available": true, "implementation": "podman", "version": "5.8.7" },
  "kvm": { "available": false, "reason": "/dev/kvm is absent on this host" }
}
```

- A feature is available only when its prerequisites hold at manifest time:
  - `dockerApi`: podman, `newuidmap` and `newgidmap`, and a subordinate range
    of at least 65536 ids for the service user.
  - `kvm`: a `/dev/kvm` the service user can open.
- Each available feature adds a label: `ah-docker` or `ah-kvm`. As with
  substrates, a consumer must not advertise a label for a feature that is not
  available.
- A request for an unavailable feature is refused with
  `422 invalid-sandbox-option`, naming the feature and the manifest's reason.
- A request for `dockerApi` when every subordinate slice is held by a live job
  answers `503 capacity-exhausted`.

**Teardown and residue.**

- The no‑residue invariant ([Isolation status](#isolation-status-linux-local-sandbox))
  extends to containers.
- Before a job reaches `destroyed` or `exited`, teardown has done all of this:
  - removed `<job directory>/containers/`, from inside a namespace that maps
    the job's slice;
  - left no process with a uid of the slice;
  - left no file with an id of the slice under the daemon's state directory or
    the service user's home.
- A cleanup‑token teardown and the reapers do the same from the slice the
  token records.

**Tests.** These live in `crates/ah-cli/tests/sandbox_jobs_docker_linux.rs`
and `crates/ah-cli/tests/sandbox_jobs_kvm_linux.rs`.

- **How they run.** Each test launches its job with a raw `POST` to a daemon
  the test owns, and runs in the blocking `Sandbox isolation | x86_64-linux`
  job.
- **Missing prerequisites fail.** A host without podman, subordinate ids or
  `/dev/kvm` fails these tests and names what is missing; they never pass
  silently.
- **Images and payloads** come from a registry mirror the test starts, or
  from `docker load` of a Nix‑built image, so the tests need no internet.
- **Each test fails before the implementation.** Today nothing serves
  `/run/docker.sock`, and `allowKvm: false` does not hide `/dev/kvm`.

The tests:

- `t_ah_sandbox_job_docker_run_small_image`: `docker run --rm <busybox> true`
  exits 0.
- `t_ah_sandbox_job_docker_buildx_build_trivial_dockerfile`:
  `docker buildx create --driver docker-container --use`, then
  `docker buildx build --load` of a two‑line Dockerfile. The built image runs.
- `t_ah_sandbox_job_docker_compose_up_one_service`: `docker compose up -d` of
  a one‑service file reaches `running`; `docker compose down` succeeds.
- `t_ah_sandbox_job_docker_healthcheck_turns_healthy`: a container with
  `--health-cmd true --health-interval 1s` reaches `healthy` within 30 s.
  This is the §23.1 reversal condition.
- `t_ah_sandbox_job_runs_the_github_runner_container_sequence`: the runner's
  sequence for a `container:` job with one service:
  1. `network create`;
  2. `create` with `-v /var/run/docker.sock:/var/run/docker.sock`, the
     workspace bind and `--network-alias`;
  3. `start`, then `exec` in the job container, which reaches the service by
     its alias;
  4. `rm --force` and `network rm`.
- `t_ah_sandbox_job_docker_privileged_stays_in_the_job`: a
  `--privileged -v /:/host` container is confined to the job:
  - its `/proc/self/uid_map` maps 0 to an id of the job's slice;
  - writing `/host/etc` fails with `EROFS`;
  - `/host/var/lib/incus` and the host's runtime directory are absent;
  - writing its cgroup's `memory.max` fails.
- `t_ah_sandbox_job_host_docker_socket_unreachable`: the job's
  `/run/docker.sock` and `/var/run/docker.sock` answer `GET /info` as the
  job's podman. A sentinel container is started on a podman service the test
  runs outside the sandbox. It is absent from the job's
  `docker ps --all`, and that service's socket path is absent in the job.
- `t_ah_sandbox_job_docker_resource_flags_are_bounded_by_the_job`:
  `docker run --memory 64m` is reported as the compat API reports it. A
  container that allocates more than the job's `memoryMax` is killed by the
  job's own limit.
- `t_ah_sandbox_job_docker_leaves_no_residue`: a job pulls an image whose
  entrypoint drops to uid 999 and writes a volume. After `DELETE`:
  - `<job directory>/containers/` is gone;
  - no process has a uid of the job's slice;
  - no file with a slice id remains under the daemon's state directory, the
    service user's home or `/tmp`;
  - a second job gets the slice back.
- `t_ah_sandbox_job_docker_api_refused_without_containers`: `dockerApi: true`
  with `allowContainers: false` answers `422`.
- `t_ah_sandbox_job_kvm_boots_tiny_guest`: with `allowKvm: true`, the job runs
  `qemu-system-x86_64 -accel kvm -nographic -no-reboot` with a Nix‑built
  kernel and initramfs, with no TCG fallback:
  - the guest prints a marker and powers off;
  - QMP `query-kvm` returns `{"enabled": true, "present": true}`
    ([QMP reference](https://www.qemu.org/docs/master/interop/qemu-qmp-ref.html),
    [`-accel`](https://www.qemu.org/docs/master/system/invocation.html)).
- `t_ah_sandbox_job_kvm_hidden_without_allow_kvm`: with `allowKvm` omitted and
  with `false`, `open("/dev/kvm")` fails in the job, and the same QEMU
  invocation exits non‑zero.

### Host integrations in a sandbox job `[status:approved]`

> Approved, 2026-12-06, by the operator, Zahary Karadjov (relayed by
> rq-reform-mgr). Proposed 2026-12-01, for the deliverable that makes every
> Linux and macOS CI runner a sandbox job; restated 2026-12-04 as a generic
> mechanism.

A CI host may run a service that its jobs' builds should use: a resource
governor that keeps the host busy without overcommitting its memory, a build
cache, a license server. A job reaches such a service only when the host
configures a host integration for sandbox jobs
(`[sandbox-jobs.integrations.<name>]`,
[Configuration](../Configuration.md#sandbox-host-integrations)). None is
configured by default, and a job without one runs as before. The carrying
rules are those of every `ah sandbox` launch
([Local-Sandboxing-on-Linux § 5.4.2](../Sandboxing/Local-Sandboxing-on-Linux.md#542-host-endpoints-carried-into-a-sandbox-statusapproved)).

**Which endpoint.** Only the host's configuration names an integration, never
a request. A request whose `env` names a variable that a configured
integration sets for the job is refused with `422 invalid-sandbox-option`,
naming the variable. With the `runquota` preset these are `RUNQUOTA_SOCKET`,
`RUNQUOTA_ENDPOINT_OWNER_UID`, `RUNQUOTA_ENDPOINT_GROUP`, `RUNQUOTA_CLASS`,
`RUNQUOTA_CGROUP_ROOT` and `RUNQUOTA_AGENT_SESSION_SCOPE`; a variable no
integration sets stays the job's to choose.

**Size.** With an integration that delegates a cgroup subtree, a runner's
size is whatever its service grants, not its vCPU count.

- The request's `cpuMax` and `memoryMax` then bound only the job's processes
  that the service's client has not placed in the delegated subtree
  ([Local-Sandboxing-on-Linux § 21](../Sandboxing/Local-Sandboxing-on-Linux.md#21-cgroups-v2-layout)).
  Work placed there is held to the limits its client sets.
- The whole job stays under `memory.max` = the
  [host-relative](../Configuration.md#host-relative-resource-defaults)
  `memory-max`.
- Without such an integration, `cpuMax` and `memoryMax` keep their meaning as
  the job's hard limits.

**With the `runquota` preset.** A step asks RunQuota for `--width 1:<cores>`,
where `<cores>` is the count the job sees: the host's cores, because a sandbox
has no CPU affinity mask. It runs at the width it is granted. The class comes
from the endpoint (a `class-ci.sock` endpoint grants class `ci`), or from the
preset's `class` where the host serves no class sockets (macOS today). The
preset sets no `RUNQUOTA_SESSION`: a runner exists before its job is
assigned, so the job's first step names its session
(`ci/<owner>/<repo>/<run>.<attempt>/<job>`; for example, metacraft-github-actions'
`setup-dev-env` does this).

**Tests.** These live in `crates/ah-cli/tests/sandbox_jobs_rest.rs` and
`sandbox_integrations_linux.rs`, and each fails before the change. The generic
ones use a socket server the test starts and owns, and need no RunQuota:

- `t_ah_sandbox_job_reaches_its_integration_socket`: a job's step connects
  to the test's server through the configured integration's `{socket}`.
  Negative control, `t_ah_sandbox_job_without_integration_has_no_socket`.
- `t_ah_sandbox_job_integration_socket_not_replaceable`: inside the job, the
  socket cannot be unlinked, renamed or bound over.
- `t_ah_rest_env_cannot_name_integration_variables`: a request that sets a
  variable of the job's configured integration is refused with `422`; the
  same request with no integration configured is accepted.
- `t_ah_sandbox_job_cannot_raise_its_bounds`: writes to the `cpu.max` and
  `memory.max` of the job's own cgroups fail inside the job.
- Preset, against a test-owned `runquotad`:
  - `t_ah_sandbox_runquota_preset_ci_step_holds_host_lease`: a job's step that
    runs `runquota run -- sleep` shows its lease in the daemon's
    `runquota leases --json`, with session `ci/...` and class `ci`. The session
    is joined through `sessions --json` and `status --json`.
  - `t_ah_sandbox_runquota_preset_leased_step_runs_at_granted_width`: for each
    N in 1..cores, a step granted N CPUs consumes about N CPUs of CPU time per
    second of wall time, even with `cpuMax` below N; a busy loop that holds no
    lease is throttled to `cpuMax`.

### Get

`GET /api/v1/sandbox-jobs/{job}` → `200` [SandboxJob](#sandboxjob) | `404`.

### List

`GET /api/v1/sandbox-jobs?label=<k>=<v>&state=<s>&substrate=<s>&includeTombstones=<bool>`
→ `200 { "items": [SandboxJob…] }`

`label` may repeat (AND). Tombstones are excluded unless `includeTombstones=true`.
This is GARM's `ListInstances` (filtered by `garm-pool-id`).

### Destroy

`DELETE /api/v1/sandbox-jobs/{job}[?wait=false]` → `200` (destroyed) | `202`
(destroying, when `wait=false`) | `404` (unknown — treat as success).

### Logs

`GET /api/v1/sandbox-jobs/{job}/logs?stream=stdout|stderr&offset=<n>` →
`200 text/plain` with the bytes from `offset` (default 0) to the current end, at
most 1 MiB per response, and the header `X-Ah-Log-Next-Offset`. Logs are kept
until the tombstone expires. The CLI `--via-daemon` path polls this endpoint.

### Cleanup-token teardown

`POST /api/v1/sandbox-jobs/cleanup` `{ "cleanupToken": "…" }` → `200
{ "outcome": "freed" | "alreadyFreed" }`

Idempotent teardown for reapers that hold a token but no live job (R5, R7). If
the token names a ledger entry, this is equivalent to `DELETE`. Otherwise the
substrate tears the resource down from the token alone. Malformed tokens →
`400`; tokens of another server or tenant → `404`.

### SandboxJob

```json
{
  "id": "sbj_01j8z6q6x7m3v2k9c4b5n8r1td",
  "name": "garm-runner-7f3a",
  "substrate": "local-sandbox",
  "state": "running",
  "terminationReason": null,
  "exitCode": null,
  "commandExitCode": null,
  "commandSignal": null,
  "error": null,
  "labels": { "garm-pool-id": "p-123" },
  "command": ["bash", "-s"],
  "createdAt": "2026-09-24T12:00:00Z",
  "startedAt": "2026-09-24T12:00:01Z",
  "endedAt": null,
  "expiresAt": "2026-09-24T18:00:00Z",
  "tombstoneExpiresAt": null,
  "ttlSeconds": 21600,
  "idleTimeoutSeconds": null,
  "cleanupToken": "local-sandbox.v1.eyJqb2JJZCI6…",
  "host": { "serverId": "ahsrv-…", "os": "linux", "arch": "x86_64" },
  "addresses": [],
  "links": { "self": "/api/v1/sandbox-jobs/sbj_…", "logs": "/api/v1/sandbox-jobs/sbj_…/logs" },
  "startingPoint": null
}
```

`env` and `stdin` are never returned. `startingPoint` is the resolved starting
point (see [Starting a job from a starting point](#starting-a-job-from-a-starting-point)),
or `null`.

## Error model

Problem+JSON ([API.md § API Conventions](API.md#api-conventions)) with a stable
machine-readable `code` extension member. `type` is
`https://docs.agent-harbor.com/errors/sandbox-jobs/<code>`.

| status | `code`                       | when                                                                                                                                                                                           |
| ------ | ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 400    | `invalid-request`            | malformed body, empty `command`, bad `name`/label syntax, malformed token                                                                                                                      |
| 403    | `forbidden`                  | caller's roles do not permit launch/destroy                                                                                                                                                    |
| 404    | `not-found`                  | unknown job (incl. other tenants' jobs, expired tombstones), foreign token                                                                                                                     |
| 409    | `name-conflict`              | `name` in use by a live job; body carries `existingJobId`                                                                                                                                      |
| 422    | `invalid-sandbox-option`     | `ttlSeconds` > max, dynamic mode requested, `image`/`flavor` on local-sandbox, `startingPoint` with `workingDirectory`, on a host without a branching snapshot provider, or on `vm`/`cloud-vm` |
| 422    | `starting-point-unavailable` | `startingPoint` names no starting point this server holds, or one older than `maxAgeSeconds`                                                                                                   |
| 501    | `substrate-unavailable`      | the requested substrate has no backend on this server (`vm`/`cloud-vm` pre-AH1)                                                                                                                |
| 503    | `admission-shed`             | control plane saturated; retry later (same gate as session launches)                                                                                                                           |
| 503    | `capacity-exhausted`         | `maxConcurrentJobs` reached for the substrate; retry later                                                                                                                                     |

A `501 substrate-unavailable` is returned **before** any ledger entry is
written: nothing was recorded, nothing can leak. A `workingDirectory` the
server refuses is a `400 invalid-request` naming the field, also before
anything is recorded.

## CLI ≡ REST equivalence

The `ah sandbox` command offers a client path onto these endpoints
(`--via-daemon`, `--detach`). Its flags, stdin/environment forwarding and exit
status are specified in the CLI specification
[`specs/CLI/sandbox.md`](../CLI/sandbox.md). The domain contract is:

- **One request model.** The CLI client builds the same
  `CreateSandboxJobRequest` a REST caller sends. The `local-sandbox`
  substrate turns every job into a sandbox-launcher invocation through a
  single translation (`SandboxJobOptions` → launcher options). That
  translation always enforces static mode and a disabled escape hatch.
- **One launcher.** The substrate runs the same sandbox launcher the
  in-process path uses, with the sanitized environment described in
  [Launch](#launch). A job launched from the CLI through the daemon, one
  launched by a raw `POST`, and an in-process run with the same options
  therefore get the same sandbox and report the same exit status.
- **Auto-daemonization.** The client path discovers or starts the per-user
  daemon exactly like every other on-demand client
  ([Auto-Daemonization](../Auto-Daemonization.md)). No other daemon is
  involved.
- **Proof.** The gate test `t_ah_rest_direct_launch` runs one probe through
  all three paths and requires identical observations.

## Server settings that stop every launch

A server starts no sandbox job, on any substrate, while one of these settings is
made for it. A server or an enrolled executor starts no `script` or `workflow`
operation ([Graph-Workflows.md](../Graph-Workflows.md#shared-operation-api))
either while one is made for the process that would run it:

- `AH_USER_CONFIG_LOCATION`, `AH_CHAT_HISTORY_KEY_FILE` or `AH_RECORDINGS_DIR`
  is set, to whatever value;
- `XDG_CONFIG_HOME` is set to another value than `.config` in the server's
  `HOME`. A slash at the end makes no difference. An empty or relative value, a
  link to that folder or a path with `..` is another value, and so is every
  value when `HOME` is not an absolute path;
- the host's configuration sets `credentials.storage-path`, or has a file that
  may set it and cannot be used. A system file that the server may not read
  does not count.

A job is then answered with `501 substrate-unavailable`, an operation ends as
not started. The text names the setting, not its value, and says to remove it
for that process. When the server itself would run the operation, the same
answer first names every setting of the task's sandbox that refuses it. A create
request with an `Idempotency-Key` that has a job gets the same answer; the job
itself goes on and can be read by its id. The capability manifest does not show
these settings.

## Isolation status (Linux `local-sandbox`)

Measured through these endpoints by `crates/ah-cli/tests/sandbox_jobs_rest.rs`
(AH4 part 3):

| invariant                                                                                                            | status                                                                                                                   |
| -------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| process enumeration: a job sees neither host processes nor another job's                                             | holds                                                                                                                    |
| signal/kill: a job cannot signal a host process or another job                                                       | holds                                                                                                                    |
| same-port illusion: two jobs bind the same TCP and UDP port, each reaches its own listener, the host port stays free | holds                                                                                                                    |
| filesystem: system dirs sealed, private `/tmp`, host `/tmp` unreachable                                              | holds (with the workspace under `/tmp` too: `sandbox_isolation_linux.rs`)                                                |
| filesystem: `$HOME` and other host paths outside the workspace not writable                                          | holds: static mode is default-deny for writes (agent-harbor#589, `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1) |
| no residue: no tagged process and no owned workspace after exit/destroy                                              | holds                                                                                                                    |

These suites run in the blocking `Sandbox isolation | x86_64-linux` CI job
(`just test-sandbox-isolation`). Running the daemon as a dedicated service user
whose home holds nothing sensitive is still recommended as defence in depth.

## Implementation status

| part                                                           | status                                                                                                |
| -------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------- |
| endpoints, ledger, TTL sweeper, idempotency, name conflict     | AH2 — implemented                                                                                     |
| `local-sandbox` substrate (Linux)                              | AH2 — implemented                                                                                     |
| `local-sandbox` substrate (macOS, Windows)                     | launcher runs; not yet gated                                                                          |
| signed capability manifest + labels                            | AH2 — implemented                                                                                     |
| `ah sandbox --via-daemon/--detach`                             | AH2 — implemented                                                                                     |
| `vm` substrate                                                 | AH1 — returns `501` until then                                                                        |
| `cloud-vm` substrate, cloud reconcile source, expiry reaper    | AH6 — implemented (adapters with a user-data launch: `aws-ec2`)                                       |
| ledger in the daemon DB + `ah gc` integration                  | AH6 (v1 ledger: JSON files in the daemon state dir)                                                   |
| RESUME branch of R4                                            | not planned for v1                                                                                    |
| `startingPoint` on launch (per-job branch of a starting point) | AH5 — implemented for `local-sandbox`; `vm`/`cloud-vm` reject it (image-backed layers not mapped yet) |
| `dockerApi`, `allowKvm` hiding, manifest `features` (Linux)    | approved — [Docker and KVM in a job](#docker-and-kvm-in-a-job-statusapproved); not implemented        |
