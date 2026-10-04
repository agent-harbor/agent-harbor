# `just dev-services-*` cannot start or manage the development PostgreSQL

|             |                                                       |
| ----------- | ----------------------------------------------------- |
| Status      | fixed (2026-10-01)                                    |
| Recorded    | 2026-10-01                                            |
| Observed in | agent-harbor `9a7f50605` (`agents-to-dev-2026-09-30`) |
| Area        | development services, PostgreSQL-backed test suites   |

## Observed

`just dev-services-start` fails outright:

```
FTL start http server on localhost:8080 failed error="listen tcp 127.0.0.1:8080: bind: address already in use"
error: Recipe `dev-services-start` failed on line 5438 with exit code 1
```

and with that port freed it fails again:

```
FTL TUI startup error error="open /dev/tty: no such device or address"
```

`just dev-services-stop` does not stop anything — it prints process-compose's
usage text and exits. `just dev-services-status` reports
`Error: unknown command "ps" for "process-compose"`.

So there is no working documented way to bring up the development database.

This does not affect the automated suites: `just test-rust`, `just test-platform`
and the `*-pg` recipes stand up their own throwaway cluster via
`scripts/with-ephemeral-postgres.sh` and do not go through `dev-services-*` at
all (verified: the wrapper chain exports a working `DATABASE_URL` and `select 1`
succeeds through it). What is lost is the _interactive_ path — `just dev-psql`,
`just dev-postgres-url`, running a REST server against a persistent local
database, and any manual investigation of a schema between test runs.

## Expected

`just dev-services-start` starts the worktree's PostgreSQL and returns.
`just dev-services-stop` stops it. `just dev-services-status` reports on it.
All three work on a machine shared with other services, and in a non-interactive
context (a script, CI, or an agent session) with no controlling terminal.

## Investigation

Four independent defects, in `Justfile` (the `dev-services-*` recipes) and
`scripts/dev-postgres-setup.sh`:

1. **`up -d` does not mean detached.** In process-compose, `-d` is
   `--hide-disabled`; detached is `-D`/`--detached`. The recipe therefore runs
   in the foreground and tries to open its TUI, which fails wherever there is no
   `/dev/tty`.
2. **process-compose's own API port is not worktree-isolated.**
   `scripts/dev-postgres-setup.sh` carefully derives the PostgreSQL port from a
   hash of the worktree path (`5432 + offset`, giving 5438 here), and
   `scripts/dev-identity-setup.sh` does the same for Vault (8200+) and SPIRE
   (8081+). Nothing does it for the process-compose API, which stays on the
   default 8080 and collides with whatever else holds that port — on this shared
   build machine, another user's service.
3. **`down` is passed a flag it rejects.** `-f/--config` is a flag of `up` only.
   `process-compose -f process-compose.dev.yaml down` prints usage and stops
   nothing; plain `process-compose down` (with the right API address) works.
4. **`logs`/`ps` are not commands in the pinned process-compose.** The available
   commands are `list` and `process logs`; there is no top-level `ps` or `logs`.

The same four shapes are present in the `identity-services-*` recipes
(`up -d --tui=false`, `down -f …`, `logs -f`, `ps`), which have never been
exercised either.

## Resolution

The API transport is now a unix socket under the worktree's own state
directory, which removes the port question entirely instead of adding a fourth
hand-tuned port band. `PC_SOCKET_PATH` is exported by the two setup scripts, so
every recipe that already sources one inherits it, and `-U` is the only
per-command change:

```sh
export PC_SOCKET_PATH="$(dirname "$AH_DEV_PGDATA")/process-compose.sock"
process-compose -f process-compose.dev.yaml up -D -U   # start, detached
process-compose down -U                                 # stop
process-compose list -U                                 # status
process-compose process logs <name> -f -U               # logs
```

Verified end to end through the recipes themselves: `just dev-services-start`
returns with PostgreSQL accepting connections on this worktree's port,
`just dev-services-status` lists the four processes, `just dev-postgres-url`
prints the URL, and `just dev-services-stop` stops the cluster.

The `identity-services-*` family carried all four defects too and is fixed the
same way, but Vault and SPIRE were not exercised here, so that half is fixed by
inspection rather than by a run.

## Follow-on

A test should assert the recipes actually work, because all four defects are the
kind that only appear when someone runs them: the start recipe had evidently not
been run on a machine with a busy 8080 or without a TTY, and stop/status had
evidently not been run at all. At minimum, a check that `dev-services-start`
followed by a connectivity probe succeeds in a non-interactive shell. That is
not added here: it would start a real cluster in every run of whatever suite
owns it, so where it belongs needs a deliberate decision.
