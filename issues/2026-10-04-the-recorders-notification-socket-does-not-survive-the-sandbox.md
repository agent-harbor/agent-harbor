# The recorder's notification socket is named inside the sandbox but cannot be reached from it

|             |                                                             |
| ----------- | ----------------------------------------------------------- |
| Status      | open                                                        |
| Recorded    | 2026-10-04                                                  |
| Observed in | agent-harbor @ 99ed7203c0 plus M6's third-deliverable tree   |
| Area        | `crates/ah-cli/src/agent_launchers.rs`, `crates/ah-cli/src/agent/start.rs` (the Linux local sandbox arm), `crates/ah-tui/src/record.rs` |

## Observed

`AH_NOTIFICATION_SOCKET` is a member of
`agent::start::SANDBOX_RUNTIME_PARENT_ENV_VARS`, so its **name** crosses the
Linux local sandbox's environment allowlist and a sandboxed agent is told where
the recorder's notification socket is. The socket itself is not there.

`agent_launchers::request_capture_notification_socket` allocates it directly
under the OS temp directory:

```rust
// macOS sockaddr_un paths are short (104 bytes including the NUL). Keeping
// this socket directly under the OS temp dir prevents long artifact paths
// from breaking transparent request capture before the agent starts.
std::env::temp_dir().join(format!("ahrc-{}-{short_session}.sock", std::process::id()))
```

and the sandbox gives the agent a **private `/tmp`**. Measured from inside a
default (sandboxed) `ah claude` launch, by a stand-in agent reading its own
`/proc/self/mountinfo`:

```
MNTNS=mnt:[4026534269]          # the host's is mnt:[4026531841]
TMP_ENTRIES=4                   # `ls -a /tmp | wc -l`; the host's is 5267
TMP_LIST=. .. .ah-dns-nsswitch.conf .ah-dns-resolv.conf
3508 504 0:77 / /tmp rw,nosuid,nodev,relatime - tmpfs tmpfs rw,size=262144k,uid=1000,gid=100
```

`/tmp` is a fresh private `tmpfs` holding nothing but the sandbox's own DNS stub
files. Nothing bind-mounts the notification socket's directory either: the three
pushes into `extended_mount_rw` on that arm are the task-manager socket's parent
directory, the request-capture **output** directory, and (as of M6's third
deliverable) the supervisor notification endpoint's directory. So an allowlisted
name points at a path that cannot exist.

## Expected

`specs/LLM-Request-Capture.md` describes `ah agent record` as creating and
advertising this socket for the process it launches, and the launched process in
the default configuration is sandboxed. A variable is on the sandbox allowlist
because the value is meant to be usable inside; `AH_TASK_MANAGER_SOCKET` is the
worked example — it is propagated *and* its directory is bind-mounted.
Advertising an endpoint that cannot be opened is worse than not advertising it,
because a consumer reports a connection failure rather than taking a route that
is available.

Not specified where the socket must be allocated. Proposed: a control-plane
endpoint belongs where `ah_core::task_manager_wire::ScopedSocketPath` puts one —
under `AH_SOCKET_DIR`, else `XDG_RUNTIME_DIR/ah` on Linux — in a `0700`
directory of its own, which the sandbox arm can then bind-mount the way it
already does for the task-manager socket.

## Evidence

The namespace, mount and `/tmp` figures above were taken by instrumenting the
stand-in agent of
`crates/ah-cli/tests/launched_sub_session_notifications.rs::a_sandboxed_sub_session_reaches_its_supervisor_through_the_append_only_endpoint`
to dump `/proc/self/ns/*`, `ls -a /tmp` and `/proc/self/mountinfo` to a path
outside the fixture, and running the suite unmodified otherwise. The
instrumentation was removed afterwards; the measurement is of the production
launch path.

The allowlist membership and the absence of a bind mount are read from the
source, not measured: `SANDBOX_RUNTIME_PARENT_ENV_VARS` lists
`AH_NOTIFICATION_SOCKET`, and `extended_mount_rw` has no fourth push. Whether a
sandboxed agent ever *tries* to connect — that is, whether transparent request
capture's consumer runs inside the sandbox at all — was **not** measured, so the
observable cost of this defect is unquantified. What is established is that the
name is reachable and the socket is not.

## Suggested direction (optional)

Either allocate it through `ScopedSocketPath` and bind-mount its directory on
the Linux arm, or remove `AH_NOTIFICATION_SOCKET` from
`SANDBOX_RUNTIME_PARENT_ENV_VARS` so a sandboxed consumer sees no name and takes
whatever route it has. The first is the right end state; the second is the
honest one until somebody needs the first, and it is a one-line change. The
trade-off against moving the path is the comment quoted above: `sockaddr_un` is
104 bytes including the NUL, and `ScopedSocketPath::new` already handles that by
falling back to a directory under canonical `/tmp` when the generated path would
reach its 100-byte limit — which on the sandbox arm is the case the bind mount
has to cover anyway.

## Related

- `crates/ah-cli/src/supervisor_notify.rs` — M6's append-only endpoint, which is
  a sibling of this socket rather than a verb on it partly *because* of this
  defect, and which does allocate through `ScopedSocketPath` and is
  bind-mounted.
- `specs/Agent-Notification-Channel.md` § "A launched sub-session and its
  supervisor".
- `specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1 — the private `/tmp`
  and which mounts are carried across it.
