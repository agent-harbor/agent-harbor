<!-- cspell:ignore sandbx -->

# A misspelled configuration key or section is silently ignored, so a restraint can be lost with no diagnostic

|             |                                                                                |
| ----------- | ------------------------------------------------------------------------------ |
| Status      | open                                                                           |
| Recorded    | 2026-10-05                                                                     |
| Observed in | agent-harbor @ 068e3f25d5                                                      |
| Area        | `crates/config-core` (`schema::SchemaRoot`, `loader::validate_against_schema`) |

## Observed

`config_core::schema::SchemaRoot` carries `#[serde(deny_unknown_fields)]`, but
the generated JSON Schema does not, because the root's first field is
`#[serde(flatten)] pub ui: ah_config_types::ui::UiRoot` and `schemars` drops
`additionalProperties: false` for a flattened struct. Validation therefore
accepts any unknown key, at any depth where the same pattern repeats.

Measured with `$CARGO_TARGET_DIR/debug/ah` and `AH_HOME` on a scratch directory
holding only `config.toml`:

| `config.toml`                                                   | `ah config get editor`                                                                       |
| --------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| `editor = "vim"` + `not_a_key = 1`                              | `"vim"` (no warning)                                                                         |
| `editor = "vim"` + `[[default_agents]]` / `software = "claude"` | `"vim"`, and `ah config get default-agents` → `Configuration key 'default-agents' not found` |
| `editor = "vim"` + `[sandbx]` / `mode = "disabled"`             | `"vim"` (no warning)                                                                         |

The second row is the one that cost real time: `default_agents` with an
underscore "works" only in the sense that it is an unknown key nobody reads, so
a caller who writes the JSON/ENV spelling of the key in TOML gets no agent and
no message.

The third row is the security-relevant direction. A misspelled section name is
indistinguishable from an absent one, so a `[sandbox]` table a user wrote to
_narrow_ what a session may do — `allow-network = false`, a `profile`, a
`rw-paths` list — is dropped in silence if the section name is mistyped, and
the session runs with whatever the remaining layers permit.

With the **correctly spelled control beside it**, through
`ah config --explain-security` — which is the surface an operator would point
at this question:

```
$ cat $AH_HOME/config.toml                 # [sandbox]
editor = "vim"
[sandbox]
allow-network = false
mode = "static"
$ ah config get sandbox
{"allow-network":false,"mode":"static"}
$ ah config --explain-security | head -4
Security-critical configuration (effective after the monotonic policy floor):
session: no third-party grant
repository: …
layers: all present layers loaded
$ ah config --explain-security | grep -A1 '^sandbox.mode:'
sandbox.mode:
  requested value: "static"

$ cat $AH_HOME/config.toml                 # [sandbx] — one character
editor = "vim"
[sandbx]
allow-network = false
mode = "static"
$ ah config get sandbox ; echo "exit=$?"
Configuration key 'sandbox' not found
exit=1
$ ah config --explain-security | head -4
Security-critical configuration (effective after the monotonic policy floor):
session: no third-party grant
repository: …
layers: all present layers loaded
$ ah config --explain-security | grep -A1 '^sandbox.mode:'
sandbox.mode:
  requested value: (no scope set it)
```

`layers: all present layers loaded` in both: the audit surface added for
exactly this question reports the typo'd file as having been used. Nothing on
stderr either way.

## Expected

The root type declares the intent in code:

```rust
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct SchemaRoot {
```

and `SchemaRoot::credentials`'s own doc comment states the consequence it is
relying on, verbatim:

> The section exists because this root is `deny_unknown_fields`: a key with no
> schema makes the whole file fail to load, so an invariant over keys nobody can
> write is an invariant over nothing.

As measured, a key with no schema does **not** make the file fail to load. The
`[credentials]` section was added for a reason that does not hold.

`specs/Configuration.md` §Keys decides the general question in the course of
ruling out a different feature, verbatim:

> Any key adopting the suffix must state so explicitly, so an unrecognized
> `<key>-<os>` remains an error rather than a key that silently does nothing.

The sentence is about the `<key>-<os>` suffix, but its reason is not: it
states, as the behaviour already in force, that an unrecognized key is an error
and not something that silently does nothing. As measured, every unrecognized
key silently does nothing, so the clause rules out a feature on the strength of
a property the schema does not have.

§"A layer that does not load" states the diagnostic contract for a layer that
cannot be used; a key that is neither used nor reported falls outside it, and
the section's own argument — "the keys whose entire purpose is restraint are in
this file … **fails open while looking configured**" — applies to a misspelled
restraint exactly as it does to a discarded layer.

## Evidence

Validation behaviour, from a throwaway `config-core` test that compiled the
live schema and validated documents against it directly:

```
--- unknown key
  OK
```

for `editor="vim"\nnot_a_key=1\n`. The CLI rows in the table above were run as
`AH_HOME=<scratch> AH_LOG_LEVEL=error ah config get editor`.

The `additionalProperties` absence was read off the generated schema: the root
object has keys `["$schema", "definitions", "description", "properties",
"title", "type"]` and `v.get("additionalProperties")` is `None`.

## Suggested direction

Two options, with different costs, and the trade-off is real.

1. **Make the schema deny unknown root keys**, by hand-writing
   `JsonSchema for SchemaRoot` (or hoisting `UiRoot`'s fields into the root
   type so nothing is flattened) and emitting `additionalProperties: false`.
   A misspelled key then becomes a layer load failure, which
   `specs/Configuration.md` §"A layer that does not load" already reports with
   the key named. The cost is that a configuration file written for a _newer_
   `ah` stops loading entirely under an older one — and because a layer is
   all-or-nothing, that is the whole file, not the one key. For a repository's
   committed `.agents/config.toml` shared across a team on mixed versions, that
   is a real forward-compatibility break.

2. **Report unknown keys without failing the layer**: validate as now, and
   separately diff the document's keys against the schema's, warning on the
   leftovers through the same `config_core::warn_about_unloaded_layers` path.
   That keeps forward compatibility and still breaks the silence. It needs a
   recursive key walk the engine does not have today.

Option 2 preserves the property that makes option 1 dangerous, and the
diagnostic channel it needs now exists. Whichever is chosen, the
`SchemaRoot::credentials` doc comment should stop asserting the behaviour that
does not hold.

## Related

- `issues/2026-10-02-rest-task-creation-silently-ignores-extensions-and-idempotency-key.md`
  — the same class at the REST boundary (`CreateTaskRequest` has no
  `deny_unknown_fields`), with the same forward-compatibility trade-off written
  out.
- `issues/2026-10-05-the-checked-in-config-schema-describes-a-different-configuration-than-ah-validates-against.md`
  — the published schema would have made this visible.
- `issues/2026-10-05-a-discarded-configuration-layer-is-announced-only-on-stderr-so-a-machine-caller-cannot-see-it.md`
  — the adjacent gap on the channel: a layer that _is_ reported is reported
  where a machine caller cannot read it.
- `specs/Configuration.md` §"A layer that does not load".
