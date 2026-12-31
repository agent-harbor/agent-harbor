# Local Sandboxing on macOS

<!-- cspell:ignore MACSB RMODE TIOCGETA TIOCSETA TIOCSETAW TIOCSETAF TIOCDRAIN TIOCGETD TIOCGPGRP TIOCSPGRP FIONREAD TIOCEXCL -->
<!-- cspell:words runquota runquotad RUNQUOTA -->

## Implementation Status

- Status: Implemented (`✓`)
- Seatbelt SBPL Profile Generator: `✓` ([`crates/ah-sandbox-macos/src/lib.rs`](../../crates/ah-sandbox-macos/src/lib.rs))
- Path Policy Compiler: `✓` ([`crates/ah-sandbox/src/path_policy_builder.rs`](../../crates/ah-sandbox/src/path_policy_builder.rs))
- CLI Interface (`ah sandbox`): `✓` ([`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs), [`specs/CLI/sandbox.md`](../CLI/sandbox.md))
- AgentHarborFS FSKit / Interpose Mounts: `✓` ([`crates/agentharborfs-fskit-host`](../../crates/agentharborfs-fskit-host))
- Private temporary directory per launch (MACSB-REQ1): `✓` for `ah <agent>` and both approaches of `ah sandbox` ([`crates/ah-core/src/launch_temp_dir.rs`](../../crates/ah-core/src/launch_temp_dir.rs); the chroot approach's placement is `launch_private_temp_dir` in [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs))
- Capture listener and model egress under the network-denied default (MACSB-REQ2): `✓` for `ah <agent>` ([`crates/ah-sandbox-macos/src/lib.rs`](../../crates/ah-sandbox-macos/src/lib.rs) `loopback_allow_rules`, [`crates/ah-cli/src/agent/model_egress.rs`](../../crates/ah-cli/src/agent/model_egress.rs)); `ah sandbox` keeps the plain `(deny network*)`
- `~/Library/Logs` read-write (MACSB-REQ3): `✓` for `ah <agent>` and `ah sandbox` approach 2 (`configure_macos_launcher` in [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs)); ☐ for the chroot approach, whose view does not hold the host's logs ([issue](../../issues/2026-11-18-the-chroot-approach-of-ah-sandbox-on-macos-does-not-reach-the-hosts-library-logs.org)); closed by [MACSB-REQ4](#macsb-req4-the-chroot-approach-chroots-into-the-whole-filesystem-agentharborfs-fskit-overlay-root-statusapproved) when that is implemented
- Chroot into the whole-filesystem AgentHarborFS (FSKit) overlay root (MACSB-REQ4): ☐ not implemented; approach 1 still chroots into a small staging root; blocked on Background Process Packaging BPP-M4 delivering the signed app with its FSKit extension (2026-11-23)
- The workload's own terminal modes (MACSB-REQ5, proposed; implemented ahead of approval as the fix for the [issue](../../issues/2026-12-07-a-recorded-claude-codes-terminal-turns-canonical-with-echo-mid-session-so-mouse-reports-show-as-text-and-keys-never-reach-it.org)): `✓` for `ah <agent>` and `ah sandbox` approach 2 (`allow_inherited_terminal` in [`crates/ah-macos-launcher/src/lib.rs`](../../crates/ah-macos-launcher/src/lib.rs), called by `configure_macos_launcher`); ☐ for approach 1's root daemon launch
- Agent Harbor's own state hidden (§5.2): `✓` for `ah <agent>` and both approaches of `ah sandbox` (read and write denied, ancestors pinned against renaming: [`crates/ah-sandbox-macos/src/lib.rs`](../../crates/ah-sandbox-macos/src/lib.rs) `rename_pins_for_hidden_subpaths`; the `ah <agent>` set is `agent_harbor_hidden_state_paths` in [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs)); the notification channel's hook, proxy-note and monitor endpoints are bound for `ah <agent>` only

---

## Requirements

Namespace `MACSB`.

### MACSB-REQ1: Each sandboxed launch has a private temporary directory `[status:approved]`

✓ Implemented for `ah <agent>` and for both approaches of `ah sandbox`
(Seatbelt approach 2, and the chroot approach 1 since 2026-11-13). Operator
decision of 2026-11-11, taking option (b) of "Decision needed (2026-11-08)",
item 2, in
`issues/2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session.org`.

Under the macOS default sandbox (`ah <agent>` and `ah sandbox`, Seatbelt
approach 2 and the chroot approach alike), every launch gets a temporary
directory of its own, and `TMPDIR`, `TMP` and `TEMP` in the workload's
environment name it. The sandbox profile grants the workload writes there.
No other launch, sandboxed or not, sees the directory or its entries, and the
workload's temporary files do not depend on the temporary directory of the
process that launched it. The directory goes away with the launch.

Rationale: the launching process's `$TMPDIR` is arbitrary (the test suite on
macOS uses `/Users/Shared/.aht-<hash>/run-<pid>`), so a profile that granted it
would grant whatever a user's `TMPDIR` happens to be, and one that did not
left the workload unable to write its temporary files. A private directory
per launch is what the Linux sandbox (private `/tmp`,
[Local-Sandboxing-on-Linux.md](Local-Sandboxing-on-Linux.md)) and the Windows
sandbox (the session's temporary directory,
[Local-Sandboxing-on-Windows.md](Local-Sandboxing-on-Windows.md)) already
give, and it is where the request capture wrapper keeps its own files
([LLM-Request-Capture.md](../LLM-Request-Capture.md), LRC-REQ6).

Observed when it holds: two concurrent sandboxed launches each report a
different `TMPDIR`; a file one creates there is absent from the other's and
from the host's view while both run; a default sandboxed `ah claude` launch
whose parent `TMPDIR` lies outside `/tmp`, `/private/tmp` and `/var/folders`
writes its temporary files without a Seatbelt `deny(1) file-write*`; and
nothing of the directory remains after the launch exits.

How it is implemented
([`ah_core::launch_temp_dir::PrivateLaunchTempDir`](../../crates/ah-core/src/launch_temp_dir.rs)):

- **Where.** In this user's own temporary root,
  `confstr(_CS_DARWIN_USER_TEMP_DIR)` (`/var/folders/…/T/`), which the system
  creates for this user alone and which does not read `TMPDIR`. The
  directory is new, named `ah-launch-<launcher pid>-<random>`, has mode
  `0700` and is owned by this user; the launch refuses to start when it
  cannot create one so (a root not owned by this user or by root, a
  directory that does not come out `0700`).
- **Environment.** `TMPDIR`, `TMP` and `TEMP` name it (its canonical
  `/private/var/folders/…` path, the one Seatbelt matches), set after the
  agent's and every wrapper's own environment so nothing names another
  temporary directory.
- **Profile.** The profile grants the directory by its own path: writes, and
  `exec` of what the workload puts there (Codex runs its `apply_patch` helper
  from a temporary directory). The launching process's `TMPDIR` is not
  granted, whatever it is.
- **Lifetime.** The launcher runs the workload as its child under the same
  profile (`sandbox-exec -p`, as for a launch-owned Git worktree, §13),
  forwards `SIGHUP`/`SIGTERM` to it, waits, removes the directory with
  everything in it (a directory the workload made read-only included;
  symbolic links are removed, never followed), and exits with the workload's
  status (`128+N` for a workload killed by signal `N`). A launch that fails
  before the workload starts removes it too. Only a launcher that is itself
  killed leaves its directory behind, in the user's temporary root, which
  macOS cleans periodically.
- **Under the chroot approach** (approach 1 of `ah sandbox`, the root
  daemon's `chroot(2)`), a chrooted workload sees only what the chroot root
  holds, so the directory is made in that root's own `tmp/` (the launch's
  staging root, `/tmp/ah-sandbox-chroot/sandbox-<pid>/tmp/`, which no other
  launch's chroot contains): a new `0700` directory owned by this user, under
  a `tmp/` that must be this user's or root's. The workload the daemon starts
  in the chroot is told its path there, `/tmp/ah-launch-…`; a launch the
  local launcher runs instead (the daemon is unavailable and this process
  cannot `chroot`) is told the host path. The profile grants both. The
  launcher removes the directory when the command ends, except when it
  `exec`s the command in a chroot of its own (the CLI itself running as
  root), where the directory stays in the staging root.

What it does not do: the profile still grants writes to the shared system
temporary roots (`/tmp`, `/private/tmp`, `/var/folders`) and reads of `/`, so
another sandboxed launch of the same user that looks for the directory can
list and write it; the directory is private against other users, against
every launch that uses its own `TMPDIR`, and from the launcher's own
`TMPDIR`. Narrowing those grants is a separate change to §5.1.

### MACSB-REQ2: The network-denied default mirrors Linux's model egress allowance `[status:approved]`

✓ Implemented for `ah <agent>`. Operator decision of 2026-11-12 ("Mirror
Linux"), settling "Decision needed (2026-11-12): the capture wrapper's
loopback listener and the agent's model egress under Seatbelt" in
`issues/2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session.org`.

Under the macOS default sandbox with the network not allowed (the default),
the request capture wrapper serves its MITM listener on loopback, and the
profile lets the workload connect to that listener and outbound to the
agent's model endpoint(s), as the Linux sandbox's egress firewall admits them (EG3, [Egress-Broker.md](Egress-Broker.md) § "Base
allowlist: the agent's own LLM endpoint is always included"). Every other
network operation stays denied. `--allow-network` is unchanged.

_Note, 2026-12-30:_ the network is on by default since [the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on) (☐ the
code still has it off). This requirement holds for every launch without it.

Rationale: without it a default sandboxed `ah claude` cannot reach its model
at all on macOS, captured or not, while the same launch works on Linux; and
opening the network would give up the egress-off default (§7.1) for every
host when only the model's is needed.

Observed when it holds: a default sandboxed captured launch starts its
capture wrapper (no `deny(1) network-bind` for `127.0.0.1`) and the agent
reaches it; an agent pointed at a loopback model endpoint connects to it and
is refused (`EPERM`) another loopback port with a live listener, any remote
address, and every bind; an agent with a remote model endpoint reaches that
host and no other.

How it is implemented. Seatbelt cannot name a remote host: a `remote ip` or
`local ip` filter accepts only `localhost` or `*` as its host, and a profile
naming an address is rejected with `host must be * or localhost in network
address` (measured on macOS 26 with `sandbox-exec`; `remote tcp` behaves the
same). A per-host allowlist in the profile is therefore impossible, and
`(remote tcp "*:443")` would admit every HTTPS host. So:

- **No listening.** The profile admits no `bind(2)`. Seatbelt cannot confine
  one to loopback: `(local ip "localhost:*")` also matches the wildcard
  address, so a profile with `(allow network-bind (local ip "localhost:*"))`
  and the matching `network-inbound` rule lets the workload bind `0.0.0.0`
  or `::` and accept connections arriving on any interface (measured on
  macOS 26.5: such a listener accepted a connection to the host's LAN
  address). That would be an inbound channel from the network, which the
  Linux namespace never offers. The capture wrapper's MITM listener is
  therefore bound by `ah`, outside the profile, on `127.0.0.1`, and handed to
  the wrapper as an inherited descriptor (`raw-tls-mitm-launch --listen-fd`,
  which checks that it is a stream socket bound to a loopback address and
  marks it close-on-exec so the agent does not inherit it); `accept(2)` on an
  inherited listener needs no rule, while `listen(2)` inside the profile is
  refused like `bind(2)`. `ah` holds the socket until the agent
  ends, so the port the profile names is never free for another process to
  take.
- **Loopback endpoints by port.** Outbound TCP is allowed only to named
  loopback ports, `(allow network-outbound (remote ip "localhost:N"))`, one
  per port (`ah_sandbox_macos::loopback_allow_rules`): the capture wrapper's
  listener, each model endpoint on loopback (a local LLM proxy, a test's
  stand-in), and the relay below. A port the SDS5 carve-out denies is never
  allowed.
- **Remote endpoints through a host-side relay.** `ah`, which runs the agent
  as its child outside the profile (MACSB-REQ1, "Lifetime"), runs an HTTP
  `CONNECT` relay on a loopback port for as long as the agent runs
  ([`ModelEgressRelay`](../../crates/ah-cli/src/agent/model_egress.rs)). It
  opens a tunnel only to a model endpoint's `host:port`, compared by name,
  resolving the name on the host side for each tunnel (so it follows DNS
  rotation as EG3's in-namespace resolver does), and answers everything else
  `403`. The comparison is of the normalised name (lowercase, no trailing
  dot, no IPv6 brackets) and port, so an IP literal is admitted only if the
  endpoint URL names that literal. An address the name resolves to that is
  on this host (loopback or unspecified) is not dialled: from the relay,
  outside the profile, it would be a host service, where on Linux it would be
  the namespace's own loopback. The workload is given it as `HTTPS_PROXY`/`ALL_PROXY` (both
  spellings), with loopback in `NO_PROXY`; the capture wrapper's upstream
  client and the agents honour these. The workload therefore needs no DNS
  and no non-loopback socket for its model traffic. In a captured launch the
  relay is the wrapper's alone: the wrapper clears the four proxy variables
  for the agent (before any of its own `--child-env-template`s, so an agent
  that reaches the MITM through them, such as Codex, keeps those), because an
  agent that honours them would otherwise tunnel to its provider past the
  capture. A captured agent that connects to the relay deliberately still
  reaches only the model hosts, as one that bypasses the connect redirection
  does on Linux.
- **Who can use the relay.** It accepts any local connection, with no
  token: any process of any user on the host can open a tunnel through it,
  but only to the launch's model endpoints, which an unsandboxed process can
  reach directly anyway; it grants nothing beyond them. Sandboxed launches
  with their own profiles reach it only if their profile names its port. It
  is a plain `CONNECT` tunnel and sees no request content. Its request head
  is limited to 8 KiB and 30 s, as is the connection to the model host; an
  open tunnel has no deadline and ends when either side closes. It stops
  accepting when the agent ends (tunnels still open then end with their
  connections); a launcher that is killed takes it down with it.
- **Which endpoints.** For a captured launch, the capture wrapper's route
  upstreams and custom backends (the hosts the wrapper connects to; the agent
  itself talks only to the wrapper). Otherwise EG3's source order: an
  explicit endpoint override (`--llm-api`, `--llm-api-proxy-url`, an account
  whose provider sets `api_server`); else the base-URL variables the launch
  sets; else the agent's default provider endpoint.
- **Ordering.** Every carve-out carries a filter, and a filtered rule wins
  over the unfiltered `(deny network*)` in either order (measured on macOS
  26, as for the exact-path AF_UNIX allowances; issue
  `2026-10-26-seatbelt-unix-socket-allowances-are-overridden-by-the-later-network-deny`,
  closed); the builder emits them after the deny anyway.

Differences from Linux that Seatbelt leaves:

- The loopback interface is the host's, not a private one, and Seatbelt
  cannot confine a bind to it, so the workload cannot listen at all (a test
  server, a language server on TCP); it may connect only to the ports named
  above (on Linux the namespace's loopback is the workload's own, wholly
  usable, and the host's is reachable only at named ports).
- A remote model host is reached through the relay's `CONNECT` tunnel, so a
  client that ignores the proxy variables cannot reach it (on Linux it
  connects directly). Plain-HTTP remote endpoints are not relayed (`CONNECT`
  only).
- DNS stays denied (the resolver's Mach service is not reachable from the
  profile), where Linux answers allowlisted names in the namespace.
- The session's necessary services ([Local-Sandboxing-on-Linux.md](Local-Sandboxing-on-Linux.md)
  §7, "Necessary services") are its upstream LLM and the Agent Harbor REST
  server, reachable from every sandboxed session, each as exactly that
  service. The upstream LLM is the model endpoints above, a captured
  launch's route upstreams and custom backends among them. The REST server
  is reachable only as the daemon's token-only session listener, which
  admits nothing but the session's capability token or an SDK token, so
  every call is authenticated as the session; the main REST port stays
  denied by the SDS5 carve-out. The profile is to name the listener's
  loopback port as it names a loopback model endpoint. It does not yet: on
  macOS the session listener is not admitted, and a sandboxed session does
  not reach the REST server.
- The other Linux host-loopback exceptions (the SDS10 endpoint brokers, the
  AL2c limit-ingest listener) are not admitted on macOS.

  approval: pending (operator decision 2026-12-04, relayed by fm-mgr: the upstream LLM and the REST server are necessary services of a sandboxed session)

### MACSB-REQ3: `~/Library/Logs` stays read-write in the sandbox; Agent Harbor's logs are not sensitive `[status:approved]`

✓ Holds for `ah <agent>` and for `ah sandbox`'s Seatbelt approach 2. Both
build their profile with `configure_macos_launcher`
([`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs)), which
grants writes on all of `~/Library/Logs`, and neither arm's hidden set names a
path there. Test: `library_logs::the_default_profile_keeps_library_logs_read_write`
in that file runs a command under the profile (through `sandbox-exec`, so the
kernel enforces it) with both hidden sets denied, and checks that it reads
`agent-harbor.log`, appends to it, creates another log and a log directory, and
cannot write beside `Logs`; without the grant the append is refused.
☐ Not for the chroot approach (approach 1): its profile carries the same grant,
but the chroot holds only the workspace, the working directory, the sandbox
tools and the interpose socket, so the host's `~/Library/Logs` is not in the
workload's view. A workload there can create and write a `~/Library/Logs` of
its own inside the chroot's staging root, and a nested `ah` can log there, but
it can neither read nor write the host's logs. Read from the code, not run: the
approach needs the root daemon
([issue](../../issues/2026-11-18-the-chroot-approach-of-ah-sandbox-on-macos-does-not-reach-the-hosts-library-logs.org)).
The operator's decision of 2026-11-21 closes this gap by giving approach 1 the
whole host view ([MACSB-REQ4](#macsb-req4-the-chroot-approach-chroots-into-the-whole-filesystem-agentharborfs-fskit-overlay-root-statusapproved)); this
item stays ☐ until that is implemented. Operator decision of 2026-11-17, settling
the "Logs" item of
internal issue record.

Under the macOS default sandbox, `~/Library/Logs` stays readable and writable
by the workload, Agent Harbor's own log files there included
(`~/Library/Logs/agent-harbor.log` and the per-binary logs of
[Logging-Guidelines.md](../Logging-Guidelines.md) § Platform-Specific Log
Locations). Agent Harbor's logs are not classified as sensitive, so they are
not part of the hidden set of §5.2, and a workload may read and rewrite them.

Rationale: the Agent Harbor processes a workload runs (a nested `ah`, the
capture wrapper) log to their standard location, `$HOME/Library/Logs`, and an
`ah` that cannot open its log refuses to run. The logs carry no secret by the
logging rules ([Logging-Guidelines.md](../Logging-Guidelines.md)), so hiding
them would cost the nested tools their logging and protect nothing the
specs count as sensitive. A log a workload rewrote is not trusted evidence of
what that workload did; the session's recording is.

Observed when it holds: a default sandboxed `ah <agent>` workload can create,
read and append to a file under `~/Library/Logs`, including
`agent-harbor.log`, without a Seatbelt `deny(1) file-write*`, and a nested
`ah` inside the session starts and logs there. The paths of §5.2 stay hidden.

### MACSB-REQ4: The chroot approach chroots into the whole-filesystem AgentHarborFS (FSKit) overlay root `[status:approved]`

☐ Not implemented, and blocked (2026-11-23, campaign manager): its tests
need the AgentHarborFS FSKit extension registered and enabled and the
privileged daemon running, which on fleet Macs comes with the signed full
app that Background Process Packaging BPP-M4 delivers
([PKG-REQ8](../Packaging.md#pkg-req8-a-fleet-macs-deploy-installs-the-full-end-user-app-activates-every-part-of-it-and-checks-it-statusapproved)).
It is not built around that milestone. Approach 1 still chroots into the staging root
`/tmp/ah-sandbox-chroot/sandbox-<pid>/` that holds only the sandbox tools,
the working directory, the workspace and the interpose socket (§15, "High‑level
flow (current implementation with chroot + Seatbelt)").

Operator decision of 2026-11-21 (relayed by the campaign manager): "ah
sandbox approach 1 (chroot) on macOS: make it chroot into the
whole-filesystem AgentHarborFS (FSKit) overlay root now, as
Local-Sandboxing-on-macOS.md's design describes (CLI creates the FSKit
branch, passes the mount point, daemon chroots to it, drops privileges,
applies Seatbelt, execs), instead of today's small staging root. That puts
~/Library/Logs (and the rest of the host view) in the workload's view,
closing MACSB-REQ3's chroot gap". And: "never replace the operator's
installed /Applications copy, and tell me first if a test needs an FSKit
extension approval or any root step."

`ah sandbox`'s approach 1 follows the flow of §10.0 "FSKit mount privilege
considerations" and of §15 "High‑level flow (future with FSKit + ES)", steps
2 to 4 and 6:

1. The CLI, unprivileged, creates an AgentHarborFS FSKit branch whose root is
   an overlay of the whole host filesystem, and binds it to a mount point.
2. The CLI sends the mount point path in the launch request to the privileged
   daemon.
3. The daemon `chroot`s to that mount point, drops privileges to the
   requesting user's UID and GID, applies the Seatbelt profile and `exec`s
   the workload. It no longer builds a staging root (no copied sandbox tools,
   no mirrored paths).
4. The workload therefore sees the host's paths at their usual places,
   `~/Library/Logs` included, through the overlay, and the Seatbelt profile
   (the same `configure_macos_launcher` profile as approach 2, §5.2's hidden
   set included) decides what it may read and write. MACSB-REQ1's private
   temporary directory and MACSB-REQ3's `~/Library/Logs` grant hold there
   as they hold for approach 2.
5. At teardown the CLI unmounts the branch and the daemon releases the
   session.

Development and tests of this requirement:

- The operator's installed `/Applications` copy of Agent Harbor is never
  replaced, removed or re-signed; a test uses a bundle at another path.
- Before a test needs an FSKit extension approval (activating or enabling the
  AgentHarborFS extension in System Settings), or any root step (starting or
  installing the root daemon, `sudo`, a LaunchDaemon), the operator is told
  first, and the step waits for the operator.

Rationale: the staging root gives the workload a view in which the host's
paths, `~/Library/Logs` among them, do not exist, so a Seatbelt grant on them
has nothing to act on (MACSB-REQ3's chroot gap, and the
[issue](../../issues/2026-11-18-the-chroot-approach-of-ah-sandbox-on-macos-does-not-reach-the-hosts-library-logs.org)).
Chrooting into the overlay root is the design this spec already gives for
FSKit isolation (§1, §10.0): the chroot makes the overlaid view appear at `/`,
the overlay keeps the workload's writes off the host, and Seatbelt keeps the
capability surface, so the host view comes back without giving up the
confinement.

Observed when it holds: with approach 1 selected
(`AH_MACOS_SANDBOX_APPROACH=1`) and the AgentHarborFS FSKit extension
active, a workload's `/` is the FSKit mount point (its mount table entry), it
reads and appends to the host's `~/Library/Logs/agent-harbor.log`, a nested
`ah` starts and logs there, its writes elsewhere stay in the branch, the paths
of §5.2 stay hidden, and no `/tmp/ah-sandbox-chroot/sandbox-<pid>/` staging
root is created.

### MACSB-REQ5: The workload sets the modes of the terminal it inherits, and of no other `[status:proposed]`

A sandboxed workload can read and set the modes of the terminal it inherits
from its launcher (raw mode, echo), drain its output, read its window size,
line discipline and pending input, and read and set its foreground process
group (job control in an interactive shell). The
profile allows those ioctls, and only those, on that terminal by exact path,
so every other terminal stays refused:

- the device behind each standard stream of the launcher that is a terminal
  (`/dev/ttys005`), and
- `/dev/tty`, when the launcher has a controlling terminal. Seatbelt checks an
  ioctl against the path its descriptor was opened by, so a program that opens
  `/dev/tty` itself needs that name too; `/dev/tty` only ever reaches the
  opener's own controlling terminal.

Each is one rule, `(allow file-ioctl (require-all (literal "<path>")
(require-any (ioctl-command …) …)))`, over the commands `TIOCGETA`,
`TIOCSETA`, `TIOCSETAW`, `TIOCSETAF`, `TIOCDRAIN`, `TIOCGWINSZ`, `TIOCGETD`,
`TIOCGPGRP`, `TIOCSPGRP` and `FIONREAD` (`TERMINAL_IOCTL_COMMANDS` in
[`crates/ah-sandbox-macos/src/lib.rs`](../../crates/ah-sandbox-macos/src/lib.rs)).
Every other ioctl on the terminal stays refused, `TIOCSTI` above all: it
pushes input into the terminal, and when that terminal is the user's own
(`ah sandbox` run in a shell, `ah <agent> --no-record`), the next reader is
the user's shell, outside the sandbox. `TIOCEXCL`, `TIOCFLUSH`,
`TIOCSWINSZ` and `TIOCSCTTY` stay refused too. Some of what is allowed can
still disturb a terminal that is the user's own, and that is accepted:
`TIOCSETAF` discards pending input, modes the workload sets outlast it (echo
off, for one), and `TIOCSPGRP` can move the foreground to another process
group of the launcher's session, which the user's shell takes back when it
next runs a job.

Rationale: the profile's `(deny default)` covers `file-ioctl`, and every
terminal mode change is an ioctl (`tcsetattr(3)` is `TIOCSETA`). Without the
rule, `ah claude --sandbox-profile local` ran Claude Code on a terminal that
kept canonical mode with echo. The kernel echoed every mouse report as
`^[[<35;…M` text, and typed keys reached Claude Code only after Enter, if at
all ([issue](../../issues/2026-12-07-a-recorded-claude-codes-terminal-turns-canonical-with-echo-mid-session-so-mouse-reports-show-as-text-and-keys-never-reach-it.org)).
The workload could already write anything to this terminal; none of the
listed commands puts input in front of an unsandboxed reader of it.

Scope: the profile `configure_macos_launcher` builds, used by `ah <agent>` and
by `ah sandbox`'s Seatbelt approach 2, and the `ah-macos-launcher` binary's
`--allow-inherited-terminal`. The root daemon's launch for approach 1 builds
its own profile from the request's fields and does not carry this rule.

Test: `crates/ah-macos-launcher/tests/terminal_modes.rs` runs `stty raw -echo`
under the real profile on a pseudo-terminal the test opens. It is refused
without the rule and succeeds with it, through the device name and through
`/dev/tty`. A second terminal the workload can open stays refused, and on the
allowed one so do `TIOCEXCL` (which a blanket `file-ioctl` allowance would
let through) and `TIOCSTI`; the same probe run unsandboxed gets both through.
On macOS 26.5 Seatbelt refuses `TIOCSTI` to a sandboxed process even under a
blanket allowance (measured), so the list is what keeps it refused only where
that does not hold.

---

## 1) Scope & goals (macOS‑specific)

- Follow the approved sandbox principles, tool neutrality and "the sandbox
  never blocks development progress"
  ([Agent Harbor Sandboxing Strategies § Principles](Agent-Harbor-Sandboxing-Strategies.md#principles)).
  Where this document conflicts with them, the principles win, and this
  document changes.

- Provide a developer‑illusion environment on macOS: familiar paths, tools, and configs; host build caches usable in place.

- Maintain a hardened posture with no publicly known escape paths (defense‑in‑depth across AgentHarborFS, chroot, Seatbelt, and Endpoint Security).

- Default to a dynamic read allow‑list for filesystem access (block‑until‑approved); offer a static RO/overlay mode for trusted sessions.

- Debugging enabled for in‑sandbox processes; configurable to disable.

- Internet egress enabled in the default `local` profile ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has it off) and off in stricter profiles; no inbound unless explicitly configured.

— macOS mechanisms —

- Filesystem isolation: FSKit‑backed AgentHarborFS overlay with per‑process branch binding, chroot into the AgentHarborFS root, and Seatbelt (SBPL) profile applied.

- Dynamic policy: Endpoint Security (ES) authorization for filesystem opens/execs, signals/trace (debug), and outbound network connects.

- Networking isolation options for localhost semantics (see section 7): fail with error, rewrite to alternative loopback device, or rewrite to alternative port.

---

## 2) Security & threat model

- Threat: potentially hostile tooling/code (from an AI agent or dependencies) attempting to exfiltrate secrets, modify the host, or interfere with other tenants.

- Objective: prevent writes outside approved locations; prevent reads of sensitive data without explicit approval; prevent process and network visibility/collision with the host.

- Defense‑in‑depth: AgentHarborFS (view and write policy), chroot (path confinement), Seatbelt (deny‑by‑default capability surface), and ES (dynamic gating + auditing).

---

## 3) macOS prerequisites

- macOS 12+ recommended (Big Sur+ supported) with current security patches.

- Endpoint Security client entitlement (system extension) approved on the machine; extension runs as root and is enabled by the user.

- Container/host app for system extension activation; Full Disk Access granted to enable comprehensive file event visibility.

- Code signing and hardened runtime as required by Apple for system extensions; development provisioning profiles during development.

- FSKit host app + filesystem extension installed (for AgentHarborFS mount control), or equivalent mechanism to mount AgentHarborFS.

---

## 4) Isolation requirements (process view)

macOS has no PID namespaces; unlike Linux, there is no kernel primitive that makes host processes invisible to a sandboxed process. Process isolation is therefore achieved through a combination of three layers:

### 4.1 Interpose library for process APIs (primary isolation mechanism)

The same `DYLD_INSERT_LIBRARIES` injection used for filesystem and network hooks also interposes process enumeration and manipulation APIs. This is the primary mechanism that gives sandboxed processes a Linux‑like view where only same‑session processes are visible.

The interpose shim maintains the session's **cohort PID set** (received from the supervisor and kept current via a shared‑memory region or Unix socket updates). Interposed APIs:

- **Process enumeration**: `sysctl(CTL_KERN, KERN_PROC, ...)`, `proc_listpids`, `proc_listallpids`, `proc_pidinfo` — results are filtered to return only PIDs in the session cohort. Host processes are invisible.
- **Signal delivery**: `kill`, `killpg` — signals targeting PIDs outside the cohort are denied with `ESRCH` (as if the process does not exist), matching Linux PID namespace semantics.
- **Process inspection**: `proc_pidpath`, `proc_name`, `proc_pidfdinfo` — return results only for cohort PIDs; non‑cohort lookups return `ESRCH`.
- **Wait/reap**: `waitpid`, `wait4` — naturally scoped to child processes; no interposition needed.
- **Task ports**: `task_for_pid`, `task_name_for_pid` — denied for non‑cohort targets (complementing ES enforcement below).

The shim follows the same critical invariant as the filesystem hooks: **never fall back to unhooked syscalls**. If the cohort set is unavailable, interposed calls fail with an error rather than returning unfiltered results.

### 4.2 EndpointSecurity authorization (enforcement backstop)

ES provides a kernel‑level backstop that cannot be bypassed even if the interpose library is circumvented (e.g., by statically linked binaries or direct syscall invocation):

- `AUTH_SIGNAL`: signals from inside→outside are denied; same‑cohort signals are allowed.
- `AUTH_TRACE` / `AUTH_GET_TASK`: debug/trace attach is denied for cross‑boundary targets; same‑cohort allowed when debug mode is enabled.

The supervisor maintains a cohort/session registry to classify processes (inside vs outside) for ES policy decisions.

### 4.3 Seatbelt profile (defense‑in‑depth)

The Seatbelt (SBPL) profile restricts `process‑info*` and task access operations as an additional layer. This provides coarse‑grained restriction even before ES or the interpose library act.

The profile denies by default, `file-ioctl` included; the terminal-mode ioctls on the workload's own terminal are the only ioctls it allows (MACSB-REQ5).

---

## 5) Filesystem policy requirements

### 5.1 Baseline

- Present the host filesystem at its usual locations to preserve developer muscle memory, overlaid by AgentHarborFS.

- Flip the majority of the tree to read‑only within the AgentHarborFS/seatbelt view; writable carve‑outs provided explicitly.

- Writable areas:
  - Project working directory/ies.
  - The launch's private temporary directory (MACSB-REQ1), named by `TMPDIR`, `TMP` and `TEMP`.
  - Language/tool caches (e.g., `$CARGO_HOME`, `$GOCACHE`, `$PIP_CACHE_DIR`, `$HOME/.cache/sandbox/*`).
  - Additional team/project‑specific paths as required.

- Executable areas, besides the system tool directories and the launched
  program's own directory: the directory of the agent executable the launch
  resolved (as found and canonical; for Codex every `PATH` candidate it ranks)
  and the running `ah`'s directory, because the launched program is often one
  of Agent Harbor's wrappers (the prompt-stdin `sh`, the request-capture
  wrapper) and the agent runs `ah` itself
  ([direct-launchers.md](../CLI/direct-launchers.md), responsibility 3).
  This is option (a) of the operator's decision on the exec of the
  agent behind wrappers (issue
  `2026-10-22-on-macos-a-default-sandboxed-ah-claude-fails-with-eperm-and-the-event-monitor-cannot-read-its-session.org`),
  granted at the granularity the profile already uses for the launched
  program: the whole directory, so every sibling of the agent or of `ah` is
  executable too (all of `~/.local/bin` for a native Claude Code install, all
  of `~/.cargo/bin` for an `ah` installed there; `/usr/local/bin` and
  `/nix/store` are granted regardless). That is the breadth an unwrapped
  launch of the same agent always had. The exec grants are not a
  confinement boundary of their own: the workload may read `/` and may
  execute what it writes in its workspace and private temporary directory,
  so it can run a copy of any binary it can read; what the profile confines
  is where the workload writes and what it connects to.

### 5.2 Secrets & sensitive paths

- Default‑deny access to sensitive locations (e.g., `$HOME/.ssh`, `$HOME/.gnupg`, cloud credential dirs, keychains). Access only via explicit approval.
- **Both homes.** As on Linux ([Local-Sandboxing-on-Linux.md §5.2](Local-Sandboxing-on-Linux.md#52-secrets--sensitive-paths)), the credential paths, Agent Harbor's own state and a `~` in a configured hidden path are denied under `HOME` and again under the account's own home (the effective user's password-database entry) when that is another directory, with that home's default layout (`~/Library/Application Support/agent-harbor`, `~/.config`, `~/.local/state`). On a server that holds the sessions of several people under one service account, the home that counts is the service account's own.
- **Symbolic links in a hidden set.** Seatbelt matches the resolved path, so a rule on a link alone covers nothing. A hidden path that resolves through a link is denied at its target as well, within the same three limits as on Linux: a link that resolves nowhere keeps only its own name denied and the session goes on (logged); a target in the Nix store is left in view (logged at debug level), and only there: any other target is denied by its real location, whatever its mode; a target that is, or contains, a directory the session needs (the working directory or workspace, a home, a system directory such as `/`, `/Users`, `/System` or `/private/var`) refuses the start with a message naming the link. This holds for `ah sandbox` and for `ah agent start`.
- Agent Harbor's own sensitive state is hidden in every profile and cannot be un-hidden: the daemon and CLI databases (`daemon.sqlite`, `state.db` and their `-wal`/`-shm`/`-journal` files), the key files (`chat-history.master.key`, `sandbox-capability.key`), `recordings/`, the credential `vault/`, the connector proposal directory `connector-proposals/` (the approver credential), the credential registry's `credentials/keys/` and its login acquisition directory `credentials/temp/` (the throw-away HOMEs in which `ah credentials add` and `reauth` run an agent's login; an interrupted login leaves its token there), and the key store `keys/` (the remote-server API keys `ah server add` writes as `keys/<name>.apikey`) beside every user configuration file — in `$XDG_CONFIG_HOME/agent-harbor` (default `~/.config/agent-harbor`), the platform user configuration directory, `$AH_HOME` and the directory of the file `AH_USER_CONFIG_LOCATION` names ([Sensitive-Data-Sources.md § Session availability](../Sensitive-Data-Sources.md#session-availability-three-conditions-all-required); the path set is [`ah_domain_types::agent_harbor_state`](../../crates/ah-domain-types/src/agent_harbor_state.rs)). The set names entries, not Agent Harbor's directories, so the user `config.toml` and the registry's `accounts.toml` stay reachable. Since 2026-11-25 it also names the daemon's control socket (`daemon.sock`), ACP socket (`acp.sock`) and PID file (`server.pid`) in every state root, `$AH_HOME` included: the workload is handed only the task-manager socket, which an `AH_HOME` daemon binds in `$AH_HOME/run/task-manager/` (AD-REQ10 of [Auto-Daemonization.md](../Auto-Daemonization.md)), so nothing it needs is in the root itself ([Sensitive-Data-Sources.md](../Sensitive-Data-Sources.md) SDS1, note of 2026-11-25). The `ah <agent>` profile also hides the control and ACP sockets the daemon's PID file publishes, wherever they are. No sandboxed workload needs a stored key: the daemon, which reads the server keys, and the launcher, which reads the registry and projects an account into the agent's environment or an AH-owned projection directory ([Credentials-Management.md](../Credentials-Management.md)), both run outside the sandbox, as do the login flows. A nested `ah` inside a session cannot use the user's stored server keys or registry accounts; the key of a remote launch travels with that launch. Not covered: the key store beside a user configuration file that only the system file's `user-config-location` key moves, and a credentials directory that only the `credentials.storage-path` setting moves (the set is resolved from the environment; internal issue record). The user `config.toml` must stay readable, so an `api_key` written inline into it would be readable too; Agent Harbor never writes one, and moves one it finds into `keys/` when a command loads the server catalog ([Remote-Mode.md](../Remote-Mode.md) RMODE-REQ1). An inline key in a configuration Agent Harbor may not rewrite (a dotfiles link into the Nix store) stays readable until the user removes it from the file's source, as the command's warning asks. A read-write carve-out nested strictly inside a hidden path (the session's own `recordings/<session>/artifacts`) stays reachable. On macOS every Seatbelt profile — `ah sandbox` approach 2 and the `ah <agent>` default sandbox alike — hides each path with a `(deny file-read* (subpath …))` and a `(deny file-write* (subpath …))` rule, emitted after the allowances (Seatbelt applies the last matching rule), which also cover entries created after launch; each path is named as resolved too, since Seatbelt matches the resolved path (`/private/var/…` for `/var/…`). A read deny does not stop `connect(2)`, which Seatbelt checks as `network-outbound`, and a network-allowed profile admits every Unix-socket connect, so each hidden path also gets a `(deny network-outbound (remote unix-socket (path …)))` rule after every network rule, in either network posture (since 2026-11-25; before, a sandbox with the network allowed could connect to the daemon's control socket). The profile builder also pins every ancestor of a hidden path with a `(deny file-write* (literal …))` rule: Seatbelt checks a rename only against the paths it names, so renaming a writable ancestor (an `AH_HOME` under a `--mount-rw` directory, `/tmp` or `/var/folders`) would otherwise carry the hidden entry to a path no rule names (measured on macOS 26); the literal rule refuses renaming the directory itself and leaves creating and writing entries inside it allowed (`ah_sandbox_macos::rename_pins_for_hidden_subpaths`). The builder re-allows a write subpath nested inside a denied path after the denies (`ah_sandbox_macos::write_subpaths_reopened_after_denies`). ✓ The `ah <agent>` profile hides the set resolved from the launching process's environment before the agent's own replaces it (`crate::sandbox::agent_harbor_hidden_state_paths`: `AH_HOME`, `AH_DAEMON_DB_PATH`, `~/Library/Application Support/agent-harbor` and the credential directories, the existing per-worktree directories of development builds, the state root and daemon database this build resolves with its development-channel suffix, and the session's database), and no longer grants writes to `~/Library/Application Support/agent-harbor`; the agent's managed HOME under `$AH_HOME/agents` and the launch's private temporary directory stay writable by their exact paths. Since the database is hidden, the macOS arm binds the session's notification endpoints outside the profile, as the Linux arm does — the hook's drain endpoint, the Active Proxy note's `proxy-inject` endpoint and the session's own monitor's endpoint (`specs/Agent-Notification-Channel.md` § "The drain endpoint") — and the profile admits a connect to exactly each socket and carries each socket's directory in read-only (`(deny file-write* (subpath …))` after every write allowance, with its ancestors pinned like a hidden path's: `ah_sandbox_macos::SbplBuilder::deny_write_subpath`), so the agent cannot unlink a socket and bind a listener in its place; they are closed when the agent ends. The task-manager sockets the workload is handed — the recorder's (`--task-manager-socket` or `AH_TASK_MANAGER_SOCKET`) and the agent's own `--task-manager-socket`, which on the direct route to the daemon's own socket is the daemon's ([ACP.md § Which daemon a recorded launch reports to](../ACP.md)) — are admitted the same way, by exact path as given and as resolved, but each is carried read-only by its own path rather than its directory (`(deny file-write* (subpath <socket>))`, ancestors pinned): the daemon's socket lies below `$AH_HOME` (in `$AH_HOME/run/task-manager/` since AD-REQ10 of [Auto-Daemonization.md](../Auto-Daemonization.md), admitted by that exact socket path and never the directory or `$AH_HOME/run/`; a daemon that predates it, or one whose `AH_HOME` is too deep for that path to fit `sun_path`, in `$AH_HOME` itself), beside the agent's writable managed home, which a carry of `$AH_HOME` would seal. The daemon's control socket (`daemon.sock`) and ACP socket (`acp.sock`) are never admitted, even when handed as a task-manager socket, directly or through a symbolic link (`macos_sandbox_task_manager_sockets` in `crates/ah-cli/src/agent/start.rs`). Not covered: the recorder's, the command-trace server's and the safety-prompt gate's sockets the workload also inherits ([issue](../../issues/2026-11-25-the-macos-sandbox-admits-no-connect-to-the-recorder-command-trace-and-safety-prompt-sockets-it-hands-the-workload.org)). ✓ `ah sandbox`'s approach 2 does the same for a session declared with `--session-id` (the hook's, the note's, the monitor's and the TUI injection's endpoints, handed down under the names the Linux arm uses), since 2026-11-14; approach 1 binds none (the daemon `chroot`s the workload away from host sockets, and that profile does not hide the database). Tests: `crates/ah-cli/tests/macos_sandbox_agent_harbor_state.rs` (`ah_sandbox_hosts_the_declared_sessions_endpoints_outside_the_profile` for `ah sandbox`), and the kernel-enforced `a_hidden_path_under_a_write_allowance_is_neither_readable_nor_writable_nor_movable`, `a_carried_socket_directory_is_connectable_but_cannot_be_replaced` and `a_socket_carried_by_its_exact_path_is_connectable_but_cannot_be_replaced` in `crates/ah-sandbox-macos`, and `the_macos_sandbox_admits_exactly_the_task_manager_sockets_the_workload_is_handed` in `crates/ah-cli/src/agent/start_tests.rs`; for the daemon's endpoints, `the_default_sandbox_hides_the_daemon_endpoints_of_a_visible_ah_home` (`macos_sandbox_agent_harbor_state.rs`, both network postures) and `a_hidden_unix_socket_refuses_a_connect_in_every_network_posture` (`crates/ah-sandbox-macos`).
- The local stores of the mail and chat clients (the Slack, Discord, Telegram Desktop, Signal and WhatsApp desktop apps, Apple Messages and Apple Mail, Outlook, Thunderbird, Evolution and the other clients [`ah_domain_types::client_stores`](../../crates/ah-domain-types/src/client_stores.rs) lists) belong to the same set since SDS9 and are hidden the same way, so the history those clients hold reaches a session only through the daemon's history adapters ([Sensitive-Data-Sources.md § History adapters as implemented (SDS9)](../Sensitive-Data-Sources.md#history-adapters-as-implemented-sds9)).

- **Sensitive Path Blacklist Floor**: Even when relaxed read access is configured (e.g. `sandbox.mode = "static"`, where non-blacklisted files are readable without interactive gating), sensitive credential directories remain blocked by default via `sandbox.blacklist-paths`. This includes `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/Library/Keychains`, and cloud credential caches, matching the cross-platform path classification standard ([`Agent-Harbor-Sandboxing-Strategies.md`](Agent-Harbor-Sandboxing-Strategies.md) §5.2) and [`crates/ah-sandbox/src/path_policy_builder.rs`](../../crates/ah-sandbox/src/path_policy_builder.rs).

### 5.3 Dynamic read allow‑list (default mode)

- First access to a non‑allowed path blocks via ES AUTH_OPEN/AUTH_EXEC; supervisor prompts the human to approve/deny.

- Approval takes effect without restarting the target process; denial returns `EACCES/EPERM`.

- Approvals can persist at user / project / organization scopes with TTL and deterministic precedence per the unified configuration model in [Configuration.md](../Configuration.md).

### 5.4 Static RO/overlay mode (opt‑in)

- Provide a read‑only view with a configurable blacklist of sensitive directories and a configurable set of writable overlays.

- No interactive gating; intended for trusted or non‑interactive sessions.

---

## 6) Process & debugging requirements

- Debugging enabled by default, confined to in‑sandbox processes only (same cohort). Optional `--no-debug` disables it.

- Process isolation enforcement is layered as described in section 4: interpose library filters process enumeration and signals, ES provides a kernel‑level backstop for signals and debug attach, and Seatbelt adds defense‑in‑depth.

- The interpose library ensures `ps`, `top`, and similar tools see only in‑session processes; `kill` of out‑of‑session PIDs fails with `ESRCH`. ES ensures that even processes bypassing the interpose library cannot send signals or attach debuggers across the boundary.

---

## 7) Networking requirements and localhost strategies

### 7.1 Baseline networking policy

- Default (`local` profile): the network is allowed ([the operator's decision of 2026-12-04](../Sandbox-Profiles.md#the-default-sandbox-has-the-internet-on); ☐ the code still has it off).

- Without the network: no egress and no inbound (no bind at all), except what
  MACSB-REQ2 admits for `ah <agent>`: connecting to the capture wrapper's
  listener, which `ah` binds and hands down, and to the agent's model
  endpoint(s), a remote one through the host-side model egress relay.

- With the network: allow outbound network (still default‑deny via ES with approvals and caching). No inbound unless explicitly configured.

- Loopback ports denied even with egress allowed. Every profile `configure_macos_launcher` builds with the network allowed — `ah sandbox` and the `ah <agent>` default sandbox alike — carries `(deny network-outbound (remote ip "localhost:<port>"))` for each port of the desktop automation range 47230–47245, where a desktop session's Appium server listens, and for 10100, the Mac2 driver's WebDriverAgent ([Computer-Use.md § Appium Topology](../Computer-Use/Computer-Use.md#appium-topology)). Those servers drive the operator's login session, so these deny entries keep a sandboxed workload off both, whatever the servers themselves check (☐ target: WebDriverAgent accepts requests only from the session that started it; SEC-764, SEC-776). The range is fixed, so a session started after the launch is covered too. Without network these ports were never reachable. Test: `a_network_allowed_profile_denies_the_desktop_automation_ports` (`crates/ah-cli/src/sandbox.rs`, macOS).

- ES subscriptions: AUTH_SOCKET_CONNECT (outbound) and AUTH_SOCKET_BIND (listening/bind).

### 7.2 Localhost isolation strategies

- Strategy A — Fail with error (policy‑enforced):
  - Each sandbox session is assigned a listening port range on startup.
  - Environment exposes `LISTENING_BASE_PORT` (and optionally `LISTENING_PORT_COUNT`).
  - Optionally restrict listening to a specific loopback device exposed via `LISTENING_LOOPBACK_DEVICE` (e.g., `127.0.0.2`).
  - On `bind(2)` events outside the allowed port window or on disallowed loopback devices, ES denies the operation and the supervisor surfaces a concise error to the agent (and audit log). No rewrite occurs.

- Strategy B — Rewrite to alternative loopback device (dynamic loader injection via environment):
  - The launcher sets an environment variable to preload a small interpose library for `bind()` and `connect()`.
  - When programs attempt to listen on or connect to localhost, the interposed library rewrites the destination to the configured device (e.g., `127.0.0.2`).
  - The target device is provided via `LISTENING_LOOPBACK_DEVICE`; the library reads this on process start.
  - ES remains subscribed for defense‑in‑depth and auditing; localhost rewrites continue to satisfy policy without prompting.

- Strategy C — Rewrite to alternative port (dynamic port mapping):
  - The same injected library interposes `bind()`/`connect()` and consults a sandbox‑managed port map to rewrite to an alternative port.
  - The sandbox runtime maintains a shared memory file with `{original_port → mapped_port}` entries; the interposed library reads this mapping on demand.
  - The supervisor/launcher assigns and manages the port map per session (aligned with the session’s allocated port window). ES audits outcomes.

Notes:

- Strategies B/C are mutually exclusive with A; they can be toggled via CLI/config.
- Loopback device aliases (e.g., `lo0` alias `127.0.0.2`) must be preconfigured by the launcher when device‑based isolation is enabled.
- For outbound non‑localhost traffic, ES default‑deny with user approvals (domain/IP caching) still applies when egress is enabled.

---

## 8) Package manager integration (Nix and others)

- For multi‑user Nix setups, bind `/nix/store` read‑only and the nix‑daemon socket into the sandbox; allow egress to substituters only when egress is enabled.

- Installing additional packages during a session must not risk store integrity; prefer daemon‑mediated, content‑addressed stores.

---

## 9) Nested virtualization (optional capability)

- Containers inside the sandbox: allowed via explicit toggle; never expose host control sockets; pre‑allow storage directories.

- VMs inside the sandbox: allowed via explicit toggle; prefer user‑mode networking; exposing hardware acceleration is opt‑in and called out explicitly.

---

## 10) Privilege model & hardening

### 10.0 Privilege requirements and daemon architecture

#### Chroot privilege requirements

- The `chroot(2)` system call requires `root` privileges on macOS. This affects both the AgentHarborFS interpose and FSKit-based isolation strategies.

- **AgentHarborFS interpose**: Does not strictly require chroot because the interpose library can rewrite all file accesses of the sandboxed process via DYLD injection. However, chroot provides defense-in-depth by ensuring path namespace isolation even if the interpose library is bypassed.

- **FSKit-based isolation**: Requires chroot because the overlay filesystem must be mounted in a directory different from the original paths. The FSKit mount presents the overlaid view at a specific mount point, and chroot is necessary to make this view appear at `/` for the sandboxed process.

#### Privileged daemon approach

To avoid requiring `sudo` for every sandbox invocation, Agent Harbor uses a privileged daemon architecture:

- **Daemon lifecycle**: A long-lived daemon (`ah-fs-snapshots-daemon`) runs as `root` and listens on a Unix domain socket (typically `~/Library/Caches/agent-harbor/run/ah-fs-snapshots-daemon.sock`).

- **Developer setup**: One-time passwordless `sudo` configuration via `/etc/sudoers.d/agent-harbor-dev` grants permission to start/stop the daemon and kill its processes. This enables rapid iteration without password prompts during development.

- **Session creation flow**:
  1. User's CLI process (non-privileged) sends a launch request to the daemon via the Unix socket.
  2. Daemon (running as `root`) performs privileged operations:
     - Creates the chroot environment (mirrors workspace paths, sandbox-tools binaries, interpose socket).
     - Calls `chroot(2)` to enter the isolated namespace.
     - Drops privileges via `setuid(2)`/`setgid(2)` to the requesting user's UID/GID.
     - Applies the Seatbelt SBPL profile.
     - Executes the workload via `exec(2)`.
  3. Daemon manages PTY forwarding, session socket multiplexing, and cleanup.

- **PTY forwarding**: The CLI creates a PTY pair and sends the slave file descriptor to the daemon via `SCM_RIGHTS` ancillary data over the Unix socket. The daemon uses the slave FD as the workload's stdio, while the CLI retains the master FD for terminal I/O forwarding.

- **Session isolation**: Each sandbox session operates in its own chroot environment with isolated filesystem view, process tree, and resource limits. The daemon tracks active sessions for cleanup and graceful shutdown.

#### FSKit mount privilege considerations

- **Mount creation responsibility**: FSKit filesystem creation and branch binding do **not** require `root` privileges. The **user-space CLI process** creates the FSKit volume and binds a per-process branch via the FSKit host app and XPC control plane. This minimizes privileged operations in the daemon.

- **Daemon handoff flow**: The CLI creates the FSKit branch, then passes the mount point path to the daemon via the launch request. The daemon receives the mount point path, chroots to it, drops privileges via `setuid(2)`/`setgid(2)`, applies Seatbelt, and execs the workload.

- **File ownership**: Files created within the FSKit overlay are automatically owned by the user because the workload runs with the user's UID/GID after privilege drop. The daemon never creates files as `root` within the overlay—only the workload (running as the user) creates files.

- **Chroot + FSKit integration summary**: CLI creates FSKit branch → CLI sends mount point path to daemon → Daemon chroots to mount point → Daemon drops privileges → Daemon applies Seatbelt → Daemon execs workload. This ensures the workload runs as the user while benefiting from the isolated filesystem view, and the daemon performs minimal work (chroot + privilege drop + Seatbelt + exec).

#### Privilege separation summary

- Prefer no‑sudo startup for the developer workflow; privileged steps are performed by the daemon which drops privileges immediately after chroot and before workload execution.

- Seatbelt profile is applied after chroot and privilege drop, before `exec(2)` of the workload.

- ES extension (when deployed) enforces dynamic policy and is resilient to supervisor faults (failsafe default‑deny with audit).

### 10.1 Executable mmap policy

- Default: `file-map-executable` is allowed for all processes to maximize compatibility with common developer tools that rely on `mmap` for I/O (e.g., `cat`, language runtimes, debuggers). This keeps the current mac sandbox behavior unchanged.

- Configurable policy flag (CLI and config file): `--mmap-exec-policy <mode>` with modes:
  - `allow` (default) — allow executable mmaps globally.
  - `deny-with-allowlist` — deny by default and permit only executables on the allowlist to request executable mmaps.
  - `deny` — deny executable mmaps entirely (fails fast with `EPERM/EACCES`).

- Allowlist model (used when policy is `deny-with-allowlist`):
  - List entries are paths to executables or code-signed identifiers. The launcher resolves the running binary and matches it against the list before inserting `file-map-executable` rules.
  - Separate lists may be provided per organization/project/user scope, following the existing policy precedence; effective list is the union of active scopes.
  - Seatbelt rules remain narrow even in allowlist mode: only the matched executable’s location (and its adjacent `.dylib` directory) is granted `file-map-executable`; no blanket write+exec is implied.

- Non-executable mmaps (`file-map` / data pages) continue to follow the filesystem read/write policy; this section governs only executable mappings.

- Rationale: keeping `allow` as the default avoids breaking standard UNIX tools on macOS, while `deny-with-allowlist` and `deny` give teams a hardened posture when running untrusted agent workloads or CI jobs.

---

## 11) Resource governance & quotas (macOS)

- Apply per‑session governance using a combination of:
  - POSIX resource limits for file descriptors, core size, and address space.
  - CPU throttling via process priority/QoS adjustments and periodic supervision.
  - Memory pressure monitoring with soft/hard thresholds; supervisor can terminate on breach.
  - Optional I/O throttling via controlled access to heavy I/O paths (AgentHarborFS policy) and back‑pressure in the supervisor.

- Expose live metrics to the supervisor for observability.

- **Host endpoints carried into a sandbox** `[status:approved]` (approved
  2026-12-06 by the operator; proposed 2026-12-01, restated 2026-12-04 as a
  generic mechanism).
  For each host integration of the launch
  ([Configuration § Sandbox host integrations](../Configuration.md#sandbox-host-integrations)),
  every Seatbelt profile admits a connect to **exactly that socket**, by its
  path as given and as resolved. It is carried read-only by its own path,
  with its ancestors pinned, as the task-manager sockets are (§5.2). The
  profile also allows `file-read-metadata` on the socket's directory, because
  a client may check that directory's owner and mode before it connects.
  - **Where it appears.** At its host path: macOS has no mount namespace to
    place it elsewhere, so `directory` and `socket-name` do not apply, and
    `{socket}` and `{directory}` are the host path and its directory.
  - **The client's environment.** The launcher sets the integration's `env`.
    There is no user namespace, so `{uid}` and `{gid}` are the caller's real
    ids, and the directory's real owner and group are what a client sees.
  - **What it does not do.** There is no `cpu.max` to split, so
    `delegate-cgroup` is refused on macOS and reported. A service that sizes
    work does it by its own client-side means, not through the sandbox.
  - **The `runquota` preset on macOS** sets only `RUNQUOTA_SOCKET`, and
    `RUNQUOTA_CLASS` from its `class` key: macOS serves no class sockets yet,
    so a sandbox job's class (`ci`) is claimed by name over the shared socket.
    An agent session's sandbox gets no class.
  - **Tests**, on macOS arm64:
    `t_ah_sandbox_integration_socket_is_carried_and_templated_macos` against a
    test-owned socket server, with the negative control
    `t_ah_sandbox_without_integrations_admits_no_host_socket_macos` (a connect
    to the same server's socket is denied); and, for the preset,
    `t_ah_sandbox_runquota_preset_ci_step_holds_host_lease` against a
    test-owned `runquotad`.

---

## 12) Policy, supervisor & audit

- Supervisor mediates approvals, maintains policy stores (org → project → user → session) with deterministic precedence, and writes an append‑only audit log.

- Directory‑granularity prompt coalescing; LRU caches with TTL to minimize prompt noise.

- Non‑interactive mode defaults to deny.

---

## 13) CLI & configuration defaults (macOS)

```
ah sandbox [OPTIONS] -- CMD [ARGS...]

DESCRIPTION: Launch a macOS sandboxed session (AgentHarborFS + chroot + Seatbelt + ES) and run CMD.

OPTIONS:
  --mode <dynamic|static>          Dynamic approvals (default) or static RO/overlay mode
  --no-debug                       Disable in‑sandbox debugging/attach
  --allow-network                  Enable outbound network (still policy‑gated)
  --network-strategy <strategy>    Localhost strategy: fail|rewire-device|rewire-port
  --listening-base-port <port>     Start of the allowed listening port window
  --listening-port-count <n>       Size of the listening port window (optional)
  --listening-loopback <ip>        Allowed loopback device (e.g., 127.0.0.2)
  --rw <PATH>...                   Additional read‑write paths
  --overlay <PATH>...              Paths made writable via overlay
  --blacklist <PATH>...            Sensitive directories hidden in static mode

ARGUMENTS:
  -- CMD [ARGS...]                 Command and arguments to run in the sandbox
```

Environment exposed to the workload:

- `LISTENING_BASE_PORT` and optional `LISTENING_PORT_COUNT` (when a port window is configured).

- `LISTENING_LOOPBACK_DEVICE` (when device‑based isolation is active).

Lifecycle of the launching process: without the daemon, `ah sandbox` applies
the Seatbelt profile and `exec`s the workload over its own process. When the
workspace it prepared is a Git worktree the launch owns (`--fs-snapshots git`),
that process is the worktree's only owner, so it does not `exec`: it runs the
workload as a child under the same profile (`sandbox-exec -p`, the same SBPL
the in-process launcher applies), forwards `SIGHUP`/`SIGTERM` to it, waits
for it, removes the worktree, and exits with the workload's status, as it
would have under `exec`: the workload's own code, or `128+N` for a workload
killed by signal `N` ([CLI/sandbox.md § Exit Codes](../CLI/sandbox.md#exit-codes)).
A workload the privileged daemon ran (approach 1) is reported the same way,
from the status the daemon sends over the session socket (§15). A launch with
a private temporary directory (MACSB-REQ1, approach 2) runs the workload the
same way, so that it can remove the directory afterwards; the directory, the
notification drain endpoints and the worktree are all removed before the
launcher exits. The launcher's signal forwarding — the stand-in's to its
child, and approach 1's to the daemon's session — is registered before the
workload starts and removed when the launch stops waiting for it, however
the wait ends (the workload's exit, an error, or a library caller abandoning
the launch), so it never outlives its workload. `ah sandbox` removes a
launch-owned Git worktree on every exit of the command, a failure after the
preparation included
([FS-Snapshots-Overview.md § Operational Notes](../FS-Snapshots/FS-Snapshots-Overview.md),
[Git-Based-Snapshots.md § Launch-owned worktrees](../FS-Snapshots/Git-Based-Snapshots.md)).

---

## 14) Acceptance criteria (macOS)

- Filesystem policy verified: writes outside approved areas fail; secrets unreadable without approval; dynamic gating blocks/unblocks correctly; static mode honors blacklists/overlays.

- Process isolation verified: inside→outside signals denied; same‑cohort signals allowed; debug attach limited to in‑sandbox when enabled.

- Networking isolation verified:
  - Without the network: no egress; localhost only.
  - Strategy A: `bind()` outside the assigned port window or on disallowed device is denied with a clear error; audit recorded.
  - Strategy B: localhost binds/connects are rewritten to the configured loopback device; applications operate normally; audit records the rewritten destination.
  - Strategy C: binds/connects are rewritten per port map; connections succeed on remapped ports; audit records mapping.

- CLI E2E: run, approve, deny, persist; teardown leaves no residue (mounts, processes, and limits removed deterministically).

---

## 15) Design & mechanics — architecture

Components

- CLI (Rust, user process): Parses configuration, creates PTY pair for interactive sessions, sends launch requests to the privileged daemon, and forwards terminal I/O via the PTY master FD and session socket.

- Privileged daemon (`ah-fs-snapshots-daemon`, runs as `root`): Receives launch requests via Unix domain socket; performs chroot, privilege drop (`setuid`/`setgid`), Seatbelt application, and workload execution. Manages PTY slave FD forwarding (received via `SCM_RIGHTS`), session socket multiplexing, and cleanup of chroot environments.

- FSKit host app + filesystem extension: Provides AgentHarborFS overlay with per‑process branch binding and XPC control. (Not yet integrated with daemon; approach 1 is to chroot into it, [MACSB-REQ4](#macsb-req4-the-chroot-approach-chroots-into-the-whole-filesystem-agentharborfs-fskit-overlay-root-statusapproved).)

- Endpoint Security system extension: Subscribes to AUTH_OPEN, AUTH_EXEC, AUTH_SIGNAL, AUTH_TRACE/GET_TASK, AUTH_SOCKET_CONNECT, and AUTH_SOCKET_BIND; enforces policy and communicates with supervisor for approvals. (Future milestone: not yet implemented.)

- Supervisor (UI/daemon): Prompts the human, merges policy stores, maintains caches and audit logs, and manages the port mapping shared memory file for Strategy C. (Future milestone: basic functionality exists; ES integration pending.)

High‑level flow (current implementation with chroot + Seatbelt)

1. CLI parses config (defaults + project overrides), determines localhost strategy, and creates a PTY pair for interactive sessions.

2. CLI sends a launch request to the privileged daemon via Unix socket, including the PTY slave FD via `SCM_RIGHTS` ancillary data.

3. Daemon (as `root`) prepares the chroot environment: mirrors workspace paths, copies sandbox-tools binaries to `/bin` and `/usr/bin` within chroot, and mirrors the AgentHarborFS interpose socket.

4. Daemon calls `chroot(2)`, then drops privileges to the user's UID/GID via `setuid(2)`/`setgid(2)`.

5. Daemon applies the Seatbelt SBPL profile (deny by default, with explicit read/write/exec allowances and optional network restrictions).

6. Daemon execs the workload with the PTY slave FD as stdio.

7. CLI forwards terminal I/O: PTY master → session socket for output relay; stdin → PTY master for input forwarding. Session socket supports multiple followers for live monitoring.

8. On exit, the daemon sends the exit status via the session socket and cleans up the chroot environment in the background.

The daemon's reply to the launch request (step 2) is its acceptance: it comes
as soon as the workload is spawned, and the exit status arrives only in step 8
([Privileged-Daemon.md § Sandbox launch flow](Privileged-Daemon.md#sandbox-launch-flow-macos)).
The CLI bounds the wait for that reply (5 seconds) and for the daemon to
attach to the session socket (10 seconds), and nothing after it: the workload
runs as long as it runs, and its status is the launch's result (success for
`0`; otherwise `ah sandbox` exits with that status, §13). A command never runs twice. The CLI falls back to its local launcher only when the
daemon provably started nothing — the socket could not be reached, or the
daemon answered with a refusal. A request that went out and got no
well-formed reply in time, or a daemon that accepted and then left the session
without an exit status, fails the launch instead, because the daemon may be
running the workload.

High‑level flow (future with FSKit + ES)

1. CLI parses config and determines localhost strategy.

2. CLI creates FSKit branch and binds it to a per-process mount via the FSKit host app and XPC control plane. This operation does not require `root` privileges.

3. CLI sends launch request to daemon, including the FSKit mount point path.

4. Daemon chroots to the FSKit mount point, drops privileges to user UID/GID via `setuid(2)`/`setgid(2)`, applies Seatbelt, sets env (including `LISTENING_*`), configures dynamic loader injection if needed, and execs the workload.

5. ES mediates gated operations; supervisor prompts and records decisions; caches reduce prompt volume.

6. Teardown: CLI unmounts FSKit volume, daemon cleans up chroot environment, processes terminated; audit preserved.

---

## 16) AgentHarborFS + Seatbelt integration

- AgentHarborFS presents a mostly read‑only view with explicit writable carve‑outs; per‑process branches ensure isolation across concurrent sessions.

- Launcher applies a minimal SBPL profile (deny by default) with filesystem allowances for AgentHarborFS paths and essential system operations; optional loopback‑only network when egress is disabled.

---

## 17) Dynamic read allow‑list — implementation (macOS)

- ES blocks the calling thread for AUTH_OPEN/EXEC.

- Path canonicalization is performed relative to the AgentHarborFS root to defeat symlink/`..` tricks.

- Supervisor consults merged policy and LRU caches; unknown paths prompt the user; allow/deny decisions unblock the thread.

- Directory‑granularity approvals coalesce prompts; kernel caching flags remain off in favor of user‑space caches.

---

## 18) Networking mechanics — ES + rewrite library

- ES enforcement:
  - Outbound: AUTH_SOCKET_CONNECT default‑deny (except loopback); approvals can persist by domain/IP with TTL; loopback auto‑allow.
  - Listening: AUTH_SOCKET_BIND policy enforces the session’s port window and (optionally) allowed loopback device.

- Rewrite library (when enabled):
  - Injected via the dynamic loader into all workload processes launched by the sandbox.
  - Interposes `bind()` and `connect()` to apply either device rewrites (Strategy B) or port rewrites (Strategy C).
  - Reads `LISTENING_LOOPBACK_DEVICE` and the session port map shared memory file; fails closed if the map is unavailable.
  - Ad‑hoc code signing acceptable for development; production uses hardened signing aligned with the launcher.

---

## 19) Port management

- The supervisor allocates a non‑overlapping port window per session; conflicts are prevented across concurrent sessions.

- For Strategy C, a per‑session port map is created and kept in shared memory backed by a file under the session state directory; updates are atomic.

- Collisions with host daemons are avoided by assigning windows from a reserved high‑port pool.

---

## 20) Supervisor protocol (events relevant to macOS)

Transport: UNIX domain socket; newline‑delimited JSON.

Messages (additions):

- `event.net_request { id, pid, exe, op: "connect|bind", addr, port, is_loopback }`

- `cmd.approve { id, scope: "once|project|user|org", persist: bool }`

- `cmd.deny { id }`

- `event.audit { id, decision, scope, ts }`

- `event.net_rewrite { pid, op, from: {addr,port}, to: {addr,port} }` (when B/C are enabled)

Timeouts yield default‑deny with a clear UI message; all decisions are audited.

---

## 21) Logging & telemetry

- Structured logs (JSON) for launcher, ES extension, and supervisor including session id, pid, op, path/addr, decision, latency.

- Metrics: ES decision rates, cache hit rates, prompt counts, resource usage; exposed to the CLI and UI.

---

## Implementation

- [`crates/ah-sandbox`](../../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/ah-sandbox-macos`](../../crates/ah-sandbox-macos): macOS Seatbelt sandbox profile generation (`SbplBuilder`) and sandbox initialization FFI.
- [`crates/ah-cli/src/sandbox.rs`](../../crates/ah-cli/src/sandbox.rs): CLI entry point for `ah sandbox` on macOS.
- [`crates/agentharborfs-fskit-host`](../../crates/agentharborfs-fskit-host): Apple FSKit filesystem host provider on macOS 15.4+.

## Key Integration Tests

- [`crates/ah-cli/tests/sandbox_path_classes.rs`](../../crates/ah-cli/tests/sandbox_path_classes.rs): Asserts §5.2 path classification invariants (workspace CoW, overlay caches, read-only passthrough, blacklisted paths, drive-wide default-deny).
- [`crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs`](../../crates/ah-cli/tests/sandbox_workspace_agentharborfs.rs): Tests macOS sandbox workspace isolation with AgentHarborFS and disable fallback.
