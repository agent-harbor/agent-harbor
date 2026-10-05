# `specs/config.schema.expected.json` describes a different configuration than the one `ah` validates against

|             |                                                                                       |
| ----------- | ------------------------------------------------------------------------------------- |
| Status      | open                                                                                  |
| Recorded    | 2026-10-05                                                                            |
| Observed in | agent-harbor @ 068e3f25d5                                                             |
| Area        | `crates/config-core` (`build.rs`, `schema_gate`), `specs/config.schema.expected.json` |

## Observed

The checked-in schema has **20 root properties**. The schema `ah` actually
validates every configuration layer against has **39**, and 51 definitions:

```
CHECKED-IN properties (20):
['browser-automation', 'browser-profile', 'chatgpt-username', 'codex-workspace',
 'editor', 'enforced', 'fleet', 'log-level', 'remote-server', 'rendezvous',
 'repo', 'sandbox', 'server', 'service-base-url', 'sharing',
 'terminal-multiplexer', 'tui-font', 'tui-font-style', 'ui', 'ui-default']

LIVE properties (39):
['agent-session-user', 'browser-automation', 'browser-profile',
 'chatgpt-username', 'codex-workspace', 'credentials', 'default-agents',
 'default-split-mode', 'editor', 'editor-open-command', 'editor-placement',
 'enforced', 'experimental', 'experimental-features', 'fleet',
 'fleet-followers', 'fleetctl', 'llm-provider', 'log-level', 'monitoring',
 'org', 'remote-server', 'rendezvous', 'repo', 'research', 'sandbox',
 'sandbox-profile', 'secret-shielding', 'server', 'service-base-url',
 'session', 'session-viewer', 'sharing', 'sudo', 'terminal-multiplexer',
 'tui-font', 'tui-font-style', 'ui', 'ui-default']
```

Every key named in `specs/Configuration.md` §"Security-critical keys and the
monotonic policy floor" is absent: no `credentials`, `monitoring`, `session`,
`secret-shielding`, `sudo`, `org`, `experimental` or `sandbox-profile`.

The one security-critical property that _is_ present is **wrong**. The
checked-in `sandbox` is an array of `{name, type}`:

```json
"sandbox": {
  "default": [],
  "items": {
    "properties": {
      "name": { "type": ["string", "null"] },
      "type": { "type": ["string", "null"] }
    },
    "type": "object"
  },
  "type": "array"
}
```

The live `sandbox` is `ah_config_types::sandbox::SandboxConfig` — an object with
`mode`, `allow-network`, `rw-paths` and the rest. A reader following the
published schema would write an array where `ah` requires a table.

The cause is that `crates/config-core/build.rs` renders the file from a
**hand-written minimal mirror** of the root type, declared inside the build
script, rather than from `config_core::schema::SchemaRoot`. Its `UiRoot` mirror
carries 13 of `ah_config_types::ui::UiRoot`'s fields, and its `RepoSection`,
`Fleet` and `SandboxProfile` mirrors are similarly reduced. The gate in
`config_core::schema_gate` then faithfully verifies the file against the
mirror, so it is green while the file and the real schema disagree.

## Expected

`config_core::schema_gate`'s own module documentation states what the file is
for, verbatim:

> `specs/config.schema.expected.json` is a **generated, checked-in** artifact:
> `build.rs` renders it from the `SchemaRoot` mirror it carries, and the file
> in `specs/` is the reviewable record of the resulting configuration surface.

A record of the configuration surface that omits half of it — including every
security-critical section — is not reviewable in the sense that sentence
claims.

`specs/Configuration.md` §"Configuration Schema, Validation & Evolution" is
more specific, and it names this file and its audience:

> 1. **Compact Agent Catalog**: Provides AI agents with a relatively small,
>    machine-readable resource (`specs/config.schema.expected.json`) capturing
>    the full configuration surface. Agents read this catalog to understand
>    available keys, discover types, detect pattern inconsistencies, and avoid
>    introducing redundant CLI flags.

and states the property the mirror breaks:

> 4. **Zero DRY Drift**: The JSON Schema is derived directly from the canonical
>    Rust structs in `crates/ah-config-types` and `crates/ah-cli/src/config.rs`
>    using `schemars::JsonSchema`.

It is not derived from those structs; it is derived from a reduced copy of a
reduced copy of them, declared in a build script. The same section's
§"Mutual Coverage Gate (Spec ↔ Implementation)" then requires, verbatim:

> - **Spec → Implementation**: Every configuration section or key defined in
>   `specs/Configuration.md` MUST exist in the code-generated schema.

§Keys defines `default-agents`, `agent-session-user` and
`command-execution-shell`, and the published schema contains none of the three.
Two of them (`default-agents`, `agent-session-user`) are in the **live** schema
and were lost to the mirror; `command-execution-shell` is in neither, which is
a separate gap this file would also have made visible.

`milestones/Configuration.status.md` ticks

> - [x] Build fails when schema differs from expected

which is true of the mirror and not of `SchemaRoot`.

## Evidence

```
$ python3 -c "
import json
d=json.load(open('specs/config.schema.expected.json'))
print(len(d['properties']), sorted(d['properties']))"
20 [...]
```

The live list is from a throwaway test in `config-core` that printed
`serde_json::to_value(schemars::schema_for!(config_core::schema::SchemaRoot))`'s
`properties` and `definitions` keys; the mirror is
`crates/config-core/build.rs`'s own `mod` of `UiRoot`/`RepoSection`/… , read
directly.

A second measurement from the same session, on a different consequence of the
same mirror: `milestones/Session-Sharing.milestones.org` claims
`SharingConfig` was "wired into `crates/config-core/src/schema.rs` and the
generated `specs/config.schema.expected.json`". `sharing` is in both, so that
claim holds — which is why the divergence is not obvious from any one key.

## Suggested direction

Render the file from `config_core::schema::SchemaRoot` itself rather than from a
mirror. The gate's documentation is honest that a mirror is what renders it
today — it says so in as many words — so this is a change to the arrangement
and not a repair of a slipped one; what it removes is a whole class of silent
divergence, by leaving nothing to diverge. The cost is that `build.rs` would
need `ah-config-types` as a build dependency (it currently has only `schemars`,
`serde` and `serde_json`), which pulls the real type graph into the build
script; the alternative — a test in `config-core`'s normal suite that asserts
the mirror and `SchemaRoot` generate the same document — keeps the build
script's dependencies small and moves the failure to the test suite, where the
gate module's doc comment says a generated artifact should be verified anyway.

Either way the first regeneration is a large diff, because 19 properties and
~45 definitions are missing.

## Related

- `specs/Configuration.md` §Keys, §"Security-critical keys and the monotonic
  policy floor".
- `milestones/Configuration.status.md` — "Build fails when schema differs from
  expected".
- `issues/2026-10-05-a-misspelled-configuration-key-is-silently-ignored.md` —
  the live schema's own `additionalProperties` hole, which this file would have
  made visible had it described the live schema.
