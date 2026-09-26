# Sandboxed reviewers get no network even though `ah review` passes `--allow-network true`

|             |                                                                                   |
| ----------- | --------------------------------------------------------------------------------- |
| Status      | open                                                                              |
| Recorded    | 2026-09-26                                                                        |
| Observed in | agent-harbor @ 05ce9055fc                                                         |
| Area        | reviewer sandbox networking; `crates/sandbox-core`, `crates/ah-cli/src/review.rs` |

## Observed

A six-reviewer run with the sandbox active never reached the model. The launcher log
accumulated the same error 36 times in about six minutes:

```
ERROR: Reconnecting... waiting for network
```

No reviewer produced any log output, none of the six wrote a status file, and no
report was produced.

The identical command with `--no-sandbox` added produced **zero** network errors, and
all six agents ran with CPU accumulating:

```
# sandbox active (no --no-sandbox): 36 network errors, 0 agents working
ah review changes dev^..HEAD --security-suite --agent codex \
  --working-copy worktree --fs-snapshots git --home-isolation host

# same target, sandbox off: 0 network errors, 6 agents working
ah review changes dev^..HEAD --security-suite --agent codex \
  --working-copy worktree --fs-snapshots git --home-isolation host --no-sandbox
```

Three minutes into the sandbox-free run, all six agent processes were alive with
4–5 seconds of CPU each and rising, and the launcher log held no network errors.

The host has working connectivity throughout: `codex exec` from the same shell
returns normally.

## Expected

`--allow-network true` should give the sandboxed agent working egress. `ah review`
requests exactly that on the caller's behalf: `effective_review_allow_network` returns
`Some(true)` whenever the sandbox is enabled, and the value is forwarded to the agent
as `--allow-network true`. An agent that cannot reach its own API is not a usable
reviewer, so with the documented default flags a sandboxed review cannot succeed.

Failing that, the failure must be loud. Not specified. Proposed: when the sandbox is
active and `--allow-network true` was requested, egress to the agent's API must either
work or abort the session with a diagnosis. Retrying "waiting for network" forever is
the worst of the three, because the run then presents as slow rather than broken —
and, combined with the hang recorded in the sibling issue, never terminates at all.

## Evidence

Same binary, same target, same flags apart from `--no-sandbox`; error counts taken
from the launcher log with `grep -c 'waiting for network'`. Agent liveness measured as
`pgrep -x '.codex-wrapped'` filtered to processes whose `/proc/<pid>/cwd` is a
reviewer worktree, with CPU time sampled over several minutes.

I did **not** determine the root cause. Two obvious candidates are ruled out:

- `slirp4netns`, which the sandbox uses for internet access, is present on `PATH`
  both inside and outside the dev shell (`slirp4netns-1.3.3`).
- `SandboxConfig`'s `egress_allowlist_hosts` and `egress_allowlist_ips` both default
  to empty, and the DNS-informed filtering path is gated on
  `!egress_allowlist_hosts.is_empty()`, so the EX8b allowlist should not be engaging
  at all with default configuration.

So the loss is somewhere between `--allow-network true` arriving at the agent command
and egress actually working inside the netns. Whether the flag is inert, or the
namespace is set up without the slirp4netns path, or the guest's resolver is
unreachable, is not established here.

## Suggested direction (optional)

A test that asserts egress from inside a sandbox built with `allow_network: Some(true)`
and default (empty) allowlists would localize this quickly and keep it localized —
the existing tests at `crates/ah-core/src/agent_executor.rs`
(`test_sandbox_config_to_cli_args_allow_network`) only pin that the **flag is
forwarded**, which is true here and not the property that broke.

## Related

- `issues/2026-09-26-review-run-hangs-when-a-reviewer-agent-exits-nonzero.md` — why
  this presents as a hang rather than an error
- `crates/sandbox-core/src/process/mod.rs` — `network_isolation`, slirp4netns, EX8b
