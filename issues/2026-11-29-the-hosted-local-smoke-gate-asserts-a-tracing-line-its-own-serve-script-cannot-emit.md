# The hosted-local smoke gate inherits the caller's `RUST_LOG`, so a quiet caller fails a healthy stack

> [!IMPORTANT]
> **This issue's original title and diagnosis were WRONG, and the correction is
> at the bottom (`CORRECTED 2026-11-30`). Read that first.** The serve script
> needs no log level: `ah-rest-server` already defaults to a global `info`. The
> real fault was narrower — the gate inherited `RUST_LOG=error` from the
> reporting session's own environment — and the remedy this issue originally
> suggested would have been **inert** for exactly that case. The filename keeps
> the original framing because the record was already published under it.

**Status:** RESOLVED 2026-11-30 — fixed on the smoke side, with a
self-proving contract test (`tests/hosted_local_smoke_log_level_contract.py`,
`just test-hosted-local-smoke-log-level-contract`)
**Recorded:** 2026-11-29
**Observed on:** gpu-server-002, `agent-harbor` `agents` (worktree `5e4c1da4`),
`platform` at the pinned `f1a507e2`
**Area:** `scripts/hosted-local-serve.sh`; `scripts/hosted-local-smoke.sh`;
`Justfile` recipes `start-rest-server-hosted-local`,
`smoke-hosted-local-with-negative-control`

## Summary

`just smoke-hosted-local-with-negative-control` is the recipe the Justfile names
as the one to use when reporting a green:

> This is the recipe to run when reporting a green. … A smoke check only ever
> observed in its passing arm cannot be distinguished from one that asserts
> nothing.

**It cannot report a green**, because one of the three checks whose conjunction
is the verdict asserts a `tracing::info!` line, and the serve script it starts
the server with sets no log level, so nothing is emitted at `info`.

Measured, in that order:

```
=== positive arm: dev services UP, the check must report UP ===
  [PASS] postgres answers -- SELECT 42 returned 42 on 127.0.0.1:5572/agent_harbor
  [PASS] rest server answers -- GET http://127.0.0.1:8090/healthz -> 200
  [FAIL] third_party_posture logged -- no 'third_party_posture' line in
         .../hosted-local-smoke.server.log
hosted-local-smoke: 2/3 checks passed; stack_up=no
hosted-local-smoke: FAIL (expected the stack UP; it is not)
error: Recipe `smoke-hosted-local-with-negative-control` failed ... exit code 1
```

So the bring-up itself works — a real PostgreSQL answering a query and a real
`ah-rest-server` answering on its bind address — and the gate still fails.

## Why the third check cannot pass as wired

`scripts/hosted-local-smoke.sh` documents where the line comes from:

> `platform/crates/ah-platform-api/src/hosted_boot.rs:377`, immediately after
> arming the interlock: `tracing::info!(third_party_posture =
%third_party.describe_posture(), ...)`

The statement exists — at `hosted_boot.rs:398` in the pinned platform, so the
line number in the comment has drifted but the call is there. The problem is the
level filter:

1. `grep -nE 'RUST_LOG|tracing|log.level|--log' scripts/hosted-local-serve.sh`
   returns **no hits**: the script `exec`s the binary with no log
   configuration.
2. The resulting server log contains **no level markers at all** — counting
   `TRACE|DEBUG|INFO|WARN|ERROR` over it yields nothing. Its only content is the
   script's own echoes plus one `[ah-rest-server] Server listening on port 8090`
   line, which is not a `tracing` event.

So no `tracing` event of any level reaches that file, and an assertion on an
`info!` line is unsatisfiable.

## The control: the same gate passes with `RUST_LOG=info`

Same host, same build (cache-warm), same recipe, one environment variable added:

```
env RUST_LOG=info just smoke-hosted-local --expect-up
  [PASS] postgres answers -- SELECT 42 returned 42 on 127.0.0.1:5572/agent_harbor
  [PASS] rest server answers -- GET http://127.0.0.1:8090/healthz -> 200
  [PASS] third_party_posture names the refusal -- third_party_clients_enabled=false
hosted-local-smoke: 3/3 checks passed; stack_up=yes
hosted-local-smoke: PASS (stack is up)
```

and the line is then visible in the log:

```
third_party_posture=third_party_clients_enabled=false pin=cc669b1270d53c12...
```

That is the whole difference. It is a one-variable fix, and the control
establishes that nothing else about the bring-up was wrong.

## Suggested remedy, and one caution

Set the level in `scripts/hosted-local-serve.sh` rather than relying on the
caller's environment — `RUST_LOG="${RUST_LOG:-info}"` keeps an operator's
override working while making the gate self-sufficient. Setting it in the smoke
script instead would leave
`just start-rest-server-hosted-local` (the documented foreground way to run the
server) still silent, which is its own surprise: an operator who starts the
server that way sees no `tracing` output and no posture line.

**The caution is about what the gate was protecting.** The posture check is
there so a green names the third-party refusal and the build it was measured
against. Making it pass by relaxing the assertion would remove exactly that,
so the fix belongs on the emitting side, not the asserting side.

## Why this matters beyond the gate

The posture line is the only place the running process states
`third_party_clients_enabled=<bool>` with its measured per-plane build pin. With
no log level configured, a hosted-local server records nothing about its own
third-party posture, so an operator cannot tell from the logs whether the
interlock was armed. The gate noticed; an operator reading the log would not.

## CORRECTED 2026-11-30: the cause was an ambient `RUST_LOG=error`, not a missing level

Everything measured above happened. The **diagnosis** drawn from it does not
hold, and acting on the suggested remedy would have produced a change that
could not fix the observed failure.

### What the measurement missed

The two observations in "Why the third check cannot pass as wired" — that
`hosted-local-serve.sh` matches no `RUST_LOG|tracing|log.level|--log`, and that
the resulting log carries no level markers — are both true. The inference that
the first _causes_ the second is false, because the binary configures its own
level and does not need the script to:

- `crates/ah-rest-server/src/main.rs`: `--log-level` has
  `default_value = "info"`, passed to `ah_logging::init` as `default_level`.
- `ah_logging::default_env_filter_directive` turns that into a **global**
  directive, `info,ah_rest_server=info,` plus a handful of crates pinned down
  to `info`. It is not scoped to the component, so an `info!` from
  `ah-platform-api` passes it.
- `ah_logging::init_with_writer` builds the filter as
  `EnvFilter::try_from_default_env().unwrap_or_else(|_| …default…)`, so
  `RUST_LOG` **outranks** that default whenever it is set.

The reporting session had `RUST_LOG=error` exported in its own environment —
not by the dev shell, not by `repro.nim`, not by any script in the chain
(`grep` over `flake.nix`, `scripts/nix-env.sh`, `repro.nim`, `.envrc` and
`scripts/hosted-local-*.sh`: no hits). The gate inherited it.

### The three-arm control

One binary (`a79a3ed8…/debug/ah-rest-server`, built 2026-11-29 23:37), one
command, nothing varied but the variable:

| arm               | INFO lines | `Starting Agent Harbor REST API server` |
| ----------------- | ---------- | --------------------------------------- |
| `env -u RUST_LOG` | **25**     | yes                                     |
| `RUST_LOG=error`  | **0**      | no                                      |
| `RUST_LOG=info`   | **25**     | yes                                     |

The `error` arm's only output is `[ah-rest-server] Server listening on port …`
— which is the **exact content** this issue reported as the whole of the server
log. So the original log is fully explained by the ambient variable, and a
caller without it would have seen the gate pass.

(That control establishes the default level only. It took the SQLite path
because no `--config` was passed, so it says nothing about the real-hosted
boot, which is not what was in question.)

### Why the original remedy was inert

It proposed `RUST_LOG="${RUST_LOG:-info}"` in `scripts/hosted-local-serve.sh`.
`:-` expands to its default **only when the variable is unset or empty**, and
in the failing case `RUST_LOG` was set to `error`. The change would have left
the observed failure exactly as it was while appearing to address it — the
worst of the available outcomes. It was written into the tree and reverted
before commit, on noticing that the binary's default was already `info`.

### The real defect, and the fix that landed

A narrower one, and still worth fixing: **a check that asserts a log line must
control the log level of the process it launches.** As written, the recipe the
Justfile designates for reporting a green failed 2/3 for any caller quieter
than `info`, with a real PostgreSQL answering and a real server on its bind
address — and its failure message pointed at the posture, not at the level.

`scripts/hosted-local-smoke.sh` now:

- launches the serve script under `env RUST_LOG="$AH_HOSTED_LOCAL_SMOKE_RUST_LOG"`,
  defaulting to `info` **independently of the caller's `RUST_LOG`** (a default
  derived from it would reintroduce the fault), still overridable for someone
  who wants `debug` out of a smoke run;
- prints the level it forced and the caller's, so the run states it;
- names, in the failure itself, the level the server ran at and how many
  `tracing` lines the log holds — "0" distinguishes "the level failed" from
  "the posture was not reported", which is the distinction this investigation
  lacked.

`scripts/hosted-local-serve.sh` is deliberately left alone, so
`just start-rest-server-hosted-local` keeps honouring an operator's own level.

`tests/hosted_local_smoke_log_level_contract.py` pins all five properties and
**proves itself by mutation on every run** (5/5 rejected, with the unchanged
copy required to pass first). That arm caught a real weakness in the
contract's own first draft: a property asserting
`third_party_clients_enabled=false` as a file substring stayed green when the
operative comparison was replaced by a constant, because the string also
occurs in comments and in the PASS message. It now tests the live matcher.

### The method error worth keeping

I diagnosed a repository defect from a variable set in **my own session's
environment**, and did not check the binary's default before concluding that
the script's silence caused the log's silence. Two cheap steps would each have
caught it: `echo $RUST_LOG`, and reading `ah_logging::init` before asserting
what it does without `RUST_LOG`. The A/B I did run (`RUST_LOG=info` → 3/3) was
real, and still supported the wrong conclusion, because it only ever varied
the thing I already suspected and never tested its absence. **A two-arm A/B
that omits the unset arm cannot tell "X is required" from "X overrides
something broken in my environment."**
