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

`specs/Sandboxing/Agent-Harbor-Sandboxing-Strategies.md` § "5) Networking" states the
design principle directly:

> - **Egress off by default** (policy‑controlled) with simple **opt‑in** to enable;
>   **no inbound** unless explicitly configured.

`--allow-network true` is that opt-in. It is accepted, the sandbox still has no
egress, and the agent retries forever. The principle is not merely unmet; the opt-in
exists and does nothing, which is worse than if it were absent, because a caller
reading the flag concludes the network is on.

`ah review` requests the opt-in on the caller's behalf — `effective_review_allow_network`
returns `Some(true)` whenever the sandbox is enabled — so with default flags a
sandboxed review cannot reach any model and cannot succeed.

**Where the specification is incomplete, and why that matters here.**
`specs/Sandbox-Profiles.md` is marked `status: Early-Draft, Needs-Expansion` and it
does not say:

- which profile `ah review` selects for a reviewer (the `local` process sandbox is
  the evident answer, but it is nowhere stated);
- how `--allow-network` maps onto that profile's network options — the spec lists
  "Options include ... network" for `container` and "networking" for `vm` without
  defining the local profile's;
- whether the `local` profile is expected to reach the internet directly at all, or
  only through the brokered path that the named confinement profiles require
  ("**Brokered egress only** — no direct network").

That gap is what let this ship. If reviewers are meant to use brokered egress, then a
bare `--allow-network true` is unsatisfiable by design and the defect is that it is
accepted without a broker and without a diagnosis. If they are meant to have direct
egress, the defect is in the netns setup. The specification cannot currently settle
which, and it should: **proposed**, `Sandbox-Profiles.md` gains a per-profile
statement of egress mode and of how `--allow-network` is honoured or refused in each,
and a sandboxed session whose requested egress cannot be provided aborts with that
reason rather than retrying.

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
