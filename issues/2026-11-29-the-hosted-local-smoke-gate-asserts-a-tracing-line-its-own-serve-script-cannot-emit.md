# The hosted-local smoke gate asserts a `tracing` line its own serve script cannot emit

**Status:** open — the recipe the Justfile designates for "reporting a green" cannot report one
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
