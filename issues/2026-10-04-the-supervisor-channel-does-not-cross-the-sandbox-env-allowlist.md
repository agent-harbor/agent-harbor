# A launched sub-session's notifications still cannot reach its supervisor when the sandbox is on, which is the default

|             |                                                                                                                                                                                                                               |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                                                                                                                                          |
| Recorded    | 2026-10-04                                                                                                                                                                                                                    |
| Observed in | agent-harbor @ f33299a420 + M6's supervisor-channel fix                                                                                                                                                                       |
| Area        | `crates/ah-cli/src/agent/start.rs` (`SANDBOX_RUNTIME_PARENT_ENV_VARS`, `sandbox_parent_env_is_allowed`, `build_sandbox_process_environment`); `crates/ah-cli/src/session_progress.rs` (`supervisor_channel_env_for_children`) |

## Observed

M6's fix carries the supervising session and its daemon database to a launched
sub-session as `AH_SUPERVISOR_SESSION_ID` / `AH_SUPERVISOR_DAEMON_DB_PATH`. On
Linux the local sandbox builds the untrusted agent's environment from a closed
allowlist, and neither name is on it, so **both are dropped** and a sandboxed
sub-session is in exactly the pre-fix state.

The same launch, twice, against one fixture whose `$B` is a tempdir with its own
`HOME` and `AH_HOME`, with a stand-in `claude` behind the production
`AH_CLAUDE_BINARY` override that prints the environment it was given and then
runs the real `ah agent issue confirmed` with no `--session`. Only
`--no-sandbox` differs:

```
$ ah claude --non-interactive --no-viewer --no-sandbox --working-copy in-place --cwd $B/repo "probe"
AH_SESSION_ID=d4d66d9f-3dbd-40ec-8bfb-02394394e568
AH_SUPERVISOR_SESSION_ID=ses_super
AH_SUPERVISOR_DAEMON_DB_PATH=/home/zahary/.cache/ah-verify-m6/final/ah-home/daemon.sqlite
issue.confirmed published to session ses_super as event 1: session d4d66d9f-3dbd-40ec-8bfb-02394394e568 confirmed an issue: issues/2026-10-04-sandboxed-sub-session-found-this.md

$ ah claude --non-interactive --no-viewer              --working-copy in-place --cwd $B/repo "probe"
AH_SESSION_ID=323b75df-40c8-46ac-ab60-2fa2e10afea6
AH_SUPERVISOR_SESSION_ID=<unset>
AH_SUPERVISOR_DAEMON_DB_PATH=<unset>
confirmed issue_file:2026-10-04-sandboxed-sub-session-found-this.md at /home/zahary/.cache/ah-verify-m6/final/repo/issues/2026-10-04-sandboxed-sub-session-found-this.md — but nothing was published: no notification queue was reachable. One needs a recipient session (AH_SUPERVISOR_SESSION_ID, else AH_SESSION_ID, else a session this command registered) AND the daemon database holding it (AH_SUPERVISOR_DAEMON_DB_PATH, else this machine's); the session_progress log line names the one that was missing
```

The supervisor's queue was emptied between the two runs, and after the sandboxed
one it is still empty:

```
$ sqlite3 $B/ah-home/daemon.sqlite "select id, session_id, kind from agent_session_events"
(no rows)
```

This is the default configuration, not an exotic one: `ah agent start`'s own
diagnostic says so — "such as `ah codex` and `ah review` sandbox by default, so
drop `--no-sandbox`" — and `ReviewCommon::no_sandbox` is a plain `#[arg(long)]`
that defaults to `false`, so every reviewer in an `ah review` fan-out is
sandboxed unless the caller opts out.

## Expected

`specs/Agent-Notification-Channel.md` § "An issue was confirmed" → "What causes
one, what it carries, and what withdraws it" states, without qualification:

> A confirmation therefore reaches a supervisor from a supervising agent's own
> process, from its children, from an `ah exec` loop script, and from a
> sub-session the substrate launched on its behalf.

and § "Whose queue a producer publishes to" → "A launched sub-session and its
supervisor":

> So the recipient and its database travel **as a pair** —
> `AH_SUPERVISOR_SESSION_ID` and `AH_SUPERVISOR_DAEMON_DB_PATH` — exported
> together by whichever component displaces the child's inheritance, with the
> database resolved in that component, whose view of it is still the
> supervisor's.

A sandboxed reviewer is a sub-session the substrate launched on its behalf, and
the sandbox is a third component that displaces the child's inheritance —
alongside the recorded re-exec and `ah review`'s reviewer environment, both of
which the fix handles. The pair has to survive it.

## Evidence

Measured, not inferred.

- `build_sandbox_process_environment` (`crates/ah-cli/src/agent/start.rs`) keeps
  only parent variables that `sandbox_parent_env_is_allowed` admits:
  membership in `SANDBOX_RUNTIME_PARENT_ENV_VARS`, or one of the prefixes
  `LC_`, `AH_CMDTRACE_`, `AH_H5_FS_INTERPOSE_`, `AGENTHARBORFS_INTERPOSE_`.
  Neither supervisor variable matches. Driven directly with the five relevant
  names in the parent environment, the function returned
  `["PATH", "TEMP", "TMP", "TMPDIR"]`.
- `AH_SESSION_ID` survives only because the Linux arm re-adds it explicitly
  from the clap-captured `self.session_id` after the allowlist has dropped it.
  Nothing re-adds the supervisor pair, so the child resolves its recipient from
  the recording id — which is the first half of
  `issues/2026-10-03-a-launched-sub-sessions-notifications-cannot-reach-its-supervisor.md`,
  unchanged.
- The two end-to-end cells in
  `crates/ah-cli/tests/launched_sub_session_notifications.rs` both pass
  `--no-sandbox`, so neither sees this. The reviewer cell passes `--no-sandbox`
  to `ah review changes`, which forwards it to each reviewer launch.

**Not a widening of the sandbox's write set.** Worth stating explicitly, because
the obvious fix exports a host path into an untrusted process.
`crates/ah-cli/src/sandbox.rs`'s `create_sandbox_from_args_with_cgroup_root`
selects `static_mode: false`, and
`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.4.1 specifies that posture:

> Dynamic mode keeps the host view writable where DAC allows (interactive agent
> sessions write their own state under `$HOME`), applies `readonly-paths` … and
> leaves write gating to the supervisor (§5.3).

Measured: a stand-in agent inside the default sandbox read the supervisor's
`daemon.sqlite` and appended to it, and the appended bytes were present in the
host file afterwards. So the database is already reachable by that process and
naming it adds no access. Under `--mode static` the same write is default-denied
(§5.4.1's closed writable list), which is where the trade-off below bites.

## Suggested direction (optional)

- **Add the two names to `SANDBOX_RUNTIME_PARENT_ENV_VARS`.** Smallest change,
  and in dynamic mode it is sufficient on its own because the path is already
  writable. Cost: it says nothing for static mode, where the write is denied and
  the channel would fail with a `warn` instead of a publish — so the no-op moves
  rather than disappearing, and static mode is the REST direct-launch substrate.
- **Reach the queue through a socket rather than a path**, the way recorder
  events already do: `AH_NOTIFICATION_SOCKET` and `AH_TASK_MANAGER_SOCKET` are
  both on the allowlist and the Linux arm bind-mounts the task-manager socket's
  directory into the sandbox for exactly this reason. An append-only endpoint on
  the supervisor's side also narrows the capability from "read/write the
  supervisor's whole ledger" to "append one event", which is what the channel
  actually needs. Cost: a new endpoint and a protocol, and the producer's
  `AgentEventQueue` use becomes two code paths.
- **Have the supervisor poll its own queue for its children's confirmations**
  rather than letting a child write. Cost: this inverts the design the channel
  rests on — § "Whose queue a producer publishes to" exists because the reader
  cannot poll — so it is the least likely of the three.

## Related

- `issues/2026-10-03-a-launched-sub-sessions-notifications-cannot-reach-its-supervisor.md`
  was closed by M6's fix for the unsandboxed path; this is the same defect on
  the sandboxed path and is why M6's third deliverable stays un-ticked.
- `milestones/2026-10-01-agentic-ux-improvements.milestones.org` § M6, third
  deliverable.
- `specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md` § "Acceptance
  criteria" — "Default policy prevents writes outside approved locations" is the
  criterion the static-mode half of the trade-off has to respect.
