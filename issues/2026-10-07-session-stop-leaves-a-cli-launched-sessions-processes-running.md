# `ah session stop` leaves a CLI-launched session's processes running

|             |                                                  |
| ----------- | ------------------------------------------------ |
| Status      | in-progress (branch `claude/session-cli-fixes`)  |
| Recorded    | 2026-10-07                                       |
| Observed in | agent-harbor @ 038405d69                         |
| Area        | `crates/ah-rest-server/src/executor.rs` (`stop_task`) |

## Observed

```text
$ ah session stop e651f77b-737c-4960-94ac-e426e241e5bf; echo $?
0
$ ah session stop 290a1e1b-0609-4ddb-95d9-080258fdbeab; echo $?
0
```

Six minutes later the launch's whole tree was still running:

```text
4182587 ah session new --branch branch-7a4d6a38-… --role implementation --agent claude …
4183133 ah session new --no-record --branch branch-7a4d6a38-… …
4183311 ah tui acp-client --session-home … --acp-agent-cmd claude-code-acp --non-interactive …
4183310 slirp4netns --configure --mtu 1500 … tap0
```

and had to be killed by hand (the outer launcher only by `SIGKILL`).

## Expected

`specs/REST-Service/API.md` § "Stop / Cancel":

> `POST /api/v1/sessions/{id}/stop` → graceful stop (agent asked to wrap up).

A stop that marks the row stopped and asks nothing of the agent is not a stop.

## Evidence

`TaskExecutor::stop_task` retires only processes the daemon itself registered in
`running_tasks`. A session launched by the CLI is attached to the daemon through
its recorder (`recorder_senders`), which `cancel_task` signals and `stop_task`
does not.
