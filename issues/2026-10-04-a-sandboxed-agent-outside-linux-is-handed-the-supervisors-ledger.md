# A sandboxed agent on macOS and Windows is handed the supervisor's whole ledger by path

|             |                                                         |
| ----------- | ------------------------------------------------------- |
| Status      | open                                                    |
| Recorded    | 2026-10-04                                              |
| Observed in | agent-harbor @ 99ed7203c0 plus M6's third-deliverable tree |
| Area        | `crates/ah-cli/src/agent/start.rs` — the macOS and Windows sandbox arms |

## Observed

M6's third deliverable settles that an untrusted sandboxed agent must be given a
**capability** (`AH_SUPERVISOR_NOTIFY_SOCKET`, append one event) and not a
**path** (`AH_SUPERVISOR_DAEMON_DB_PATH`, a read-write handle to the
supervisor's entire ledger). On Linux that holds, by two mechanisms: the local
sandbox builds the child's environment from the closed allowlist
`SANDBOX_RUNTIME_PARENT_ENV_VARS`, which neither supervisor variable is on, and
`AgentStartArgs::bind_supervisor_notify_endpoint` binds the endpoint that
replaces it.

Neither mechanism exists on the other two sandbox arms.

`bind_supervisor_notify_endpoint` is declared `#[cfg(target_os = "linux")]` and
has no counterpart, so on macOS and Windows no endpoint is bound and
`supervisor_notify::endpoint_from_env` answers `None`.

And neither arm filters the child's environment. The macOS arm applies the
prepared command's variables to **this** process and then `launch_in_sandbox`
applies the Seatbelt profile and `execv`s in place, inheriting `environ`
verbatim — there is no `build_sandbox_process_environment` on that path, because
that function is itself Linux-only. The Windows arm starts from
`std::env::vars().collect()`.

Since `AH_SUPERVISOR_SESSION_ID` and `AH_SUPERVISOR_DAEMON_DB_PATH` are
deliberately **not** in `INTERNAL_ENV_VARS` — that is how `ah agent start`
learns which supervisor to bind an endpoint for — `scrub_internal_env_vars`
leaves them in place, and both reach the sandboxed agent. A sandboxed agent on
those platforms therefore holds exactly the handle the Linux design refuses to
hand it, and can read every session row, every parentage edge and every other
session's queue in the supervisor's database, and write to all of it.

## Expected

`specs/Agent-Notification-Channel.md` § "A sandboxed sub-session cannot be
handed a path, so it is handed a capability" states the rule without qualifying
it by platform, and gives the reason as a property of the data rather than of an
OS: a database path is a read-write handle to the supervisor's entire ledger
where the channel needs "append one event".

The channel does still *work* on those platforms — the pair reaches the agent,
so `ah agent issue confirmed` publishes — so this is a confidentiality and
integrity gap, not a silence. That is also why it is easy to miss: the
functional cell passes.

## Evidence

Read from the source rather than measured; this host is Linux and neither arm
can be exercised here. The three load-bearing facts are each a single
construct, cited by symbol:

- `AgentStartArgs::bind_supervisor_notify_endpoint` carries
  `#[cfg(target_os = "linux")]` and its only call site is inside the
  `#[cfg(target_os = "linux")]` sandbox block.
- the macOS arm's environment handling is a loop over
  `cmd.as_std().get_envs()` calling `std::env::set_var` on the current process,
  followed by `launch_in_sandbox`, which ends in `execv`.
- the Windows arm's is `let mut env_vars: Vec<(String, String)> =
  std::env::vars().collect();`.

`agent::start::tests::the_sandbox_env_carries_a_capability_and_not_the_supervisors_ledger`,
which pins the Linux behaviour, is itself `#[cfg(target_os = "linux")]`, so none
of the three claims it makes is asserted anywhere for the other two platforms.

The nested-launch half of this — an endpoint inherited from an enclosing launch
surviving into a launch that bound none — was the same gap on Linux's
non-sandbox arms and **is fixed**: `AH_SUPERVISOR_NOTIFY_SOCKET` is now a member
of `INTERNAL_ENV_VARS`, which is platform-independent. What remains is the pair.

## Suggested direction (optional)

Two directions, with different costs.

Windows is the cheaper one and the clearer win: that arm is already
spawn-and-wait — `run_in_job_object_with_dlls` returns an exit code and cleanup
follows — so `ah agent start` outlives the agent and *could* host an endpoint
exactly as the Linux arm does. The work is a non-Linux `cfg` on
`bind_supervisor_notify_endpoint`, a named-pipe or AF_UNIX transport decision,
and dropping the pair from the job object's environment.

macOS is structural. `launch_in_sandbox` `execv`s in place, so nothing survives
to serve a socket, and the arm would have to become spawn-and-wait first — which
has its own cost, since exec-in-place is what keeps the Seatbelt profile applied
to the agent itself. A narrower interim step is available and worth considering
on its own: scrub the pair from the environment on both arms and accept that the
channel is silent there, which trades a working-but-over-privileged channel for a
non-working one. That is a real trade-off and not obviously the right way round
— M6 exists because silence was the expensive failure — so it should be decided
rather than assumed.

Whichever is chosen, the platform-independent half is to make
`specs/Agent-Notification-Channel.md` say which platforms the capability rule
holds on, so the next reader is not told a rule that two of three arms do not
implement.

## Related

- `crates/ah-cli/src/supervisor_notify.rs` — the module doc now records this
  divergence rather than claiming the rule holds everywhere.
- `milestones/2026-10-01-agentic-ux-improvements.milestones.org` M6, third
  deliverable.
- `specs/Sandboxing/Local-Sandboxing-on-macOS.md`,
  `specs/Sandboxing/Local-Sandboxing-on-Windows.md`.
