# AH CLI: Executor Management

[← Back to CLI Overview](README.md)

---

## 12) Executor Management (`ah executor ...`)

Commands for discovering the executors you may use, and for provisioning and managing remote executor machines.

`ah executor list` and `ah executor show` are the discovery surface: they answer "which machines may I run on, and what can each do?" over `GET /api/v1/executors`. `ah executor provision` installs Agent Harbor on a remote machine via SSH or WinRM and optionally enrolls it as an executor.

### ah executor list

```text
ah executor list [OPTIONS]

DESCRIPTION
  List the executors this caller may discover, with the capabilities an agent
  can match a target against.

  Three outcomes, and the first two are deliberately different answers because
  they have opposite remedies:

  * **The fleet is empty.** "no executors: this fleet has none enrolled."
    Remedy: enroll a machine.
  * **You may not enumerate the fleet.** "you are not entitled to see this
    fleet's executors", naming the entitlement you lack (`org.view`) and the
    role the request resolved to. This says nothing about how many executors
    exist. Remedy: obtain membership.
  * **Here they are**, one row each, and each row says whether YOU may use it.

OPTIONS
  --page <PAGE>               Page of the fleet to report (1-based; default 1).
  --per-page <PER_PAGE>       Executors per page (the server clamps to 200).
  --os <OS>                   Only executors whose advertised OS is this one.
                              An executor whose platform the server does not
                              know does NOT match: absent is not a wildcard.
  --snapshot-provider <NAME>  Only executors advertising this snapshot provider
                              (`zfs`, `btrfs`, `agentharborfs`, `git`, ...).
  --entitled                  Only executors this caller may use.
  --server <NAME|URL>         Target server (catalog name or URL); wins over
                              --remote-server. See below.
  --remote-server <NAME|URL>  Agent Harbor REST service (URL or catalog name).
  --api-key <API_KEY>         API key for `Authorization: ApiKey ...`.
  --bearer-token <TOKEN>      Bearer token for `Authorization: Bearer ...`.
  --team <TEAM>               Active team id for team-scoped requests.
```

Both discovery commands accept `--server <NAME|URL>`, like every REST-backed
`ah session` command ([session.md](session.md#ah-session-list)): the value is a
`[servers.<name>]` catalog name or a URL, resolved exactly as `ah login --server`
resolves it, and authenticated with the session `ah login` stored for that server
(renewed when it has expired or is refused) or else the catalog entry's API key.
An explicit `--api-key` / `--bearer-token` wins
([Self-Hosted-Fleet.md §3.5](../Self-Hosted-Fleet.md#35-session-commands-attach-and-multiplexer-placement)).
With no global `--api-base-url`, no `--server`, no `--remote-server` and no
configured remote server, they ask the local resident daemon.

WITH `--json`, each executor carries a `capabilities` object whose every field
is an enumerable value or a list of them, never prose:

```json
{
  "executors": [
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
  ],
  "count": 1,
  "total": 1,
  "page": 1,
  "perPage": 200,
  "entitlement": { "status": "entitled" }
}
```

An **unknown capability is absent, not `"unknown"`**: `os` and `arch` are
omitted when the server holds no durable evidence of the executor's platform,
because a matcher cannot tell a sentinel from a value. `entitled: false` is
accompanied by `entitlementReason`, one of `no-fleet-entitlement`,
`other-organization` or `owned-by-another-principal`. `total` is the fleet
before this command's filters and `count` after them, so "nothing matched my
filter" is distinguishable from "nothing is there".

Each executor also carries `sessionRoot`, beside `capabilities` rather than in
it because it is not something to match on: whether the account the executor
runs agent sessions as can become root (`access` is `yes`, `no` or `unknown`,
with `account`, `via` and `detail` when known). The human listing shows it as
the last column, `session-root=<access>` with `(<via>)` when known. It is an
informational label the executor reports about itself, and no placement reads
it ([Executor-Enrollment.md §3.1.1](../Executor-Enrollment.md#311-identity-domains),
"The session-root label").

When the caller may not enumerate, `entitlement` is
`{"status": "not-entitled", "missingEntitlement": "org.view", "role": "..."}`
and `total` is `0` — a count is exactly what the refusal withholds.

### ah executor show

```text
ah executor show <EXECUTOR_ID> [OPTIONS]

DESCRIPTION
  Show one executor's capabilities and whether you may use it. Reads the same
  inventory `ah executor list` reads, so the two cannot report different
  projections for one machine.

  An id that is not there names itself and the ids that are. An id missing from
  a PAGED window says so rather than claiming the executor is unknown.

OPTIONS
  --server <NAME|URL>         Target server (catalog name or URL); wins over
                              --remote-server. See `ah executor list`.
  --remote-server <NAME|URL>  Agent Harbor REST service (URL or catalog name).
  --api-key <API_KEY>         API key for `Authorization: ApiKey ...`.
  --bearer-token <TOKEN>      Bearer token for `Authorization: Bearer ...`.
  --team <TEAM>               Active team id for team-scoped requests.
```

### Using an executor as a target

`ah branch create --executor <id>` and `ah session new --executor <id>` (and
every per-agent launcher, which share one flag struct) take an executor id as
a target.

Both run the **capability gate before anything is provisioned**: the target is
resolved through the same discovery endpoint `ah executor list` reads, and the
request's `--working-copy` (and `--sandbox-type`, when the sandbox is on) is
matched against what the executor advertises. A mismatch is refused up front
and names the unmet requirement:

```text
executor 'exec-git-only' cannot satisfy 1 requirement(s) of this request, so
nothing was provisioned:
  - cow-overlay needs one of: snapshot.agentharborfs, snapshot.btrfs,
    snapshot.zfs; this executor advertises: snapshot.git
Run `ah executor list --json` to pick an executor that advertises what you need.
```

Naming an executor on `ah branch create` routes the creation through the
server's `POST /api/v1/branches?executorId=<id>`, which refuses a target the
caller may not use before provisioning the branch. On a session launch the
target rides the `agentHarbor.executorId` placement label, which hosted
placement already reads, and which a single-user server with BYO executors
reads too ([Self-Hosted-Fleet.md §3.4](../Self-Hosted-Fleet.md#34-placement-on-a-singleuser-server)).
A server that places no work on named executors (BYO executors disabled)
refuses a launch that names one before the task exists, saying that this
deployment does not place work on named executors. It never records the target
and runs the session on its own machine.

`ah agent start --requires <feature>[@<semver-req>]` (repeatable; also on the
per-agent launchers) asks for any executor advertising the feature instead of
a named one, e.g. `--requires os.linux`. It is sent as the task's `requires`
and needs a server (`--server <NAME|URL>` or `--api-base-url`). `ah agent start
--server <NAME|URL>` names that server as a `[servers.<name>]` catalog entry or
a URL and authenticates with the session `ah login` stored for it or the
entry's API key ([Self-Hosted-Fleet.md §3.5](../Self-Hosted-Fleet.md#35-session-commands-attach-and-multiplexer-placement));
`--api-base-url` wins when both are given. When nothing connected matches, the
launch fails before any session exists and lists the connected executors with
their advertised features:

```text
Error: creating task on remote server http://127.0.0.1:8080

Caused by:
    409 Conflict: Cannot place this session: no connected executor satisfies the
    required features (os.windows: no advertised feature with this name).
    Connected executors (with what each advertises in `connectedExecutors`):
    byo-…-laptop, byo-…-mini.
      connectedExecutors: byo-…-laptop [container.docker, os.linux, …]
      connectedExecutors: byo-…-mini [os.macos, …]
      unmet: os.windows: no advertised feature with this name
```

`ah agent start --server <NAME|URL> --executor <ID> --account <A>` delivers the
account's credential to the named executor by **launcher projection**
([Self-Hosted-Fleet.md §3.6.5](../Self-Hosted-Fleet.md#365-launcher-projection-to-a-remote-executor)):
the client seals it for the executor's vault device and the server relays only
ciphertext. It needs `--executor` (a credential cannot be sealed for a machine
the server has not chosen), an executor that advertises the `vault.device`
feature (enroll it with `ah credentials device enroll`), and a Claude
setup-token account; anything else fails before a task exists, naming the
remedy. The executor daemon's environment must supply `AH_VAULT_PASSPHRASE`.

### ah executor provision

```text
ah executor provision [OPTIONS]

DESCRIPTION
  Provision a remote machine with Agent Harbor by connecting via SSH (or WinRM
  for Windows targets), detecting the remote operating system, installing AH
  using the appropriate platform-specific method, and optionally enrolling the
  machine as an executor with an access point.

  The provisioning workflow:
  1. Connect to the remote machine via SSH or WinRM
  2. Detect the remote OS (Linux distro/version, macOS, or Windows)
  3. Install Agent Harbor using the platform-appropriate method
  4. Optionally set up ZFS or Btrfs for snapshot support
  5. Optionally enroll the machine as an executor
  6. Verify the installation with `ah health --self-check`

OPTIONS
  --host <USER@HOST>          Remote host in user@host or host format (required).
                              When no user is specified, the current username is used.
  --port <PORT>               SSH port number (default: 22). Ignored with --winrm.
  --identity-file <PATH>      Path to the SSH private key file.
  --winrm                     Use WinRM instead of SSH for Windows targets.
  --setup-zfs                 Set up ZFS on the remote machine for snapshot support.
                              Supported on Linux and macOS. Conflicts with --setup-btrfs.
  --setup-btrfs               Set up Btrfs on the remote machine for snapshot support.
                              Only supported on Linux. Conflicts with --setup-zfs.
  --enroll                    Enroll the machine as an executor after provisioning.
                              Requires --access-point.
  --access-point <URL>        Access point URL for executor enrollment.
                              Required when --enroll is specified.
  --skip-verify               Skip the post-installation `ah health --self-check` step.
```

SUPPORTED PLATFORMS:

- **Linux**: Debian/Ubuntu (apt), Fedora/RHEL (dnf/yum), SUSE (zypper), Arch (pacman), or generic `curl | sh`
- **macOS**: `curl | sh` installer
- **Windows (SSH)**: `winget install` with PowerShell fallback
- **Windows (WinRM)**: Same installation methods via WinRM transport

TRANSPORT DETAILS:

- **SSH**: Uses the system `ssh` and `scp` commands, inheriting the user's SSH agent, key chain, and `~/.ssh/config` settings. Supports all platforms including Windows with OpenSSH.
- **WinRM**: Uses `winrs` on Windows hosts or PowerShell `Invoke-Command` for cross-platform WinRM access. Requires WinRM to be enabled on the target.

EXAMPLES:

```bash
# Provision a Linux machine via SSH
ah executor provision --host user@192.168.1.100

# Provision with custom SSH port and identity file
ah executor provision --host user@server.example.com --port 2222 --identity-file ~/.ssh/id_ed25519

# Provision a Windows machine via WinRM
ah executor provision --host admin@windows-host --winrm

# Provision with ZFS snapshot support
ah executor provision --host user@host --setup-zfs

# Provision, set up Btrfs, and enroll as executor
ah executor provision --host user@host --setup-btrfs --enroll --access-point https://ap.example.com

# Provision without post-install verification
ah executor provision --host user@host --skip-verify
```

---

[← Back to CLI Overview](README.md)
