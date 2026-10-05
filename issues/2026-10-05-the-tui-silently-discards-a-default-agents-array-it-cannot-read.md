# The TUI silently discards a `default-agents` array it cannot read

|             |                                           |
| ----------- | ----------------------------------------- |
| Status      | open                                      |
| Recorded    | 2026-10-05                                |
| Observed in | agent-harbor @ 068e3f25d5                 |
| Area        | `crates/ah-tui` (`Settings::from_config`) |

## Observed

`ah_tui::settings`'s `Settings::from_config` reads the key and throws away any
deserialization failure:

```rust
if let Some(default_agents_config) = config.json.get("default-agents") {
    if let Ok(agents) =
        serde_json::from_value::<Vec<AgentChoice>>(default_agents_config.clone())
    {
        if !agents.is_empty() {
            …
            settings.default_agents = Some(normalized_agents);
        }
    }
}
```

There is no `else`. An array the TUI cannot read leaves `default_agents` as
`None`, which is the same state as "the key is not set", and the function then
falls through to the simpler `agents` key and finally to its own defaults. The
user sees the agent selector populated from somewhere other than the file they
edited, with nothing said.

The reachable failure is an unknown `software` spelling. The configuration
schema deliberately does not restate the agent-alias registry (see
`ah_domain_types`'s `AgentSoftwareSpelling`), so such a layer **loads** and the
spelling is refused where it is interpreted. Measured with
`$CARGO_TARGET_DIR/debug/ah`, `AH_HOME` on a scratch directory holding

```toml
editor = "vim"
[[default-agents]]
software = "clade"
```

```
$ ah config get editor
"vim"

$ ah session new --non-interactive --detach --json
Error: 'clade' is not an agent Agent Harbor knows. Known agents: codex, claude,
copilot, gemini, opencode, qwen, cursor-cli, cursor-gui, goose, grok, amp, agy,
antigravity, acp, cloud-codex, cloud-copilot, cloud-cursor, cloud-jules
```

`ah session new` names the spelling and lists the alternatives.
`ah task`'s reader (`default_agents_from_config`) attaches
`.context("invalid default-agents config")` and fails. The TUI is the one
reader of the three that says nothing.

## Expected

`specs/TUI-PRD.md` §Configuration states the requirement for this surface,
verbatim:

> - **Validation**: Schema validation before writing to disk
> - **Error Handling**: Clear error messages for invalid configurations

A configuration the TUI cannot read is an invalid configuration, and the
current error message for it is no message.

`specs/Configuration.md` §"A layer that does not load" settles the same
question one level down — a configuration the engine cannot use is reported,
naming the file and the key — and the argument there applies unchanged to a
key one reader cannot use.

## Evidence

The code is quoted above from `crates/ah-tui/src/settings.rs`
(`Settings::from_config`). The three-reader comparison was measured in one
session against the commit named: the same `config.toml` through
`ah config get editor`, `ah session new`, and (by reading
`ah_cli::task`'s `TaskArgs::default_agents_from_config`) `ah task`. The TUI arm
was **not** driven end to end — it is read off the code, because reaching it
needs a terminal session — so "the user sees the selector populated from
somewhere else" is inferred from `settings.default_agents.is_none()` taking the
`agents`-key branch immediately below, not observed on screen.

## Suggested direction

Report instead of discarding: keep loading the rest of the settings (the TUI
should still start), and surface the failure the way the engine now surfaces a
layer that did not load — naming the key and the reason. `serde_path_to_error`
is already a `config-core` dependency and would give the entry index
(`default-agents.0.software`) rather than just the array.

The alternative — refusing to start the TUI — is worse here than at the CLI
boundary, because the TUI is also the editor for the file that is broken.

## Related

- `milestones/TUI.status.md` notes under the settings dialog that "additional
  coverage is still needed for corrupted configs"; that is a testing gap, and
  this is the behaviour the tests would have found.
- `issues/2026-10-05-a-discarded-configuration-layer-is-announced-only-on-stderr-so-a-machine-caller-cannot-see-it.md`
  — the same key's diagnostic, reported on a channel a machine caller cannot
  read.
- `specs/Configuration.md` §"A layer that does not load" — the diagnostic
  contract this reader is the exception to.
