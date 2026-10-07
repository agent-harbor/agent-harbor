# A detached empty start hands back a session id that no agent listens on

|             |                                                                                           |
| ----------- | ----------------------------------------------------------------------------------------- |
| Status      | in-progress (branch `claude/session-cli-fixes`)                                           |
| Recorded    | 2026-10-07                                                                                |
| Observed in | agent-harbor @ 038405d69                                                                  |
| Area        | `crates/ah-cli/src/agent_launchers.rs` (`run_with_recording`), `crates/ah-tui/src/acp_client.rs` |

## Observed

Following the core loop of `ah-lib/skills/Agentic-Development-With-Agent-Harbor.md`
on a Linux host, inside the dev shell, with a git-worktree branch:

```sh
ah branch create --name demo-edit2 --fs-snapshots git --working-copy worktree --json
ah session new --branch branch-7a4d6a38-… --role implementation \
  --agent claude --non-interactive --detach --json
# {"detached":true,"session_id":"e651f77b-737c-4960-94ac-e426e241e5bf", …}
ah session prompt e651f77b-… "Edit greet.py …"
# rejected: structured_prompt_unavailable        (exit status 0)
```

`ah session list --json` then showed **two** running sessions for the one launch:

```text
{"id":"290a1e1b-0609-4ddb-95d9-080258fdbeab","status":"running","ws":"/tmp/workspace","prov":"in_place"}
{"id":"e651f77b-737c-4960-94ac-e426e241e5bf","status":"running","ws":"…/scratchpad/demo","prov":"in_place"}
```

The detached run's log names the second id as the recorder's own:

```text
INFO ah_tui::record: Session ID: 290a1e1b-0609-4ddb-95d9-080258fdbeab
```

and the agent process was `ah tui acp-client … --acp-agent-cmd claude-code-acp
--non-interactive`. A prompt to `290a1e1b-…` answered `404 Session Not Found`.
An earlier attempt the same day (session `8b960b57-…`, recorder `b316198d-…`)
showed the same split, answered `rejected: delivery_uncertain`.

So the id the caller was handed names a session no agent is attached to, and
the session the agent runs in cannot be driven either.

## Expected

`specs/CLI/direct-launchers.md` § "Starting empty":

> `--non-interactive` with **no prompt** is a supported state and not an error
> path: the session is live, has an id, has run no turn, and waits for
> `ah session prompt <id> "…"`.

and `crates/ah-cli/src/review_detach.rs`'s own statement of the pinning
contract (`DETACHED_RUN_DIR_ENV`):

> Without it the child would mint a fresh UUID run directory and the id the
> caller was handed would name nothing — the single worst outcome available
> here, because a detached run is only reachable by its id.

## Evidence

- `run_with_recording` mints `uuid::Uuid::new_v4()` for the recorder's session
  instead of adopting the `AH_DETACHED_SESSION_ID` the detaching launcher
  pinned, so the printed id and the agent's id always differ on a detached
  recorded launch.
- `structured_prompt_socket_path` in `acp_client.rs` returns `None` for every
  `--non-interactive` launch ("Noninteractive ACP sessions deliberately stop
  after their first terminal status"), so an empty start — which has no first
  turn — never registers a prompt subscriber, whichever id it runs under.
- The milestone `2026-10-01-agentic-ux-improvements.milestones.org` records
  that M8's empty start was driven end to end only from `LocalTaskHarness`
  (interactive) and from an unsandboxed direct-socket launch, never through
  the documented CLI loop.

## Related

- `issues/2026-10-07-session-show-reports-the-live-checkout-for-a-branch-session.md`
- `specs/Auto-Daemonization.md` § "Choosing foreground or detached"
