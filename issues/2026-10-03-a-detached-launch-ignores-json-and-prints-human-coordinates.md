# A detached launch ignores `--json` and prints human coordinates to a caller that asked for a machine payload

|             |                                                      |
| ----------- | ---------------------------------------------------- |
| Status      | open                                                 |
| Recorded    | 2026-10-03                                           |
| Observed in | agent-harbor @ d576f3b4e2 plus M4's uncommitted work |
| Area        | `crates/ah-cli/src/review_detach.rs`, `run_detachable` / `detach_coordinates` |

## Observed

M4 of `milestones/2026-10-01-agentic-ux-improvements.milestones.org` gives
`ah task`, `ah implement`, `ah spec`, `ah plan` and `ah research` an `auto`
that detaches when `IN_AGENT_SHELL` is set. The decision is taken in
`review_detach::run_detachable`, above the command's own body, and the detached
branch prints `common_agent_flags::detach_coordinates` — four human-labelled
lines. `--json` is not consulted.

So an agent caller that asks for a machine payload gets prose:

```
$ env IN_AGENT_SHELL=probe AH_API_BASE_URL=http://127.0.0.1:1 \
    ah task create --json --non-interactive --prompt "probe" probe-branch
Error: the detached `ah task` run exited immediately with status 1 before it
could start; its output is in …/dr/f194c937-…/detached-run.log:
```

The error above is the fixture's dead base URL killing the child, which is how
this was made to finish in milliseconds; the point is the branch taken. On the
path where the child lives, the same invocation prints

```
session   <uuid>
logs      ah session logs <uuid> --tail 50
prompt    ah session prompt <uuid> --message "<your next instruction>"
stop      ah session stop <uuid>
detached: pid …, output …
```

`--json` was passed and nothing in that output is JSON. A caller piping it into
a parser gets a parse error, not a payload and not an explanation.

## Expected

`specs/CLI/task.md` (first section) states: "`--json` is a global flag and
returns the server payload". `ah --help` describes it as "Enable JSON output
mode for agent commands." Neither is qualified by the detach decision, and
`specs/Auto-Daemonization.md` § "What changes for the caller" prints only the
human block — it does not define a machine shape for coordinates, so there is
nothing for `run_detachable` to emit even if it wanted to.

So the specification is incomplete rather than violated in one place: the
coordinate block needs a declared JSON form, and the detached branch needs to
emit it when `--json` is set.

## Evidence

Measured with the command quoted above, against a repository created for the
probe, with `AH_DETACHED_RUNS_DIR` pointing into it. The run directory
`dr/f194c937-7058-4c1b-9d7e-deef31a41ef7/` was created, which is the
discriminator `tests/e2e-tests/launcher-commands/tests/launcher_detach.rs` uses
for "this invocation detached".

The mechanism is direct rather than inferred: `TaskCreateArgs::run` receives
`json: bool` and passes it only to `run_in_this_process`, which is the future
`run_detachable` may never poll. `crates/ah-cli/src/task.rs` has its `if json`
emission sites inside that body. The same shape holds for
`ImplementArgs::run`, `SpecNewArgs::run`, `PlanNewArgs::run` and
`DiscoverArgs::run`.

The six per-agent launchers are **not** affected in `auto`: their `auto` is
`DetachAuto::Explicit`, so they reach this only on an explicit `--detach`,
`AH_DETACH_AGENTS` or `agents.detach = "always"`.

## Suggested direction (optional)

Declare the coordinate block's JSON form in `specs/Auto-Daemonization.md`
§ "What changes for the caller" — the session id plus the three follow-up argv
vectors is the minimum that keeps the "no second id namespace" property — and
have `run_detachable` emit it when `--json` is set. `json` is already in scope
at the decision point in all five commands, so this is a field on
`DetachableWork` rather than new plumbing.

The trade-off against doing nothing: a caller that asked for JSON and got prose
cannot tell a detached launch from a crash, which is the confusion this
campaign treats as a defect of the same kind as a crash. The trade-off against
inventing the shape in code first: it becomes a contract on first use, and a
second shape later is worse than a late first one.

## Related

- `milestones/2026-10-01-agentic-ux-improvements.milestones.org`, M4, and its
  § "Known testing limitations" entry recording this
- `specs/Auto-Daemonization.md` § "Choosing foreground or detached" and
  § "What changes for the caller"
