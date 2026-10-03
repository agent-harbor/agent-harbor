# `ah --config <path> claude …` cannot be recorded: the recorded re-exec rebuilds an argv the parser then rejects

|             |                                                                                                                |
| ----------- | -------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                           |
| Recorded    | 2026-10-03                                                                                                     |
| Observed in | agent-harbor @ f33299a420                                                                                      |
| Area        | `crates/ah-cli/src/agent_launchers.rs` (`build_no_record_command`); `crates/ah-cli/src/lib.rs` (`Cli::config`) |

## Observed

Every direct agent launcher dies before starting an agent when the global
`--config` flag is given, because recording is on by default:

```
$ ah --config /tmp/empty.toml claude --non-interactive --no-viewer --no-sandbox \
    --working-copy in-place --cwd /tmp/work "find the defect"
error: unexpected argument '--no-record' found

  tip: 'claude --no-record' exists

Usage: ah [OPTIONS] [COMMAND]

For more information, try '--help'.
Error: Process exited with non-zero status: 2
```

Exit code 1 from the launcher, exit 2 from the re-exec, and no agent process.
`ah claude …` with no `--config` runs normally, and `ah --config <path> review
changes …` runs normally — the reviewer's own launch is spawned with a freshly
composed argv rather than a rebuilt one.

## Expected

Not specified for this flag's placement. Proposed: a launching command must
behave the same with and without `--config`, because
`specs/Configuration.md` makes the file layer part of the ordinary precedence
chain rather than an opt-in mode, and
`ah-lib/guides/Driving-The-AH-CLI.md` § "Divert the log before you start" already
tells an agent caller that these global flags go "before the subcommand".

## Evidence

Measured, not inferred — this is what made the direct-launcher cell in
`crates/ah-cli/tests/launched_sub_session_notifications.rs` isolate its
configuration through `HOME`/`AH_HOME` instead, and the reason is recorded on
`Supervised::supervising_command` there.

- `Cli::config` (`crates/ah-cli/src/lib.rs`) is declared `#[arg(long)]` with **no
  `global = true`**, unlike its siblings `--api-base-url`, `--fs-snapshots`,
  `--ah-lib` and the rest, so clap accepts it only before the subcommand — which
  is exactly where it then collides with the rebuild.
- `agent_launchers::build_no_record_command_from_args` drops `argv[0]` and
  inserts `--no-record` at **position 1**, on the comment's own stated
  assumption that "`env_args[0]` is the subcommand". With a global flag in front
  of the subcommand that assumption is false: the rebuilt argv is

  ```
  ah --config --no-record /tmp/empty.toml claude --non-interactive …
  ```

  so `--no-record` is inserted **between `--config` and its value**, and clap
  rejects it as a top-level argument. Measured by passing that exact shape by
  hand, which reproduces the identical error and `Usage: ah [OPTIONS] [COMMAND]`
  line — so the failure is the insertion _position_, not the flag's scope.

## Suggested direction (optional)

- **Insert `--no-record` after the real subcommand** rather than at position 1:
  skip the leading global flags and their values, and put it after the first
  argument that names a subcommand. Cost: the skip needs the set of global flags
  that take a value, so it has to be derived from the `clap` command rather than
  hard-coded, or it goes stale the next time one is added.
- **Make `--config` `global = true`**, like every other flag in that struct, so
  that `ah claude --config <path>` works and a caller has a placement that the
  rebuild does not disturb. **Measured: this does not fix the case above on its
  own** — with `global = true` the same invocation still dies with `unexpected
argument '--no-record' found`, because `--config` still takes a value and
  `--no-record` is still inserted in front of it. It is a usability improvement,
  not the fix. Cost: a subcommand that wants its own `--config` can no longer
  have one (`editor.rs` and `manager.rs` each define a different `--config`, so
  this needs checking against them).
- **Forward the resolved configuration rather than the flag**, through the
  environment the recorded child already inherits. Cost: a second way to say the
  same thing.

## Related

- `milestones/2026-10-01-agentic-ux-improvements.milestones.org` § M6, whose
  third deliverable records this as one of three things its verification pass
  measured and did not predict.
- `specs/Configuration.md` — the precedence chain this flag is the file layer of.
