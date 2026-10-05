# A discarded configuration layer is announced only on stderr, so a caller that reads stdout and the exit status cannot see that a restraint was lost

|             |                                                                                                                  |
| ----------- | ---------------------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                                             |
| Recorded    | 2026-10-05                                                                                                       |
| Observed in | agent-harbor @ 068e3f25d5 + the uncommitted layer-diagnostic work on `local-agents`                              |
| Area        | `crates/config-core` (`warn_about_unloaded_layers`), `crates/ah-cli` (`config_commands`, every `--json` surface) |

## Observed

A discovered configuration layer that does not load is now reported — on
**standard error**, on every invocation that resolves configuration. Nothing
else changes: stdout carries the ordinary answer and the exit status is the
ordinary one. For a person at a terminal that is the right channel. For a
caller that reads stdout and `$?` — which is what an agent driving `ah` is —
the report does not exist.

Measured with `$CARGO_TARGET_DIR/debug/ah`, a user layer holding a TOML syntax
error plus a valid `[sandbox]` section, and `AH_LOG_LEVEL=error`:

```
$ cat $AH_HOME/config.toml
editor = "vim"
[sandbox]
mode = "static"
allow-network = false
this is broken

$ ah --config good.toml config get editor 2>/dev/null ; echo "exit=$?"
"emacs"
exit=0

$ ah --config good.toml config get editor 2>&1 >/dev/null
warning: configuration_layer_invalid: the User-scope configuration layer at
  …/config.toml is not a valid configuration layer, so it contributed nothing to
  the resolved configuration — line 5, column 6: expected `.`, `=`
warning: every setting in that file is being ignored, including any that
  restricts what a session may do. …
```

The caller asked for `editor`, got a plausible answer from a surviving layer,
and exit `0`. The layer that carried `allow-network = false` was dropped.

The same shape on the launch surface an agent actually drives:

```
$ ah session new --agent claude --non-interactive --detach --json 2>/dev/null ; echo "exit=$?"
{"detached":true,"session_id":"2b8af150-…","follow_up":{…}}
exit=0
```

A clean coordinate, exit `0`, and the session runs with the sandbox
configuration absent.

Two surfaces that could carry it, and neither does today:

- **`--json`.** `ah config get` has no JSON shape at all:
  `ConfigCommands::Get` is dispatched through `ConfigCommands::run(self,
global_config)`, which never receives the global `cli.json`, and
  `get_config_value` `println!`s the raw value. `ah --json config get editor`
  prints `"vim"`, exactly as without the flag. The `--json` surfaces that do
  exist (`ah session new --json` above) publish a fixed object with no field
  for a resolution diagnostic.
- **The exit status.** Unchanged, deliberately — see Expected.

`ah config --explain-security` _does_ report it, as a
`LAYER NOT LOADED: …` line, and is the only surface that does:

```
Security-critical configuration (effective after the monotonic policy floor):
session: no third-party grant
repository: /home/zahary/ah/security/agent-harbor
LAYER NOT LOADED: configuration_layer_invalid: the User-scope configuration
  layer at …/config.toml is not a valid configuration layer, …
```

It has no machine-readable form either: the report is prose on stdout, and
`ah config --explain-security --json` is not a flag.

## Expected

`specs/Configuration.md` §"A layer that does not load" specifies the channel,
verbatim, and this behaviour conforms to it:

> The warning names the scope, the absolute path, and the **failing key or the
> failing line**, and goes to standard error on every invocation that resolves
> configuration — not to the log, because the log level is itself a
> configuration key and logging is initialized after the merge.

So stderr is not the defect. What no document decides is whether a **machine**
consumer has any way to see it.

**Not specified. Proposed:** the same section's own argument settles it one
level up —

> the keys whose entire purpose is restraint are in this file. Losing the
> `[sandbox]` profile, its `rw-paths`, `allow-network`, the `[secret-shielding]`
> mode or the `[credentials]` scope **fails open while looking configured**

— and a caller that cannot read the warning is in exactly the state that
sentence describes. `specs/CLI/README.md` §"Global Behavior and Flags" states what `--json`
is for, verbatim:

> - `--json`: Emit machine-readable JSON.

A diagnostic that exists only as prose on another stream is outside that
contract by construction.

The **exit status is the wrong carrier**, and that is a decision rather than an
omission. The same section rejects refusing the command for a discovered
layer:

> The system layer is not writable by the user whose CLI it would break; a
> repository's `.agents/config.toml` is untrusted input, so one committed typo
> would be a denial of service against everyone who checks the repository out;
> and the command that repairs the file is `ah config`, which resolves
> configuration itself.

A non-zero exit is that refusal for every caller that checks `$?`, including
`set -e` scripts and `ah`'s own recorded re-execs — one committed typo in a
repository's `.agents/config.toml` would fail every such invocation. The
argument against refusing applies unchanged to failing the status.

## Evidence

Every block above was run against `$CARGO_TARGET_DIR/debug/ah` built from the
tree named in `Observed in`, with `AH_HOME` on a scratch directory and
`AH_LOG_LEVEL=error`. The `--json`-is-ignored claim is read off the code
(`ConfigCommands::run`'s signature and `get_config_value`'s `println!`) **and**
measured (`ah --json config get editor` prints the same bytes as without the
flag).

Not measured: whether any agent harness in use actually discards stderr. The
claim here is narrower and does not depend on it — the report is absent from
stdout, from `--json` and from the exit status, so a consumer of those three
cannot see it however it is wired.

## Suggested direction

Three options, and the cheapest is not obviously the right one.

1. **A field on the `--json` surfaces.** Add the unloaded layers to the objects
   `--json` already publishes (`ah session new`, `ah agent start`, …) as a
   `configuration_warnings` array of `{scope, path, faults}`. The record
   already exists — `config_core::Resolved::layer_errors` carries it, with
   value-free `LayerFault`s — so this is plumbing, not new information. The
   cost is that it touches every `--json` shape and each one is a published
   contract (`public-repo/api/openapi.json` for the REST mirrors), so the edit
   is wide and the golden moves.
2. **A machine-readable audit surface.** Give `ah config --explain-security` a
   `--json` form and let that be the single place a caller asks "was my
   configuration used?". Narrow, already the documented audit surface, and it
   does not move any existing contract — but it only helps a caller that
   thinks to ask, which is the property that made the original silence
   expensive.
3. **`ah config get` honours `--json`** and reports the warnings in it. Smallest
   useful step, and it closes the surface an agent is most likely to point at a
   configuration question. Does nothing for the launch surfaces.

(2) and (3) compose and neither moves a published contract; (1) is the only one
that reaches a caller who never asks, and is the only one with a real cost.
Whichever is chosen, the exit status should stay as it is, for the reason in
Expected.

## Related

- `specs/Configuration.md` §"A layer that does not load" — the channel this
  conforms to, and the argument that makes the gap matter.
- `issues/2026-10-05-a-misspelled-configuration-key-is-silently-ignored.md` —
  the same "a restraint was lost and nobody was told" shape, one level down: a
  misspelled key is not reported on _any_ channel.
- `issues/2026-10-05-the-tui-silently-discards-a-default-agents-array-it-cannot-read.md`
  — the third reader of the same key, which reports on no channel at all.
