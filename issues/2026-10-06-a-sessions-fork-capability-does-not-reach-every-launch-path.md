# A session launched by the daemon has no fork capability, so a fork cannot fork again

|             |                                                                                     |
| ----------- | ----------------------------------------------------------------------------------- |
| Status      | open (narrowed 2026-10-06; the original, wider claim was a fixture artefact and is corrected below. Re-verified 2026-10-07 by the campaign's final pass: the fixture diagnosis reproduces, and the bind-mount bullet below — which claimed a kill in combination — is corrected to unpinned) |
| Recorded    | 2026-10-06                                                                          |
| Observed in | agent-harbor @ 91996f7691 plus agentic-UX M10's tree; re-measured at a9e4150bc0     |
| Area        | `crates/ah-cli/src/session_fork.rs`, `crates/ah-cli/src/agent_launchers.rs`, `crates/ah-cli/src/agent/start.rs`, `crates/ah-tui/src/record.rs` |

## Observed

M10 gives a launched agent an in-session fork capability: a per-launch Unix
socket (`AH_SESSION_FORK_SOCKET`) whose holder can mark one moment on **its own**
session's timeline and branch from it, and nothing else. `ah agent command fork`
is the verb.

**The capability reaches the agent on every path a *launcher* starts, and on no
path the *daemon* starts.** Measured on this host with `ah` rebuilt first, from
the stand-in agent's own recorded environment
(`crates/ah-cli/tests/session_forks_itself.rs`):

| Launch                                                   | Endpoint bound for | Agent ran as | `AH_SESSION_FORK_SOCKET` | Fork |
| -------------------------------------------------------- | ------------------ | ------------ | ------------------------ | ---- |
| `ah claude … --no-sandbox` (the launcher is the host)     | the agent's own session | the same id | **present** | **works**; child resolves and carries its message |
| `ah claude …`, default `--sandbox`                        | the agent's own session | the same id | **present**, re-added after the sandbox allowlist | **works** |
| the **child session a fork creates**, launched by the daemon | nothing bound  | the child's id | **absent** | refused, naming the situation |

The third row is what is left. `ah agent record` is the agent's parent on that
path and spawns and waits, but the launcher that holds the substrate's
coordinates is not in the chain at all, and `agent::start`'s foreground launch
path `exec`s — its own comment says "the foreground exec/exit paths never
unwind" — so an endpoint bound there has no listener by the time the agent
connects (measured as a socket file present on disk answering `Connection
refused`). So an agent can fork once, and its fork cannot fork again.

It fails safely. `ah agent command fork` reports *"no session fork endpoint was
bound for this launch"* and exits non-zero with nothing on stdout, which is the
case `test_a_launch_with_no_registered_session_refuses_to_fork_and_says_why`
pins; and `SessionForkRequest::session_id` makes an endpoint inherited from an
enclosing launch a refusal naming both sessions rather than a silent fork of the
wrong one.

## Correction: the original claim was this issue's own fixture

This issue first said the capability reached the agent on **no** launch path,
that the endpoint was scoped to a different session than the agent's on every
one, and that both delivery sites were dead code. All three followed from one
fact that was not understood at the time: **a fork works, so one launch runs the
stand-in agent twice.** The second invocation is the agent of the child session
the fork created — launched by the daemon, correctly without an endpoint — and
while every invocation wrote the same fixture files, the child's record
overwrote its parent's. What was then read back was the child's: no socket, and a
session id that is not the one the endpoint was bound for.

The fixture now has the launch's own agent claim a directory atomically
(`mkdir`) before any fork of it exists, so only that invocation writes what a
cell asserts on. Neutralising that claim reproduces the old measurement exactly —
both delivery cells fail on "the launch must hand its own agent the name of the
fork endpoint it bound" — which is the evidence that the absent socket was the
fixture and not the product.

Two further claims recorded here do not survive measurement either:

* *"`agent_launchers::run_with_recording` is not always the agent's host."*
  On an unsandboxed launch it **is** — measured by walking `/proc` from inside
  the stand-in agent, whose parent chain is the launcher directly. The
  `53feed7c…`/`7d606c11…` mismatch recorded here was the same parent/child
  confusion as the table above.
* *"Under `scripts/run-test-suite.sh` a `--sandbox` launch does not reach the
  Linux local-sandbox arm, so it cannot be exercised by a cell."* It does. The
  agent's PID namespace differs from the test process's, which is that arm's
  signature, and `test_a_sandboxed_launch_delivers_its_fork_endpoint_across_the_boundary`
  asserts exactly that before it asserts anything else.

Both delivery sites are now measured rather than unpinned, each by the cell for
its own posture:

* deleting the launcher's export kills
  `test_a_launch_delivers_its_fork_endpoint_and_its_agent_forks_itself_through_it`
  (the sandboxed cell survives it, because with nothing to forward
  `agent::start`'s arm binds an endpoint of its own — the two sites cover for
  each other, which is why there are two cells);
* deleting the sandbox arm's allowlist re-add kills
  `test_a_sandboxed_launch_delivers_its_fork_endpoint_across_the_boundary`;
* the arm's bind mount of the socket's directory is **pinned by nothing**, and
  an earlier revision of this section said otherwise. All three states were
  measured: the fork mount removed alone, both mounts removed (six runs), and
  only the task-manager mount removed — three passed every time. The "killed in
  combination" recorded here does not reproduce, and cannot: `ah agent start`'s
  local-sandbox arm always builds its sandbox with `static_mode: false`
  (`crate::sandbox::create_sandbox_from_args_with_cgroup_root`), a `mount_rw`
  entry is a self-bind of a path to itself, and the dynamic posture seals
  nothing, so binding an already-visible directory to itself is a no-op.
  `mount_rw` is what re-opens paths in *static* mode, which this call site
  cannot select. The line still has a job — `mount_private_tmp_carrying_mounts`
  clones bind targets under `/tmp` across the private tmpfs, so the mount
  matters when the socket directory lands under the host `/tmp`, which is the
  production fallback with `XDG_RUNTIME_DIR` unset — but no cell reaches that
  layout, because the fixture repoints `AH_SOCKET_DIR` into its own temporary
  directory to fix its own flake. Recorded as unmeasured, not as a kill.

## Why it matters

Every working role prompt tells its agent to fork rather than spend its own
context on a side problem
(`ah-lib/roles/fragments/session-capabilities{,-lite}.md`). That is now true for
the agent a person or a caller launches. It is not true for that agent's own
fork, so a forked child told the same thing spends a turn discovering it cannot.
The prompt text already says what "no endpoint was bound" means and tells the
agent to record the defect instead of retrying, so the cost is bounded at one
turn.

## Suspected shape of the fix

The one process that is the agent's parent on **every** path, always spawns and
waits, and already owns the session id is the **recorder**
(`ah agent record`, `crates/ah-tui/src/record.rs`, which is where
`AH_SESSION_ID` is pushed into the agent's environment). Binding the endpoint
there would make the delivery structural rather than path-dependent. It is not
done here because `session_fork` lives in `ah-cli`, which `ah-tui` cannot depend
on, so it means moving the module down a crate (`ah-core` already hosts
`task_manager_wire::ScopedSocketPath`, which it uses).

A second candidate is the **task-manager socket**, which is the one control
channel measured present inside the sandbox in every probe and which the daemon
already owns: a `ForkSession` message on that union would need no new endpoint
and no new delivery at all. That is a change to an SSZ wire union and to the
daemon's handler, and is a milestone of its own.

## How to measure it

`scripts/run-test-suite.sh cargo nextest run -p ah-cli -E 'binary(session_forks_itself)'`
covers the first two rows of the table. The third has no cell: a forked child's
own agent is reached only by letting a launch's fork cascade, and the fixture
deliberately stops the cascade at one so a run costs one fork rather than a
tree. The child's recorded environment is kept in the fixture's
`later-agents.txt` and printed in the diagnostics of any failure, which is where
the "absent" of the third row is read from.
