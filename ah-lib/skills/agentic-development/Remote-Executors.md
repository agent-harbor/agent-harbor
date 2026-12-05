# Remote Executors

Part of [Agentic Development with Agent Harbor](../Agentic-Development-With-Agent-Harbor.md).

Agent Harbor can run sessions on other machines the operator made available — other
architectures, other operating systems. You do not need a Windows machine for
cross-platform work; you need a session on one.

Everything here goes through a server, because an executor is another machine:
point the commands at the Agent Harbor server that knows about it.

```sh
export AH_API_BASE_URL=https://harbor.example   # or pass --api-base-url
```

## Discovering executors

```sh
ah executor list --json           # what you may use
ah executor show <id> --json      # OS, architecture, providers, entitlement
```

`list` gives rows to **match against**; every field is a value or a list of values.
When the server knows everything:

```json
{
  "id": "linux-01",
  "capabilities": {
    "os": "linux",
    "arch": "x86_64",
    "snapshotProviders": ["git", "zfs"],
    "sandboxProfiles": ["devcontainer", "disabled", "local"],
    "entitled": true
  }
}
```

It usually does not, and a real fleet answers closer to this:

```json
{
  "id": "linux-01",
  "os": "linux",
  "arch": "x86_64",
  "capabilities": {
    "os": "linux",
    "snapshotProviders": [],
    "sandboxProfiles": ["disabled", "local"],
    "entitled": true
  }
}
```

The top-level `arch` is a display string with a default in it; `capabilities.arch`,
the one to match on, is **absent** because the server holds no record of this
machine's architecture. Read capabilities out of `capabilities`, never out of the
row beside it.

- **An unknown capability is absent, not `"unknown"`.** Do not treat a missing field
  as a wildcard; `--os linux` deliberately skips machines whose OS is unknown.
- **`entitled` is per executor.** An executor can be visible and unusable — someone
  else's laptop, another organization's machine. When `false`, `entitlementReason`
  is `no-fleet-entitlement`, `other-organization` or `owned-by-another-principal`.
  Filter with `ah executor list --entitled`.
- **`total` is the fleet, `count` is what matched your filters**, so "nothing
  matched" and "nothing is there" are different answers.

"No executors exist" and "you are not entitled to see any" have opposite remedies,
and the CLI says which:

```sh
# entitled, and the fleet is empty -> enroll a machine
no executors: this fleet has none enrolled. You are entitled to see them, ...
# not entitled -> ask for access; this says NOTHING about the fleet's size
you are not entitled to see this fleet's executors: your role 'billing_admin' ...
```

In `--json` the distinction is `.entitlement.status` (`entitled` or `not-entitled`,
the latter carrying `missingEntitlement`). Branch on the field, not on an empty list.

## Matching before provisioning

Asking an executor for something it lacks fails up front and names the unmet
requirement, which beats discovering it half-built:

```text
executor 'exec-git-only' cannot satisfy 1 requirement(s) of this request, so
nothing was provisioned:
  - cow-overlay needs one of: snapshot.agentharborfs, snapshot.btrfs,
    snapshot.zfs; this executor advertises: snapshot.git
```

## Launching on an executor

```sh
# A workspace FOR that executor; --json adds "executor_id".
ah branch create --executor <id> --from-snapshot <snap> --json

# An agent on it.
ah session new "Summarize the token refresh path." \
  --executor <id> --agent claude --no-record --no-sandbox --json
```

Each part of the launch line was measured:

- **A prompt is required.** A remote launch creates a task and the REST contract
  rejects an empty prompt, so the empty start and incremental `ah session prompt`
  of the [core loop](../Agentic-Development-With-Agent-Harbor.md#the-core-loop) are
  a **local** capability; a remote session takes its work up front.
- **`--no-record`**, because the recorder is for a human at a terminal. Without it
  you get `Failed to setup terminal: No such device or address`, or — where headless
  recording starts — seconds of recorder startup and terminal escape sequences after
  the JSON, which breaks any parser on stdout.
- **`--no-sandbox`**, because a remote launch refuses ("refusing to create a task
  with weaker protection") to create a task whose sandbox policy it cannot forward
  faithfully. If the server does not know the executor's platform you get the
  capability gate's refusal first (`sandbox=local needs one of: sandbox.local`).
  The flag withdraws only this client's local sandbox request. What confines the
  remote session is the executor: its session identity domain
  ([Executor-Enrollment.md §3.1.1](../../../specs/Executor-Enrollment.md#311-identity-domains))
  and the isolation its deployment chose
  ([Durable-Execution-State-and-HA.md](../../../specs/Durable-Execution-State-and-HA.md#multi-tenant-executors-isolation-is-a-deployment-choice-finding-from-review)).

With those, it returns in well under a second and prints `session_ids`. For a
comparison across platforms: one session per executor, the same prompt to each,
then compare. Each session works in the workspace its executor provisions; a
branch from `ah branch create --executor` lives on the server (see
[Limits](#limits)), so do not hand it to a remote session.

## Limits

- **Branch bytes still live on the server.** `ah branch create --executor`
  validates the target and refuses an unusable one before provisioning, but the
  branch is provisioned on the server's own filesystem; remote branch provisioning
  is not built. What a remote session's workspace is provisioned on is the executor
  gateway's business.
- **Only a server with BYO executors enabled honours `--executor`, and one that
  does not will not tell you.** A hosted deployment needs multi-tenant mode with the
  platform and BYO executors on. A single-user hub with BYO executors enabled places
  a native task (`ah agent start --api-base-url …`) that names an executor, and
  refuses an orchestrated one ([Self-Hosted-Fleet.md](../../../specs/Self-Hosted-Fleet.md)
  §3.4). Anywhere else — including a default `ah server start` or `ah webui`, where
  BYO executors are off — the target is accepted, validated, recorded on the task
  and then **ignored**: the session runs on the server's machine with no warning. To know where a session went, read it back
  (`runtime` and `workspace.mountPath` on `GET /api/v1/sessions/{id}`). Tracked as
  Agent Harbor issue
  `2026-10-06-executor-placement-label-is-silently-ignored-outside-hosted-byo-deployments`.
