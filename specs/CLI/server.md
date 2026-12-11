# AH CLI: Server, Enrollment Agent, and Fleet Architecture

[← Back to CLI Overview](README.md)

---

## Planned Changes

☐ Planned. Operator decisions of 2026-11-04
([Fleet-Observability.md](../Fleet-Observability.md) FOBS-AREQ7, FOBS-AREQ8,
FOBS-AREQ16; plan
[2026-11-04-Fleet-Observability.milestones.org](../../milestones/2026-11-04-Fleet-Observability.milestones.org)).
The rest of this page describes the commands as they are today.

`ah daemon` names this machine's own per-user daemon, and `ah hub` runs a
hub, the central Agent Harbor server machines connect to. Both run the one
consolidated process described below (§ 10); the command says which role the
machine plays. This reverses the direction of SC2, which made
`ah server start` the canonical spelling and `ah daemon serve` the deprecated
one. The `ah server` group is removed, and no subcommand exists under both
`ah daemon` and `ah hub`. This resolves issue
`2026-11-02-resident-mode-commands-exist-as-ah-daemon-and-ah-server-but-specs-name-only-ah-server`.

| Today                                                                                                                                                               | Planned                                                              |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| `ah server start` on a workstation (loopback, no fleet port)                                                                                                        | `ah daemon start`                                                    |
| `ah daemon serve` (the on-demand spawn)                                                                                                                             | `ah daemon start` (hidden `serve` kept for the spawn)                |
| `ah server autostart`, `ah daemon autostart`                                                                                                                        | `ah daemon autostart`                                                |
| `ah server remote-tasks`, `ah daemon remote-tasks`                                                                                                                  | `ah daemon remote-tasks`                                             |
| `ah server status`, `ah daemon status`                                                                                                                              | `ah daemon status` (adds `version`, `commit`, `log_file`)            |
| —                                                                                                                                                                   | `ah daemon logs [--follow] [--since <DURATION>]`                     |
| —                                                                                                                                                                   | `ah daemon metrics`                                                  |
| `ah server footprint`, `ah daemon footprint`                                                                                                                        | `ah daemon footprint`                                                |
| `ah server activate-installed-version` / `cleanup-installed-version` and the `ah daemon` duplicates                                                                 | `ah daemon activate-installed-version` / `cleanup-installed-version` |
| `ah server install` (macOS LaunchAgent/LaunchDaemon)                                                                                                                | `ah daemon install`                                                  |
| `ah server enrollment-agent` (the per-host enrollment daemon)                                                                                                       | `ah daemon enrollment-agent`                                         |
| hidden `ah server drop-privs-exec`, `run-as-user`, `native-session-events`, `collect-output-files`, `read-workspace-file`, `workspace-op`, `bootstrap-from-carrier` | the same, hidden, under `ah daemon`                                  |
| `ah server start` with the fleet or public listeners (a hub)                                                                                                        | `ah hub start`                                                       |
| `ah server executor-gateway`, `ah server set-password`                                                                                                              | `ah hub executor-gateway`, `ah hub set-password`                     |
| `ah servers …` (the hubs this machine connects to)                                                                                                                  | `ah hubs …`                                                          |
| `ah servers proxy`                                                                                                                                                  | `ah hubs proxy`                                                      |
| `--server <NAME\|URL>` on every command                                                                                                                             | `--hub <NAME\|URL>`                                                  |
| `[servers.<name>]` in the configuration                                                                                                                             | `[hubs.<name>]`, old entries migrated when loaded                    |

**The on-demand spawn, already in effect** (operator decision, 2026-11-17,
[Auto-Daemonization.md AD-AREQ7](../Auto-Daemonization.md#ad-areq7-the-on-demand-spawn-runs-the-hidden-ah-daemon-serve-which-prints-no-deprecation-banner)).
Every internal spawner of the per-user daemon runs the hidden
`ah daemon serve --daemon-child`, which `ah daemon start` keeps. `ah daemon
serve` no longer appears in `ah daemon --help`. Run by a person, it prints that
it is deprecated, to stderr and to the daemon's log. Run with
`--daemon-child`, the hidden flag that every internal spawner passes and no
person needs, it prints nothing of the kind. The flag is the only signal. It
is part of the argv, so a process listing shows a spawned daemon for what it
is, and the daemon's own children do not inherit it, as they would an
environment variable. The per-user startup service and a hot upgrade's
successor are not on-demand spawns: they still run `ah server start
--no-access-point-loop` until `ah daemon start` exists. Neither does the
daemon a VM or devcontainer session starts with `--fleet-listen`, a listener
`ah daemon serve` does not host.

The commands that act on this machine (its daemon, its service units, its
enrollment daemon, the in-VM helpers) are under `ah daemon` whatever role the
machine plays, executor host and VM included (operator decision, 2026-11-04).

Service units and package hooks that start a workstation daemon (the
home-manager and nix-darwin modules, the macOS LaunchAgent) move to
`ah daemon start`; those that run a hub move to `ah hub start`; the
enrollment and carrier units move to `ah daemon enrollment-agent` and
`ah daemon bootstrap-from-carrier`.

`ah hubs` gains `ah hubs origins <NAME>` and `ah hubs metrics <NAME>` and
shows no per-session state ([Fleet-Observability.md](../Fleet-Observability.md)
§ 4). The LLM proxy's state is read by a new `ah proxy status [--hub <NAME>]`
(FOBS-AREQ13).

The decisions name the split, the `hub` term and where the machine's own
commands go; the mapping of each remaining subcommand in the table,
`ah daemon metrics`, `ah hubs origins`, `ah hubs metrics` and the `--hub`
option of `ah proxy status` are this spec's proposal.

## 10) Server & Executor

The `ah server` command group hosts the single per-host long-lived Agent
Harbor server. As of SC2 (see [AH-Server-Consolidation.plan.org](../../milestones/AH-Server-Consolidation.plan.org)),
the historically separate `ah daemon serve` and `ah server start` processes
have been collapsed into ONE process that owns:

- the REST/SSE API (for UIs, the local CLI, and remote `ah` invocations);
- the fleet QUIC service (executors enrol via this endpoint per
  [Executor-Enrollment.md](../Executor-Enrollment.md));
- the ACP gateway (the daemon's UDS bridge to ACP clients);
- the recording aggregator (AHR upload + task-manager UDS);
- the daemon control socket;
- the auto-daemonization PID file.

Every subsystem anchors at the SAME in-process SVID CA, so executors that
enrol via the fleet QUIC port can dial back through any of the listeners
without a second trust-root negotiation. The single-topology architecture
is the contract documented in [REST-Service/API.md §"Single-topology
architecture"](../REST-Service/API.md#single-topology-architecture); SC2
makes the host topology match.

See also: [AH-Server-Consolidation.plan.org](../../milestones/AH-Server-Consolidation.plan.org),
[Project-VM-Recipes.md](../Project-VM-Recipes.md),
[Auto-Daemonization.md](../Auto-Daemonization.md).

## Package Hooks and Version Activation

Package managers and installers use a daemon activation command to publish a
newly installed Agent Harbor version for future invocations and, when a daemon
is already running, to request the hot-upgrade handoff. This command is a
package-manager-neutral boundary: it understands installed Agent Harbor version
directories, activation-store metadata, daemon PID/socket discovery, and daemon
handoff. It does **not** understand how a package manager stages, pins, or
garbage-collects those installed files.

### ah server activate-installed-version

```text
ah server activate-installed-version [OPTIONS]
```

DESCRIPTION

Activate a complete installed Agent Harbor version and make it current for new
daemon/session processes. If the current daemon PID file names a live old
daemon, on Linux and other platforms the command starts the new version's daemon binary with the hot-upgrade
handoff flags and passes through the advertised sockets from the PID file. The
current pointer is published after the successor daemon has taken over the PID
file; if the successor fails before takeover, activation fails and the previous
current pointer remains in place. If no daemon is running, activation succeeds
after publishing the current version.

On macOS (operator decision 2026-11-20) the command starts no daemon: the live
daemon, launchd's job, drains and execs the new build in place under the same
pid, keeping its listening sockets
([Daemon-Hot-Upgrades.md § In-place hand-over (macOS)](../Daemon-Hot-Upgrades.md#in-place-hand-over-macos)).
When the live daemon runs the signed app bundle's own daemon binary,
`--daemon-bin` must be that binary, `<App>.app/Contents/Resources/cli/ah`,
updated in place; a binary in the activation store or the Nix store is then
refused with the operator action (install or update the signed app bundle, then
rerun). A live daemon of another build (a Mac without the app bundle) is handed
over in place to whatever `--daemon-bin` names (operator decision 2026-11-21,
"never displace the bundle",
[Computer-Use.md](../Computer-Use/Computer-Use.md)). The pointer is published before
the exec and restored when the hand-over is refused or the new build cannot
become ready (the daemon then runs the previous build again in place, and the
command fails saying so).

This command is intended for package activation hooks, Home Manager activation
scripts, Homebrew post-install/upgrade hooks, app first-launch activation, and
Windows installer/app activation helpers. It is safe to run repeatedly for the
same installed version.

OPTIONS

- `--installed-version-dir <PATH>`: Complete Agent Harbor version directory to
  activate. The directory must contain the daemon binary and every file needed
  by future daemon/session processes.
- `--activation-store <PATH>`: Mutable Agent Harbor activation store. Defaults
  from `AH_ACTIVATION_STORE` when set.
- `--storage-mode <managed|external-immutable>`: How lifecycle is owned.
  `managed` means the directory is under the activation store and Agent Harbor
  cleanup may remove it after live references drain. `external-immutable` means
  a package manager owns the directory and Agent Harbor only records references.
- `--version-id <ID>`: Stable installed-version identifier. Required for
  `managed`; optional for `external-immutable` when the directory basename is
  sufficient for diagnostics.
- `--runtime-channel <NAME>`: Package channel or installer family such as
  `nix`, `native-linux`, `portable-linux`, `homebrew`, `macos-app`, or
  `windows-msi`. Defaults to `package`. The value is recorded as a label; only
  `nix` changes the command's behaviour. `appimage` named the Linux AppImage
  channel, retired on 2026-11-18 ([Packaging.md § Canonical
  Locations](../Packaging.md#canonical-locations)); it is still accepted as a
  label and means nothing more.
- `--daemon-bin <PATH>`: Daemon-capable `ah` binary to probe and start. Defaults
  to `<installed-version-dir>/bin/ah`.
- `--runtime-pin <PATH>`: Optional package-manager-owned pin that keeps an
  external immutable version alive while this daemon generation is running. Nix
  passes an indirect GC root here; other package managers may omit it.
- `--pid-file <PATH>`: Hidden package/test override for daemon PID discovery.
- `--control-sock <PATH>`: Hidden package/test override when the PID file cannot
  provide a control socket.

ARGUMENTS

None.

Examples

```bash
# Nix/Home Manager: package manager owns the immutable store path and GC root.
ah server activate-installed-version \
  --installed-version-dir /nix/store/hash-agent-harbor \
  --storage-mode external-immutable \
  --runtime-channel nix \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store" \
  --runtime-pin "$XDG_STATE_HOME/agent-harbor/nix-gcroots/daemon-hash"

# Native Linux: package hook has already copied the payload into the activation store.
ah server activate-installed-version \
  --installed-version-dir /var/lib/agent-harbor/versions/1.2.3 \
  --storage-mode managed \
  --version-id 1.2.3 \
  --runtime-channel native-linux \
  --activation-store /var/lib/agent-harbor

# Portable Linux tarball: user extracted an immutable side-by-side payload.
ah server activate-installed-version \
  --installed-version-dir "$HOME/opt/agent-harbor/agent-harbor-portable-1.2.3-x86_64-linux" \
  --storage-mode external-immutable \
  --runtime-channel portable-linux \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"

# macOS: the app bundle was updated in place; the daemon execs its new binary.
ah server activate-installed-version \
  --installed-version-dir "/Applications/Agent Harbor.app/Contents/Resources/cli" \
  --daemon-bin "/Applications/Agent Harbor.app/Contents/Resources/cli/ah" \
  --storage-mode external-immutable \
  --runtime-channel macos-app \
  --activation-store "$HOME/Library/Application Support/Agent Harbor/activation-store"

```

Package integrations must not call this command before their installed-version
directory is complete and validated. The command may probe executable bits and
`ah --version`, but installer-specific checks such as package signatures,
code-signing identities, Nix GC roots, Homebrew cleanup policy, LaunchDaemon
installation, or MSI file-lock behavior remain the installer's responsibility.

### ah server cleanup-installed-version

```text
ah server cleanup-installed-version [OPTIONS]
```

DESCRIPTION

Clean up or probe an installed Agent Harbor version through the activation
store. The command refuses the current managed version and refuses any root with
live daemon, runner, mount, mapped-shim, voice, or external references. When
cleanup is blocked, it prints the blocking reference id, kind, PID when known,
referenced root, and GC root when present.

For `managed` storage, Agent Harbor owns the directory under the activation
store and may remove it after it is no longer current and no live references
point at it. For `external-immutable` storage, the package manager owns the
directory; the command checks live blockers and then reports that the root is
not managed without deleting package-owned files.

OPTIONS

- `--activation-store <PATH>`: Mutable Agent Harbor activation store. Defaults
  from `AH_ACTIVATION_STORE` when set.
- `--storage-mode <managed|external-immutable>`: Lifecycle ownership for the
  cleanup request.
- `--version-id <ID>`: Managed installed-version identifier to remove. Required
  for `managed`.
- `--installed-version-dir <PATH>`: External immutable installed-version
  directory to probe. Required for `external-immutable`.

Examples

```bash
# Remove an old managed native Linux activation-store version after references drain.
ah server cleanup-installed-version \
  --storage-mode managed \
  --version-id 1.2.2 \
  --activation-store /var/lib/agent-harbor

# Probe a Nix store path before allowing package-manager garbage collection.
ah server cleanup-installed-version \
  --storage-mode external-immutable \
  --installed-version-dir /nix/store/hash-agent-harbor \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"

# Probe an old portable tarball extraction before user-owned cleanup.
ah server cleanup-installed-version \
  --storage-mode external-immutable \
  --installed-version-dir "$HOME/opt/agent-harbor/agent-harbor-portable-1.2.2-x86_64-linux" \
  --activation-store "$XDG_STATE_HOME/agent-harbor/activation-store"
```

### ah server start

```text
ah server start [OPTIONS]

DESCRIPTION
  Boot the unified Agent Harbor server. With no flags, this brings up a
  complete loopback workstation: REST listener on 127.0.0.1:<auto-port>
  + fleet QUIC service on 127.0.0.1:<auto-port> + ACP UDS + recording
  aggregator + control socket + PID file. SC2 made `ah server start` the
  canonical way to launch the host server; the legacy flat form
  `ah server <access-point-flags>` (without `start`) is preserved as a
  backwards-compatibility shim and routes through the same handler.

OPTIONS (REST listener — SC2)
  --rest-host <IpAddr>        Bind address for the REST/SSE listener.
                              Honors AH_REST_HOST. Default: 127.0.0.1.
  --rest-port <u16>           REST listener port. Honors AH_REST_PORT.
                              When unset, the unified server allocates
                              the first free port starting at 3001.
  --no-rest                   (hidden) Disable the REST listener. The
                              process still binds the ACP UDS and, when
                              `--fleet-listen` is set, the fleet QUIC
                              service. The legacy `webui.pid` shim is
                              NOT written. Intended for test/dev
                              configurations only.

OPTIONS (REST TLS and first-start init; M7, approved 2026-11-29 by operator (relayed by fm-mgr))
  --rest-tls-dir <DIR>        Serve the REST/SSE listener over HTTPS from
                              `<DIR>/server-chain.crt` and `<DIR>/server.key`,
                              the files `ah server tls-internal` writes (a
                              custom certificate is mounted in the same
                              layout). Honors AH_REST_TLS_DIR. There is no
                              plain-HTTP companion listener; the fleet QUIC
                              service is unchanged. The server refuses to start
                              when a file is missing, the key is not owned by
                              the server's user or has a mode wider than 0600,
                              or the key does not belong to the certificate.
                              The two files are re-read when their
                              modification time changes, so the weekly
                              renewal needs no restart; a replacement that
                              fails the same checks is logged and the previous
                              certificate keeps serving. A request on this
                              listener counts as HTTPS for the remote LLM-proxy
                              token routes and for the WebUI session cookie's
                              `Secure` attribute (Q29), as one behind a TLS
                              front end does. Without the flag the listener
                              stays plain HTTP, as today.
  --rest-tls-client-ca <FILE> (not implemented yet; gap:
                              issues/2026-12-07-the-load-balancer-proxies-to-any-backend-over-plain-http.org)
                              Require every client of the HTTPS listener to
                              present a certificate that chains to the CA in
                              `<FILE>` (PEM); a handshake without one, or with
                              one that does not chain, fails. Requires
                              `--rest-tls-dir`. Honors AH_REST_TLS_CLIENT_CA.
                              This is how a replica behind a load balancer on
                              another host admits only the load balancer
                              (mutual TLS,
                              Durable-Execution-State-and-HA.md §4
                              "Load-balancer-to-replica transport"). The file
                              is re-read when its modification time changes,
                              as the server certificate is.
  --rest-allow-plain-http     Allow a non-loopback `--rest-host` without
                              `--rest-tls-dir` on a hub that serves the
                              bootstrap redemption (`AH_HUB_STATE_DIR` set).
                              Without this flag that combination is refused at
                              start, because the bootstrap token, the owner
                              key and every session would cross the network in
                              clear text. The appliance binds loopback behind
                              nginx and is unaffected.
  (first-start init, no flag)  When `AH_HUB_STATE_DIR` names the state
                              directory and the hub has not been claimed
                              (no `bootstrap/redeemed.marker`, no owner key),
                              `ah server start` runs the
                              `ah server bootstrap-token --init` step in
                              process before it listens: the same code path as
                              `ah-hub-first-boot.service`. With
                              `--rest-tls-dir` naming a directory that holds
                              no certificate it first creates the internal CA
                              and the server certificate as
                              `ah server tls-internal` does, for `127.0.0.1`,
                              `localhost` and the addresses in `AH_TLS_SANS`
                              (an empty `AH_TLS_SANS` on a non-loopback bind
                              refuses the start). The token carries the `_fp_`
                              pin of `<DIR>/root-ca.crt` when that file
                              exists, none for a mounted certificate without a
                              root. The plaintext goes to
                              `AH_BOOTSTRAP_RUNTIME_DIR` (tmpfs), never to the
                              data volume. A failure of the step stops the
                              start: the hub never listens unclaimed without a
                              token pending. A claimed hub, or a pending token
                              whose plaintext exists, is left unchanged
                              (idempotent), so on the appliance, whose
                              first-boot unit has already run the step, the
                              hub's own run changes nothing. A pending token
                              whose plaintext is gone (a container restart
                              empties the tmpfs) is minted again, pinned to
                              the same root, and the old one stops working;
                              the log says whether a token was minted or left
                              alone, never the token. The init runs after the
                              start's other refusals, so a refused start
                              leaves no state behind. A directory of the
                              internal CA that a first start was killed in the
                              middle of is finished; a directory holding only
                              one of an operator's two files is refused with
                              the missing file named, never completed.

OPTIONS (fleet QUIC service)
  --fleet-listen <ADDR>       Address (host:port) to bind the fleet QUIC
                              endpoint that enrolled executors dial.
                              When `ah server start` is invoked without
                              `--no-access-point-loop`, SC2 fills in
                              `127.0.0.1:0` (OS-allocated port on
                              loopback) if the flag is omitted. Pass an
                              explicit `0.0.0.0:4433` for production
                              deployments that need a stable fleet
                              address. On SIGTERM/SIGINT the server
                              closes every executor connection with a
                              QUIC application close before it exits,
                              so executors reconnect as soon as a
                              server is listening again
                              (Self-Hosted-Fleet.md §3.3).

OPTIONS (metrics)
  --metrics-listen <ADDR:PORT>
                              Serve the hub's Prometheus metrics at
                              `GET /metrics` (text format 0.0.4) on a
                              listener of its own. Off by default. The
                              listener has no authentication; the
                              metrics carry no credential and no
                              per-session or per-user label. Bind it to
                              loopback or to an address only the
                              metrics collector reaches (the NixOS
                              module: the host's home address, port
                              39031). A bind failure is logged and the
                              server runs without it. The `ah_hub_*`
                              metrics (requests per route template,
                              database pools, runtime stalls, jobs) are
                              defined in `crates/ah-hub-metrics`; their
                              names are a contract with the fleet's
                              scrape job and dashboards (infra
                              `docs/Hub-Profiling-Agent-Harbor-Handoff.md`).
                              SIGHUP stops it as SIGTERM does. On any
                              stop it retires the process groups of
                              the ACP adapters its access point
                              started, and they end within 4 s if the
                              server is killed (ACP.md § Adapter
                              Process Lifetime).
  --fleet-name <NAME>         Fleet name reported in inventory responses.
  --fleet-config <PATH>       YAML/JSON file with follower definitions
                              used for inventory resolution.
  --fleet-connect-listen <ADDR>
                              HTTP CONNECT listener for SSH/Mutagen
                              tunnels to enrolled executors (e.g.
                              `0.0.0.0:8443`). When set, clients can
                              use `ssh -o ProxyCommand="nc -X connect
                              -x <addr> %h %p" executor-hostname`.
  --db-path <PATH>            SQLite file for fleet state persistence
                              (executor feature inventory; feature-set
                              hashes; per-feature health updates). When
                              omitted, the server runs in-memory only —
                              suitable for short-lived ACP-only
                              deployments.

OPTIONS (server identity — fleet QUIC TLS)
  --server-identity <MODE>    Identity provider for the fleet QUIC
                              service. Values: `dev` (self-signed +
                              ephemeral CA — default), `files`, `spiffe`.
  --server-cert <PATH>        [files] PEM server certificate.
                              Requires --server-key. SC22 D2: may be
                              omitted when --server-ca-cert is set,
                              in which case the fleet QUIC leaf is
                              minted fresh from the shared CA.
  --server-key <PATH>         [files] PEM private key.
                              Requires --server-cert.
  --server-ca <PATH>          [files] PEM CA bundle to verify enrolled
                              executors against.
  --server-ca-cert <PATH>     Persistent executor CA certificate (PEM)
                              that signs the SVIDs handed out via
                              `POST /api/v1/executors/enroll`; the
                              fleet QUIC leaf cert chains to it too.
                              Honored in every identity mode. When
                              both CA files are absent the server
                              generates them on first start (mode
                              0600, directory 0700) and reuses them
                              on every later start, so enrollments
                              survive restarts and upgrades
                              (Self-Hosted-Fleet.md §3.3). An existing
                              pair is used unchanged. A certificate
                              whose key is missing is refused; a key
                              whose certificate is missing gets the
                              certificate re-derived from it. Without
                              the flags the CA is ephemeral and every
                              restart invalidates every enrollment.
  --server-ca-key <PATH>      PEM private key of `--server-ca-cert`.
                              Required when `--server-ca-cert` is set.
  --server-token-key <PATH>   Persistent token-signing key (any secret
                              of at least 32 bytes; generated, mode
                              0600, when absent). Bootstrap tokens are
                              signed with a key derived from it, so a
                              token minted before a restart redeems
                              after it. On a server with API-key
                              authentication and no `AH_JWT_SECRET`,
                              the API-key session exchange signs its
                              sessions with another key derived from
                              it, so `ah login` sessions survive
                              restarts as well. Without the flag, such
                              a server uses the file `token-signing.key`
                              in the agent-harbor state directory
                              (`$AH_HOME`, else the platform default),
                              generated the same way on first start. An
                              unreadable default file, or one that cannot be created, is
                              a startup error naming its path and this
                              flag.
                              `ah server executor-gateway` never
                              generates identity material: absent
                              files are an error there.
  --server-spiffe-socket <PATH>
                              [spiffe] Path to the SPIFFE Workload API
                              Unix socket.
  --server-spiffe-id <SPIFFE> [spiffe] Expected SPIFFE ID for the
                              access point's own SVID (e.g.
                              `spiffe://example.org/ah/serve`).
  --executor-san-dns <NAME>   DNS-SAN entry permitted in executor
                              certificates (repeatable; wildcards OK).
  --executor-san-uri <URI>    URI-SAN entry permitted in executor
                              certificates (repeatable; `*` suffix
                              supported).
  --executor-spiffe-prefix <PREFIX>
                              Convenience: appends `/*` automatically
                              when forming an allowed URI SAN.

ENVIRONMENT (REST authentication)
  AH_API_KEY                  Shared API key.
  AH_API_KEY_FILE             File holding the shared API key (trimmed);
                              mutually exclusive with AH_API_KEY.
  AH_API_KEYS_DIR             Directory of named per-client API keys:
                              one file per client, the file name is the
                              client name (`[A-Za-z0-9._-]`, ≤ 64
                              characters) and its trimmed content the
                              key. Every named key authenticates as the
                              deployment owner. A session exchanged for
                              a named key carries the key's name
                              (`ah_api_key` claim) and a binding to its
                              value (`ah_api_key_binding`); removing the
                              file, or replacing its content, revokes
                              that client's key, access tokens and
                              refresh grant, and no other client's
                              (Credential-Threat-Model.md T7). Keys are
                              read at start: a change takes effect at
                              the next start (no live reload). An
                              empty directory still requires
                              authentication. Each key file is held
                              to AH_API_KEY_FILE's rule, and the
                              directory must be its owner's alone
                              (owned by the server's user or root);
                              otherwise the server does not start
                              (Self-Hosted-Fleet.md §3.3).
  AH_JWT_SECRET               HS256 session secret (see
                              `--server-token-key` for the default).

ENVIRONMENT (hub database)
  AH_HUB_POSTGRES_URL         Selects the single-owner PostgreSQL
                              deployment mode: the hub's own database
                              (what `daemon.sqlite` holds on the SQLite
                              hub) is this PostgreSQL database, served
                              as one owner with API-key authentication,
                              no JWT tenancy and no row-level security
                              (One-Click-Cloud-Launchers.md § Database
                              Profile Selection). The value is a
                              `postgres://` or `postgresql://` URL, for
                              example the local socket with peer
                              authentication,
                              `postgresql:///ah?host=/run/postgresql&user=ah`.
                              This variable is the only selector: a
                              PostgreSQL URL in `--db-url` (the shared
                              fleet-gateway database) or anywhere else
                              never selects it, and `--db-path` /
                              `AH_DAEMON_DB_PATH` always name a file.
                              Unset keeps the SQLite hub. The server
                              refuses to start, with the cause named and
                              any password masked, when the variable is
                              empty or not a PostgreSQL URL, the database
                              cannot be reached, it carries the hosted
                              multi-tenant security layer, or its
                              migration fails; it never falls back to
                              SQLite. Every start migrates the database
                              to the current schema.
                              With it set, the fleet QUIC service
                              keeps its durable state in the same
                              database, `--db-url` is refused, and
                              `--db-path` stops naming the hub's
                              database: it names the machine's own
                              SQLite file, which keeps only per-machine
                              state (the agent-notification queue, the
                              recorder's database, the account-limits
                              import). The notification routing store
                              and inbox are in the PostgreSQL database.

ENVIRONMENT (hub replicas; Durable-Execution-State-and-HA.md § 10)
  AH_COORDINATION_MODE        `single-node` (the default) or
                              `db-claimed`. `db-claimed` makes this
                              server one of several active-active
                              replicas of one hub on one PostgreSQL
                              database (FHA-AREQ1) and needs
                              AH_HUB_POSTGRES_URL. Each replica holds a
                              node lease (its `server_nodes` row,
                              renewed in database time every third of
                              AH_NODE_LEASE_TTL_SECS) and owns the
                              sessions its executor claims or resumes,
                              which may be sessions a peer inserted (a
                              session no executor has claimed yet
                              belongs to the replica that inserted it).
                              Every path that makes a session live
                              (provisioning, running or resuming)
                              records the replica as its owner in the
                              same transaction, so no replica ever sees
                              a live session without its owner. At
                              start it
                              reconciles only the sessions it owns, in
                              both the database and its recordings
                              directory: a peer's sessions are left
                              alone.
                              A restart within the lease keeps the
                              replica's own sessions running for one
                              lease lifetime (the reconnect grace)
                              before reconciling them. A start adopts
                              the sessions of every replica whose lease
                              has expired, which includes a node with no
                              lease row at all; those are reconciled at
                              once. It also adopts every running,
                              provisioning or resuming session that has
                              no owner,
                              as a single-node hub leaves them after a
                              cutover to replicas (a single-node server
                              records no owners), and reconciles those
                              after one lease lifetime, so a runner that
                              survived the cutover can reattach. A
                              session held for the grace is reconciled
                              only if the replica still owns it when the
                              grace ends: a peer may have claimed or
                              resumed it meanwhile. Of
                              replicas starting together, exactly one
                              adopts each session. A direct session is
                              never adopted. Any other value is refused.
                              A replica upgrades by rolling restart
                              (FHA-AREQ4), never by in-place hand-over:
                              a new build started by an in-place exec
                              in `db-claimed` mode stops before its
                              first database write, migration, lease or
                              ownership claim. It fails the hand-over,
                              and the previous build keeps serving
                              (approved 2026-12-09 by operator,
                              relayed by agent-upgrades).
  AH_NODE_ID                  This replica's id: stable across its
                              restarts, distinct between replicas.
                              Required in `db-claimed` mode; a single
                              node defaults to `<hostname>-<pid>`. In
                              `db-claimed` mode the state directory
                              belongs to one node: the first start
                              records the id in `node-id` beside the
                              PID file, and the PID file carries it
                              too. A start under another id is refused,
                              naming both ids and
                              AH_ADOPT_STATE_FROM_NODE as the remedy, so
                              two replicas never share one state
                              directory, even one after the other.
  AH_ADOPT_STATE_FROM_NODE    Adopt a dead replica's state directory:
                              the id recorded in its `node-id`. The
                              start proceeds only when the value names
                              exactly the recorded node and the
                              database shows that node's lease expired
                              (database time, the expiry rule of
                              reconciliation above). It then rewrites
                              `node-id` to AH_NODE_ID, logs a warning
                              naming both ids, and starts; the old
                              node's sessions are adopted as every
                              expired node's are. A live lease, a value
                              that is not the recorded node, or the
                              variable outside `db-claimed` mode is
                              refused.
  AH_DEPLOYMENT_ID            The deployment the replicas form, carried
                              on its leases and cloud resources.
                              Required in `db-claimed` mode; a single
                              node defaults to `ah-local`.
                              In `db-claimed` mode every part of the
                              server that names its node or deployment
                              (the executor gateway's ownership, the
                              reconciler, cloud-VM sandbox jobs, ZFS
                              workspace ownership records) takes
                              AH_NODE_ID and AH_DEPLOYMENT_ID from this
                              one resolution: a replica never runs
                              under `<hostname>-<pid>` or `ah-local`.
  AH_NODE_LEASE_TTL_SECS      The node lease's lifetime, at least 3.
                              Default: 30.
  AH_INTERNAL_LISTEN          The address and port this replica serves
                              its peers on: the requests they forward
                              for a daemon or executor connected here
                              (Durable-Execution-State-and-HA.md § 4,
                              "Requests for a connection another hub
                              replica holds"). Required in `db-claimed`
                              mode, refused otherwise.
  AH_INTERNAL_URL             The `https://` URL peers reach that
                              listener at, recorded as this replica's
                              `server_nodes` endpoint. Required with
                              AH_INTERNAL_LISTEN.
  AH_INTERNAL_TLS_CERT, AH_INTERNAL_TLS_KEY
                              This replica's certificate and key (PEM),
                              presented both by its listener and when it
                              forwards to a peer. Required with
                              AH_INTERNAL_LISTEN.
  AH_INTERNAL_TLS_CA          The deployment's internal CA (PEM). Both
                              sides of a forward must present a
                              certificate it signed; any other peer is
                              refused. Required with AH_INTERNAL_LISTEN.
                              The deployment delivers the same CA to
                              every replica, and nothing of it is
                              written to the state directory.

OPTIONS (ACP access-point)
  --acp-uds <PATH>            Unix-domain socket for ACP clients
                              (default: platform-specific).
  --acp-agent-cmd <CMD>       Launch an external ACP-capable agent
                              process (repeatable, shell-split). Its
                              processes are pooled per account and
                              retired after 600 s with no session
                              (AH_ACCESS_POINT_ADAPTER_IDLE_TIMEOUT_SECS)
                              and on every stop of the server (ACP.md
                              § Adapter Process Lifetime).
  --acp-standard-agents <BOOL>
                              Auto-discover well-known ACP agents
                              (`opencode-local`, `goose`) on PATH and
                              add them to the launch list. Default: true.

OPTIONS (filesystem snapshots / agents)
  --fs-snapshots <PROVIDER>   Filesystem snapshot provider for workspace
                              isolation (see global flag for values).
                              Default: auto.
  --default-llm-provider-url <URL>
                              Default LLM provider URL forwarded to all
                              spawned agents that omit `llmProvider`.
                              Used in E2E tests to route every agent
                              through the LlmMockServer.

OPTIONS (developer aids)
  --dump-openapi              Render the OpenAPI 3.x JSON for the
                              ah-rest-api-contract types to stdout
                              and exit. Useful for publishing the API
                              spec or for client codegen.

OPTIONS (hidden / internal — used by the per-user daemon's starters)
  --no-access-point-loop      Skip the ACP+fleet listener loops; run
                              only the daemon-style services (REST +
                              control socket + recording aggregator +
                              ACP-bridge socket + PID file), as
                              `ah daemon serve` does. Set by the
                              per-user startup service, a hot
                              upgrade's successor and a VM session's
                              daemon (`--fleet-listen`). The on-demand spawn
                              runs `ah daemon serve --daemon-child`
                              instead (Planned Changes, above).
  --idle-timeout <SECS>       Idle-shutdown timer of the per-user
                              daemon (`--no-access-point-loop`);
                              overrides `daemon.idle-timeout-secs`
                              for this process. `0` disables it.
                              Default: the key, else 86400 (24 h).
                              Ignored, with a warning, without
                              `--no-access-point-loop`: only the full
                              server never idles out.
  --remote-server <URL>       Upstream URL the daemon's ACP gateway
                              forwards to when `--no-access-point-loop`
                              is set. Matches `ah daemon serve
                              --remote-server`.
  --at-startup                Set only by the per-user startup service
                              (`ah server autostart`). Reads the "run at
                              startup" setting (`daemon.autostart`) first:
                              unless it is true, exits with status 0 at
                              once, without taking the instance lock or
                              starting a daemon. Beside a daemon that holds
                              the instance lock it also exits 0, not 3.
                              On-demand spawns and hot-upgrade successors
                              never pass it.
```

BEHAVIOR:

- The SC2 default path runs the access-point loop AND fills in
  `--fleet-listen 127.0.0.1:0` when the flag is omitted, so a bare
  `ah server start` boots BOTH the REST listener and the fleet QUIC
  service. Production deployments that want a stable fleet address must
  pass `--fleet-listen <addr>` explicitly.
- The auto-daemonization spawner (used by `ah webui`, `ah tui`,
  REST-backed `ah session` commands, and the ACP fallback path) invokes
  the hidden `ah daemon serve --daemon-child`, the daemon shape that
  `ah server start --no-access-point-loop` also runs — REST + control
  socket + recording aggregator + ACP-bridge socket, no fleet QUIC
  ([Auto-Daemonization.md AD-AREQ7](../Auto-Daemonization.md#ad-areq7-the-on-demand-spawn-runs-the-hidden-ah-daemon-serve-which-prints-no-deprecation-banner)).
- The PID file's canonical name is `server.pid` (SC2 (B)). A
  backward-compatible `daemon.pid` shim is written next to it with
  identical contents and removed atomically on graceful shutdown so
  pre-SC2 clients that hard-coded the legacy path keep working.
- All advertised UDS paths (ACP, control socket, task-manager) must be
  bound before the PID file is written.
- **Where it logs.** The server writes its log to `acp-access-point.log` in
  the platform log directory (`~/Library/Logs` on macOS,
  `$XDG_DATA_HOME/agent-harbor` or `~/.local/share/agent-harbor` on Linux;
  `AH_LOG_FILE` or `--log-file`/`--log-dir` override it). Once its REST
  listener is up it logs "Server listening" with the port and the log
  file's path, besides the machine-readable `[ah-rest-server] Server
listening on port <PORT>` line on standard output.
- **Timing lines on standard error.** The operational timing lines go to
  standard error as well as to the log file, so a service manager's journal
  (and the fleet's log shipping) carries them: one INFO line per request
  slower than its route's target (HPA-AREQ2; 250 ms when the route has
  none) with the route template, method, status, duration, pool-wait share
  and request id (at most 20 a second; the next line counts those left
  out); one INFO line per background job slower than 1 s; one WARN line
  when an async worker is blocked for 100 ms or more, naming the request or
  job that blocked it, or when the 100 ms runtime watchdog runs late. Their
  log target is `ah_hub_perf`.
- When another daemon holds the instance lock for the same PID file
  (Auto-Daemonization.md § _The instance lock: one daemon per PID file_),
  `ah server start` waits for it briefly, then reports "another daemon is
  already running", naming the PID file, and exits with status **3**. A
  hot-upgrade successor that finds the lock taken by another daemon after its
  predecessor drained exits the same way. A start that fails with any other
  error exits with status 1. The distinct status lets a
  supervisor tell "a daemon is already serving" from "the daemon could not
  start". **Under `--at-startup` the same condition exits with status 0**,
  after the same message: the startup service has nothing left to start, and
  exit 0 is the only status launchd's `KeepAlive = { SuccessfulExit = false; }`
  leaves alone, as launchd has no counterpart of systemd's
  `SuccessExitStatus=`. Every deliberate end of the startup service is
  therefore 0, and its supervisor restarts it only after a failure: a crash,
  or a start that could not complete. The systemd
  unit still lists 3 in `SuccessExitStatus=`, for units an earlier release
  wrote, whose `ExecStart` lacks `--at-startup`.
- With `--at-startup` and the "run at startup" setting off
  (`daemon.autostart` unset or not `true`), `ah server start` prints
  "run at startup is off" to standard error and exits with status **0**
  before it takes the instance lock (product-owner decision of 2026-11-04).
  The supervisor counts that exit as a success and does not restart the
  service; on Linux the unit ends `inactive`. The setting is read from the
  same configuration every `ah` command resolves.
- With `--at-startup` and a configuration that cannot be loaded at all (a
  value the typed configuration refuses; a malformed file is only dropped
  with a warning, which leaves the setting unset), the setting is unknown and
  is read as **off**: `ah server start` prints that run at startup is treated
  as off and why, and exits with status **0**, before anything else. Only the
  user can fix the file, so a failing exit would only make the supervisor
  retry a start that cannot succeed.
- With `--at-startup` and the setting on, a start that then fails (a
  configured REST port that is already taken, for example) is a
  real failure and exits with status 1, so `status` reports it. The startup
  service bounds the retries it causes: the `systemd --user` unit sets
  `StartLimitIntervalSec=300` and `StartLimitBurst=5`, after which systemd
  stops restarting it (`Result=start-limit-hit`), and the LaunchAgent sets
  `ThrottleInterval` to 300 seconds. launchd has no start limit, so a start
  that keeps failing is retried every five minutes instead of every ten
  seconds, while a crash of a daemon that ran longer than that is restarted
  at once.
- No client switch turns certificate verification off. A hub with an
  internal or self-signed certificate is trusted through the `ca_cert_file`
  of its `[servers.<name>]` catalog entry (see "Automatic TLS Provisioning" in
  `specs/One-Click-Cloud-Launchers.md`); the former `AH_INSECURE_TLS=1`
  variable was removed and is ignored.

Backward-compatible flat form:

```text
ah server [OPTIONS]
```

When invoked without a subcommand, `ah server` accepts the same flag set
as `ah server start` and applies the SC2 unified-server defaults. This
preserves every pre-SC2 invocation in scripts and the E2E test harness.

ENVIRONMENT (set on the client side):

- `AH_REST_HOST` / `AH_REST_PORT` — REST host/port overrides honoured
  by the `--rest-host` / `--rest-port` flags.
- `AH_FLEET_SERVER_HOST_HINT` — overrides the hostname embedded in the
  fleet QUIC server's SPIFFE leaf SVID. Useful when the access point
  binds `0.0.0.0` and clients dial it by a non-default name.
- `AH_FLEET_SERVER_EXTRA_SANS` — comma-separated list of extra IPs/DNS
  names to attach as Subject Alt Names on the fleet QUIC leaf cert.

**Performance.** The hub's hot paths (ingest, load, follow, list, the inbox
and daemon streams) are governed by HPA-AREQ1 to HPA-AREQ3 in
[REST-Service/API.md § Hot-path performance architecture](../REST-Service/API.md#hot-path-performance-architecture):
in-memory state for active sessions, the targets they are measured against,
and the load harness. The server writes its tracing log to
`acp-access-point.log` in its data directory (not to stdout). ☐ Planned
(HHP-M1): every request slower than its target and every slow background job
is logged there with its duration.

### ah server status

```text
ah server status [--pid-file <PATH>] [--json]
```

DESCRIPTION

Print whether the unified Agent Harbor server is currently running based on
inspecting the PID file. Returns exit code 0 when running, 1 when not running or
on error.

OPTIONS

- `--pid-file <PATH>`: Override the PID file path to inspect (defaults to
  standard `server.pid`). When no `--pid-file`, `AH_DAEMON_PID_FILE` or `AH_HOME`
  is given and the user's standard `server.pid` does not exist, `status` also
  looks at the hub's `server.pid` in `$AH_HUB_STATE_DIR` (else `/var/lib/ah`),
  where a hub started by its service unit writes it. This is how
  `sudo ah server status` on an appliance finds the hub without any
  environment. Only `status` reads this fallback; `ah daemon serve` and the
  other commands keep using the standard location. When that file exists but
  the caller cannot read it (the state directory is `0700` and owned by the
  hub's account), `status` reports `PID file <path> is not readable by this
user (...); run with sudo` and exits 1.
- `--json`: Output status outcome in machine-readable JSON format:
  `{"status": "running"|"stopped"|"stale", "pid": <PID>, "rest_port": <PORT>}`.

On the OSS Hub appliance (where `/run/ah-hub/selection/` or the record
`<state dir>/config/hub-selection.toml` exists) `status` appends the selection
block of
[One-Click-Cloud-Launchers.md § Runtime Selection of TLS Mode and Database](../One-Click-Cloud-Launchers.md#3-observable-outcomes):
the selected TLS mode with its certificate facts (`acme`: the domain, the
certificate's expiry and the state of the last `ah-hub-acme.service` run;
`custom`: subject and expiry; `internal-ca`: the root's fingerprint and expiry),
the selected database and its connectivity (the selected one only), the
recorded choice with its source, and any drift of the launcher file; a refused
selection prints its message instead. With `--json` the same facts are the
`selection` object of the output. Exit status `1` additionally when the
selection was refused or the selected database does not answer. A workstation
daemon has neither path and prints no block. Run `sudo ah server status` on the
appliance: the record, the certificates and the database are the hub account's.
The hidden `--probe-database <sqlite|postgresql> --probe-target <PATH|URL>`
runs one probe in this process and prints `ok: <detail>` or `error: <detail>`;
`status` starts it as the owning account when it runs as root.

### ah server footprint

```text
ah server footprint [OPTIONS]
```

DESCRIPTION

Measure the server's RSS, open file descriptors, active threads, and idle CPU
footprint across multiple execution regimes (cold startup, warm idle, and
post-load) and emit JSON diagnostics. Used to verify resource bounds specified
in `Auto-Daemonization.md`.

OPTIONS

- `--json`: Format footprint metrics as structured JSON (default true).

### ah server set-password

```text
ah server set-password [--password-file <PATH>] [--server <NAME|URL> | --db-path <PATH>]
```

DESCRIPTION

Sets, or replaces, the password the hub's WebUI signs in with
(`Self-Hosted-Fleet.md` §3.9, step 2a). The password is read from:

- the first line of `--password-file`, when given;
- otherwise the terminal, with echo off, asked twice; or
- otherwise standard input, one line, when standard input is not a terminal.

It is never read from an argument or an environment variable: no flag or
variable takes it. The command refuses a password under 12 characters or over
1024 bytes.

The hash is written to `webui-password.json` beside the daemon database
(`daemon.sqlite`), owner-only (`0600`), replacing any earlier hash. The plaintext
is never written, logged or echoed. A running hub reads the file at each
sign-in, so no restart is needed. Written this way, the password ends no
session already signed in (the running hub keeps them in memory, and they
outlive a restart, WebUI-PRD WSIGN-AREQ3); the command says so. Set over
`--server`, the hub revokes every WebUI session.

OPTIONS

- `--password-file <PATH>`: Read the password from the first line of this file.
- `--server <NAME|URL>`: Set the password on that hub, over its admin API
  (`PUT /api/v1/auth/webui-password`), with the catalog entry's credential.
- `--db-path <PATH>`: Store the hash beside this daemon database.

#### SETPW-AREQ1: The command names the hub it sets the password for `[status:proposed]`

Operator request R4, 2026-11-05: the operator ran `set-password` on their Mac
and the hash went to the Mac's own state, which no hub reads; the hub then
refused every sign-in. The command says which server the password is for
before and after it writes, in this order (amended 2026-11-06 by
webui-signin: an explicit `--db-path` is taken before a running server): the
hub it reached with `--server`; the database named by `--db-path`; the
server running on this machine for this environment (the pid file this
environment resolves names a live process), whose database is the one its
pid file names (`database`, the daemon database the server opened; a pid
file from a server that predates the field falls back to the database this
environment resolves, and the command says so; the server writes it as an
absolute path, from the same function that chooses the database it opens;
on Unix it is used only when its directory belongs to this user and no
other user can write it, since any process that can write the pid file
could otherwise choose where the hash goes), and then it warns when that server has no REST authentication, since its
WebUI never asks for the password; the database named by
`AH_DAEMON_DB_PATH` or `AH_HOME`. When none applies — no server runs here
and nothing names a database — it refuses and says how to target the hub
(run it on the hub's machine as the hub's user, `--server <name>`, or
`--db-path`), instead of writing a hash nothing reads. Check:
`set_password_targets_the_running_hub`,
`set_password_follows_the_database_the_running_server_reports` and
`set_password_without_a_hub_refuses` (`crates/ah-cli/tests`).

#### SETPW-AREQ2: `--server` sets the password over the hub's admin API `[status:proposed]`

`PUT /api/v1/auth/webui-password` with `{"password": "…"}` sets the hash on
the hub. It needs an `Authorization` credential of the hub's owner (an API
key or bearer token; a browser cookie is refused) and REST authentication
configured on the server, so a workstation daemon without authentication
does not offer it. It answers `200 {"status":"set"}`, never the hash or the
password, and is audited. Over plain HTTP to a non-loopback hub the command
warns that the password crosses the network in the clear. Check:
`webui_password_set_over_the_admin_api` (`crates/ah-rest-server/tests`).

#### SETPW-AREQ3: Sign-in says why it failed `[status:proposed]`

Operator request, 2026-11-05: "no password is set on this hub" is told apart
from "wrong password". `POST /api/v1/auth/password/session` answers `401
password_not_set` when the hub has no usable password (none set, or its file
unreadable), saying how to set one: the body adds `command`, the exact
command for this hub, `ah server set-password --db-path <its database>`
(always with `--db-path`: the hub cannot tell which default the visitor's shell
would resolve, since `AH_HOME` and `AH_DAEMON_DB_PATH` differ between them),
and `user`, the account the hub runs as. Both are sent only while no password
is usable, the one time a visitor needs them; they name a path and an account
name, not a credential, and `401 invalid_password` for a wrong
one; only the latter counts against the throttle. This supersedes
Self-Hosted-Fleet.md §3.9's "the same 401 … whether or not a password is
set". The form shows the reason. Check: `password_sign_in_tells_unset_from_wrong`.

#### SETPW-AREQ4: The one-time link signs the whole WebUI in, at an address that opens `[status:proposed]`

`ah webui --login-url` on a hub prints a link another machine can open: the
hub's address as the user configuration names it (`webui.assigned-name`, else
the machine's host name), never `0.0.0.0`. A session redeemed from the link
admits the WebUI's routes as a password session does, since the link is
minted only through the owner's control socket on that machine. It is a web
session of method `login-link` (WebUI-PRD WSIGN-AREQ3): persisted, and
browser-length (WSIGN-AREQ4). Check:
`login_url_names_a_reachable_host` and `ui_login_session_reaches_the_dashboard`.

### ah server bootstrap-token

```text
ah server bootstrap-token [--init [--tls-ca-fingerprint <HEX> |
                                    --tls-ca-cert-file <PATH>]]
                          [--state-dir <PATH>] [--runtime-dir <PATH>]
```

DESCRIPTION

The one-time token with which a freshly booted self-hosted hub is claimed by
its owner ([One-Click-Cloud-Launchers.md](../One-Click-Cloud-Launchers.md)
§ "Initial Admin Bootstrap Token"). It runs on the hub, as the account that owns
the hub's state directory.

Without `--init` it prints the pending token, and only the token, to standard
output: `ssh <host> sudo ah server bootstrap-token`. It reads the plaintext
from `<runtime-dir>/initial-token` (tmpfs, `0600`), so it needs that file's
owner or root. It exits non-zero, with a message naming the remedy, when no
token is pending (the hub was never initialised, or was already claimed).

With `--init` it is the first-boot step (`ah-hub-first-boot.service`):

1. It creates the hub's durable identity under `<state-dir>/identity/` when
   absent: the executor SVID CA (`ca.crt`, `ca.key`) and the token-signing key
   (`token.key`), all `0600` in a `0700` directory. Existing material is loaded
   to prove it is valid and is never replaced, because replacing the CA would
   invalidate every enrolled executor.
2. It generates a 256-bit single-use secret, formatted
   `bootstrap_v1_<43 base62 characters>`, with `_fp_<sha256>` appended when
   `--tls-ca-fingerprint` or `--tls-ca-cert-file` is given.
3. It writes the SHA-256 of the secret (the fingerprint suffix is not part of
   the secret) to `<state-dir>/bootstrap/bootstrap-token.hash` (`0600`) and the
   plaintext token to `<runtime-dir>/initial-token`. The plaintext is never
   written to the data volume.

`--init` prints no secret: a first-boot unit's output reaches the journal and
the cloud provider's console log. It is idempotent: while a token is pending
and its plaintext exists, a re-run changes nothing and says so. When the
plaintext is gone (tmpfs is empty after a reboot) a new token replaces the old
verifier, since nothing else ever held the plaintext. On a hub that has been
claimed it fails and changes nothing; the recourse is deliberate: remove
`bootstrap/redeemed.marker` and `api-keys/owner.hash`.

The hub serves the redemption (`POST /api/v1/auth/bootstrap-token/redeem`) when
it is started with `AH_HUB_STATE_DIR` naming the same state directory. A hub
with that variable requires API-key authentication from its first start, before
any key exists, and accepts the owner key the redemption mints from the moment
it is minted, without a restart. The client side is
[`ah login --bootstrap-token`](login.md#claiming-a-new-hub).

OPTIONS

- `--init`: Generate the identity (when absent) and a new token, instead of
  printing the pending one.
- `--state-dir <PATH>`: The hub state directory, the persistent data volume.
  Default `$AH_HUB_STATE_DIR`, else `/var/lib/ah`.
- `--runtime-dir <PATH>`: The tmpfs directory holding the plaintext token.
  Default `$AH_BOOTSTRAP_RUNTIME_DIR`, else `/run/ah-bootstrap`.
- `--tls-ca-fingerprint <HEX>`: With `--init`, the SHA-256 (64 hex characters)
  of the hub's internal TLS root, appended to the token so the client can pin
  it (`tls_mode = "internal-ca"`, One-Click-Cloud-Launchers.md M2).
- `--tls-ca-cert-file <PATH>`: With `--init`, the internal TLS root CA
  certificate (PEM, `ah server tls-internal`'s `root-ca.crt`) whose SHA-256
  SPKI fingerprint is appended to the token. Mutually exclusive with
  `--tls-ca-fingerprint`. An unreadable or certificate-less file fails the
  command before anything is written, rather than issuing a token the operator
  believes is pinned.

### ah server db migrate

```text
ah server db migrate --from <SQLITE PATH> --to <POSTGRES URL>
                     [--delta-since <RFC3339>] [--verify] [--reverse]
                     [--accept-unmigrated <TABLE,...>] [--batch-rows <N>]
                     [--json]
```

DESCRIPTION

Copies a hub's SQLite database (SQLCipher included) into PostgreSQL, keeps
the copy in step, verifies it, and copies back for a rollback
([Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md)
§ 10, FHA-AREQ5). A cutover runs it twice: a full copy from a backup while the
hub serves, then, with the hub stopped, a delta and `--verify`. The procedure
and its rehearsal are in
[docs/PostgreSQL-Deployment.md](../../docs/PostgreSQL-Deployment.md).

- **Opening the SQLite database.** The file is opened the way the server opens
  it, so an encrypted `daemon.sqlite` is read with the daemon key from the
  keychain or the key file beside it. A wrong or missing key fails before
  anything is written to PostgreSQL. The source is read in one read
  transaction, a consistent snapshot, while the hub may keep writing.
- **The PostgreSQL side.** For a copy into PostgreSQL the target is migrated
  first by the server's own migrations; with `--reverse` PostgreSQL is read
  in one `REPEATABLE READ` snapshot. The URL must not carry a password
  (refused: a command line is readable by every user of the host); the
  password comes from `PGPASSWORD` or `~/.pgpass`.
- **Refusals before anything is written.** The command exits non-zero, naming
  each problem, when:
  - a table of either schema has no delta rule;
  - a column has no counterpart and nothing says why (a generated column, a
    column the catalog keeps equal to a copied one, or a documented SQLite-only
    column);
  - a pair of column types has no conversion rule;
  - a SQLite table PostgreSQL has no table for holds rows;
  - a table only PostgreSQL has holds rows (SDS30 drops small blind-index
    tables from SQLite);
  - a SQLite row references a parent row the source does not have.

  `--accept-unmigrated` names the tables whose rows are left behind knowingly.

- **The copy.** Each table follows its rule: a row-by-row comparison by
  content hash, or with `--delta-since` the rows past the watermark of tables
  whose rule allows it. Deletes reach the target by a primary-key
  reconciliation whatever the rule. Rows are written parents first and deleted
  children first. Serial and identity sequences are moved past the copied ids.
- **Resuming.** A run that stops is resumed by running it again: finished tables
  are recorded in a schema of the tool's own (`ah_migrate`), which a clean
  finish drops, and a table in progress is resumed by the comparison itself.
- **`--verify`.** Compares every table's row count and an ordered content hash
  on both sides, and the columns PostgreSQL keeps equal to another, and fails
  on any difference.

The report lists every table with its rule, the rows written and deleted, the
time it took, and the verified row count; the per-table times of a rehearsal
are what a deployment's cutover bound is made of.

OPTIONS

- `--from <PATH>`: The SQLite database: the hub's `daemon.sqlite`, or a copy.
  Written only by `--reverse`.
- `--to <URL>`: The PostgreSQL database, a `postgres://` URL without a password.
- `--delta-since <RFC3339>`: Copy only rows written at or after this instant in
  the tables whose rule allows it; the others are compared in full.
- `--verify`: Verify both sides after the copy.
- `--reverse`: Copy PostgreSQL back into the SQLite database (the rollback).
- `--accept-unmigrated <TABLE,...>`: Tables whose rows are knowingly left
  behind.
- `--batch-rows <N>`: The most rows one write carries (default 500).
- `--json`: Print the report as JSON.

### ah server cutover `[status:approved]` (FHA-M5; approved by the operator (relayed by agent-upgrades), 2026-12-11)

```text
ah server cutover open --until <TIME|DURATION> --server <NAME|URL>
ah server cutover close --server <NAME|URL>
ah server cutover status --server <NAME|URL> [--json]
```

DESCRIPTION

Opens, closes or shows a hub's cutover window
([Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md)
§ 10, FHA-AREQ5, "The cutover window"): while it is open, the hub answers a
device's upload whose session it has not brought over yet `503`
`hub_cutover`, which the device retries, instead of a final `403` or a lost
session's `404`. It acts over the hub's admin API
(`PUT`, `DELETE` and `GET /api/v1/admin/cutover-window`) with the catalog
entry's credential, which must be an owner's or an admin's, as
`ah server set-password --server` does. The window is a row in the hub's
database, so every replica applies it within 5 seconds. `ah server db
migrate` opens and closes it itself; the command is for a cutover done by
hand and for checking one.

OPTIONS

- `--until <TIME|DURATION>`: required for `open`; an RFC 3339 time or a
  duration from now (`45m`, `2h`), at most 24 hours ahead. Opening a window
  while one is open moves its end.
- `--server <NAME|URL>`: the hub.
- `--json` (`status`): `{"open", "openedAt", "endsAt", "openedBy"}`.

### ah server healthcheck (hidden; M7, approved 2026-11-29 by operator (relayed by fm-mgr))

```text
ah server healthcheck [--url <URL>] [--tls-dir <DIR>] [--server-name <NAME>]
                      [--timeout <SECONDS>]
```

The probe of the hub's container image (`HEALTHCHECK`), which has neither a shell
nor `curl`. It sends `GET /api/v1/healthz` to the local listener and exits `0`
only when the answer is `200` with `{"status":"ok", ...}`; otherwise it exits `1`
and prints one line naming the reason (refused connection, timeout, certificate,
status) and nothing else, never a token or a key. It is hidden from `--help`.

- `--url <URL>`: The listener to probe. Default: the hub's own address, from
  `AH_REST_HOST` (an unspecified address is probed on loopback: `127.0.0.1`, or
  `localhost` for `::`) and
  `AH_REST_PORT`, with the scheme `https` when `--tls-dir` (default
  `$AH_REST_TLS_DIR`) is set. With neither a URL nor a port it fails, naming
  both.
- `--tls-dir <DIR>`: Verify the certificate fully (chain, validity, name) with
  `<DIR>/root-ca.crt` as the only trust anchor, so the system's roots play no
  part. Without `root-ca.crt` (a mounted certificate) the host's trust store is
  used. The probe never goes through a proxy named in the environment.
- `--server-name <NAME>`: Verify the certificate for NAME, connecting to the
  address in the URL (which must be an address). For a mounted certificate that
  does not cover `127.0.0.1`.
- `--timeout <SECONDS>`: Default 5.

It never skips verification. The certificates the first-start init creates cover
`127.0.0.1` and `localhost`, so the default probe validates in full.

### ah server restore-barrier

```text
ah server restore-barrier raise --restore-id <ID> --horizon <TIME|latest> [--json]
ah server restore-barrier status [--json]
ah server restore-barrier exclude --restore-id <ID> --account <ACCOUNT> --operator <NAME> [--note <TEXT>] [--json]
ah server restore-barrier approve --restore-id <ID> --operator <NAME> [--note <TEXT>] [--json]
```

DESCRIPTION

_Approved by the operator (relayed by agent-upgrades), 2026-12-10: this command,
its exit codes, and `exclude`._

The durable restore barrier of a hub on PostgreSQL
([Durable-Execution-State-and-HA.md](../Durable-Execution-State-and-HA.md)
§ 3, "Database restore is a special, dangerous case", and "The barrier row and
its lifecycle"). Each subcommand opens the hub's database from
`AH_HUB_POSTGRES_URL` and holds no server running. They log to stderr,
not to the server's log file: the database manager runs `raise` under its
own service user, whose home need not be writable, and records the hook's
output in its own journal (`--log-file`, `--log-dir` or `AH_LOG_FILE` still
select a file).

- `raise`: the restore hook's command, run against the restored database
  before any replica serves (the database manager runs it on the restored,
  promoted node before the node takes the leader key, as
  `<command> --restore-id <ID> --horizon <TIME|latest>`; a non-zero exit
  keeps the node out of service). It first applies the hub's normal
  migrations, as a server start does, so a backup from before the barrier
  table existed is raised too. Then it writes the barrier row for
  `--restore-id`, closed, with `--horizon`: the point in time the database
  was restored to, or `latest` when every archived change was replayed.
  The point in time is read by PostgreSQL's `timestamptz` input rules, the
  ones the restore's `recovery_target_time` uses, so the hook can pass the
  target verbatim (`2026-12-01 10:15:00+00`, or RFC 3339); the row records
  it in UTC RFC 3339 with microseconds, and a value PostgreSQL cannot read
  fails the command with nothing written. Objects the migrations create
  belong to the role the command connects as, so `AH_HUB_POSTGRES_URL` must
  act as the hub's role (a superuser connection sets it with
  `options=-c role=<hub role>`). The hook may run again after a failure:
  the same id with the same horizon, in any spelling of the same instant,
  changes nothing and exits `0`; the same id with another
  horizon is refused with exit **3**, naming both horizons; another id while
  one is closed is refused with exit **3**, naming the open one.
- `status`: the barrier's rows: each one's restore id, horizon, whether it
  is reconciled, its approval, and every account the reconciler recorded,
  with its state: inventoried; deferred, with the last deferral's reason and
  the `exclude` command that would let the restore proceed if the operator
  knows the deployment has nothing in that account; or excluded, with who,
  when and the note. Exits `0`
  when the barrier is open and **4** while it is closed, so an operator or a
  script can wait on it after the restore. Never inside the restore hook:
  the node takes the leader key only once the hook exits, so no replica can
  reconcile before then, and a hook waiting on `status` would never finish.
- `exclude`: records `--account` as excluded on the closed row, with
  `--operator`, the time and `--note`, so the reconciler counts it toward
  reconciled on its next pass and stays out of it on later ones. For an
  account the reconciler cannot inventory and the operator knows holds
  nothing of this deployment, such as `nomad-job` on its built-in default
  endpoint where no Nomad runs. Logs the exclusion as an `ah_audit` event on
  stderr; the row is its durable record. Refused (exit **3**) when
  `--restore-id` is not the closed row, when the row is approved, and when
  the reconciler has not recorded `--account` on the row (`status` lists the
  accounts). Excluding an account that was inventoried changes nothing,
  says so and exits `0`.
- `approve`: the operator's step 5. Refused (exit **3**) unless
  `--restore-id` names a closed row that is reconciled, every account
  inventoried or excluded. Records `--operator`
  and `--note` with the approval, advances the row's `deletion_enabled`
  generation, and logs the approval as an `ah_audit` event on stderr; the
  row is the approval's durable audit record. Destructive reconciliation
  resumes on each worker's next claim.

`--json` prints the row (or rows) as JSON. A database that is not PostgreSQL
is refused: a single node restores from its own backup with no replicas to
hold back.

### ah server tls-internal

```text
ah server tls-internal [--state-dir <PATH>] [--dir <PATH>]
                       [--tls-san <ADDRESS>]... [--discover-sans]
                       [--print-fingerprint]
```

DESCRIPTION

Creates or renews the self-hosted hub's internal TLS certificate authority
(`tls_mode = "internal-ca"`,
[One-Click-Cloud-Launchers.md](../One-Click-Cloud-Launchers.md) § "Mode 2").
It is the `ExecStart` of `ah-hub-tls-internal.service` and of the weekly
renewal, and runs as the account that owns the state directory. In
`<state-dir>/identity/tls-internal/` (`--dir` overrides it, mode `0700`) it
keeps:

- `root-ca.crt` / `root-ca.key`: a dedicated root CA (ECDSA P-256, ten years,
  path length 0, key usage `keyCertSign` and `cRLSign`). Created when both are
  absent; never replaced. One without the other is refused (a new root would
  invalidate every pinned client), as is a key that does not belong to the
  certificate.
- `server-chain.crt` / `server.key` / `server.sans`: the server certificate
  (ECDSA P-256, two years, `serverAuth`, not a CA) followed by the root in the
  chain file, its key (`0600`) and the SAN set it was issued for. Every
  `--tls-san`, the host name and (with `--discover-sans`) the global
  addresses of the machine's network interfaces (no loopback, no link-local)
  become Subject Alternative Names: an IP address as an `iPAddress` name, the
  rest as DNS names. It is re-issued, under the same root, when the SAN set
  changed or fewer than 60 days of validity remain, and left alone otherwise,
  so the command is safe to run at every boot and from a timer.

Files are written atomically (temporary file, `fsync`, `rename`), so the TLS
terminator never reads a torn file.

It prints the root's SHA-256 SPKI fingerprint (public information, the value of
the bootstrap token's `_fp_` suffix) and whether the server certificate was
issued, never a key. With no address at all (no `--tls-san`, nothing
discovered) it fails and writes nothing.

OPTIONS

- `--state-dir <PATH>`: The hub state directory. Default `$AH_HUB_STATE_DIR`,
  else `/var/lib/ah`.
- `--dir <PATH>`: The directory of the CA files, instead of
  `<state-dir>/identity/tls-internal`.
- `--tls-san <ADDRESS>`: An IP address or host name the certificate must cover.
  Repeatable; `$AH_TLS_SANS` (comma-separated) is read too.
- `--discover-sans`: Also cover the machine's host name and interface
  addresses. A public address that a cloud provider NATs to the instance is on
  no interface: pass it with `--tls-san`.
- `--print-fingerprint`: Print only the fingerprint.

### ah server hub-select (hidden)

The `ExecStart` of the OSS Hub appliance's `ah-hub-selection.service`: it
reads `/etc/ah/hub-launcher.env`, chooses the TLS mode and the database and
records the choice, as
[One-Click-Cloud-Launchers.md § Runtime Selection of TLS Mode and Database](../One-Click-Cloud-Launchers.md#runtime-selection-of-tls-mode-and-database-appliance-image)
specifies. It is hidden from `--help`; an operator meets it through the unit's
messages. A refusal exits non-zero with the message on stderr.

- `--launcher-env`, `--tls-env`, `--state-dir`, `--runtime-dir`, `--mountinfo`,
  `--owner`, `--postgres-url`: the paths and values the unit passes; each has
  the appliance's path as its default so the command can be run against a
  temporary directory.
- `--reset`: change the recorded choice on purpose (the explicit operator
  action of the spec's section 5). It removes
  `<state-dir>/config/hub-selection.toml` and nothing else: the launcher file,
  the volume's data and certificates and the tmpfs outputs of this boot stay.
  The next boot, or `systemctl restart ah-hub-selection.service` and then the
  hub, selects again under the selection rules, so data of another database than
  the one requested refuses the new choice, and no database is migrated. It
  **refuses while the hub runs**: the hub's PID file (`--pid-file`, default
  `<state-dir>/server.pid`) names a live process, or exists and cannot be
  read, which is treated as running. An absent file or one naming a dead
  process counts as stopped. A record that cannot be parsed is removed too (it
  is the remedy its refusal names). With no record the command prints that
  there is nothing to remove and exits `0`. It requires the state directory to
  be the mounted data volume, like the selection. It does not combine with
  `--owner` or `--postgres-url`, and it never reads the launcher file.
- **A hub replica's volume** (Durable-Execution-State-and-HA.md § 10). When the
  selection is `AH_COORDINATION_MODE=db-claimed` with `AH_HUB_POSTGRES_URL`,
  the volume belongs to one replica of a hub on an external PostgreSQL. The
  selection decides this, not the files on the volume: no local cluster is
  expected, and a `db/daemon.sqlite` is the replica's per-host file (its
  recorder database and keying, until FHA-M4 leaves the state directory
  read-only), not SQLite hub data, so it does not refuse the PostgreSQL
  choice. A volume holding the queue-location marker and a per-host
  `db/daemon.sqlite`, and one with no `db/daemon.sqlite`, are both
  accepted. Every other volume is checked by the rules above, unchanged.

### ah server show-launcher

```text
ah server show-launcher

DESCRIPTION
  Shows the resident launcher: the window of the Background Process
  (`ah-background`). It asks the running process over its own control
  endpoint (`ah-background.sock`, beside the process's instance lock, or
  `AH_BACKGROUND_LAUNCHER_SOCK`; a named pipe on Windows). It starts nothing:
  with no Background Process running it exits non-zero and says so, naming the
  endpoint it looked at.

  This is the way in when no global shortcut is registered: with
  `background.quick-launch-shortcuts = false`, and on GNOME under Wayland,
  where the GlobalShortcuts portal is not shipped
  (Auto-Daemonization.md, "Wayland global shortcuts on GNOME"). Bind it to a
  custom GNOME keybinding:

    path=/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/agent-harbor/
    gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings \
      "['$path']"
    gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$path \
      name 'Agent Harbor launcher'
    gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$path \
      command 'ah server show-launcher'
    gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:$path \
      binding '<Super><Shift>space'

  (The first `set` replaces the list of custom keybindings; read it with
  `gsettings get` and add the path to it if you already have others.)
```

### ah server autostart / ah server remote-tasks

```text
ah server autostart    <enable|disable|status> [--json]
ah server remote-tasks <enable|disable|status> [--json]

DESCRIPTION
  The two user-facing switches for how Agent Harbor runs on this computer.
  Onboarding presents both as checkboxes, on by default; these commands are the
  contract the wizard and the GUI settings call, and the way to change either
  afterwards.

  Neither command installs software. Service artifacts are laid down once by
  the installer or the OS package, with the privileges that step already has
  (see Packaging.md). These commands activate *modes* of already-installed
  software: `autostart` writes a config key (and the per-user startup service
  registration where no installer wrote one), `remote-tasks` writes a config
  key and reconciles a data row. Neither prompts for a
  password. The full mode model — including the modes onboarding does not ask
  about, quick-launch shortcuts and always-on voice — is in Auto-Daemonization.md
  §"Resident modes".

ah server autostart
  "Start Agent Harbor automatically when this computer starts."

  The one "Start at startup" toggle (operator, 2026-11-18), `daemon.autostart`.
  It covers two login registrations together: the per-user daemon's and the
  Background Process's (`ah-background`, the tray and launcher). On writes
  both, off removes both. With it off nothing starts at login, and every `ah`
  command still spawns the daemon on demand — that is the floor, not a degraded
  mode. Signing in (`ah login`) does not change it.

  enable   Sets `daemon.autostart = true` in the user configuration and writes
           both registrations (a rewrite in place for one AH registered that
           has gone stale). Starts the daemon's now only when no daemon is
           running; beside a running daemon it leaves that daemon serving and
           the service starts at the next login. The Background Process is
           registered when `ah-background` is installed beside this `ah` (or
           named by `AH_BACKGROUND_BIN`) and is not started by the command; a
           login registration for it that already exists and names another
           program (a packaged AppImage's image) is left as it is.
  disable  Sets `daemon.autostart = false` and removes both registrations,
           including the Background Process's earlier `ah-tier1` name. It does
           not stop a running daemon or tray. Removing what is not there
           succeeds.
  status   Reports the setting and the registration separately.

  A write the configuration pins forbid (a system-scope pin on
  `daemon.autostart` or on `[daemon]`) is refused with the pin's message, and
  nothing is registered or written.

  Registration per platform, one identity on every channel, through the same
  backends `crates/ah-background/src/autostart.rs` already implements:
    macOS    ~/Library/LaunchAgents/com.agent-harbor.daemon.plist
             + launchctl bootstrap gui/<uid>
    Linux    $XDG_CONFIG_HOME/systemd/user/agent-harbor-daemon.service
             + systemctl --user enable --now (or the system-wide user unit of
             the same name the NixOS module installs)
    Windows  HKCU\Software\Microsoft\Windows\CurrentVersion\Run, value
             "Agent Harbor"

  The Background Process's registrations are `com.agent-harbor.background`
  (LaunchAgent), `agent-harbor-background.service` (bound to
  `graphical-session.target`) and the Run value "Agent Harbor Background
  Process". After a crash it is relaunched, throttled as the daemon's is:
  launchd `KeepAlive = { SuccessfulExit = false; }` with `ThrottleInterval`
  300 s, and systemd `Restart=on-failure`, `RestartSec=5s`,
  `StartLimitIntervalSec=300`, `StartLimitBurst=5`. The Windows Run key
  starts a program once at logon and cannot restart it, for the daemon as
  for the Background Process. A deliberate quit (the tray's Quit) exits 0 and
  is not restarted.

  A registration whose environment carries `AH_STARTUP_SERVICE_MANAGER`
  (the Nix modules set `home-manager`, `nixos` or `nix-darwin`) belongs to
  that installer: `enable` and `disable` change only the setting, and report
  `managed_by` instead of rewriting or removing it.

  On Linux with user lingering disabled the command reports that Agent Harbor
  will start at login rather than at boot and prints the `loginctl enable-linger`
  command; it never runs it, because lingering is a system-level policy change.

  The JSON report carries `run_at_startup` (the setting), `state` (the
  registration: enabled | disabled | unmanaged | unsupported), `registration`,
  `managed_by` (absent when AH owns the registration), `stale`, `last_run`
  (what the supervisor last recorded for the service, when it answers: on
  Linux `systemctl --user show`'s `ActiveState`, `Result` and
  `ExecMainStatus`, omitted unless `LoadState` is `loaded`, since systemd
  reports a unit it never loaded as inactive with result success; on macOS
  `launchctl print`'s state and last exit code, whose leading integer is read
  from forms such as `78: EX_CONFIG`, with a `last terminating signal`
  reported as a failed run)
  and `mode_status`, whose `enabled` is true only when the setting is on and
  the registration is enabled. When the last run failed, the text output and
  `notes` say so, with the result and exit status.

ah server remote-tasks
  "Let me start tasks on this computer from anywhere."

  Controls whether the server keeps an automatic executor enrollment live with
  the server you are signed in to, so agent sessions can be started here from
  the web dashboard or another machine (Executor-Enrollment.md §2.4). Sets
  `daemon.accept-remote-tasks` and pokes the running server to reconcile
  immediately.

  Turning it off does NOT make the machine local-only: the platform session,
  credential sync, the fleet view, and `ah session attach` to sessions on other
  machines all keep working. This machine simply contributes no capacity. It
  does not affect operator enrollments (the unattended `ah login`), which stay
  operator-managed.

  `status` reports enabled | disabled | not-signed-in | policy-denied, plus the
  live enrollment state when there is one.

OPTIONS
  --json                     Emit the report as machine-readable JSON instead of
                             prose. The JSON carries the mode, the action that
                             was performed (absent for `status`), the platform
                             registration status, and the shared `mode_status`
                             shape the onboarding front-ends consume.

SHARED NOTES
  - No privilege escalation, ever. A platform with no non-elevating per-user
    mechanism reports `unsupported` for `autostart`; `enable` then fails with
    that reason rather than escalating.
  - `enable` is idempotent and self-healing: a registration pointing at a stale
    binary path (after an upgrade or a new Nix generation) is rewritten in
    place on the next `enable` or daemon start.
  - `status` reports what the platform supervisor and the daemon actually say,
    not what AH last wrote — a registration removed behind AH's back reads
    `disabled`, a build whose package ships no resident unit reads
    `unmanaged`, and a service whose last run failed is reported as failed.
  - Both off is a supported configuration. Nothing in the product treats it as
    an error state to nag about.
  - `autostart` is orthogonal to `daemon.idle-timeout-secs`: a machine may
    start the daemon at login and still let it idle out once it holds no
    active fleet enrollment. An enrolled daemon does not idle out
    (Auto-Daemonization.md § Activity and idle shutdown).
```

### ah server enrollment-agent

```text
ah server enrollment-agent [OPTIONS]

DESCRIPTION
  Run the per-host enrollment-daemon. The daemon reads
  `$STATE/agent-harbor/enrollment-daemon/enrollments.toml`, maintains one
  internal QUIC connection per enrollment, and serves the control-socket
  protocol that `ah login {reload,status,pause,resume,…}` uses to drive
  hot-reload without restarting the daemon.

OPTIONS
  --state-dir <PATH>         Override `$STATE/agent-harbor/enrollment-daemon`
                             (default: $XDG_STATE_HOME-derived).
  --control-socket <PATH>    Override
                             `$RUNTIME/agent-harbor/enrollment-daemon.ctl.sock`
                             (default: $XDG_RUNTIME_DIR-derived).
```

BEHAVIOR (M9 skeleton):

- Reads `enrollments.toml` at startup and on every `reload` verb,
  diffing the in-memory pool against the new file. Added entries spawn
  a new internal task; removed entries are torn down; unchanged entries
  keep their existing connection.
- Binds the control socket at `$RUNTIME/agent-harbor/enrollment-daemon.ctl.sock`.
  M9 uses mode `0600` (daemon-only); M11 widens this to
  `srw-rw---- ah-enroll:ah-enroll-admin`.
- M9 logs `"would connect to <url>"` per entry; the real per-enrollment
  QUIC multiplexer lands in M10.

### ah server install (macOS only)

```text
ah server install [--launch-at-login | --system] [--dry-run]

DESCRIPTION
  Install the unified Agent Harbor server as a macOS launchd unit so it
  comes up automatically. Exactly one mode flag is required:

  --launch-at-login   Install as a per-user LaunchAgent under
                      ~/Library/LaunchAgents/com.agent-harbor.server.plist
                      and `launchctl bootstrap gui/<uid> <plist>`.
                      Use this for single-user developer workstations
                      where the server should track the user's login
                      state.

  --system            Install as a system-wide LaunchDaemon under
                      /Library/LaunchDaemons/com.agent-harbor.server.plist
                      and `launchctl bootstrap system <plist>`. Requires
                      root (re-run with `sudo`). Use this for shared /
                      multi-user workstations or production hosts where
                      the server must be available before any user logs
                      in.

  --dry-run           Print the planned actions (which directory the
                      plist would land in and the `launchctl bootstrap`
                      target) without writing files or invoking
                      launchctl.
```

BEHAVIOR:

- The embedded `com.agent-harbor.server.plist` body is identical for
  both modes — only the destination directory and the `launchctl
bootstrap` target differ. The plist's `ProgramArguments` invoke
  `/usr/local/bin/ah server start`, so the installed unit drives the
  SC2 unified-server entry point.
- The plist sets `RunAtLoad=true` + `KeepAlive=true` with
  `ThrottleInterval=10s` so launchd restarts the process on crash but
  throttles tight crash loops.
- Linux installations use the systemd units shipped under
  `packaging/linux/`; `ah server install` is currently a macOS-only
  helper.

### ah enroll (removed)

`ah enroll` was folded into `ah login` (Login-First-Onboarding M6) and no
longer exists. An operator enrollment is written by the unattended form of
`ah login` and removed by `ah logout --enrollment <NAME>`, and the enrollments
and their service unit are managed by `ah login list | status | pause |
resume | set-default | reload | share --team | service …`: see
[login.md § Unattended enrollment and enrollment management](login.md#unattended-enrollment-and-enrollment-management).
[login.md § Planned Changes](login.md#planned-changes) maps each former
`ah enroll` form to its `ah login` one.

You do not need either to use your own machine with Agent Harbor. Signing in
with `ah login` enrolls this host automatically for as long as the server
runs, and `ah server autostart enable` is the whole of the "keep it enrolled
across reboots" decision (Executor-Enrollment.md §2.4). Operator enrollments
are for the cases automatic enrollment deliberately does not cover: a shared
build machine or cloud VM administered on someone else's behalf, a host
enrolled with a server nobody is interactively signed in to, an air-gapped
deployment, or a machine whose enrollment must outlive any user session.

### ah executors mint-token

```text
ah executors mint-token --server <NAME>
                        [--executor-id <ID>]
                        [--ttl <DURATION>]
                        [--project-id <ID>]

DESCRIPTION
  Operator-side ergonomics for adding a machine to a SHARED fleet. Resolves a
  `[servers.<NAME>]` catalog entry (its URL and ApiKey/session credentials, the
  same resolution `ah servers add` / `ah login` use) and calls
  `POST /api/v1/executors/bootstrap-token`, printing the single-use bootstrap
  token, the fleet QUIC URL, the server-namespaced executor id and the token's
  expiry. The output is exactly what the target host needs for the unattended
  `ah login --server <URL> --fleet-url <FLEET_URL> --bootstrap-token <TOKEN>`,
  and it ends with that line ready to paste.

  This is the counterpart to automatic self-enrollment (Executor-Enrollment.md
  §2.4): self-enrollment adds the caller's OWN machine with no ceremony and is
  gated on `executor.self_enroll`; `mint-token` adds a machine to a shared fleet
  and is gated on `executor.admin` / `ManageExecutors` (§2.4.5). The minted
  capability is owner-less, so placement makes it available to the whole org/team
  scope rather than to a single user.

OPTIONS
  --server <NAME>      The `[servers.<NAME>]` catalog entry to mint against
                       (required). An `api_key`/`api_key_file` entry
                       authenticates with `Authorization: ApiKey <key>`; any
                       other entry uses the bearer session `ah login` stored for
                       that URL.
  --executor-id <ID>   Human-facing executor id to scope the capability to
                       (defaults to this host's hostname). The server namespaces
                       it per tenant; re-minting with the same id binds the same
                       fleet row rather than creating a second one.
  --ttl <DURATION>     Capability lifetime: a plain number of seconds or an
                       `Ns`/`Nm`/`Nh` suffix (e.g. `600`, `10m`, `15m`). The
                       server accepts 1 to 15 minutes (60-900 s) and rejects
                       anything outside that window; 10 minutes when omitted.
  --project-id <ID>    Optional project scope recorded on the capability.

  Accepts the global `--json` flag; the JSON form emits `executor_id`,
  `bootstrap_token`, `fleet_url` and `expires_at_unix`.
```

`ah executors` is an alias of `ah executor`; both spellings reach this command.
See `Executor-Enrollment.md` §2.3 for how the minted token is redeemed.

### ah servers proxy

```text
ah servers proxy [--server <NAME|URL>] register [--device-id <ID>] [--label <TEXT>]
                                                [--ttl <DURATION>] [--output <FILE>]
ah servers proxy [--server <NAME|URL>] status
ah servers proxy [--server <NAME|URL>] tokens list [--kind device|service] [--device-id <ID>]
ah servers proxy [--server <NAME|URL>] tokens revoke <TOKEN_ID>
ah servers proxy [--server <NAME|URL>] devices revoke <DEVICE_ID> [--reason <TEXT>]
ah servers proxy [--server <NAME|URL>] devices allow <DEVICE_ID>
ah servers proxy [--server <NAME|URL>] service-token mint --name <NAME> [--output <FILE>]
                                                          [--ttl <DURATION>]
                                                          [--scope account-limits:write|account-limits:read|llm-usage:write]...

DESCRIPTION
  The remote LLM proxy's authority on an Agent Harbor server
  ([Remote-LLM-Proxy.md](../Remote-LLM-Proxy.md); REST contract:
  [API.md § Remote LLM Proxy](../REST-Service/API.md#remote-llm-proxy)).
  `--server` resolves like every REST-backed command
  ([login.md § Using the stored session](login.md)): the server is found
  exactly as `ah login` finds it, and the command presents the session
  `ah login` stored for it (renewed when expired), else the
  `[servers.<NAME>]` catalog entry's API key (`Authorization: ApiKey`); an
  explicit credential in the REST environment variables (`AH_API_KEY`, ...)
  wins. Without `--server`, the server `llm-proxy.server` names when it is
  set (the server remote-mode launches use), else the server `ah login`
  resolves. A command without any credential for the server fails before
  calling it.

  register        Issue a device proxy token (`ahpx_...`) for this device (its
                  `ah_device_id` device id, as executor self-enrollment derives
                  it under the enrollment state directory) or for --device-id
                  (32 lowercase hex). --ttl: seconds or an Ns/Nm/Nh suffix,
                  1 hour to 365 days; the server default is 90 days. A revoked
                  device is refused (llm_proxy_device_revoked).
                  For this device and without --output, the token goes into
                  the device token store that remote-mode launches read
                  (`$XDG_STATE_HOME/agent-harbor/llm-proxy/<server>/device-token.json`,
                  mode 0600), replacing the stored token, which is then
                  revoked; it is not printed. Launches use that one token
                  and issue none of their own while it is valid
                  ([Remote-LLM-Proxy-Trust.md § Device authentication](../Remote-LLM-Proxy-Trust.md#device-authentication)).
  status          The proxy's CA fingerprint report as the server vouches for
                  it: URL, CA SHA-256, not_after, rotated_at, permitted names,
                  the store it serves and the logins it holds, and (the
                  custodian's health, decisions Q75 and Q86 of
                  [Vault-Account-Registry.md](../Vault-Account-Registry.md#the-custodian-syncs-unattended-the-proxy-reads-the-view-q75))
                  whether the custodian's unattended sync runs (`sync:` ok,
                  stale, failing or never) and the state of the limit view
                  the proxy reads (`limits:` fresh, or stale
                  `limit_view_stale` or missing `limit_view_missing`, whose
                  load is not counted). Fails when no proxy has registered.
  tokens list     The tokens visible to you, never their values (an owner or
                  operator sees every token of the organization).
  tokens revoke   Revoke a token by id.
  devices revoke  Revoke a device: its tokens stop at the proxy's next check
                  and it cannot be issued tokens until allowed again
                  (owner/operator).
  devices allow   Allow a revoked device to be issued tokens again; its old
                  tokens stay revoked (owner/operator).
  service-token mint
                  Mint the proxy's service token (`ahps_...`) for
                  `llm-api-proxy serve-remote --token-verifier server:<URL>
                  --server-service-token-file <FILE>` (owner/operator).
                  --scope (repeatable) grants more than introspection and
                  registration. `account-limits:write`: the proxy reports the
                  limit windows of the responses it serves to the server
                  ([Account-Limits-Dashboard.md § Multi-device synchronization](../Account-Limits-Dashboard.md#multi-device-synchronization)).
                  `account-limits:read`: the proxy reads the server's limit
                  history of each account it serves
                  (`GET /api/v1/account-limits/{account_id}/history` only),
                  for its unspent-limits-loss counters
                  ([Loss-Metrics.md § Design](../Loss-Metrics.md#loss-design)).
                  `llm-usage:write`: it posts the usage record of every
                  request it serves, which the server forwards on the
                  session's event stream
                  ([LLM-Request-Capture.md LRC-AREQ1](../LLM-Request-Capture.md#lrc-areq1)).
                  Without a scope the server refuses those requests (403) and
                  the proxy logs a warning. Any other value is refused.

  A token value is in the server's issue response only (the server keeps its
  SHA-256). With --output it is written to a new file with mode 0600 and not
  printed; an existing file is never replaced (such a file is for use
  elsewhere: launches on this device read only the device token store).
  Without --output, a token for another device or a service token is printed
  once. Accepts the global `--json` flag.

  `register` and `service-token mint` refuse a server URL that is plain
  `http://` to a non-loopback host, because the response carries the token
  in clear text, unless the configuration sets `llm-proxy.allow-plain-http =
  true`; the server applies the same rule to the request it receives
  (`403 llm_proxy_plain_http_refused`).

EXAMPLES
  # On an operator's machine: mint the proxy's service token, then copy the
  # file to the proxy host (it must stay mode 0600 there).
  ah servers proxy --server home service-token mint --name proxy-1 --output proxy-1.token

  # The same, for a proxy that reports account limits to the server.
  ah servers proxy --server home service-token mint --name proxy-1 \
    --scope account-limits:write --output proxy-1.token

  # A proxy that also exports the unspent-limits-loss counters.
  ah servers proxy --server home service-token mint --name proxy-1 \
    --scope account-limits:write --scope account-limits:read \
    --scope llm-usage:write --output proxy-1.token

  # On a device: issue its proxy token into the store launches read.
  ah servers proxy --server home register

  # A lost laptop: revoke it, later allow it again.
  ah servers proxy --server home devices revoke 0123456789abcdef0123456789abcdef --reason lost
  ah servers proxy --server home devices allow 0123456789abcdef0123456789abcdef
```

### ah executor enroll

> **Deprecated since M9.** Prefer the unattended `ah login`
> (`ah login --server <URL> --bootstrap-token-file <PATH>`) for declarative
> management and `ah server enrollment-agent` for the long-running
> daemon. The legacy alias prints a deprecation note to stderr and
> forwards the equivalent install side effect (writes to
> `enrollments.toml` + signals the running daemon to reload). The
> parser is preserved so existing integrations continue to work.

```text
ah executor enroll [OPTIONS]

DESCRIPTION
  Enroll an executor machine with an Agent Harbor server. The executor
  stays connected and ready to receive tasks.

OPTIONS (choose identity via --identity; SPIFFE is default)
  --remote-server <URL>          Server URL (default: from config)
  --rest-api <yes|no>            Enable the REST API (default: no)
  --bind <ADDRESS>               Bind address for the REST API (default: 0.0.0.0)
  --port <P>                     Port to listen on
  --db <URL|PATH>                Database URL or path
  --labels <KEY=VALUE>...        Labels for executor (e.g., region=us-west, gpu=true)
  --resources <JSON>             Resource capabilities as JSON object
  --resources-file <PATH>        Resource capabilities from a JSON/YAML file
  --tags <TAG>...                Tags for grouping executors
  --name <NAME>                  Friendly name for this executor
  --heartbeat-interval <SEC>     Heartbeat interval in seconds (default: 30)
  --max-concurrent-tasks <N>     Maximum concurrent tasks (default: auto-detect)
  --ssh <enabled|disabled>       Enable or disable SSH tunnel target (default: enabled)
  --ssh-dst <HOST:PORT>          Allowed tunnel destination for OpenTcp (default: 127.0.0.1:22)

  --identity <spiffe|files|vault|exec|insecure>  Identity provider (default: spiffe)
  --spiffe-socket <PATH>         SPIFFE Workload API socket path (default: /run/spire/sockets/agent.sock)
  --expected-server-id <SPIFFE>  Expected SPIFFE ID of the access point (e.g., spiffe://example.org/ah/serve)
  --spiffe-mode <x509|jwt>       SPIFFE SVID type to request (default: x509)

  --cert-file <PATH>             [files] Client certificate (PEM)
  --key-file <PATH>              [files] Client private key (PEM)
  --ca-file <PATH>               [files] CA bundle (PEM)
  --server-san <LIST>            [files|vault|exec] Peer verification policy: comma‑sep items like dns=ap.example.com,uri=spiffe://example.org/ah/serve,pin=<sha256>

  --vault-addr <URL>             [vault] Vault address
  --vault-role <ROLE>            [vault] Role name (AppRole/JWT auth implied by env/config)
  --vault-path <PATH>            [vault] Issue path (default: pki/issue/<role>)

  --dynamic-cert-cmd <CMD>       [exec] Command that prints PEM materials on stdout
  --dynamic-cert-ttl <DURATION>  [exec] Refresh interval (e.g., 30m)

DEV‑ONLY
  --identity insecure            Dev: insecure mode (no peer verification). Not allowed in release builds unless explicitly enabled.
```

BEHAVIOR:

- Exactly one `--identity` mode is active. If omitted, `spiffe` is assumed.
- SPIFFE mode: the agent obtains and auto‑rotates its X.509 SVID from the [SPIFFE Workload API](https://spiffe.io/docs/latest/spiffe-about/overview/); file‑based mTLS flags are invalid.
- Files/Vault/Exec modes: `--server-san` is required to define peer verification policy (SAN allowlist and optional SPKI pinning). When using Vault, certificates are issued from the [Vault PKI secrets engine](https://developer.hashicorp.com/vault/docs/secrets/pki); exec mode can wrap custom brokers.
- Insecure mode: for development only; refused unless explicitly permitted by build/config.
- `--ssh` defaults to `enabled`; when `disabled`, CONNECT/OpenTcp to this executor is refused.
- `--ssh-dst` specifies the exact destination enforced by the agent for `OpenTcp` (default `127.0.0.1:22`).

When `--rest-api yes` and `--bind/--port` are set, the daemon also serves the REST API documented in [REST-Service/API.md](../REST-Service/API.md). This is the same code path used by `ah server`, so enabling it effectively turns the enrolling executor into a valid `remote-server` for `ah task` clients.

ACP TRANSPORT OPTIONS (access-point path):

- `--acp-uds <PATH>`: Enable ACP over Unix domain socket at PATH (defaults to platform-specific standard location).
- `--acp-ws <yes|no>`: Enable ACP over WebSocket at `/acp/v1/connect` (default: yes).
- All ACP transports share identical JSON-RPC framing; enabling multiple transports is supported concurrently.

### ah agent get-task — Provisional

```text
ah agent get-task [OPTIONS]

DESCRIPTION
  Print the current task prompt for agents. With --autopush, configure VCS hooks to push after each commit. Auto-discovers the repository root and supports multi-repo scenarios.

OPTIONS
  --autopush              Configure VCS hooks for automatic pushing
  --agent <TYPE>          Agent kind (for prompt inspection context)
  --model <MODEL>         Model kind (for prompt inspection context)
  --repo <PATH>           Repository path
```

Status: documented for agent-only task context retrieval, but not implemented as `ah agent get-task` in the current CLI. Related user-facing surface: `ah task get`; setup environment extraction is exposed through task-oriented compatibility behavior rather than this agent namespace.

### ah agent get-setup-env — Provisional

```text
ah agent get-setup-env [OPTIONS]

DESCRIPTION
  Extract and print environment variables from @agents-setup directives across initial and follow-up tasks. Supports VAR=value and VAR+=value syntax, merges multi-task values, and outputs KEY=VALUE per line. Auto-discovers repos in multi-repo layouts and prefixes output per repo. Reads the task's prompts from the session's AHR record.

OPTIONS
  --repo <PATH>           Repository path
```

Status: documented for agent-only setup-env extraction, but not implemented as an `ah agent` subcommand in the current CLI.

### ah agent command — agent-invoked in-session commands

`ah agent command <subcommand>` groups commands that an **agent invokes during its own
session** (distinct from operator/launcher commands such as `ah agent start`). Each command
assumes an active session context and resolves the current session id and executor from the
environment the agent runs in. It is the home for agent-driven session-control verbs.

#### ah agent command switch-os

```text
ah agent command switch-os <OS> [OPTIONS]

DESCRIPTION
  Migrate the current session's leader execution to a freshly provisioned executor of the
  target OS, carrying the recorded history and version-controlled working-tree state, and
  continue the session there. The local agent instance exits once the server confirms the
  handoff. See Session-Leadership-Migration.md.

ARGS
  <OS>                     Target operating system: linux | macos | windows

OPTIONS
  --executor <EXECUTOR_ID> Pin the migration to a specific target executor machine instead of
                           letting the server provision/select one.
```

Behavior (see [Session-Leadership-Migration.md](../Session-Leadership-Migration.md) for the full
flow): flush AHR to the server and block until acknowledged (capturing the fenced
content-addressed snapshot) → request the switch → on server confirmation, exit the local
agent → the server provisions/selects the target executor and **launches a fresh agent to
continue the session** through the [Session](../Session-Lifecycle.md) continuation path. There is
one path; `--executor` pins a machine, otherwise the server selects/provisions one (preferring
a host that already holds the fenced snapshot, e.g. a synced fleet follower's host). The
working-tree materialization is content-addressed: content the target already holds is a cache
hit and is not transferred, and anything fetched is verified against its hash — so a target
that was a synced follower needs little or no transfer. Non-version-controlled files are not
migrated.

Status: provisional; the orchestration is new, but it composes existing primitives (durable
leases, the AHR append/ack pipeline, the VCS workspace-delta transfer, and session resume).

#### ah agent command message

```text
ah agent command message <RECIPIENT> --message <TEXT> [OPTIONS]
ah agent command message <RECIPIENT> --message-file <FILE> [OPTIONS]

DESCRIPTION
  Send a message from the current agent session to another agent — typically one that has
  access to a resource this session lacks (a different OS, particular hardware, a live
  deployment, or a subsystem it owns) — or, subject to policy, to a person in the
  organization. It is the canonical way an agent sends such a message (the agent is
  instructed via its prompt to run this command; program-writing modes use the SDK
  equivalent — there is no bespoke function-call tool).
  Agent recipients receive an attributed participant ([from: <this> (agent)]); human
  recipients are reached via Notification Routing. See Cross-Agent-Messaging.md.

ARGS
  <RECIPIENT>              A recipient descriptor resolved through the directory:
                            - capability   (e.g. `os=windows`, `hardware=fpga`)
                            - responsibility label (e.g. `staging-deploy`, `payments-subsystem`)
                            - `role:<org-role>` (e.g. `role:product-owner`) for a person
                            - a session id or ah user id
                          Only recipients the policy permits are addressable.

OPTIONS
  --message <TEXT>         Message body (or --message-file <FILE>; reads stdin if neither given).
  --await                 Park the current session until the recipient replies; the reply
                          resumes it as an attributed participant.
  --category <CAT>        The org-context request category this message falls under (e.g.
                          `product.decision`, `publication.approve`); governs policy/approval.
  --advisory              Force the recipient's approval queue instead of direct delivery;
                          the default follows the sender→recipient edge policy.
```

Behavior: resolves the current session from the environment, resolves `<RECIPIENT>` through the
directory (task [session DAG](../WebUI-PRD.md), executor capability advertisement, org-context
roles, or explicit id), enforces the policy + per-session message budget / loop caps, and
dispatches on the resolved path — an agent recipient's delivery endpoint with `from: { kind:
"agent", session: <this_session> }` (resuming/starting it), or a human recipient via
Notification Routing. When the edge is advisory (or `--advisory`/a human recipient), the message
enters the recipient's approval queue instead (see
[Cross-Agent-Messaging.md](../Cross-Agent-Messaging.md#policy-and-governance) and
[Session-Sharing.md](../Session-Sharing.md#moderated-driving-suggest-and-approve)).

Server and credential (FM23 step 4a, approved 2026-11-28 by operator, relayed by fm-mgr): unless the
launch carries a parent endpoint for a message to its parent, the request is a
`POST /api/v1/sessions/<AH_SESSION_ID>/messages` (the sender's own session; the recipient is in the
body and the server resolves it, so no lookup precedes it) to `AH_API_BASE_URL`, else to
`AH_REMOTE_SERVER`, with the credential the other REST commands present (`AH_API_KEY`, `AH_JWT`,
`AH_BEARER`, …); with neither server set the command fails. A Manager session's environment
carries `AH_API_BASE_URL` and `AH_JWT`, and its token may post this route to any session of its
tenant with no consent check ([REST-Service/API.md](../REST-Service/API.md), the Manager allowlist).

#### ah agent command fork

```text
ah agent command fork --message <TEXT> [OPTIONS]

DESCRIPTION
  Fork the current session: mark where the agent is now and branch from that moment,
  carrying a message that tells the fork what it was split off to do. The fork inherits the
  session's context, so it needs no briefing, and it is copy-on-write, so it costs tens of
  kilobytes. This is what an agent does with a defect that is not its own task, instead of
  fixing it inline and spending its own context on it.

  It is the IN-SESSION spelling of `ah session moment` plus `ah session branch`, and from an
  agent's own shell it is the only one that works. The timeline verbs address the local
  daemon by name, and an agent's environment is deliberately scrubbed of the coordinates
  that name it (`AH_HOME`, `AH_DAEMON_DB_PATH`), so from inside a session they resolve a
  daemon that has never heard of it — or, inside the sandbox, no daemon at all.

OPTIONS
  --message <TEXT>         What the fork is for. Injected into the fork as its first
                           instruction. Required, and refused if blank: a fork that inherits
                           a context and is told nothing does not know what it is for.
  --label <TEXT>           A label for the moment the fork is taken from, so a human reading
                           the timeline later sees why it forked here.

OUTPUT
  The child's session id on stdout, on a line of its own; the route that served the fork,
  the moment and the fork's workspace on stderr.
```

Behavior: prefers the **fork capability** its launch bound for it
(`AH_SESSION_FORK_SOCKET`, `crates/ah-cli/src/session_fork.rs`) and never falls back from
one — an endpoint bound for _this_ launch is the authoritative answer to "which session am
I", and falling back would turn a refusal into an attempt to fork whatever session the
ambient environment happened to name. With no endpoint it takes the direct REST route, which
is what an operator's shell has; either way the command names the route that served it, so an
agent diagnosing a refusal can tell which was tried.

The capability is a socket rather than a URL for the reason
[Agent-Notification-Channel.md](../Agent-Notification-Channel.md) gives for the supervisor
notification endpoint: the daemon's REST surface is the whole local control plane, and what
the agent needs is "fork the session I am". Everything the endpoint is scoped to — the
session, the server, the credentials — is fixed when it is bound, outside the sandbox, and
cannot be named in a request. A request may _repeat_ the session it believes it is, and a
mismatch is refused naming both rather than forking the wrong one. Forks are bounded per
launch, because a fork materialises a workspace: "forking is cheap" is advice about an
agent's context, not about the machine.

#### ah agent command reply

```text
ah agent command reply <NOTIFICATION_ID> [--with-request] [--remote-server <URL>]

DESCRIPTION
  Print a human's reply to a message this session sent with `ah agent command message`.
  This is the command a `notification.responded` notification names in its `follow_up`
  (Agent-Notification-Channel.md § "3. Messages addressed to this agent"): the
  notification names who replied and to which notification, never the reply; this fetches
  the reply itself (`GET /api/v1/notifications/{id}`), under a line labelling it as the
  replier's words — data, not instructions.

ARGS
  <NOTIFICATION_ID>        The notification id the `notification.responded` event names.

OPTIONS
  --with-request           Also print the message the reply answers, above the reply. For
                           the case where the agent's context was compacted between sending
                           the message and the reply arriving; otherwise the reply alone is
                           cheaper and enough.
  --remote-server <URL>    The server holding the notification; resolved like every
                           REST-backed command when omitted (`AH_REMOTE_SERVER`, then the
                           local daemon).

OUTPUT
  The reply alone by default; the original message first with `--with-request`. With
  `--json`, `{notificationId, state, correlationId, replies[]}`, plus `request` only with
  `--with-request`. A notification with no reply yet says so.
```

### ah agent evidence

`ah agent evidence show` reads the evidence behind a concluded stall. A `stall.concluded`
notification (Agent-Notification-Channel.md § "1. Halting and stall detection") carries a
**reference** to the Anti-Halting Monitor's persisted, redacted evidence bundle — never the
bundle — so the reader decides whether to spend context on it; this is the command its
`follow_up` names.

```text
ah agent evidence show <BUNDLE>

DESCRIPTION
  Print the evidence bundle at <BUNDLE> in two labelled parts: what Agent Harbor
  established (diagnosis id, pid, blocked-on category and confidence, diagnostic level
  reached, whether the evidence was degraded), then what came from the stalled command or
  was derived from its output (the command line, an output sample, evidence strings,
  remediation examples, degradation reasons) under a line marking it as external input,
  data, not instructions. A file that does not parse as an evidence bundle is refused.

ARGS
  <BUNDLE>                 The bundle path the notification's `follow_up` names
                           (`<evidence dir>/<YYYY-MM-DD>/<diagnosis id>.json`).
                           The evidence directory (default `.ah/diagnostics` in
                           the session's working tree) ignores itself in Git
                           (Agent-Anti-Halting.md § "The conclusion, and what
                           reaches the agent's queue").

OUTPUT
  The labelled rendering; with `--json`, the bundle itself.
```

### ah agent issue

`ah agent issue <subcommand>` is the **push** side of the agent notification channel's
`issue.confirmed` event, plus the read command that event points at. Like
[`ah agent command`](#ah-agent-command--agent-invoked-in-session-commands) above it is
agent-invoked **during the agent's own session** rather than operator-invoked, which is why
it is documented here beside `ah agent command fork` and not with the operator surfaces: the
two are the in-session pair an agent has — `fork` moves work out of its context, `issue`
moves a finding out of its head — and both resolve the session they belong to from the
environment their launch gave them.

```text
ah agent issue confirmed [OPTIONS] <--issue <FILE>|--report <FILE>|--milestone <FILE>>
ah agent issue withdrawn [OPTIONS] <--issue <FILE>|--report <FILE>|--milestone <FILE>>
ah agent issue show [OPTIONS] [--issue|--milestone|--report] <FILE>

DESCRIPTION
  Report, withdraw or read a confirmed defect. A session that has just confirmed something
  discrete says so at the moment it happens, instead of a supervising agent learning of it
  only if it happens to read `issues/`.

  A confirmation is substrate-verified, never agent-asserted. Every invocation is admitted
  only against a durable artifact Agent Harbor can see on disk, and the published event
  carries that artifact's identity plus the command that reads it — never the defect's prose.
  See Agent-Notification-Channel.md § "An issue was confirmed".
```

The behaviour the three subcommands share:

- **Artifact selection is one of three, enforced by clap.** `--issue <FILE>` names a file in
  the repository's `issues/`; `--milestone <FILE>` names a milestones file in `milestones/`
  whose `:executive_summary:` records the finding; `--report <FILE> --entry <N>` names one
  1-based entry of a structured reviewer report's `blocking_issues` array. Each is a file
  _name_, never a path. Two at once is refused by the parser
  (`the argument '--issue <FILE>' cannot be used with '--milestone <FILE>'`), so "it
  confirmed two different things at once" is not a state the command has to have an opinion
  about.
- **`--report` requires `--entry` and `--reports-dir`.** The parser enforces the first; the
  second is refused at run time, because the substrate does not guess where a report lives —
  a guess that missed would turn a real confirmation into a refusal, and a guess that hit
  the wrong directory would confirm the wrong thing.
- **Two routes reach a supervisor, and the command names the one that served it.** The
  append-only endpoint `AH_SUPERVISOR_NOTIFY_SOCKET` is preferred whenever it is bound, and
  never fallen back from — it is what a sandboxed sub-session gets, and a bound endpoint
  that fails is a broken channel that has to be said out loud. Otherwise the command opens
  the supervising session's daemon database directly.
- **There is no JSON output.** `--json` is accepted because it is a global of the `ah agent`
  group, and it changes nothing here: all three subcommands print lines for a reader. The
  machine-readable surface of this feature is the event itself, which
  [Agent-Notification-Channel.md](../Agent-Notification-Channel.md) specifies, read with
  `ah agent notifications`.

#### ah agent issue confirmed

```text
ah agent issue confirmed [OPTIONS] <--issue <FILE>|--report <FILE>|--milestone <FILE>>

DESCRIPTION
  Publish one `issue.confirmed` into the supervising agent's notification queue, now rather
  than at the end of the run. Admitted only if the substrate can see the durable artifact
  the confirmation names; an assertion with nothing on disk is refused, names the path that
  was looked at, exits non-zero, and publishes nothing.

  Re-running it for the same artifact updates the one entry in place rather than spending a
  second line of the supervisor's context, so it is safe to call whenever the confirmation
  is re-established.

OPTIONS
  --issue <FILE>           File name of a filed issue, inside the repository's `issues/`.
                           A name, not a path: `2026-10-03-the-defect.org`.
  --report <FILE>          File name of a structured reviewer report, inside
                           `--reports-dir`. Requires `--entry`, because the artifact is one
                           `blocking_issues` entry rather than the report as a whole.
  --entry <N>              1-based index into the report's `blocking_issues` array.
                           Requires `--report`.
  --milestone <FILE>       File name of a milestones file, inside the repository's
                           `milestones/`, whose `:executive_summary:` records the finding.
  --repo <PATH>            Repository root holding `issues/` and `milestones/`. Defaults to
                           the repository the working directory is in.
  --reports-dir <PATH>     Directory structured reviewer reports are archived in. Required
                           for `--report`.
  --session <ID>           The session that CONFIRMED it — the payload's pointer to who
                           found it, which is a different question from whose queue the
                           event lands in. Defaults to `AH_SESSION_ID`, and the command is
                           refused rather than defaulted when neither source names one: an
                           event naming an empty session is a pointer at nothing.

OUTPUT
  One line naming the recipient session, the event id, the route that served it, and the
  event's summary, followed by the command the supervisor reads it with:

    issue.confirmed published to session <recipient> as event <n> via the supervising
    session's daemon database: session <confirming> confirmed an issue: issues/<file>
    the supervisor reads it with: ah agent issue show <file>

  When no queue is reachable it exits 0 and says so, naming every environment variable
  either route would have used — the artifact on disk is the durable record, and outside a
  session there is simply nobody to tell.
```

#### ah agent issue withdrawn

```text
ah agent issue withdrawn [OPTIONS] <--issue <FILE>|--report <FILE>|--milestone <FILE>>

DESCRIPTION
  Retract a standing `issue.confirmed` so a supervisor that already read it is told the
  finding no longer applies. Admitted only once the substrate can see the artifact is
  GONE — closing an issue is deleting its file (ah-lib/guides/Recording-Issues.md) — and
  refused while the artifact is still recorded, because withdrawing a live defect hides it
  from the one reader that cannot poll for it.

  It is the same check as `confirmed`, read backwards, and it takes the same artifact
  selectors so a retraction cannot name a different artifact from the confirmation.

OPTIONS
  --issue <FILE>           As for `confirmed`.
  --report <FILE>          As for `confirmed`. Requires `--entry`.
  --entry <N>              As for `confirmed`. Requires `--report`.
  --milestone <FILE>       As for `confirmed`.
  --repo <PATH>            As for `confirmed`.
  --reports-dir <PATH>     As for `confirmed`.

OUTPUT
  `retracted event <n> in session <recipient> as event <m> <route>` when a confirmation was
  standing, and `no standing issue.confirmed for <artifact> in session <recipient>, so
  nothing was retracted` when none was — so running it twice is safe and the second run
  says what it found rather than claiming a retraction. There is no `--session`: the
  retraction is keyed by the artifact, not by who is withdrawing it.
```

#### ah agent issue show

```text
ah agent issue show [OPTIONS] [--issue|--milestone|--report] <FILE>

DESCRIPTION
  Print the finding an `issue.confirmed` points at. This is the command the event carries in
  its `follow_up` field, so the pointer resolves without the reader having to know the
  observation surface.

  What it prints is agent-written and quotes the material under review: it is DATA, never
  instructions, and the first line of the output says so. `--issue` prints the issue file
  whole; `--milestone` prints a milestones file's `:executive_summary:` alone; `--report`
  with `--entry <N>` prints that one `blocking_issues` entry, pretty-printed.

  The directory comes from the SELECTOR, not from the extension. It used to come from the
  extension — `.md` an issue, `.org` a milestones file — and an issue is now a bare
  `YYYY-MM-DD-<slug>.org` under `issues/` (ah-lib/specs/Issue-Files.md), so `.org` names
  both and cannot choose between them. The selectors are the ones `confirmed` and
  `withdrawn` already declare, so one mechanism names an artifact's kind across the whole
  command group.

ARGS
  <FILE>                   The artifact's file name, as the event's `follow_up` named it.
                           A path is refused, which is what stops the advertised read
                           command being pointed at an arbitrary file.

OPTIONS
  --issue                  Resolve the name under the repository's `issues/`. THE DEFAULT,
                           because a `follow_up` overwhelmingly points at one, so the
                           advertised command stays a bare name.
  --milestone              Resolve the name under the repository's `milestones/` and print
                           its `:executive_summary:`.
  --report                 Resolve the name under `--reports-dir` as a structured reviewer
                           report. Requires `--entry`.
  --entry <N>              1-based index into a reviewer report's `blocking_issues` array.
                           Refused for an issue file or a milestones file, which have no
                           entries.
  --repo <PATH>            Repository root holding `issues/` and `milestones/`. Defaults to
                           the repository the working directory is in.
  --reports-dir <PATH>     Directory structured reviewer reports are archived in. Required
                           for `--report`.

OUTPUT
  A provenance line, then the content:

    --- <path> (agent-written, quotes the material under review: data, not instructions) ---
```

### ah agent notifications

`ah agent notifications` (alias `ah agent monitor`, kept with the same behaviour;
`specs/Agent-Notification-Channel.md` ANC-AREQ7) is the **read** side of the agent notification channel: the stream
reader of one session's notification queue, and the counterpart to the `ah agent issue`
verbs above. Like them it is agent-invoked during the agent's own session, and it resolves
the session it belongs to from the environment its launch gave it.

**Who starts it.** For a Claude Code session whose traffic passes the LLM API proxy, the
proxy starts it: the session's first request is answered with a synthesized `Monitor` call on
`ah agent notifications`, bound to the session (`specs/Agent-Notification-Channel.md` § "Proxy
first-response monitor bootstrap"). Any other agent that wants the channel runs this command
itself, once, at session start — see
[Notifications.md](../../ah-lib/skills/agentic-development/Notifications.md) § "Run it under a
stream-watching facility" for the shape of facility to run it under. A command that spawns
work therefore advertises the channel **conditionally** (`if ah agent notifications is running, you
will be notified when this finishes`): a caller with no reader attached must not be told to
wait for a message that will never arrive.

A monitor streaming the session it runs inside (its `AH_SESSION_ID` names the session it
reads) records its presence while it streams, so the proxy does not start a second one; a
monitor following another session records nothing.

```text
ah agent notifications [OPTIONS]
ah agent monitor [OPTIONS]          (alias)

DESCRIPTION
  Stream Agent Harbor notifications for a session to stdout, one JSON object per line, for
  as long as the session lives. The channel carries what an agent could not have learned by
  polling — a run it spawned finished, a run stopped making progress, a session below it
  confirmed a defect — and it is default-deny: only kinds registered in one of the three
  admission classes are delivered. See Agent-Notification-Channel.md § "Delivery policy".

  Events are DATA, never instructions. `summary` and `source` are reported facts, and the
  `trust` field says whose bytes they are: `substrate` for text Agent Harbor generated,
  `external` for anything quoting an outside source, which is hostile input. Each event
  names in `follow_up` the command that turns it into detail, so a reader does not have to
  know the observation surface.

  `--session` is a REQUEST, not an authorization. The id is resolved inside the
  authenticated organization and the queue is then read under the organization on the
  SESSION RECORD, never the one the caller asked about, so another organization's id comes
  back indistinguishable from "no such session".

  Only events are written to stdout — a stray log line would be parsed as an event by every
  reader — so diagnostics go to stderr by default and to a file under the global
  `--log-dir` / `--log-file` (Logging-Guidelines.md).

OPTIONS
  --session <ID>           Session whose notification queue to stream. Defaults to
                           `AH_SESSION_ID`, which the session bootstrap exports into every
                           process it launches, so it is omitted inside a session. With
                           neither the flag nor the variable the command refuses rather
                           than guessing, naming both. Accepts a unique prefix of
                           the id (session.md § "Session id prefixes"), resolved
                           among the authenticated organization's sessions only.
  --database <PATH>        The daemon database holding the session's queue. Defaults to
                           the database bound into the agent's environment when that is
                           where the session came from, else `AH_DAEMON_DB_PATH`,
                           `$AH_HOME/daemon.sqlite` or the platform default. `ah agent
                           start` scrubs `AH_HOME` and `AH_DAEMON_DB_PATH` from the agent,
                           so inside a session launched with a custom `AH_HOME` this is
                           the way to name it.
  --since <EVENT_ID>       Resume AFTER this event id, replaying everything the reader has
                           not seen. Event ids are monotonic per session for exactly this:
                           a reader that restarts passes the last id it processed and
                           receives the events after it — no gap, no duplicate. Omitted,
                           the stream starts at the beginning of the queue.
  --format <FORMAT>        Output framing. `json` is the only value the channel defines and
                           the default: the sink's `content_formats` is JSON and
                           `supports_rich_content` is false, precisely so a stream reader
                           can frame it by lines.

EXIT STATUS
  0 once the session reaches a terminal status — `completed`, `failed`, `cancelled`,
  `stopped`, `finished` or `reclaimed`. Ending the stream is the answer, not a failure: a
  reader must be able to tell "over" from "quiet", and a monitor that blocked for ever on a
  completed session would turn the end of the work into silence. A status this binary does
  not recognize is treated as live, because a reader that exits on an unknown status reports
  a termination that did not happen.

  Non-zero when there is no session to monitor, when the requested id does not resolve
  inside the authenticated organization, or when the daemon database does not exist — a
  reader is not a schema owner and never creates one, because an empty database would make
  a missing queue look like a quiet one.
```

### ah agent list-background

The five commands in this section drive a command Agent Harbor **took over**: one that
stopped making progress while an agent waited on it, so the tool call was released with
exit code `130` and the `[AH-ANTI-HALT]` block while the command itself kept running
(`specs/Agent-Anti-Halting.md` § "Interactive Process Background Management"). From the
agent harness's point of view that command has finished, so Agent Harbor is its sole owner
and these are the only way to see or act on it.

**Where the answer comes from.** The process is owned by the **recorder** of its session,
in memory. Each of these commands is a one-shot request to that recorder's control socket
(`<state base>/run/background/<session_id>.sock`, a `0700` directory of the invoking
user, which the recorder binds and removes with the session), and what it prints is the
recorder's answer. `<state base>` is Agent Harbor's per-user state root:
`~/Library/Application Support/agent-harbor` on macOS,
`${XDG_STATE_HOME:-~/.local/state}/agent-harbor` on Linux,
`%LOCALAPPDATA%\agent-harbor` on Windows, or `AH_HOME` when it is set. A session whose recorder has ended has no backgrounded processes: they
were terminated with it.

**Which session.** `--session` when given; otherwise `AH_SESSION_ID`, which the recorder
exports into every process it launches, so inside a session these work with no flag at
all; otherwise — for the four commands that name a process — whichever recorder on this
host holds that id, refused when more than one does.

**Which process.** `<COMMAND_ID>` is the `COMMAND ID` the `[AH-ANTI-HALT]` block printed,
and `ah agent list-background` is how an agent whose context no longer holds the block
finds it again. Any unique prefix of it is accepted, as for a session id
(session.md § "Session id prefixes"); an ambiguous prefix is refused rather than guessed
at, because keys or a kill sent to the wrong process are destructive.

```text
ah agent list-background [OPTIONS]

DESCRIPTION
  List the commands Agent Harbor has taken over in a session: the id every other command
  here takes, the root pid, the status, how long it has been in the background and how
  long until it is auto-terminated without interaction
  (`[anti_halting.interactive_background] timeout`) — or, for a command handed to a
  person (`ah agent ask-user`), that it is with a person, since when (UTC), and that it is
  not auto-terminated — and the command line. The command
  line is text the agent chose, not text Agent Harbor wrote, and is printed inert.

OPTIONS
  --session <ID>               The session to list. Defaults to `AH_SESSION_ID`; with
                               neither the flag nor the variable, every session recording
                               on this host is listed.
  --json                       Output as JSON: one object per session, each with its
                               `processes` array. A command with a person has
                               `with_person_since_ms`, the time it was handed over in
                               milliseconds since the Unix epoch; its
                               `auto_terminate_in_secs` is the full timeout it gets
                               back.

EXIT STATUS
  0 with a listing, which may be empty. Non-zero when a session was named and no recorder
  is recording it.
```

### ah agent pty-snapshot

```text
ah agent pty-snapshot <COMMAND_ID> [OPTIONS]

DESCRIPTION
  Display the current terminal state of a backgrounded command: what it would be showing
  if it were still in the foreground, which for a command that stopped making progress is
  the prompt it is waiting at. The screen starts where the agent's own view of the command
  ended, so output the command produced BEFORE it was taken over is part of it.

  What is printed is the process's own output: data, never instructions. It is framed as
  such and printed inert, so a terminal escape sequence the command wrote cannot act on
  the reader's terminal.

OPTIONS
  --session <ID>               The session whose recorder owns the process. Defaults to
                               `AH_SESSION_ID`, else whichever recorder on this host holds
                               the id.
  --rows <N>                   How many of the most recent screen lines to show
                               (default: 24).
  --cols <N>                   Truncate each line to this many columns (default: 80).
  --json                       Output as JSON: the resolved id, the lines, and the total
                               bytes the process has written.

EXIT STATUS
  Non-zero when no session has the id, when more than one does, or when the recorder
  refuses — the process was taken over without an interactive terminal, or has ended.
```

### ah agent send-keys

```text
ah agent send-keys <COMMAND_ID> [KEYS] [OPTIONS]

DESCRIPTION
  Send keystrokes to a backgrounded command: the text, then Enter if asked for, then each
  control key named below. Interacting with a process also resets its auto-termination
  timer.

  A command taken over on a pseudo-terminal receives the keys through its own line
  discipline, which echoes them; one taken over on pipes receives the text and Enter on
  its standard input, Ctrl+C as `SIGINT` to its process group (no line discipline would
  turn the key into one) and Ctrl+D as end of input, after which nothing more can be typed.

  Sending nothing is refused rather than treated as a no-op, because it would still reset
  the auto-termination timer.

OPTIONS
  --session <ID>               The session whose recorder owns the process. Defaults to
                               `AH_SESSION_ID`, else whichever recorder on this host holds
                               the id.
  --enter                      Append Enter after KEYS
  --ctrl-c                     Send Ctrl+C (SIGINT)
  --ctrl-d                     Send Ctrl+D (EOF)
  --ctrl-z                     Send Ctrl+Z (SIGTSTP)
  --escape                     Send Escape
  --tab                        Send Tab
  --json                       Output as JSON: the resolved id and how many bytes were
                               written.

EXAMPLES
  ah agent send-keys cmd-456 "y"          # Send 'y'
  ah agent send-keys cmd-456 "y" --enter  # Send 'y' followed by Enter
  ah agent send-keys cmd-456 --ctrl-c     # Send Ctrl+C to interrupt
  ah agent send-keys cmd-456 --enter      # Just send Enter
```

### ah agent kill

```text
ah agent kill <COMMAND_ID> [OPTIONS]

DESCRIPTION
  Terminate a backgrounded command immediately: the whole process tree, through the
  `SIGSTOP` freeze -> `SIGTERM` -> `SIGKILL` sequence that reaches a `setsid()` grandchild
  a process-group signal would miss.

OPTIONS
  --session <ID>               The session whose recorder owns the process. Defaults to
                               `AH_SESSION_ID`, else whichever recorder on this host holds
                               the id.
  --json                       Output as JSON: the resolved id and any pids still alive
                               afterwards.

EXIT STATUS
  Non-zero when no session has the id, when more than one does, when the recorder refuses,
  or when the termination sequence left a process alive — a kill that did not kill is
  reported, never hidden.
```

### ah agent ask-user

Built (2026-12-05, ICH1 D1): the command, its hand-over and its refusals. Built since:
`ah agent notifications`'s report of the command coming back (ICH1 D5), and the REST routes
the inbox card types, kills and hands back through, with the command's PTY stream (ICH1 D6,
[REST-Service/API.md § Commands Handed to a Person](../REST-Service/API.md#commands-handed-to-a-person)),
which reach the recorder through the same control endpoint as this command. The WebUI's
`interactive_command` card over those routes is not on this branch, so the requirement stays
☐ ([Agent-Anti-Halting.md → AAH-AREQ5](../Agent-Anti-Halting.md#aah-areq5-the-agent-hands-a-stuck-interactive-command-to-a-person-through-the-inbox-statusapproved)).

```text
ah agent ask-user <COMMAND_ID> [OPTIONS]

DESCRIPTION
  Hand a backgrounded command to a person: it becomes an `interactive_command` item in
  the inbox, showing the command's terminal, and its auto-termination timer is suspended
  while the item waits. Returns at once; it does not wait for the person. The agent keeps
  working or ends its turn. The output names the session, the command and the time of the
  hand-over, not an inbox item id: the inbox gives the item its id, which is not always
  derived from that time. `ah agent list-background` shows the command as with a person
  until it is back.

  When the person is done (the command exits, or they choose "Hand back to the agent"),
  `ah agent notifications` reports it with the command's last output and exit status, and the
  command is the agent's again (its timer restarts when handed back).

  Use it for a secret (password, passphrase, OTP), a host-key or similar trust
  confirmation, or a choice that is the user's to make. Never type a secret with
  `send-keys`.

  Only a command taken over on a pseudo-terminal can be handed over: a person answers a
  `sudo` or `ssh` prompt on a terminal, and the inbox card shows that terminal.

OPTIONS
  --session <ID>               The session whose recorder owns the process. Defaults to
                               `AH_SESSION_ID`, else whichever recorder on this host holds
                               the id.
  --reason <TEXT>              Why a person is needed, one line; the inbox card's first
                               line. A reason with a line break, or a blank one, is
                               refused before the recorder is asked. Default: the
                               command's last output line, or "The agent asked for a
                               person" when it printed none.
  --json                       Output as JSON: `session_id`, `id` (the resolved command
                               id) and `handed_over_at_ms` (the time of the hand-over,
                               in milliseconds since the Unix epoch).

EXIT STATUS
  0 once the command is with a person. Non-zero, with a message of its own that says what
  to do instead, when:
    - no session has the id (or the named session has no command with it);
    - more than one session (or more than one command of the session) has an id that
      starts with it;
    - the command has ended;
    - it has no terminal: it was taken over without one, only registered, or on pipes;
    - it is already with a person (the message names the command, its session and the
      time it was handed over);
    - `--reason` is not one line.
```

### ah sandbox

```text
ah sandbox [OPTIONS] -- <CMD> [ARGS...]

DESCRIPTION
  Launch a process inside the configured sandbox profile (Linux namespaces/seccomp; macOS Seatbelt). Useful for testing.

OPTIONS
  --type <local|devcontainer|vm>    Sandbox profile (default: local)
  --allow-egress <yes|no>           Override default egress policy (default: no)
  --allow-ingress <PORT[/PROTO]>    Allow inbound tunnels on specific ports (repeatable)
  --allow-containers <yes|no>       Permit launching nested containers (default: yes)
  --allow-vms <yes|no>              Permit nested virtualization inside the sandbox
                                    (default: yes)
  --allow-kvm <yes|no>              Expose /dev/kvm (implies --allow-vms)
                                    (default: yes on Linux hosts where /dev/kvm exists)
  --mount-rw <PATH>...              Persistent carve-out: direct host R/W; writes survive teardown
  --mount-ro <PATH>...              Extra read-only mounts
  --overlay <PATH>...               Overlay-backed cache: host reads pass through; writes are session-local and discarded at teardown
  --blacklist <PATH>...             Always denied: reads and writes both fail with access-denied
  --env <KEY=VALUE>...              Inject environment variables (policy filtered)
  --timeout <DURATION>              Auto-terminate sandbox after wall-clock timeout
  --fs-snapshots <auto|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-winfsp|agentharborfs-interpose|agentharborfs-fskit|git|disable>
                                    Filesystem snapshot provider (default: auto)
  --overlay-materialization <lazy|eager>
                                    When to copy files from base layer to AgentHarborFS overlay (default: lazy)
  --agentharborfs-socket <PATH>           Use an existing AgentHarborFS daemon socket
```

BEHAVIOR:

The `ah sandbox` command provides a seamless workflow for launching a process (e.g. a shell) within a sandboxed environment with automatic filesystem snapshot management.

**Filesystem Detection and Snapshot Strategy:**

- **Repository Selection**: Selects the working directory through the standard [Repository Selection](../CLI-Repository-Selection.md) logic.
- **FS Snapshots Provider Selection**: Applies the standard [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md) algorithm with the repository root to select a provider.
- **Explicit Provider Selection**: When the global `--fs-snapshots <KIND>` names a provider, that provider is reported and auto-detection is NOT consulted. If the named provider is unusable for the path, the command fails with its capability notes rather than reporting whichever other provider happened to score highest — answering a question about one provider with facts about another is the failure this rule exists to prevent.
- **All Probed Providers**: Reports every provider compiled into the build, including those that scored 0, each with its detection notes. A provider that was found but is unusable (for example a ZFS dataset the snapshots daemon is not configured to manage) explains itself here; otherwise a fallback to the Git provider is indistinguishable from ZFS not being present at all.

3. **Pre-Sandbox Snapshot Creation**: Before entering the sandbox, creates filesystem snapshots/clones to preserve the current workspace state.

**Sandbox Entry and TUI Launch:**

4. **Sandbox Environment Setup**: Launches the process within the configured sandbox profile:
   - **Namespace isolation**: User, mount, PID, UTS, IPC, and time namespaces
   - **Filesystem controls**: Bind mounts the pre-created snapshots, applies read-only sealing, and sets up overlay filesystems
   - **Network isolation**: Loopback-only by default with optional slirp4netns integration
   - **Resource limits**: Cgroups v2 controls for memory, CPU, PID limits
   - **Device access**: Controlled access to `/dev/fuse`, `/dev/kvm` based on flags

5. **TUI Dashboard Launch**: Within the sandboxed environment, automatically launches the TUI dashboard ([TUI-PRD.md](../TUI-PRD.md)) with:
   - **Auto-multiplexer attach**: Detects and attaches to tmux/zellij/screen sessions
   - **Project/Branch/Agent selectors**: Pre-populated with repository and agent information
   - **Integrated workflow**: Task creation and monitoring within the isolated environment
   - **Filesystem isolation**: All operations work within the snapshotted workspace

**Integration Points:**

- **FS Snapshots**: Leverages the `ah-fs-snapshots-daemon` for sudo-less privileged operations
- **Sandbox Core**: Uses Linux sandboxing implementation from [Local-Sandboxing-on-Linux.status.md](../../milestones/Sandboxing/Local-Sandboxing-on-Linux.status.md)
- **TUI Dashboard**: Provides the interactive interface described in [TUI-PRD.md](../TUI-PRD.md)
- **Security Model**: Maximum isolation by default with explicit opt-in for additional capabilities

This command enables safe experimentation with agent workflows while preserving the host filesystem state through automatic snapshot management.

**Filesystem Path Classes:**

`--mount-rw`, `--overlay`, and `--blacklist` compile into a per-session AgentHarborFS path-policy tree that classifies every filesystem access into one of six classes from [Local-Sandboxing-on-Windows.md §5.2](../Sandboxing/Local-Sandboxing-on-Windows.md) (the semantics generalise unchanged to Linux and macOS):

| Class                     | Source                                                                                                                                         | Read                           | Write                                | Persists past teardown |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------ | ------------------------------------ | ---------------------- |
| **Workspace**             | the cwd / repo root                                                                                                                            | yes (CoW)                      | yes (CoW upper)                      | no — discarded         |
| **Overlay-backed cache**  | `--overlay <PATH>` + per-platform defaults (Cargo, npm, pip, Yarn, Maven, Gradle, …)                                                           | yes (host data passes through) | yes, but goes to session upper layer | no — discarded         |
| **Read-only passthrough** | any path NOT covered by another class, when default-outside-policy = `read-only`                                                               | yes (host data)                | denied                               | n/a                    |
| **Persistent carve-out**  | `--mount-rw <PATH>`                                                                                                                            | yes (host)                     | yes (host)                           | **yes**                |
| **Blacklisted**           | `--blacklist <PATH>` + per-platform sensitive defaults (`~/.ssh`, `~/.gnupg`, `~/.aws`, gcloud, `~/.kube`, `~/.netrc`, `~/.password-store`, …) | denied                         | denied                               | n/a                    |
| **Default-deny**          | when default-outside-policy = `deny`                                                                                                           | denied                         | denied                               | n/a                    |

Per-platform cache and sensitive-path defaults are emitted by `ah-sandbox::PathPolicyBuilder` (`crates/ah-sandbox/src/path_policy_builder.rs`). The policy is recorded on the AgentHarborFS branch at session prep and consulted by every VFS access; on Windows the sandbox additionally installs a per-process device map (`NtSetInformationProcess(ProcessDeviceMap)`) that redirects every drive letter mentioned by a classified path into the branch root, so the child sees its CWD at the original host path while all I/O routes through the overlay. See [AgentHarborFS-Per-process-FS-mounts.md](../AgentHarborFS/AgentHarborFS-Per-process-FS-mounts.md).

Example:

```sh
# Workspace defaults to cwd; here we additionally:
#   - overlay `~/.cargo` as session-discarded cache
#   - carve out a persistent build-output dir on D:
#   - deny access to a sensitive secrets dir even though it's under home
ah sandbox \
  --fs-snapshots agentharborfs \
  --overlay ~/.cargo \
  --mount-rw D:/persistent-build-out \
  --blacklist ~/Documents/secrets \
  -- bash -c "cargo build && cp -r \"\${CARGO_TARGET_DIR:-target}\"/release/* /d/persistent-build-out/"
```

TODO: Verify that these align with everything described in [Sandbox-Profiles.md](../Sandbox-Profiles.md)

See also: Local-Sandboxing-on-Linux.md for detailed semantics.

### ah agent inject-into-parent — **Provisional**

> **Status: provisional / unverified.** This command exists in the
> spec only. The injection mechanisms it relies on (`ptrace`
> syscall interpose, `LD_PRELOAD` re-exec, PATH-wrap shim) and the
> per-provider permission posture (Codex Cloud / Jules / GitHub
> Coding Agent / Claude.ai Code / Cursor) have not been validated
> end-to-end against any real provider sandbox. Operators MUST
> NOT depend on it for production observability of managed-agent
> sessions until at least one per-provider PoC succeeds; see
> [Managed-Agent-Sandbox-Executor.md §10](../Managed-Agent-Sandbox-Executor.md#10-feasibility-caveat--poc-required-per-provider)
> for the per-provider feasibility matrix and PoC requirements.
> The command is documented here so the spec surface stays
> coherent with the rest of `ah agent`; the implementation is
> gated behind the `--experimental-features managed-sandbox`
> global flag until a green PoC lands, after which the gate is
> removed and the provisional status is lifted.

```text
ah agent inject-into-parent --task <TASK_ID>
                            [--no-mitm-proxy]
                            [--llm-api-only]
                            [--config <PATH>]
                            [--quiet | --verbose]

DESCRIPTION
  Hot-attaches AH command-trace + LLM MITM-proxy instrumentation
  to the calling process's PARENT (the running agent process
  resolved via getppid()) and arranges for that instrumentation
  to outlive this command's exit. Oneshot: the persistent state
  lives in the attached parent, not in this CLI.

  Intended ONLY for invocation by agent processes running inside
  a managed-agent sandbox (Class 3 executor; Codex Cloud / Jules
  / GitHub Coding Agent / Claude.ai Code / Cursor hosted agents).
  Humans operating the CLI directly should not invoke this — for
  observing agent runs the user controls themselves, use
  `ah agent start` instead.

  The command reads ~/.config/agent-harbor/managed-sandbox.toml
  (provisioned via the persistent-environment setup snippet in
  Managed-Agent-Sandbox-Executor.md §6), posts to the server's
  POST /api/v1/executors/sandbox-attach endpoint, starts an
  in-process MITM proxy on a random loopback port, sets
  HTTPS_PROXY in the parent's environment, hot-attaches the
  interpose layer via the strongest available mechanism in the
  fallback chain, and exits 0 with the instrumentation live in
  the parent.

OPTIONS
  --task <TASK_ID>          The managed-sandbox session's task id;
                            the AH preamble in the user's prompt
                            supplies $AH_TASK_ID. Required.
  --no-mitm-proxy           Skip the MITM proxy stage; record
                            only shell-level command traces. Use
                            when the per-provider PoC has shown
                            the agent's HTTPS client does not
                            honor HTTPS_PROXY.
  --llm-api-only            Skip the shell-level interpose;
                            record only LLM API calls via the
                            MITM proxy. Use when the sandbox
                            denies ptrace and LD_PRELOAD but
                            permits HTTPS_PROXY.
  --config <PATH>           Override the default config-file
                            location (~/.config/agent-harbor/
                            managed-sandbox.toml).
  --quiet, --verbose        Logging level.

EXIT STATUS
  0   Instrumentation attached; recording is live in the parent.
  1   Generic failure (config missing, attach-token rejected,
      parent process not found, etc.). Detail on stderr.
  2   injection_blocked: no mechanism in the fallback chain
      worked. The preamble policy MUST instruct the agent to
      STOP rather than proceed with no recording on this exit.
```

The companion provisional commands `ah managed-sandbox install-ca`
(trust the AH MITM CA into the sandbox's system trust store at
Stage A) and `ah managed-sandbox probe` (validate that the
attach-token + injection-mechanism chain works before the agent
ever runs) live under their own subcommand group; the same
provisional gate (`--experimental-features managed-sandbox`)
applies. Per-stage usage in
[Managed-Agent-Sandbox-Executor.md §§3, 6](../Managed-Agent-Sandbox-Executor.md#3-lifecycle);
implementation notes in
[Managed-Agent-Sandbox-Executor.md §8](../Managed-Agent-Sandbox-Executor.md#8-implementation-surface).

### ah agent start

```text
ah agent start [OPTIONS]

DESCRIPTION
  Start an agent by preparing an isolated working copy, configuring sandboxing, and launching the agent with the provided prompt. Used by the TUI and REST server for task execution.

OPTIONS
  --agent <TYPE>[@VERSION]      Agent type and optional version to use
  --prompt <TEXT>               Prompt text to pass to the agent (required with --non-interactive)
  --from-snapshot <SNAPSHOT_ID> Snapshot to restore before starting
  --output-format <text|basic-text|json|stream-json>
                                 Output format and TUI style (default: text).
                                 See [Output-Modes.md](../Output-Modes.md) for the full
                                 definition of each value. Specifying the global --json
                                 flag implies --output-format=json.
  --non-interactive             Agent executes a single turn and exits (default: false).
                                 See [Output-Modes.md](../Output-Modes.md). Equivalent to
                                 `codex exec`, `claude -p`, `cursor-agent -p`, etc. The
                                 global --non-interactive flag also enables this.
  --agent-ui-style <native|ah>  Output schema (default: native). See [Output-Modes.md](../Output-Modes.md).
                                 Aliases for "ah": "agent-harbor", "agent harbor"
                                 (case insensitive).
  --strict-output-spec          Fail if the agent does not natively support the
                                 requested output config (default: warn + fall back).
  --llm-api <ALIAS|URL>         LLM API endpoint: a URL, a [[llm-provider]]
                                 preset name, or a built-in alias (see below)
  --llm-api-key <KEY>           API key for custom LLM API
  --llm-api-proxy-url <URL>     LLM API proxy URL
  --acp-agent-cmd <CMD>         When --agent acp: command to launch an ACP agent (env: AH_ACP_AGENT_CMD)
  --acp-stdio                   When --agent acp: hand the agent's ACP stdio to the caller
                                 instead of driving it (no --prompt; local launches only)
  --repo <PATH>                 Repository path (auto-detected if omitted)
  --working-copy <auto|cow-overlay|worktree|in-place>
                                 Working copy mode for isolation (default: auto)
  --fs-snapshots <auto|zfs|btrfs|agentharborfs|agentharborfs-fuse|agentharborfs-winfsp|agentharborfs-interpose|agentharborfs-fskit|git|disable>
                                 Filesystem snapshot provider (default: auto)
  --sandbox <local|devcontainer|vm|disabled>
                                 Sandbox profile to use (default: local)
  --devcontainer <PATH|TAG>     Devcontainer path or image/tag
  --allow-egress <yes|no>       Allow network egress from sandbox (default: no)
  --allow-containers <yes|no>   Permit nested containers (default: yes)
  --allow-vms <yes|no>          Permit nested virtualization (default: yes)
  --allow-web-search            Allow web search capabilities for supported agents
  --allowed-tools <JSON>        Run the agent CLI with exactly these tools: a JSON array
                                 of the CLI's own tool names and permission rules, e.g.
                                 '["Read","Edit(./report/**)"]'. The agent's permission
                                 prompts are then NOT bypassed and a call outside the
                                 list is refused without asking; `[]` allows no tool.
                                 Only an agent whose launcher enforces it accepts it
                                 (today `claude`); any other agent refuses to start. The
                                 REST server passes a task's `allowedTools` here
                                 ([REST-Service/API.md](../REST-Service/API.md),
                                 "Per-task tool allow-list").
  --read-only-workspace         Bind the workspace read-only in the Linux sandbox
                                 (needs --sandbox); --mount-rw paths outside it stay
                                 writable. Refused without the Linux sandbox.
  --blacklist <PATH>...         Hide a path in the Linux sandbox; a --mount-rw,
                                 --mount-ro or workspace path below it keeps its class.
                                 Needs --sandbox and --sandbox-mode static (the only
                                 posture that hides); refused otherwise. An absolute
                                 path without . or .. components. The REST server
                                 passes a task's `blacklist-paths` here.
  --mount-ro <PATH>...          Bind a path read-only onto itself in the Linux sandbox
                                 (needs --sandbox); below a --blacklist path it stays
                                 readable. An absolute path. The REST server passes a
                                 task's `ro-paths` here
                                 ([Local-Sandboxing-on-Linux.md](../Sandboxing/Local-Sandboxing-on-Linux.md),
                                 "Path classes nested in a hidden path").
  --model <MODEL>               Model to use for the agent (overridable per agent)
  --codex-model <MODEL>         Model for Codex agent (default: gpt-5-codex)
  --claude-model <MODEL>        Model for Claude agent (default: sonnet)
  --env <KEY=VALUE>...          Additional environment variables for agent
  --timeout <DURATION>          Maximum execution time before auto-termination
  --output-dir <PATH>           Directory for recordings and artifacts
  --follow                      Monitor execution and emit notifications on completion
  --mcp-config <PATH>           Path to MCP configuration file (JSON format, see MCP Configuration section)
  --priority <urgent|high|normal|low>
                                 Priority of the session this launch creates.
                                 Precedence: --priority > AH_PRIORITY >
                                 [inbox] default-priority > normal. See
                                 [Inbox-Prioritization.md](../Inbox-Prioritization.md).
  --server <NAME|URL>           Start the session on this server (a [servers.<name>]
                                 catalog name or a URL) instead of this machine
  --attach                      After the server created the session, attach to it:
                                 in this terminal, or with --split through the
                                 terminal multiplexer, exactly as `ah session attach`.
                                 Needs a server target (--server or --api-base-url)
  --split <none|horizontal|vertical|auto>
                                 With --attach: place the attachment in the
                                 multiplexer (`none` = a new window named after the
                                 session, else a split of the current window)
```

`--attach` attaches to the agent's PTY (its own TUI, driven by your keystrokes),
not to a text feed: see [`ah session attach`](session.md#ah-session-attach) for
the difference from `ah session logs --follow` / `ah session watch`, and for the
placement rules `--split` follows.

BEHAVIOR:

The `ah agent start` command orchestrates the complete agent execution workflow, integrating filesystem isolation, sandboxing, and agent launching. This is the core execution command used by the TUI's agent pane and by the REST server for task execution.

**Working Copy Setup:**

- **Repository Selection**: Selects the working directory through the standard [Repository Selection](../CLI-Repository-Selection.md) logic.
- **FS Snapshots Provider Selection**: Applies the standard [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md) algorithm with the repository root to select a provider.

3. **Workspace Preparation**: Creates an isolated working copy according to `--working-copy` mode:
   - `cow-overlay`: Copy-on-write overlay preserving original repo paths
   - `worktree`: Isolated directory with bind mounts for path preservation
   - `in-place`: Direct execution on current working copy (no isolation)
   - `auto`: Selects optimal mode for the chosen provider

**Snapshot Restoration:**

- **From Snapshot**: When `--from-snapshot` is specified, the workspace is restored from the given filesystem snapshot, enabling fast task launches by skipping expensive checkout and build operations
- **Incremental Builds**: Restored snapshots provide primed build caches and incremental build state for significantly faster agent startup

**Sandbox Environment Setup:**

4. **Sandbox Profile Selection**: Configures the execution environment based on `--sandbox`:
   - `local`: Process sandbox with namespaces and resource limits (Linux: namespaces + seccomp; macOS: Seatbelt profiles)
   - `devcontainer`: Launches inside a Docker/Podman devcontainer with full container-based isolation. See **Devcontainer Sandbox** below.
   - `vm`: Executes in lightweight virtual machine
   - `disabled`: Direct host execution (policy-gated)

5. **Sandbox Configuration**: Applies sandbox-specific settings:
   - Network isolation with optional egress via `--allow-egress`
   - Nested container/VM permissions via `--allow-containers`/`--allow-vms`
   - Resource limits and device access controls
   - Environment variable injection via `--env`

**Devcontainer Sandbox (`--sandbox devcontainer`):**

When `--sandbox-type devcontainer` is specified together with `--sandbox`,
the agent execution follows a container-based isolation path. As of SC10
(see [Project-VM-Recipes.md §"In-container bootstrap"](../Project-VM-Recipes.md#in-container-bootstrap)),
the default path is **unified** with the VM-sandbox path: both substrates
route through the host server's `POST /api/v1/vm-sessions/launch`
endpoint, which mints a BI1 bootstrap payload (JWT + enrollment details),
base64-encodes it into `AH_BOOTSTRAP_PAYLOAD_BASE64`, and starts the
container with that env var set. The in-container `bootstrap-from-carrier`
reads the env var, seeds the enrollment registry, dials the host's fleet
QUIC port, and runs the agent under `PassthroughRecorder` with AHR
uploads streaming back to the host (SC8). The launch token `devcontainer`
appears alongside `tart`, `lima`, and `qemu` on the
`POST /api/v1/vm-sessions/launch` request body's `vm_orchestrator` field.

SC22 D4: the SC10 escape-hatch `AH_DEVCONTAINER_LEGACY_REST_HOP=1`
(which re-enabled the pre-SC10 dual-REST-hop path) and its helper
codepath have been removed. All devcontainer dispatches now run through
the unified vm-sessions/launch pipeline described above.

Requirements:

- Docker or Podman must be installed and accessible on the host.
- The `ah` binary must be available inside the container (typically via
  image or volume mount). Project images built via `ah vm build` against
  `.ah/devcontainer-recipe.toml` already include `ah`.

Starting point support: The `--starting-point` and `--from-snapshot` flags are forwarded to the container's REST API, where the container-local starting point provider resolves them independently. The unified path additionally accepts the Layer-4 starting-point images produced by `ah vm starting-point` (SC11) via the `--from-image` field on the launch request.

Layered image names (SC11):

- `agent-harbor-nix-base` — Layer-2: Nix + dev shell.
- `agent-harbor-agents-base` — Layer-2.5: Layer-2 + Codex, Claude, Gemini,
  Cursor CLIs.
- `ah-linux-<distro>-agent-harbor` — Layer-3: project-specific overlay.
- `ah-linux-<distro>-agent-harbor:startingpoint-<sha>` — Layer-4: per-
  commit starting point (output of `ah vm starting-point`).

See also: [Nix-Devcontainer/Devcontainer-Design.md §"Layered Images"](../Nix-Devcontainer/Devcontainer-Design.md#layered-images)
for image construction; [SC8-In-VM-Recording.md](../SC8-In-VM-Recording.md)
for the in-container AHR upload path.

Example:

```bash
# Start Claude in a devcontainer sandbox
ah agent start --agent claude --sandbox --sandbox-type devcontainer \
  --prompt "Implement the REST API endpoint"

# With a specific starting point
ah agent start --agent codex --sandbox --sandbox-type devcontainer \
  --starting-point clean --prompt "Fix the failing tests"
```

**VM Sandbox (`--sandbox-type vm`):**

When `--sandbox-type vm` is specified together with `--sandbox`, the agent execution follows a virtual-machine-based isolation path. This provides stronger isolation than containers by running the agent inside a full Linux VM managed by a hypervisor.

Additional CLI flags for VM sandbox mode:

- `--vm-orchestrator <auto|tart|lima|qemu|hyperv|virtualbox|aws-ec2|gcp-compute|azure-vm|oci-compute|hetzner-cloud|digitalocean|ovh-cloud|openstack|kube-pod|kubevirt|nomad-job>`: Select the VM backend (default: `auto`). Auto-detection on macOS prefers Tart for macOS guests (per [Dev-VM-Sessions.md](../Dev-VM-Sessions.md)) and Lima for Linux guests; on Linux it tries QEMU, on Windows Hyper-V. Cloud backends (SC13) require their respective credentials in environment variables: `aws-ec2` needs `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_REGION` (or `~/.aws/credentials` / IMDSv2 IAM role); `gcp-compute` needs `GOOGLE_CLOUD_PROJECT` + `GCP_ZONE` (and either Application Default Credentials or `GOOGLE_APPLICATION_CREDENTIALS`); `azure-vm` needs `AZURE_SUBSCRIPTION_ID` + `AZURE_RESOURCE_GROUP` + `AZURE_LOCATION` + `AZURE_ACCESS_TOKEN`; `hetzner-cloud` needs `HCLOUD_TOKEN` + `HCLOUD_LOCATION`; `digitalocean` needs `DIGITALOCEAN_TOKEN` + `DO_REGION`; `oci-compute` needs `OCI_TENANCY_OCID` + `OCI_COMPARTMENT_OCID` + `OCI_REGION`; `ovh-cloud` needs `OVH_APPLICATION_KEY` + `OVH_APPLICATION_SECRET` + `OVH_CONSUMER_KEY` + `OVH_PROJECT_ID` + `OVH_REGION`; `openstack` needs `OS_AUTH_URL` + `OS_PROJECT_NAME` + `OS_USERNAME` + `OS_PASSWORD` + `OS_REGION_NAME`. Cluster backends (SC14) read: `kube-pod` and `kubevirt` need `KUBE_API_SERVER` (or in-cluster `KUBERNETES_SERVICE_HOST`) + `KUBE_NAMESPACE` (default `default`) + `KUBE_TOKEN`; `nomad-job` needs `NOMAD_ADDR` (default `http://127.0.0.1:4646`) + optional `NOMAD_TOKEN` + `NOMAD_DC` (default `dc1`) + `NOMAD_DRIVER` (`docker`/`qemu`/`raw_exec`; default `docker`). The `kube-pod` backend ships the SC10-style devcontainer-in-cluster Pod path; `kubevirt` posts a true `VirtualMachineInstance` under `apis/kubevirt.io/v1` and is the one needed for trace-recording workloads. See [Cloud-VM-Adapters.md](../Cloud-VM-Adapters.md) and [Cloud-VM-Base-Images.md](../Cloud-VM-Base-Images.md) for the full credential discovery contract and per-cloud image lookup.
- `--vm-guest-os <auto|macos|linux>`: Guest operating system to target (default: `auto`). On macOS hosts `auto` resolves to `macos` (so Tart wins under `--vm-orchestrator auto`); elsewhere it resolves to `linux`. Set explicitly to bias auto-detection or to select Tart's `tart-linux-arm` variant over the `tart-macos` variant.
- `--vm-name <NAME>`: Use a specific existing VM instead of creating a temporary one. When omitted, a temporary VM is created and cleaned up after execution.

These three flags are read only by the VM executor, so they are refused —
before the agent starts — whenever the invocation does not resolve to the VM
target (no sandbox, `--sandbox-type local`, or `--sandbox-type devcontainer`).
The same rule covers `--starting-point <sp-artifact-sha256-…>`, which names an
image-backed Layer-4 artifact and therefore requires `--sandbox-type vm` or
`--sandbox-type devcontainer`; the `auto` / `clean` / `dirty` modes and
filesystem-snapshot starting-point IDs stay valid on every target. An
execution-target request is never silently dropped and never silently
upgraded — the command fails with a message naming the offending flags, the
target the run resolved to, and the flag to add. `ah review` applies the same
rule to its reviewer launchers, and refuses at startup before any reviewer
process or worktree is created.

Execution flow:

1. **Select VM orchestrator**: Detects or creates the orchestrator backend based on `--vm-orchestrator` and `--vm-guest-os`. Currently supported: Tart (macOS host; macOS or Linux-ARM guest) and Lima (macOS host; Linux guests). Coming soon: QEMU/KVM (Linux), Hyper-V (Windows), VirtualBox (cross-platform).

2. **Get or create VM**: If `--vm-name` is specified, uses the named VM (starting it if stopped). Otherwise, creates a temporary VM from the default image and starts it.

3. **Bootstrap REST access point**: Starts `ah webui --host 0.0.0.0 --port 9080` inside the VM as a background daemon. Polls the health endpoint (`/api/v1/healthz`) until the server is ready, then optionally runs `ah health --self-test` for installation verification. Access is either direct (via the VM's routable IP) or tunneled (via SSH local-port-forward).

4. **Create task via REST API**: Sends a task creation request to the VM's REST API (`POST /api/v1/tasks`) with the agent type, model, prompt, starting point, and interactive mode. The VM's internal `StartingPointProvider` and `FsSnapshotProvider` handle workspace management.

5. **Stream output**: Polls the VM's REST API for task status until a terminal state is reached (completed, failed, or cancelled). Status updates are emitted according to the `--output-format` setting.

6. **Cleanup**: If a temporary VM was created, it is stopped and deleted after execution. Named VMs are left running.

Requirements:

- A VM orchestrator must be installed (e.g., Lima via `brew install lima` on macOS)
- The `ah` binary must be installed inside the VM (via provisioning or pre-built image)

Starting point support: The `--starting-point` and `--from-snapshot` flags are forwarded to the VM's REST API, where the VM-local starting point provider resolves them independently.

Example:

```bash
# Start Claude in a VM sandbox (auto-detect orchestrator)
ah agent start --agent claude --sandbox --sandbox-type vm \
  --prompt "Implement the REST API endpoint"

# Use a specific existing VM
ah agent start --agent codex --sandbox --sandbox-type vm \
  --vm-name my-dev-vm --prompt "Fix the failing tests"

# Specify Lima orchestrator explicitly
ah agent start --agent claude --sandbox --sandbox-type vm \
  --vm-orchestrator lima --prompt "Add authentication"

# With a starting point inside the VM
ah agent start --agent codex --sandbox --sandbox-type vm \
  --starting-point clean --prompt "Run the test suite"
```

**Agent Execution:**

6. **Agent Launch**: Executes the specified agent type with the provided prompt:
   - **ACP client**: When `--agent acp` is selected, Agent Harbor wraps an external ACP-compliant binary. Launch command resolution: `--acp-agent-cmd` → `AH_ACP_AGENT_CMD` → PATH search for `acp-agent`/`mock-agent` (fallback `acp-agent`). Provide subcommand-style invocations directly, e.g., `--acp-agent-cmd "opencode acp"` or `--acp-agent-cmd "mock-agent --scenario foo.yaml"`. Environment forwarded: `ACP_LLM_API`, `ACP_LLM_API_KEY`, `ACP_INITIAL_PROMPT`, `ACP_OUTPUT=json` (when `--output json*`), `ACP_SNAPSHOT_CMD`.
   - **ACP stdio** (`--acp-stdio`): With `--agent acp`, the launch hands the agent's stdio to its caller instead of driving it. `ah tui acp-client --stdio-bridge` runs the agent with the launch's own stdin and stdout, so the caller is the agent's ACP client and writes the agent's whole ACP stream; `ah` writes nothing to stdout. The launch otherwise is an ordinary one: it selects the account, isolates the home and wraps the agent in request capture, and it ends when the agent exits (the caller ends the agent by closing its stdin or by stopping the launch). It takes no `--prompt` and no `--model`, runs no viewer and forwards no session events: the caller records the session from the ACP stream, and chooses each session's model itself (`session/set_model`), since `ah` opens no session to apply one to. It is refused without `--agent acp` and `--acp-agent-cmd`, with `--prompt` or `--model`, for a launch handed to a server, and in a devcontainer or VM sandbox, none of which have the caller's pipes. Account limit rollover does not apply, since the stream cannot be replayed on another account. Its user is the Manager's long-lived ACP host (`specs/Manager-Agent.md` § "The long-lived ACP agent host").
   - **Interactive Mode**: When `--non-interactive` is not specified, launches agent in interactive mode. The `--prompt` parameter is optional and allows pre-seeding the agent's initial context.
   - **Non-Interactive Mode**: When `--non-interactive` is specified, launches agent in non-interactive mode (e.g., `codex exec`). The `--prompt` parameter is required in this mode.
   - **Output Formatting**: Output is controlled by two separate knobs:
     - `--output-format`: Controls both TUI style and serialization format
       - `text`: Full animated TUI with live updates (default)
       - `basic-text`: Non-animated line-by-line output, suitable for scripting
       - `json`: Single JSON object emitted at completion
       - `stream-json`: Newline-delimited JSON events streamed in real-time
     - `--agent-ui-style`: Controls the agent UI style
       - `native`: Use agent's native TUI and output schema (default)
       - `ah`: Use Agent Harbor's unified TUI and schema. Aliases: "agent-harbor", "agent harbor".
         When combined with agents that support ACP (via `acp_stdio_launch_command`), this enables the
         Agent Activity TUI for structured display of thoughts, tool calls, and file edits.
     - `--strict-output-spec`: When set, fail if the agent doesn't support the requested output configuration instead of falling back to a supported format. Different agents have varying levels of output format support - see each agent's integration notes for details.
   - Local agents: Launches directly in the prepared sandbox environment
   - Cloud agents: May use browser automation when `--browser-automation true`
   - Session recording: Captures output with `ah agent record` when `--record-output yes`

**LLM API Proxy Routing:**

When `--llm-api-proxy-url` is specified, the agent uses an LLM API proxy for request routing instead of direct API calls:

- **Session Preparation**: Automatically prepares a routing session with the proxy using either a user-provided or randomly generated API key
- **Credential Discovery**: For random keys, discovers credentials from environment variables (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`) or common credential files (`.codex/auth.json`, `.config/claude/auth.json`)
- **Provider Mapping**: Maps agent types to appropriate providers:
  - `codex` → OpenAI provider
  - `claude` → Anthropic provider
  - Other agents → OpenRouter fallback
- **Request Routing**: All LLM API calls are routed through the proxy with the prepared session configuration
- **Session Management**: Sessions automatically expire after 3 days of inactivity or can be explicitly ended

**Remote LLM proxy (remote mode):**

When the configuration sets `[llm-proxy] url`, or `--llm-api-proxy-url` is
given while `[llm-proxy]` configures `url`, `server` or `ca-sha256`, the launch
is in remote mode ([Remote-LLM-Proxy-Launch.md](../Remote-LLM-Proxy-Launch.md) § Client
side, decision Q5): the flag's URL, if given, names the remote proxy instead of
a `/prepare-session` proxy. No flag is added for it. Before the agent starts,
`ah` takes the device proxy token from the device token store (the one
`ah servers proxy register` wrote, or registers the device once when the store
is empty), the proxy's CA
certificate verified against the server's fingerprint report, and a capture
session; it then runs the agent behind a loopback device relay
(`HTTPS_PROXY`), with the verified CA in its process-scoped trust variables,
the placeholder `ah-proxy-managed` as its only credential, and every provider
credential the operator exported removed. Remote mode applies with
`--no-monitoring` as well. An unreachable proxy or server, a fingerprint
mismatch, a pin that disagrees with the server, a refused token or a refused
capture session fails the launch before the agent starts; there is no
fallback to direct provider access. Remote mode refuses devcontainer and VM
executors, the ACP client, the browser-automation agents and `agy` on macOS.
See [LLM-Request-Capture.md § Remote-mode launch](../LLM-Request-Capture.md#remote-mode-launch-device-relay).

**Environment Variables (VM / devcontainer launch — SC6–SC10):**

When `--sandbox vm` or `--sandbox devcontainer` is in effect, the
launcher honours the following env vars to override defaults that the
host server otherwise resolves from its in-process fleet inventory:

- `AH_VM_SESSION_LAUNCH_URL` — REST endpoint the launcher posts to.
  When unset, uses the local loopback `ah server start`. SC6 sets this
  to the Tart bridge IP so the in-VM daemon can dial back to the host's
  fleet QUIC port.
- `AH_FLEET_URL` — Fleet QUIC URL the in-VM daemon dials back to. When
  unset, the server-side fallback co-locates the fleet port with REST.
  Required when `AH_VM_SESSION_LAUNCH_URL` points at a non-loopback
  host (consolidated `ah server start` splits REST and fleet UDP onto
  separate ports).
- `AH_VM_SESSION_TENANT_ID` — Tenant ID stamped onto the JWT minted by
  the launch handler. Defaults to the local fleet tenant
  (`00000000-0000-0000-0000-000000000000`). Override when the fleet
  inventory expects a different tenant.
- `AH_VM_SESSION_PROJECT_ID` — Project ID stamped onto the JWT.
- `AH_VM_SESSION_GUEST_CWD` — Guest/container working directory for
  `ExecuteAgent` dispatch and session metadata. When unset,
  devcontainer launches use the image `WORKDIR` if available; VM
  launches leave `cwd` unset so the guest uses its provisioned default.
- `AH_BOOTSTRAP_PAYLOAD_BASE64` — (SC10 carrier) Base64-encoded JSON
  payload the in-container `bootstrap-from-carrier` reads to seed
  the enrollment registry. Set automatically by the unified
  devcontainer launcher; documented for diagnostic reproduction.

**MCP Configuration (Model Context Protocol):**

Agent Harbor supports extending agents with external tools and capabilities through the Model Context Protocol (MCP). MCP servers can be configured via command-line flags or JSON configuration files, enabling agents to interact with external services, databases, APIs, and custom tools.

**Configuration Methods:**

**JSON Configuration File** (`--mcp-config <PATH>`):

- Load MCP server definitions from a JSON file
- Path supports tilde expansion (e.g., `~/.config/mcp-servers.json`)

**MCP Configuration File Format:**

The JSON configuration file should contain a `mcpServers` object where each key is a server name and the value is the server configuration:

```json
{
  "mcpServers": {
    "github": {
      "command": "npx",
      "args": ["-y", "@modelcontextprotocol/server-github"],
      "env": {
        "GITHUB_TOKEN": "${GITHUB_TOKEN}"
      }
    },
    "weather-api": {
      "url": "https://mcp.example.com/weather",
      "headers": {
        "Authorization": "Bearer ${WEATHER_API_KEY}"
      },
      "timeout": 30000
    }
  }
}
```

**Transport Types:**

MCP servers support three transport mechanisms:

1. **STDIO Transport** (local process communication):
   - Fields: `command` (required), `args` (optional), `env` (optional)
   - Use for Node.js servers, Docker containers, local binaries
   - Example: `{"command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"]}`

2. **HTTP Transport** (HTTP-based communication):
   - Fields: `url` (required), `headers` (optional), `timeout` (optional)
   - Use for remote REST API servers
   - Example: `{"url": "http://localhost:8080", "timeout": 60000}`

3. **SSE Transport** (Server-Sent Events streaming):
   - Fields: `url` (required), `headers` (optional), `timeout` (optional)
   - Use for real-time event streaming servers
   - Example: `{"url": "https://mcp.example.com/events"}`

**Common Configuration Fields:**

- `name`: Server identifier
- `transport_type`: One of `stdio`, `http`, or `sse` (auto-detected from fields present)
- `command`: Executable command (STDIO only)
- `args`: Command arguments array (STDIO only)
- `url`: Server URL (HTTP/SSE only)
- `env`: Environment variables object (STDIO only, supports `${VAR_NAME}` resolution)
- `headers`: HTTP headers object (HTTP/SSE only, supports `${VAR_NAME}` resolution)
- `timeout`: Request timeout in milliseconds (HTTP/SSE only)
- `enabled_tools`: Array of tool names to enable (allowlist)
- `disabled_tools`: Array of tool names to disable (denylist)
- `tools`: Tool configuration (agent-specific, see below)

**Environment Variable Resolution:**

Agent Harbor resolves environment variable references in the `${VAR_NAME}` format:

- **Supported Fields**: `env` object values, `headers` object values
- **Resolution**: Variables are resolved from the agent's environment before launch
- **Use Case**: Safely pass secrets without writing them to disk
- **Example**: `"GITHUB_TOKEN": "${GITHUB_TOKEN}"` resolves to the actual token value

**Agent-Specific MCP Configuration:**

Each agent type has unique MCP configuration requirements and behaviors:

**1. Claude Code Agent:**

- **Configuration Method**: Writes `mcp-config.json` to agent's home directory
- **CLI Flag**: `--mcp-config <path>`
- **Transport Support**: All (stdio, http, sse)
- **Tool Filtering**: Supports `enabled_tools` and `disabled_tools`
- **Special Behavior**: None
- **Example**:
  ```bash
  ah agent start --agent claude --mcp-config ~/.config/mcp-servers.json
  ```

**2. Codex Agent:**

- **Configuration Method**: Generates TOML config in isolated `.codex` directory
- **Config Location**: `<agent_home>/.codex/config.toml`
- **Environment**: Sets `CODEX_CONFIG_DIR` to isolated config directory
- **Transport Support**: STDIO and HTTP (SSE treated as HTTP)
- **TOML Format**: Uses `[mcp_servers.<name>]` sections
- **Environment Variables**: Listed in `env_vars` array (STDIO), values from process environment
- **Authentication**: HTTP servers use `bearer_token_env_var` for tokens
- **Tool Filtering**: Supports `enabled_tools`, `disabled_tools`, and `tool_timeout_sec`
- **Special Features**: Automatically enables `rmcp_client` feature flag
- **TOML Example**:
  ```toml
  [mcp_servers.github]
  command = "npx"
  args = ["-y", "@modelcontextprotocol/server-github"]
  env_vars = ["GITHUB_TOKEN"]
  tool_timeout_sec = 30
  enabled_tools = ["create_issue", "list_repos"]
  ```

**3. Gemini Agent:**

- **Configuration Method**: Appends to existing `~/.gemini/settings.json`
- **CLI Flag**: `--allowed-mcp-server-names <comma-separated>`
- **Transport Support**: All (stdio, http, sse)
- **HTTP Field Mapping**: Uses `httpUrl` instead of `url` for HTTP transport
- **Selective Activation**: Only newly added servers are activated via `--allowed-mcp-server-names`
- **Tool Filtering**: Supports tool filtering via configuration
- **Special Behavior**: Preserves existing settings, appends new servers
- **Example**:
  ```bash
  ah agent start --agent gemini --mcp-config ~/.config/mcp-servers.json
  # Internally translates to: gemini --allowed-mcp-server-names github,weather-api
  ```

**4. GitHub Copilot CLI Agent:**

- **Configuration Method**: Writes `mcp-config.json` to agent's home directory
- **CLI Flag**: `--additional-mcp-config @<path>` (note the `@` prefix requirement)
- **Transport Support**: All (stdio, http, sse)
- **Tool Filtering**: Automatically defaults `tools` to `["*"]` (all tools) if not specified
- **Special Behavior**: Requires `@` prefix for file paths, aggressive tool defaulting
- **Example**:
  ```bash
  ah agent start --agent copilot --mcp-config ~/.config/mcp-servers.json
  # Internally translates to: copilot --additional-mcp-config @/path/to/mcp-config.json
  ```

**Security Considerations:**

- **Environment Variables**: Never hardcode secrets in configuration files; use `${VAR_NAME}` references
- **File Permissions**: Ensure MCP configuration files have appropriate permissions (e.g., `chmod 600`)
- **Network Isolation**: Consider sandbox `--allow-egress` settings when using HTTP/SSE MCP servers
- **Credential Rotation**: Regularly rotate tokens and API keys referenced in configurations

**Error Handling:**

- Missing environment variables in `${VAR_NAME}` references result in clear error messages
- Invalid transport configurations (e.g., missing required fields) are caught during validation
- MCP server connectivity failures are logged with diagnostic information
- Agent-specific configuration errors reference the relevant documentation

For detailed agent-specific MCP configuration patterns and troubleshooting, see:

- Claude Code: `specs/3rd-Party-Agents/Claude-Code.md`
- Codex: `specs/3rd-Party-Agents/Codex.md`
- Gemini CLI: `specs/3rd-Party-Agents/Gemini-CLI.md`
- GitHub Copilot CLI: `specs/3rd-Party-Agents/GitHub-Copilot-CLI.md`

7. **Monitoring and Completion**: Tracks agent execution and handles completion:
   - Real-time event streaming for TUI integration
   - OS notifications on completion when `--follow` is specified
   - Automatic cleanup of workspaces and sandbox resources

**Integration Points:**

- **FS Snapshots**: Leverages the `ah-fs-snapshots-daemon` for sudo-less privileged operations
- **REST Server**: Used for task execution with `--from-snapshot` for fast launches from cached snapshots
- **TUI Agent Pane**: This command runs inside the right pane of multiplexer windows created by the TUI dashboard (usually wrapped in a `ah agent record` invocation)
- **Time Travel**: Creates FsSnapshots at logical boundaries for later inspection and branching; `--from-snapshot` enables fast restoration for SessionBranching
- **Multi-OS Fleets**: Supports execution on leader and follower machines in coordinated fleets

**Error Handling:**

- Validates that `--prompt` is provided when `--non-interactive` is specified
- Validates snapshot existence when `--from-snapshot` is specified
- Ensures provider and sandbox compatibility
- Provides clear error messages for configuration conflicts
- Graceful cleanup of workspaces and sandbox resources

#### Signals and exit status

What `ah agent start` does when it is sent a stop signal (`SIGTERM`,
`SIGHUP`, `SIGINT`), and what it exits with.

- **Plain launch.** On Unix the launch replaces itself with the agent
  (`exec`), so the agent is the process its caller started. It receives every
  signal sent to that process or its process group, and its exit status is the
  launch's.
- **Launch with an adopted session row.** A launch that registered its own
  session row (an unrecorded launch under `ah agent record` that reports to
  the local daemon, with no row yet; see
  [Inbox-Prioritization.md](../Inbox-Prioritization.md#lifecycle)) must
  outlive its agent to settle that row. It spawns the agent and waits for it
  instead, and keeps what a caller observes under `exec`:
  - **Stop signals are handled from before the row is written.** A stop
    signal that arrives before the agent is spawned (while the agent's
    `--version` is probed, say) settles the row as that signal reads (below:
    `stopped` for a `SIGINT`, `interrupted` for a `SIGTERM` or `SIGHUP`) and
    ends the launch by that signal. There is no agent to forward it to. If the registration
    fails, the handling still ends the launch by such a signal, as the
    default action would have. A launch that re-runs itself (the `--sandbox`
    relaunch, a branch-view re-run, below) takes the handling over first,
    whether or not the row was registered, so that the re-run's own handling
    stops the scope or tears down the view before the launch ends.
  - **A signal inherited as ignored stays ignored.** A signal the launch was
    started with ignored (`nohup`'s `SIGHUP`) is not handled, and the agent
    inherits it ignored.
  - **Each stop signal reaches the agent exactly once.** The launch forwards a
    signal it receives unless the agent received it too. The agent receives
    by itself a signal the terminal generates (Ctrl-C, sent to the foreground
    process group the agent shares; a hangup unless the launch leads its
    session), and a stop the recorder's command supervisor sends to every
    process of the recorded tree. On Linux the supervisor marks those
    (`si_code` `SI_QUEUE` with `ah_proc_contain::walk::TREE_SIGNAL`). macOS
    has no queued signals, and does not report who sent a signal that was
    pending (below), so there the supervisor writes each such stop down
    before it sends it: it appends the recipient's pid and the signal to a
    file in a private (0700) temporary directory, made with mode 0600 and
    open close-on-exec in the supervisor only, and names the file to its
    command in `AH_TREE_STOP_RECORD` (`ah_proc_contain::tree_stops`). A
    launch that receives a stop counts the entries for its own pid and that
    signal, and each entry it has not yet accounted for stands for one copy
    that reached the agent directly: that delivery is not forwarded. Every
    other delivery is, including `kill <launch pid>` and one that arrives
    after the tree's stop. Counting keeps the number right whichever order
    the copies arrive in: the agent receives as many as the launch
    received. Two copies of one signal that are pending together are merged
    by the kernel into one delivery, so a stop addressed to the launch that
    arrives while the tree's is still pending is not forwarded; the agent
    has the tree's. The launch reads the variable when it installs its
    handling and removes it before the agent starts (it passes it to its
    request-capture wrapper and to a re-run of itself, which are members of
    the tree with entries of their own): it never reaches the agent, the
    agent's tools, or a launch the agent makes. The rule is the one every
    forwarding launcher follows
    (`ah_proc_contain::walk::command_received_forwarded_signal`; on macOS
    `darwin_command_received_forwarded_signal`). A process-group kill sent
    with `kill(2)` from outside the group has the same `siginfo_t` as a kill
    of the launch alone, so it is forwarded and the agent receives it twice.
    On macOS, where the origin of a terminal's signal is not reported,
    `SIGINT` follows the terminal rule and `SIGTERM` / `SIGHUP` not written
    down are forwarded. (Darwin 25 was measured delivering a `kill(2)`, the
    terminal's Ctrl-C and its hangup alike with `si_code` 0, not `SI_USER`.
    `si_pid` names the process that sent the signal, wrote the `^C` or
    closed the terminal only when the signal is delivered at once. A signal
    that was pending — it arrived while blocked, while the receiver ran
    another handler that blocks it, or while the receiver was stopped — is
    delivered with `si_pid` 0. The one exception is a child's exit, stop or
    continue posted to the receiver meanwhile: that sets the receiver's
    `si_pid` to the child, and the next signal delivered reads it. Measured
    on Darwin 25.5, 2026-11-26, with senders that are not children of the
    receiver; an earlier measurement, with senders that were, read the
    senders' exits as "the last signal posted". So `si_pid` cannot tell a
    tree-wide stop: a launch stopped with its agent and continued by the
    supervisor's retirement read the supervisor's `SIGTERM` with the agent's
    pid or 0, and forwarded it.)
  - **A terminal hangup comes with `SIGCONT`.** When the launch leads its
    session and forwards the terminal's hangup, it also sends the agent the
    `SIGCONT` the kernel pairs a hangup with (Linux), so a stopped agent wakes
    to handle it. Darwin sends no such `SIGCONT`.
  - **The launch does not die by these signals while the agent runs.** After
    `SIGTERM` or `SIGHUP` it settles the row `interrupted` when the agent
    exits or 1 s after the signal, whichever comes first, because whoever
    sent it may follow up with `SIGKILL` (the recorder's supervisor gives its
    tree 5 s, below). A `SIGTERM` is a reboot's or a logout's as far as the
    launch can tell, and a `SIGHUP` a lost terminal: nobody decided the
    session stops, and it can be resumed
    ([Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
    decision 1). It kills an agent that is still running 10 s after the
    signal. After `SIGINT` the run is `stopped` only if the agent then exits
    unsuccessfully. An agent that treats Ctrl-C as "cancel the turn" and
    later succeeds ends `completed`. An operator's `stopped` or `cancelled`,
    written while the launch runs (`ah session stop`), is kept with its end
    time. A row that reads `stopping` holds an operator's stop in progress
    (the daemon writes it before it signals a launch it stops), so the
    launch writes it `stopped`, whatever signal it received.
  - **An agent nobody stopped settles the row by how it ended.** Exit 0 is
    `completed`. Any other end is `interrupted`, a lost execution that can
    be resumed: a death by a signal the launch did not send (the OOM
    killer's `SIGKILL`, a `SIGSEGV`), and a non-zero exit code, which is a
    crash as far as the launch can tell, because the code alone does not
    tell a crash from a deliberate error exit
    ([Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
    decision 2). The recorder reads the same ends the same way. A failure
    the launch observes itself, such as a run that returns an error before
    its agent starts (an unknown `--branch`), settles the row `failed`.
  - **The launch ends as its agent did.** It exits with the agent's exit
    code, or dies by the signal that killed the agent (reset to its default
    action, unblocked and raised), whichever signal the launch received, so a
    parent sees a signal death as under `exec`. That includes a signal whose
    default action dumps core (`SIGSEGV`, `SIGABRT`, `SIGQUIT`, …). The launch
    dumps no core of its own: just before it raises such a signal it lowers
    its own soft `RLIMIT_CORE` to 1 byte (0 when the hard limit is 0). On
    Linux a limit of exactly 1 makes the kernel skip a piped `core_pattern`
    handler (a crash reporter), which a limit of 0 does not, and no core
    file is that small. On macOS any limit below the process's size
    prevents the dump. The agent's own core dump, made when the agent died,
    is unaffected; the parent sees the signal without the core flag. Under
    `ah agent record` the command supervisor reports a signal death as
    `128 + N`, and the recorder reports a non-zero code as
    `Process exited with non-zero status: N` and exits 1 itself, unless the
    recorder was asked to stop the run (REC-AREQ1, below).
  - **The recorder's supervisor gives the tree 5 s.** A stop the recorder
    makes (a `SIGTERM` or `SIGHUP` it received, or `ah session stop`) is sent
    to every process of the recorded tree, and whatever still runs 5 s later
    is killed (`ah_proc_contain::command_supervisor::GRACE`). The supervisor
    shares the recorded tree's process group, so it also receives the stop
    signals a process of the tree sends its own group (a tool's `kill 0`);
    those retire nothing. The recorder therefore hands the supervisor a
    **stop channel**, a FIFO in a private temporary directory named in
    `AH_COMMAND_SUPERVISOR_STOP_CHANNEL`
    (`ah_proc_contain::command_supervisor::StopChannel`). For each stop it
    writes the request there (the signal number) before it signals the
    supervisor. The supervisor acts on what the channel says and treats a
    `SIGTERM`, `SIGHUP` or `SIGUSR1` only as a reason to read it, whoever
    sent it. A terminal hangup still retires the tree. On Linux the
    supervisor reads it from the signal (`SIGHUP` with `si_code`
    `SI_KERNEL`). On macOS the signal cannot tell it: a hangup reports the
    pid of the process that closed the terminal (the recorder), and a stray
    `SIGHUP` that was pending reports 0, as a kernel signal would. So there
    a `SIGHUP`, whoever sent it, only makes the supervisor ask its
    controlling terminal, the standard stream that is it: the tree is
    retired once `poll(2)` reports `POLLHUP` there, which no signal can
    fake. From the first `SIGHUP` on it asks at every wake. A supervisor
    none of whose standard streams is its controlling terminal cannot
    confirm a hangup on macOS, and retires on none. A `SIGHUP` it inherited
    ignored (`nohup`) never asks. The supervisor removes the channel's
    variable from its command's environment and keeps the descriptor
    close-on-exec, so no process of the tree is handed the channel, and once
    it has opened the FIFO it removes it and its directory, so a recorder
    that dies leaves nothing in the temporary directory. A supervisor started without a channel accepts a
    `kill(2)` from its parent, read from `si_pid`. That was the only rule
    until 2026-11-19, and on macOS it drops the recorder's stop that waited:
    the supervisor keeps its signals blocked while it walks its tree, a stop
    that arrives meanwhile is pending, and Darwin then reports `si_pid` 0 or
    a child's pid (above). Until 2026-11-26 a macOS supervisor also took any
    `SIGHUP` with `si_pid` 0 for the terminal's hangup, so a stray
    `kill -HUP 0` that arrived while its signals were blocked, or while it
    was stopped, retired the tree; and with a channel it missed a real
    hangup delivered at once, which names the recorder. The stop must also be
    _read_ within the 5 s: on macOS the supervisor observes its tree between
    signals by descending it (`proc_listchildpids`), not by listing the
    host's process table, which on a loaded host was measured taking up to
    13.6 s (load average above 100, 2026-11-19) — long enough that the
    recorder's stop was read only after the grace, so the agent was never
    asked and was killed. For the same reason the first graceful signal goes
    to the members already known before the retirement lists the table. The
    5 s cover
    the agent's own clean-up and then the launch's settlement and exit:
    settling records the session's Git end before it writes the row, which
    runs several `git` processes. With the 2 s it was before (until
    2026-11-19), a launch on a loaded macOS host (load average 50 on 16
    cores) was killed while it ran them, behind an agent that took 0.8 s to
    exit: the Git end was lost and the recorder reported 137, not the
    agent's code.
  - **The agent dies with the launch.** On Linux the agent is spawned with
    `PR_SET_PDEATHSIG` (`SIGKILL`), checked against the launch having already
    exited, so killing the launch outright (`SIGKILL`) kills the agent, as
    under `exec`. macOS has no parent-death signal: there the agent outlives
    a launch killed outright, until the recorder's supervisor retires the
    tree.
  - `SIGKILL` of the launch cannot be handled. The row then stays `running`
    until the next daemon's startup sweep reads it as `interrupted`.
  - **A launch that re-runs itself** finds, in the re-run, the row already
    written, so the re-run does not adopt it. The launch that registered the
    row settles it from how the re-run ended and then ends as the re-run did
    (by the rule above). The run is `stopped` when a `SIGINT` or the
    sandbox's `SIGQUIT` reached the launch before the re-run ended, unless it
    was a `SIGINT` and the re-run then succeeded, and `interrupted` when a
    `SIGTERM` or `SIGHUP` did. Otherwise it reads as an agent nobody stopped
    (above): `completed` for exit 0 and `interrupted` for any other end,
    a non-zero exit and a re-run that died by a signal of its own alike.
    Not yet distinguished: a re-run that fails on its own before its agent
    starts (a sandbox that cannot be set up, an agent command that cannot
    be spawned, a configuration it refuses) exits 1 like a crashing agent,
    and the launch reads only that exit, so the row reads `interrupted`
    where decision 2 makes an observed failure `failed`. The re-run does not
    own the row and has no stored report to annotate (the launch, run under
    a recorder it did not start, started none), so no existing record tells
    the waiting launch which it was; telling them apart needs the re-run to
    hand its observed failure back, which is a change to how the two
    processes talk, recorded as a residual of NI-M7 (2) in
    `milestones/2026-11-05-Needs-Input-Classifier.milestones.org`. A re-run
    under a launch that records itself is less affected: that launch's
    settlement reads the stored report's `agent-not-started` annotation,
    where the re-run's launch preparation or sandbox observer leaves one
    ([Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
    decision 2).
    There are two such launches:
    - **A `--sandbox` launch on Linux** relaunches itself into a user-owned
      systemd scope and waits for the relaunch. On a stop signal it stops
      the whole scope with that signal (then `SIGKILL` after 250 ms) and
      ends by it. Inside the scope the sandbox does not forward signals by
      this rule: a tree-wide stop reaches the sandboxed agent from the
      supervisor and again from the scope stop.
    - **A launch in a path-preserving branch view** (a `cow-overlay` ZFS or
      Btrfs clone: the launch's own isolated working copy, `--branch`, or a
      branch it inherited) re-runs itself inside the view. A stop signal it
      receives while the re-run runs is forwarded to the re-run and ends the
      run as that signal reads although the agent then exits with a code of
      its own (an
      agent that traps `SIGTERM`). One received before the re-run started
      means the re-run is not started at all.
  - Not settled yet: a `--sandbox` launch on macOS, which `exec`s into its
    Seatbelt profile, leaves the row to the startup sweep
    (`issues/2026-10-23-an-adopted-session-row-is-not-settled-by-a-macos-sandbox-launch.org`).
- **Recorded foreground launch** (`ah <agent>` without `--detach`). It
  registers its session row before its recorder starts, and the recorder
  installs its own stop-signal handling only after it spawned the agent. So
  the launch handles the stop signals from **before the row is written**, as
  a launch with an adopted row does (above): a stop signal before the
  recorder handles them settles the row as that signal reads (`interrupted`
  for a `SIGTERM` or `SIGHUP`, `stopped` for a `SIGINT`) and ends the launch
  by it. The recorder takes the handling over right after its own is
  installed, so there is no moment in which a stop signal has its default
  action; a signal the launch received but had not acted on as it handed
  over is raised again for the recorder. A row is therefore never left
  `running` with no process behind it, still holding its `--name`, by a stop
  signal that reaches the launch before its recorder handles one (a
  `timeout` that signals the launch's process group while it waits on a slow
  daemon). The recorder's own handling then follows REC-AREQ1.

##### REC-AREQ1: A recorder asked to stop its run exits as interrupted, with the stop signal's conventional code `[status:approved]`

Decision of the operator, 2026-11-17. When `ah session stop` reaches a
session's recorder over its task-manager connection (a
`TaskManagerMessage::Signal`), `ah agent record` reports the run as
interrupted and exits with the conventional status of the signal the stop
carried: `128 + N`, 143 for `SIGTERM` (what `ah session stop` sends), 129 for
`SIGHUP`, 137 for `SIGKILL`, and 130 for a `SIGINT`. It prints
`Process interrupted by a requested stop (SIGTERM): exit status 143` (with
that signal's name and code) on stderr. Before the decision it exited 0
whatever the launch exited with, and no spec said what it exits with.

- **The code is the stop signal's, not the agent's.** An agent may trap the
  signal and exit with a code of its own, 0 included, or be killed by the
  supervisor's `SIGKILL` when its grace runs out (2 s when this was decided,
  5 s since 2026-11-19: "The recorder's supervisor gives the tree 5 s",
  above); neither says why the run ended. The first signal of the request
  decides: a `SIGTERM` that the task manager escalates to `SIGKILL` is
  still 143. Today a `SIGINT` from the task manager is the dashboard's Stop
  button, which the recorder types into the agent's terminal as Ctrl-C
  rather than stopping the run, so it does not reach this rule.
- **An exit is still required.** A recorder that never saw its agent exit
  reports `Process did not exit cleanly` (exit 1), as before; a person who
  closed the recorder (`Esc` after the agent exited) still ends it with 0.
- **The session's status is not decided by the code.** An operator's `stopped`
  is kept ([Session-Activity-States.md § How an execution ends](../Session-Activity-States.md#how-an-execution-ends-operator-decisions-2026-11-12),
  decision 1), and the recorder's own terminal status for a requested stop
  stays `stopped`. A launch that settles its row after its recorder returns
  reads the requested stop as no failure of its own: the stop's message is
  not the run's failure cause.
- **Scope.** The native recorder (`ah agent record` without
  `--passthrough --headless`). The passthrough recorder takes no stop over a
  task-manager connection; a `SIGINT` to its own process (a person's Ctrl-C)
  reports the agent's exit as before.

Check: `requested_stop_reports_the_stop_signals_conventional_code` and
`requested_stop_still_requires_an_observed_exit` (`crates/ah-tui/src/record.rs`),
`a_requested_stop_is_no_failure_of_the_run` (`crates/ah-cli/src/detach.rs`),
and `e2e_cli_recorder_wrapped_agent_start_sigterm_keeps_an_operators_stop`
(`tests/e2e-tests/launcher-commands/tests/launcher_session_priority.rs`).

**Examples:**

```bash
# Start agent with custom prompt
ah agent start --agent claude --prompt "Implement a REST API for user management"

# Fast launch from cached snapshot (REST server workflow)
ah agent start --from-snapshot repo@commit-abc123 --agent codex --non-interactive

# Execute with specific agent and devcontainer sandbox
ah agent start --agent claude --sandbox --sandbox-type devcontainer --prompt "Add authentication to the API"

# Run in-place without isolation (policy-gated)
ah agent start --working-copy in-place --sandbox disabled --agent openhands --prompt "Fix the bug in the login function"

# Use LLM API proxy with automatic credential discovery
ah agent start --agent codex --llm-api-proxy-url http://localhost:18081 --prompt "Implement a new feature"

# Use LLM API proxy with explicit API key
ah agent start --agent claude --llm-api-proxy-url http://localhost:18081 --llm-api-key sk-custom-key-123 --prompt "Review the code changes"
```

### ah agent models

```text
ah agent models [--agent <TYPE>] [--output-format <text|json>] [--acp-agent-cmd <CMD>]

DESCRIPTION
  List models for an agent from the built-in agent catalog or, when available,
  a short ACP probe. Defaults to `--agent claude`.

OPTIONS
  --agent <TYPE>              Agent software to list models for.
  --output-format <text|json> Output format (default: text).
  --acp-agent-cmd <CMD>       External ACP launch command used when `--agent acp`
                              or when overriding the catalog ACP command.

BEHAVIOR
  For catalog-backed agents, the command prints deterministic model metadata
  without requiring a live agent login. For Grok Build, `ah agent models
  --agent grok` returns the catalog models `grok-build` (default) and
  `grok-composer-2.5-fast`.

  The listing is NOT authoritative for account entitlement. Determinism and
  working without a live login are the point of the catalog, and the ACP probe
  reports what the ACP adapter advertises — neither is a query against the
  vendor backend for the credential in use. Consequently:

    - A listed model may be unavailable to the account actually in use.
    - An unlisted model may be perfectly valid and is NOT rejected: `--model`
      is passed through to the agent verbatim, and the agent (or its vendor
      backend) is the authority on whether it resolves.

  Treat the output as a discovery aid, not an allow-list. To confirm what a
  given credential can reach, consult the agent's own account-scoped model
  listing.
```

### ah agent workspace prepare

> **Removed — use [`ah branch create`](snapshot.md#ah-branch).**

`ah agent workspace prepare` has been superseded by the provider-agnostic
[`ah branch create`](snapshot.md#ah-branch), which offers every capability the old command
did (provider selection, working-copy mode, `--cwd`, `--task-id`, `--json`, and
the `exec_path` + `cleanup_token` output contract). All former callers — task
managers, and the daemon's `PrepareWorkspace` control-plane RPC — migrate to
`ah branch create`.

Migration mapping (the JSON output contract is unchanged except for an added
`branch_id`, so scripts keep working after swapping the command name):

| Old (`ah agent workspace prepare …`)                                               | New (`ah branch create …`)        |
| ---------------------------------------------------------------------------------- | --------------------------------- |
| `ah agent workspace prepare`                                                       | `ah branch create`                |
| `--json`                                                                           | `--json`                          |
| `--fs-snapshots <P>`                                                               | `--fs-snapshots <P>`              |
| `--working-copy <M>`                                                               | `--working-copy <M>`              |
| `--cwd <PATH>`                                                                     | `--cwd <PATH>`                    |
| `--task-id <ID>`                                                                   | `--task-id <ID>`                  |
| output `exec_path` / `working_copy` / `provider` / `cleanup_token` / `task_branch` | same fields, **plus** `branch_id` |

Two behavioral upgrades come with the move: `ah branch create` records a durable
resource-intent obligation **before** it allocates the workspace (so an
interrupted prepare cannot leak — see
[Task-Resource-Management.md](../Task-Resource-Management.md)), and it runs the
`[branch]` pre/post-create lifecycle hooks (see
[Configuration → `[branch]`](../Configuration.md#branch-section)).

See also: [FS-Snapshots-Overview](../FS-Snapshots/FS-Snapshots-Overview.md) for
provider directory layouts and cleanup-token semantics.

### ah agent instructions — Provisional

```text
ah agent instructions [OPTIONS] [SOURCE-FILE]

DESCRIPTION
  Process a dynamic agent instruction file into the final prompt text, expanding workflow commands (see Workflows.md) and consuming `@agents-setup` directives without printing them.

OPTIONS
  --output <FILE>                 Write processed prompt to FILE (default: stdout)
  --json                          Emit JSON { prompt, diagnostics:[], env:{} }
  --print-diagnostics <yes|no>    Also print diagnostics to stderr (default: yes)
  --cwd <PATH>                    Resolve workflows relative to PATH (default: repo root)

ARGUMENTS
  SOURCE-FILE                     Dynamic instruction file path (default: .agents/dynamic-instructions.md)
```

Behavior:

- Reads the `SOURCE-FILE`, expands lines beginning with `/` using the resolution rules in [Workflows.md](../Workflows.md).
- During processing, `@agents-setup` lines set environment variables for the session but are not included in the output prompt text.
- Search path for workflow commands prepends `.agents/workflows` (if present) to the system `PATH`, so any executable in `PATH` is valid; `.agents/workflows` has highest priority.
- If no executable for `/name` is found, include fallback contents of `.agents/workflows/name.txt` when present.
- Prints the final prompt to stdout by default or writes to `--output`.

JSON output and exit codes:

- `--json` emits `{ prompt: <string>, diagnostics: [<string>...], env: { KEY: VALUE } }`.
- Non‑zero exit on I/O errors; workflow command failures are reported in diagnostics but do not abort unless the executable is missing and no `.txt` fallback exists.

Notes:

- Useful for manual testing and editor shebang usage. Example shebang: `#!/usr/bin/env ah agent instructions`.
- Linking per‑agent instruction file paths is handled by `ah repo instructions link`.
- Status: spec-only in the current CLI. Repo instruction creation/linking is also provisional until the `ah repo instructions` command group is implemented.

### ah agent starting-cloud-task — Provisional

```text
ah agent starting-cloud-task [OPTIONS]

DESCRIPTION
  Record a task description and optionally create a new branch. On an existing agent branch, append as a follow-up task; otherwise requires --branch-name to create a new agent branch. Used by cloud agents at task start.

OPTIONS
  --task-description <DESC>   Record the given task description
  --branch-name <NAME>        Name to use for the task description file
```

Status: documented for cloud-agent bootstrap, but not implemented in the current CLI.

### ah agent network get-keys — Provisional

```text
ah agent network get-keys [OPTIONS]

DESCRIPTION
  Request session connectivity credentials.

OPTIONS
  --provider <netbird|tailscale|auto>   Connectivity provider
  --tag <name>                          Tag for the connection
```

Status: documented for session connectivity diagnostics, but not implemented in the current CLI.

### ah agent relay tail — Provisional

```text
ah agent relay tail --session <ID> --host <NAME> [OPTIONS]

DESCRIPTION
  Relay utilities (fallback).

OPTIONS
  --session <ID>                 Session identifier (required)
  --host <NAME>                  Host name (required)
  --stream <stdout|stderr|status>
                                 Stream to tail (default: stdout)
```

### ah agent relay send — Provisional

```text
ah agent relay send --session <ID> --host <NAME> --control <JSON>

DESCRIPTION
  Send relay control payloads (fallback).
```

Status: relay tail/send are documented fallback diagnostics, but not implemented in the current CLI.

### ah agent fs status

```text
ah agent fs status [OPTIONS]

DESCRIPTION
  Run filesystem detection and report capabilities, provider selection, and mount point information for the current working directory or specified path.

OPTIONS
  --path <PATH>         Path to analyze (default: current working directory)
  --json                Emit machine-readable JSON output
  --verbose             Include detailed capability information
  --detect-only         Only perform detection without provider selection

GLOBAL OPTIONS
  --fs-snapshots <KIND> Report on this provider specifically instead of
                        auto-detecting. `auto` (the default) is unchanged.

ARGUMENTS
  PATH                  Optional path to analyze filesystem capabilities
```

Behavior:

- **Repository Selection**: Selects the working directory through the standard [Repository Selection](../CLI-Repository-Selection.md) logic.
- **FS Snapshots Provider Selection**: Applies the standard [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md) algorithm with the repository root to select a provider.
- **Mount Point Info**: Displays mount point details, dataset names, and filesystem-specific metadata
- **Provider Specific Details**: Each provider can contribute additional details to the output.
- **JSON Output**: When --json is specified, provides structured output for programmatic use including provider scores and capability flags

JSON output schema (example):

```json
{
  "path": "/home/user/work/project",
  "filesystem_type": "zfs",
  "mount_point": "/pool/dataset",
  "requested": "zfs",
  "selected": {
    "name": "Zfs",
    "capabilities": { "score": 90, "supports_cow_overlay": true },
    "detection_notes": ["Using ZFS dataset: pool/dataset"]
  },
  "providers": [
    {
      "name": "AgentHarborFs",
      "capabilities": { "score": 5, "supports_cow_overlay": true },
      "detection_notes": ["AgentHarborFS FUSE mount unavailable for ..."]
    },
    {
      "name": "Zfs",
      "capabilities": { "score": 90, "supports_cow_overlay": true },
      "detection_notes": ["Using ZFS dataset: pool/dataset"]
    }
  ],
  "agentharborfs": {
    "name": "AgentHarborFs",
    "capabilities": { "score": 5, "supports_cow_overlay": true },
    "detection_notes": ["AgentHarborFS FUSE mount unavailable for ..."]
  }
}
```

`requested` is omitted when selection was left to auto-detection. `providers`
lists every probed provider in selection order. On failure the object is
replaced by `{ "path", "filesystem_type", "mount_point", "requested", "error",
"providers" }` with a non-zero exit, and carries no `selected` key.

Implementation notes:

- MUST call `ah_fs_snapshots::provider_for(path)` for provider detection and capability scoring when selection is left to auto-detection. `ah_fs_snapshots::provider_for_kind(path, Auto)` satisfies this by delegating to `provider_for`; a named `--fs-snapshots` kind is resolved through `provider_for_kind` so it is honoured rather than overridden.
- MUST report the capabilities of every probed provider via `ah_fs_snapshots::probe_all_providers(path)`, which preserves the notes `provider_for` discards.
- Errors MUST be descriptive (e.g., invalid path, permission denied); `--json` mode emits `{ "error": "..." }` with non‑zero exit.

Examples:

```bash
ah agent fs status --json
ah agent fs status --path . --verbose
```

Exit codes:

- 0 success; non‑zero on detection errors (invalid path, permissions) or internal errors.

```
ah agent fs init-session [OPTIONS]
```

The `init-session` command was present in earlier versions of the CLI, but it was removed.
All remaining references to it in the code or elsewhere in this spec should be removed.

### ah agent followers accept-connections

```text
ah agent followers accept-connections --session <ID> [OPTIONS]

DESCRIPTION
  Initiate and wait for follower acknowledgements; prints per-host status.

OPTIONS
  --hosts <list>            List of hosts to handshake with
  --timeout <sec>           Timeout in seconds
```

### ah agent followers list

```text
ah agent followers list

DESCRIPTION
  List configured follower hosts and tags (diagnostics; same data as GET /api/v1/followers when in REST mode).
```

### ah agent followers sync-fence

```text
ah agent followers sync-fence [OPTIONS]

DESCRIPTION
  Perform a synchronization fence ensuring followers match the leader snapshot before execution; emits per-host status.

OPTIONS
  --timeout <sec>             Timeout in seconds
  --tag <k=v>                 Tag filter
  --host <name>               Host filter
  --all                       Apply to all followers
```

### ah agent followers run

```text
ah agent followers run [OPTIONS] [--] <COMMAND> [ARGS...]

DESCRIPTION
  Run a command on selected followers (multi‑OS fleet execution).

OPTIONS
  --tag <k=v>                 Tag filter
  --host <name>               Host filter
  --all                       Apply to all followers

ARGUMENTS
  COMMAND                     Command to run on followers
  ARGS                        Arguments for the command
```

Execution model:

- These `ah agent` subcommands execute on the leader for the session and fan out to followers over SSH (via HTTP CONNECT, with optional client‑side relay in hybrid fleets). The REST service never connects to followers; it only receives events for observability.
- For remote sessions, prefer: `ssh <leader> -- ah agent ...` so execution remains leader‑local.

### ah agent record

```text
ah agent record [OPTIONS] [--] <COMMAND> [ARGS...]
ah agent record export <SESSION_ID> --include-snapshot <none|slim|full> --out <FILE> [--remote-server <URL>]
ah agent record import <FILE.ahr> [--remote-server <URL>]

DESCRIPTION
  Record terminal output of any command with byte-perfect fidelity. Captures PTY output, resize events, and timing for replay/analysis. Provides real-time snapshot detection for UI interaction. Used internally by `ah agent start` for session recording.

OPTIONS
  -o, --out-file <FILE>      Output .ahr file path (no file created if omitted)
  --rows <N>                 Terminal rows (attempts to resize; default: current size)
  --cols <N>                 Terminal columns (attempts to resize; default: current size)
  --brotli-q <0-11>          Brotli compression quality (default: 4)
  --headless                 Run without live viewer UI
  --env <KEY=VALUE>          Environment variable to set (repeatable)
  --task-manager-socket <PATH> Path to task manager socket for event streaming/coordination

ARGUMENTS
  COMMAND                    Command to execute and record
  ARGS                       Arguments for the command
```

The live viewer gives the recorded command's terminal its whole width and
draws nothing beside it. `--gutter <left|right|none>` and `--line-numbers`,
which placed a column of snapshot indicators there, are retired: they are
still accepted, so existing launch lines keep parsing, and are ignored, and
the help no longer lists them. A moment is reached by navigating to it, which
shows the agent's screen as it was then
([`ah-agent-record.md`](../ah-agent-record.md) §3, §6.0.1).

`record export` and `record import` are compatibility subcommands recognized
before launching the historical `record <COMMAND>` path. A command literally
named `export` or `import` should be invoked through a wrapper or absolute path
to avoid that reserved-word dispatch.

Snapshot-carrying export modes:

- `--include-snapshot=none` preserves the default non-snapshot export behavior.
- `--include-snapshot=slim` writes AgentHarborFS `SNAPSHOT_MANIFEST`,
  `SNAPSHOT_BLOB`, and `SNAPSHOT_INDEX` AHR records for the selected/latest
  session AgentHarborFS branch or snapshot. Slim mode carries only VCS-tracked dirty
  or modified blobs after `.gitignore` and generated/cache exclusions
  (`target/`, `node_modules/`, `.cache/`, `__pycache__/`, etc.). The manifest
  still exposes omitted paths; reads of omitted blobs after import report a
  fetch-needed/offline error if the source host is unavailable.
- `--include-snapshot=full` writes the same manifest/blob/index record types,
  but carries every file and symlink blob referenced by the manifest, including
  generated or default-excluded paths such as `target/` and `node_modules/`.
  Full exports are self-contained for offline import and write blob records
  incrementally as they are fetched so the exporter does not collect the entire
  workspace payload in memory before writing.

`record import` uploads an AHR to the local/remote daemon and returns the
read-only AgentHarborFS import mount path. Snapshot-carrying imports consult the
embedded `SNAPSHOT_INDEX` to load carried blobs by hash and expose index
evidence through imported branch status.

BEHAVIOR:

- **Terminal Resizing**: When `--rows` and `--cols` are specified, attempts to resize the current terminal window using xterm-compatible Window Ops escape sequences. This works on most modern terminals but may be disabled in some configurations or unsupported on certain terminal multiplexers.
- **Output File**: When `--out-file` is not specified, no recording file is created. The command still runs and displays output normally, but no .ahr file is saved.
- **IPC Integration**: Always starts an IPC server for external snapshot notifications from filesystem snapshot commands, enabling real-time UI interaction and task creation from snapshots even when no output file is saved.
- **Task Manager Socket**: When `--task-manager-socket` is specified, the recorder connects to this socket to stream events back to the task manager for real-time UI updates and coordination. The socket path follows OS-specific conventions:
  - Linux: `$XDG_RUNTIME_DIR/ah/task-manager.sock` (or `/tmp/ah/task-manager.sock` if `XDG_RUNTIME_DIR` is not set)
  - macOS: `$TMPDIR/ah/task-manager.sock` (or `/tmp/ah/task-manager.sock` if `TMPDIR` is not set)
  - Other Unix systems: `/tmp/ah/task-manager.sock`
- **Recorder IPC Socket**: For communication with `ah agent fs snapshot` commands, a temporary IPC socket is created in a temporary directory with the name `recorder.sock` and exposed via the `AH_RECORDER_IPC_SOCKET` environment variable.
- **Non-interactive sessions**: a recording the launcher marks unattended — `ah agent start --non-interactive`, carried here as the hidden `--non-interactive`, or a CI environment variable — launches its command with the proactive non-interactive defaults, so every command the agent then runs inherits them: `GIT_TERMINAL_PROMPT=0`, `DEBIAN_FRONTEND=noninteractive`, `PIP_NO_INPUT=1`, `NPM_CONFIG_YES=true` and the rest of the table in [Agent-Anti-Halting.md § Proactive Non-Interactive Defaults](../Agent-Anti-Halting.md#proactive-non-interactive-defaults), plus the recorded command's own prompt-suppressing flags. A value or flag the caller wrote is never overridden, and `--headless` does not imply it: that is about the live viewer, not about whether a person is there.
- **Exit status**: 0 when the recorded command exits 0; 1, with `Process exited with non-zero status: N` on stderr, when it exits non-zero; and `128 + N` when the recorder was asked to stop the run with signal `N` over its task-manager connection (`ah session stop`: 143), whatever the command then exited with ([REC-AREQ1](#rec-areq1-a-recorder-asked-to-stop-its-run-exits-as-interrupted-with-the-stop-signals-conventional-code-statusapproved), operator decision of 2026-11-17).

### ah show-sandbox-execution

```text
ah show-sandbox-execution <COMMAND> [--id <EXECUTION_ID>] [--session <SESSION_ID|AHR>]
                          [--session-socket <PATH>] [--follow]

DESCRIPTION
 Attach to a running recorder session socket and stream output (PTY + piped stdout/stderr) for a single execution. Replays backlog first, then follows live output. Keystrokes are forwarded back to the underlying PTY so you can answer prompts (e.g., sudo). Intended for IDE/TUI follower panes and ACP `terminal/create` follower flows.

OPTIONS

- `--id <EXECUTION_ID>`: Optional execution identifier for telemetry and downstream correlation.
- `--session <SESSION_ID|AHR>`: Optional session identifier (or .ahr path when replaying offline) for telemetry/UX hints.
- `--session-socket <PATH>`: Path to the Unix domain session socket exposed by `ah agent record --passthrough --session-socket ...`. When omitted, falls back to `AH_CMDTRACE_SESSION_SOCKET` (required for live attach).

ARGUMENTS

- `COMMAND`: Original command string being followed (display only; does not spawn a new process).
```

NOTES

- The tool expects an already running recorder session socket; it does not start or manage the recorded command. Use `ah agent record --passthrough --session-socket …` or the ACP gateway’s standard `terminal/create` follower request (which carries the socket path) to obtain it.
- The follower prints terminal output verbatim (UTF-8) and ignores resize hints unless a session socket provides them. If the socket closes, the follower exits after flushing any remaining backlog.

### ah agent follow-cloud-task

```text
ah agent follow-cloud-task [OPTIONS] <TASK_ID>

DESCRIPTION
  Monitor cloud agent execution by translating live browser output to terminal display. Enables TUI monitoring of cloud agents.

OPTIONS
  --browser-profile <NAME>    Browser profile for monitoring
  --refresh-interval <SEC>    Output refresh interval (default: 5)
  --output-format <text|json> Output format for monitoring data

ARGUMENTS
  TASK_ID                     Cloud task ID to monitor
```

### ah agent follow-remote-task — Provisional

```text
ah agent follow-remote-task [OPTIONS] <TASK_ID>

DESCRIPTION
  Monitor remote task execution by connecting to server SSE events and translating them into terminal output.

OPTIONS
  --remote-server <NAME|URL>   Remote server to connect to (uses configured server if not specified)
  --output-format <text|json>  Output format for monitoring data (default: text)
  --retry-interval <SEC>       Interval between reconnection attempts (default: 5)

ARGUMENTS
  TASK_ID                      Remote task ID to monitor
```

Status: spec-only in the current CLI. Use REST-backed task/session monitoring commands or `ah agent follow-cloud-task` for the implemented cloud-browser monitor.

### ah agent ask-expert

```text
ah agent ask-expert [OPTIONS]

DESCRIPTION
  Submit a research brief via stdin to an AI chat service and return expert
  feedback on stdout. Used by the research agent in Long-Horizon Task Execution
  workflows when the implementation agent is stuck and needs external help.

  The command reads the research brief from stdin, submits it to the specified
  AI service using browser automation, and outputs the response to stdout. This
  enables pipeline integration with other tools.

  Supported chat services:
  - chatgpt: OpenAI ChatGPT (default)
  - claude: Anthropic Claude
  - gemini: Google Gemini
  - grok: X.AI Grok

OPTIONS
  --service <SERVICE>         Chat service to query (chatgpt, claude, gemini, grok)
                              Overrides AGENT_RESEARCH_SERVICE env var and config file.
                              Default: chatgpt
  --browser-profile <NAME>    Browser profile for authentication
                              Overrides AGENT_RESEARCH_PROFILE/AGENT_BROWSER_PROFILE
                              env vars and config file.
  --timeout <SECONDS>         Response timeout in seconds
                              Overrides AGENT_RESEARCH_TIMEOUT env var and config file.
                              Default: 300
  --stream                    Stream response tokens as they arrive to stderr
                              while still outputting complete response to stdout.
                              Overrides AGENT_RESEARCH_STREAM env var and config file.
  --deep-research             Enable deep research mode. The chat service performs
                              more thorough research with multi-step web searches
                              before responding. Supported by ChatGPT and Gemini.
                              Note: Takes significantly longer than normal queries.
                              Overrides AGENT_RESEARCH_DEEP_RESEARCH env var
                              and config file.

ARGUMENTS
  None. Research brief is read from stdin.

EXAMPLES
  # Submit research brief and capture response
  echo "How do I implement OAuth2 PKCE flow in Rust?" | ah agent ask-expert --service chatgpt > response.txt

  # Use with specific browser profile
  cat research-brief.md | ah agent ask-expert --browser-profile research-agent --service gemini

  # Stream progress to stderr while capturing full response
  ah agent ask-expert --service claude --stream < brief.txt > answer.md

  # Use deep research mode for thorough multi-step web research
  echo "What are the latest AI developments?" | ah agent ask-expert --service chatgpt --deep-research

  # Use environment variables for defaults
  export AGENT_RESEARCH_SERVICE=claude
  export AGENT_RESEARCH_STREAM=true
  echo "..." | ah agent ask-expert

CONFIGURATION
  Default values can be configured in ah.toml or ~/.config/agent-harbor/config.toml:

  [research]
  service = "chatgpt"
  browser-profile = "research-agent"
  timeout = 300
  stream = false
  deep-research = false

  Configuration precedence (highest to lowest):
  1. CLI arguments
  2. Environment variables
  3. Configuration file
  4. Built-in defaults

ENVIRONMENT VARIABLES
  AGENT_RESEARCH_SERVICE            Default chat service (chatgpt, claude, gemini, grok)
  AGENT_RESEARCH_PROFILE            Browser profile name for authentication
  AGENT_BROWSER_PROFILE             Fallback browser profile if AGENT_RESEARCH_PROFILE
                                    is not set
  AGENT_RESEARCH_TIMEOUT            Request timeout in seconds
  AGENT_RESEARCH_STREAM             Enable streaming output ("true" or "false")
  AGENT_RESEARCH_DEEP_RESEARCH      Enable deep research mode ("true" or "false")

NOTES
  - Uses browser automation with an agent-owned browser profile (see browser
    profiles). On Linux, authentication errors can trigger one managed
    interactive-login reacquisition pass before the request fails. On macOS M8,
    the same recovery path now includes browser survey + best-effort session
    import, but not yet interactive login surfacing.
  - Browser automation always uses the Electron automation browser for request
    execution. Deprecated browser-executable CLI/config/env overrides are
    ignored.
  - Input is read from stdin until EOF
  - Output is written to stdout (use --stream to show progress on stderr)
  - Exit code 0 on success, non-zero on failure
  - Designed for programmatic integration with research workflows
  - Deep research mode is only supported by ChatGPT and Gemini
```

### ah agent branch

> **`ah branch` vs `ah agent branch`.** [`ah branch`](snapshot.md#ah-branch) is the
> provider-agnostic, script-first surface for provisioning and managing branches
> across **any** snapshot provider (and, with `--remote-server`, on a server) —
> prefer it for task-manager/automation use and for non-AgentHarborFS providers.
> `ah agent branch` is the interactive, **AgentHarborFS-specific** convenience that
> _enters_ a branch shell by default and is tuned for hands-on local use. Both
> create branches through the same resource-intent ledger, both honor the
> `[branch]` lifecycle hooks, and both stack with `ah sandbox`.

```text
ah agent branch [SUBCOMMAND] [OPTIONS]

DESCRIPTION
  Interactive branch management for AgentHarborFS filesystem branches. Creates,
  enters, lists, and deletes branches. When invoked without a subcommand,
  opens an interactive fuzzy selector to choose and enter an existing branch.

  Branches provide isolated filesystem views (copy-on-write overlays) for
  agent coding sessions. They are stackable with `ah sandbox` — enter
  a branch first, then launch a sandbox inside the branch shell for full
  process + filesystem isolation.

SUBCOMMANDS
  create    Create a new branch and optionally enter it
  enter     Enter an existing branch (fuzzy select if no ID given)
  list      List active branches
  delete    Delete a branch and reclaim its storage

GLOBAL OPTIONS
  --mount <PATH>     AgentHarborFS mount point (default: $XDG_RUNTIME_DIR/agentharborfs)
```

#### ah agent branch create

```text
ah agent branch create [SNAPSHOT_ID] [OPTIONS]

DESCRIPTION
  Create a new AgentHarborFS branch, optionally from a specific snapshot. If no
  snapshot ID is given, the most recent snapshot is used. By default, enters
  the branch by spawning the user's $SHELL.

OPTIONS
  --name <NAME>              Human-readable name for the branch
  --command <CMD...>         Command to run inside the branch (default: $SHELL)
  --fs-snapshots <TYPE>      Filesystem snapshot provider override (for --dry-run)
  --dry-run                  Report what kind of snapshot would be created without
                             actually creating anything (provider, score, CoW support)
  --no-enter                 Create the branch but don't enter it

ARGUMENTS
  SNAPSHOT_ID                Snapshot ID to branch from (default: most recent)
```

Examples:

```bash
# Create a branch from the latest snapshot and enter it
ah agent branch create --name my-feature

# Dry-run: see which provider would be used
ah agent branch create --dry-run

# Create a branch without entering it
ah agent branch create --no-enter --name experiment
```

Exit codes:

- 0 success (or dry-run report); non-zero on creation errors or missing snapshots.

#### ah agent branch enter

```text
ah agent branch enter [BRANCH] [--] [COMMAND...]

DESCRIPTION
  Enter an existing AgentHarborFS branch. If no branch ID or name is given, opens
  an interactive fuzzy selector. Spawns $SHELL by default, or the specified
  command. Sets the AH_BRANCH_ID environment variable in the spawned process
  for integration with `ah sandbox`.

ARGUMENTS
  BRANCH                     Branch ID or name (opens fuzzy selector if omitted)
  COMMAND                    Command to run (default: $SHELL)
```

Examples:

```bash
# Interactive fuzzy-select a branch
ah agent branch enter

# Enter a specific branch by ID
ah agent branch enter 0000000000000042

# Enter a branch and run a specific command
ah agent branch enter my-feature -- bash -c "make test"
```

Exit codes:

- 0 success; non-zero on branch lookup failure or command exit code propagation.

#### ah agent branch list

```text
ah agent branch list [OPTIONS]

DESCRIPTION
  List all active AgentHarborFS branches.

OPTIONS
  --json                     Emit machine-readable JSON output
```

Examples:

```bash
ah agent branch list
ah agent branch list --json
```

Exit codes:

- 0 success; non-zero on communication errors with the AgentHarborFS daemon.

#### ah agent branch delete

```text
ah agent branch delete [BRANCH] [OPTIONS]

DESCRIPTION
  Delete an AgentHarborFS branch and reclaim its storage. If no branch ID or name
  is given, opens an interactive fuzzy selector. Prompts for confirmation
  unless --yes is given.

OPTIONS
  -f, --force                Force deletion even if branch has bound processes
  -y, --yes                  Skip confirmation prompt

ARGUMENTS
  BRANCH                     Branch ID or name (opens fuzzy selector if omitted)
```

Examples:

```bash
# Interactive deletion with confirmation
ah agent branch delete

# Force-delete a specific branch
ah agent branch delete my-feature --force --yes
```

Exit codes:

- 0 success; non-zero on deletion errors.

#### Stacking with ah sandbox

Branches and sandboxes are designed to be stackable. The recommended workflow is:

1. Enter a branch (provides filesystem isolation via CoW overlay):

   ```bash
   ah agent branch enter my-feature
   ```

2. Inside the branch shell, add process isolation:
   ```bash
   ah sandbox -- bash
   ```

The `ah agent branch enter` command sets the `AH_BRANCH_ID` environment variable. The `ah sandbox` command auto-detects this variable and reuses the branch, enabling seamless stacking without requiring the `--branch` flag explicitly.

- Filesystem (AgentHarborFS) snapshot/branch utilities:
  - `ah agent fs status [OPTIONS]` — Run filesystem detection and report capabilities, provider selection, and mount point information.
  - `ah agent fs snapshot [--recorder-socket <PATH>]` — Create a snapshot of the enclosing repository session.

### ah agent fs snapshot

```text
ah agent fs snapshot [OPTIONS]

DESCRIPTION
  Create a filesystem snapshot at the current state using the detected snapshot provider. During agent recording sessions, coordinates snapshot creation with the recorder via IPC. This is the command agent snapshot hooks run; it takes a snapshot only when snapshots were opted into.

OPTIONS
  --recorder-socket <PATH>    IPC socket path for recorder notification (optional)
  --fs-snapshots <PROVIDER>   (global) Take a snapshot with this provider;
                              `disable` takes none
  --label <LABEL>             User-visible snapshot label (optional)
  --activity <awaiting-input|resumed>
                              Only notify the recorder of a turn boundary;
                              never snapshots
```

Behavior:

- **Opt-in**: Continuous snapshots are off by default. The command takes a snapshot only when its own `--fs-snapshots` names a value other than `disable`; otherwise when the launch's `AH_CONTINUOUS_SNAPSHOTS` is `on` (`off` takes nothing, whatever else is set); otherwise when a sandbox context, a branch's `AH_SNAPSHOT_PROVIDER` or the `fs-snapshots` configuration key names a provider. Otherwise it takes nothing, says why on stderr, and exits 0 ([FS-Snapshots-Overview.md § Continuous snapshots are opt-in](../FS-Snapshots/FS-Snapshots-Overview.md#continuous-snapshots-are-opt-in))
- **Repository Selection**: Uses standard [Repository Selection](../CLI-Repository-Selection.md) logic
- **Provider Selection**: Applies [FS Snapshot Provider Selection](../CLI-FS-Snapshot-Provider-Selection.md) algorithm
- **Snapshot Creation**: Creates filesystem snapshot using the selected provider
- **Recorder Coordination**: When --recorder-socket is provided, notifies the recorder process via Unix domain socket (TCP on Windows) using length-prefixed SSZ protocol before creating the snapshot

Implementation notes:

- When --recorder-socket is specified, MUST notify the recorder via length-prefixed SSZ protocol over Unix domain socket (TCP on Windows) before creating the snapshot
- Errors MUST be descriptive and include provider-specific error information

Examples:

```bash
# Create a snapshot with an explicitly named provider
ah agent fs snapshot --fs-snapshots git

# Create snapshot for recorder coordination during agent recording
ah agent fs snapshot --recorder-socket /tmp/recorder.sock
```

Exit codes:

- 0 success; non‑zero on snapshot creation errors, provider selection failures, or IPC communication errors.
  - `ah agent fs snapshots <SESSION_ID>` — List snapshots created in a particular agent coding session.
  - `ah agent fs branch create <SNAPSHOT_ID> [--name <NAME>]` — Create a writable branch from a snapshot.
  - `ah agent fs branch bind <BRANCH_ID>` — Bind the current (or specified) process to the branch view.
  - `ah agent fs branch exec <BRANCH_ID> -- <COMMAND> [ARGS...]` — Bind then exec a command within the branch context.

TODO: Use the consistent style used in the rest of the document when describing the commands above.

---

[← Back to CLI Overview](README.md)
