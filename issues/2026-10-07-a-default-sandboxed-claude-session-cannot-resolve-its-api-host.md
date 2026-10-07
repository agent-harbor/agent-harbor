# A default sandboxed Claude session cannot resolve its API host

|             |                                                                  |
| ----------- | ---------------------------------------------------------------- |
| Status      | open                                                             |
| Recorded    | 2026-10-07                                                       |
| Observed in | agent-harbor `claude/session-cli-fixes` @ 2466217bd (gpu-server-001, inside the dev shell) |
| Area        | Linux local sandbox restricted egress (EG3 allowlist, in-netns filtering DNS resolver) |

## Observed

The documented loop (`ah branch create --fs-snapshots git --working-copy
worktree` → `ah session new --branch <id> --agent claude --non-interactive
--detach` → `ah session prompt <id> "Edit greet.py …"`) delivers the prompt, and
Claude answers it with:

```text
"error":{"code":-32603,"message":"Internal error: API Error: Can't reach the API server
— check your internet or DNS (ENOTFOUND)","data":{"errorKind":"server_error"}}
```

(detached run `83b06170-a47b-4fba-a498-c9c5c056ede8`). The same loop with
`--allow-network true` (session `77db831c-…`) works end to end: Claude edits
`greet.py` in the branch worktree and `ah session diff` shows it.

So in the default configuration — no `--allow-network`, which the planner turns
into an uplink restricted to the agent's LLM endpoint — the agent cannot resolve
that endpoint.

Two further confusions on the way: the session stayed `running` after its turn
failed, and nothing the caller reads (`ah session prompt` said `accepted`,
`ah agent monitor` was silent) reported that the turn errored; the reason was
only in the detached log.

## Expected

`crates/ah-cli/src/agent/start.rs` `sandbox_egress_plan`'s own contract:
"A network-isolated coding agent still needs to reach its own model endpoint …
restricted launches enable the uplink only together with an nftables allowlist."
The allowlisted endpoint must be reachable by name.

## Evidence

Measured as above. Not yet established: whether the allowlist was seeded with
the right host for an OAuth-authenticated Claude Code (the launch log reported
no `EG3:` line, because the inner launcher's logs do not cross the sandbox), or
whether the in-netns resolver fails to answer at all. The next step is
`AH_LOG_LEVEL=debug` on the inner launcher, which needs the allowlist widened
for it, or a `--no-record` launch that logs to the terminal.

## Related

- `issues/2026-10-07-a-delivered-prompt-to-a-cli-launched-session-is-never-projected.md`
