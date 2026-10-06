# A session's fork capability reaches the agent on some launch paths and not others

|             |                                                                                     |
| ----------- | ----------------------------------------------------------------------------------- |
| Status      | open                                                                                |
| Recorded    | 2026-10-06                                                                          |
| Observed in | agent-harbor @ 91996f7691 plus agentic-UX M10's tree                                |
| Area        | `crates/ah-cli/src/session_fork.rs`, `crates/ah-cli/src/agent_launchers.rs`, `crates/ah-cli/src/agent/start.rs`, `crates/ah-tui/src/record.rs` |

## Observed

M10 gives a launched agent an in-session fork capability: a per-launch Unix
socket (`AH_SESSION_FORK_SOCKET`) whose holder can mark one moment on **its own**
session's timeline and branch from it, and nothing else. `ah agent command fork`
is the verb. The capability itself works — measured end to end against a real
daemon, a real session, a real endpoint and the real binary by
`crates/ah-cli/tests/session_forks_itself.rs::test_a_session_forks_itself_through_its_bound_endpoint`.

**What is not reliable is the delivery of the socket's name to the agent.**
Measured by hand on this host, each run on a cold `AH_HOME`, with the binary
rebuilt first:

| Launch                                                            | `AH_SESSION_FORK_SOCKET` in the agent | Fork |
| ----------------------------------------------------------------- | ------------------------------------- | ---- |
| `ah claude --non-interactive --no-viewer` (default, sandboxed)     | present, scoped to the agent's own session | works, child session created and resolvable |
| the same, repeated later                                           | absent                                 | refused |
| `ah claude … --no-sandbox`                                         | absent, or present but scoped to a **different** session | refused |
| a forked child session launched by the **daemon**                  | present, host already gone (`Connection refused`) | refused |

**Re-measured by M10's verification pass, and the first row did not reproduce.**
Three further hand runs on this host — the fixture of
`crates/ah-cli/tests/session_forks_itself.rs` replayed as a shell script, each
on a cold `AH_HOME` with `ah` rebuilt first, two `--no-sandbox` and one default
`--sandbox` — gave the **same** result every time:

| Run | Posture      | Endpoint bound for | Agent ran as | `AH_SESSION_FORK_SOCKET` in the agent | Fork |
| --- | ------------ | ------------------ | ------------ | ------------------------------------- | ---- |
| 1   | `--no-sandbox` | `77170c8e-…`     | `5b87af58-…` | **absent**                            | refused (404 at the moment call) |
| 2   | `--no-sandbox` | `9a68e032-…`     | `f3568a59-…` | **absent**                            | refused (404 at the moment call) |
| 3   | default (`--sandbox`) | `7fc272f0-…` | `0a979344-…` | **absent**                            | refused (404 at the moment call) |

So on this host the capability reaches the agent on **no** launch path, and the
endpoint is scoped to a different session from the agent's on every one of
them. Run 3 did not reach the Linux local-sandbox arm at all (nothing in the
launch log records the arm or its bind mounts), which is consistent with that
arm being unreachable in the Nix dev shell rather than with the arm being
wrong. The successful default-sandboxed measurement recorded above should be
treated as unconfirmed until it is reproduced.

Mutation-tested as well, because "unpinned" understates it: deleting
`agent_launchers::run_with_recording`'s export, and deleting the sandbox arm's
re-add *and* its bind mount, each leave every cell in `ah-cli` green. Neither
delivery site is measured by anything.

The cause is that no single process in the launch chain is reliably both (a) the
agent's parent and (b) still holding the substrate's coordinates:

- `agent_launchers::run_with_recording` holds the session id it generated and
  the daemon's coordinates, and awaits the recorded child — but it is **not
  always the agent's host**. Measured: one launch bound an endpoint for session
  `53feed7c-…` while the agent ran as `7d606c11-…`.
- `agent::start`'s foreground launch path `exec`s (its own comment: "the
  foreground exec/exit paths never unwind"), so an endpoint bound there has no
  listener by the time the agent connects. Measured as a socket file present on
  disk answering `Connection refused`.
- `agent::start`'s Linux local-sandbox arm does spawn-and-wait and is the
  agent's parent, which is why M6's supervisor notification endpoint is bound
  there — but under `scripts/run-test-suite.sh`'s environment that arm is not
  the one a `--sandbox` launch takes, so it cannot be relied on either and
  cannot be exercised by a cell.

## Why it matters

Every working role prompt now tells its agent to fork rather than spend its own
context on a side problem
(`ah-lib/roles/fragments/session-capabilities{,-lite}.md`). The prompt text is
written so that it is not a lie where the capability is absent — it says what
"no endpoint was bound" means and tells the agent to record the defect instead
of retrying — but an agent that is told to fork and intermittently cannot is
still being asked to behave differently from run to run for reasons it has no
way to see.

## Mitigation in place

`SessionForkRequest::session_id` lets the caller state which session it believes
it is, and a mismatch is **refused naming both sessions** rather than forking
the wrong one. So the worst outcome — an inherited endpoint silently forking an
enclosing session — is a loud refusal. That is a guard, not a fix.

## Suspected shape of the fix

The one process that is the agent's parent on **every** path, always
spawns-and-waits, and already owns the session id is the **recorder**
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

## Not reproducible under the test harness

The default-sandboxed success was measured by hand twice and could not be
reproduced under `scripts/run-test-suite.sh`, where the same launch does not
reach the local-sandbox arm. Anyone working on this should measure by hand
first and treat a green suite as insufficient evidence.
