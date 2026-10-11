# AH CLI: Extensions Management

[← Back to CLI Overview](README.md)

---

## Extensions Management (`ah extensions ...`)

Extensions are named packages bundling skills, MCP servers, plugins, required credentials, and UI surfaces into reusable units, translated into each agent's native format at launch and synced to executors.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the CLI commands, exit codes, and flag mappings for managing Extensions. For package manifests, security sandboxing, and trust tier validation, see the domain specification: [Extensions.md](../Extensions.md).

```text
ah extensions [--json] <SUBCOMMAND>

DESCRIPTION
  Manage Extensions — unified add-on units bundling agent-affecting capabilities (skill
  files, MCP servers, plugins, and credentials) and workspace UI surfaces (`[[ui_plugins]]`),
  translated to each agent's native format at launch and synced to the executor. Enablement
  and per-extension options are managed via configuration — the `extensions.<name>.enabled` and
  `extensions.<name>.options.<key>` keys of the `extensions` config fragment, sourced across
  the database scopes (tenant / team / workspace / repo) and config-file layers.
```

### ah extensions list

```text
ah extensions list [OPTIONS]

DESCRIPTION
  List available and default-enabled Extensions by scope, each with its enablement state.
  A disabled Extension (whose offered catalog entry was removed) is displayed with its
  `disabled_reason` and remediation text, never silently dropped.

OPTIONS
  --scope <SCOPE>              Filter by scope (tenant, team, workspace, repo)
  --installed                  Show only locally cached/installed Extensions
  --active                     Show Extensions enabled for the current workspace
  --json                       Output the list in structured JSON format
```

### ah extensions info

```text
ah extensions info <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Show an Extension's manifest: title, readme, skills, MCP servers, plugins, UI plugins,
  required credentials, options schema, declared capabilities, session effects, and — when
  the Extension is disabled — its remediation instructions.

OPTIONS
  --json                       Output metadata as JSON
```

### ah extensions add

```text
ah extensions add <NAME> [OPTIONS]

DESCRIPTION
  Enable an Extension by setting `extensions.<NAME>.enabled = true` in the `extensions`
  fragment at the chosen scope. Repo-scope enablement propagates to every workspace
  including the repo.

OPTIONS
  --from <PATH>                Add/install from a local file or directory
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)
  --yes                        Bypass interactive confirmation for unsigned sources under warn policy
```

### ah extensions remove

```text
ah extensions remove <NAME> [OPTIONS]

DESCRIPTION
  Disable an Extension by clearing or setting `extensions.<NAME>.enabled = false` in the
  `extensions` fragment at the chosen scope.

OPTIONS
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)
```

### ah extensions options

```text
ah extensions options <NAME> --set KEY=VALUE [OPTIONS]

DESCRIPTION
  Configure extension options via `extensions.<NAME>.options.<KEY>`. Keys and value types
  are validated against the manifest's `[[options]]` schema; `secret-ref` options resolve
  to vault credentials rather than plaintext values.

OPTIONS
  --set <KEY=VALUE>            Option key and value (repeatable)
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)

EXAMPLES
  ah extensions options repo-stats --set project=storefront --set window=90d --scope repo
```

### ah extensions install

```text
ah extensions install <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Fetch a signed Extension from the Marketplace registry, verify its signature against
  configured trust anchors, and add it to the local cache.

OPTIONS
  --from <PATH>                Install from a local source package or directory
  --force                      Re-download and build even if already present in cache
```

### ah extensions publish

```text
ah extensions publish <PATH> [OPTIONS]

DESCRIPTION
  Publish a signed Extension package to the configured Marketplace registry (requires the
  `publication.approve` grant).
```

### Planned Changes: Enabled Practices

☐ **Per-scope enable and disable.** Two subcommands write only an Extension's
enablement key. They are the CLI form of the per-scope toggles in the
[Practices view](../Enabled-Practices.md#the-practices-view):

```text
ah extensions enable <NAME> [OPTIONS]
ah extensions disable <NAME> [OPTIONS]

DESCRIPTION
  `enable` writes `extensions.<NAME>.enabled = true` and `disable` writes
  `extensions.<NAME>.enabled = false` in the `extensions` fragment at the chosen
  scope. With `--clear`, either command removes the key at that scope instead, so the
  effective value is inherited from lower-precedence scopes or the built-in default.

OPTIONS
  --scope <SCOPE>              Scope to update (tenant, team, workspace, repo; default: tenant)
  --clear                      Remove the key at the scope instead of writing it

EXAMPLES
  ah extensions disable spec-driven-development --scope repo
  ah extensions enable agents-branch-workflow --scope repo
```

They differ from `add` and `remove`. `add` brings an Extension into the local store,
under the trust policy, before enabling it. `remove` also clears the
`extensions.<NAME>.disabled` state and can purge the package. `enable` and
`disable` install, verify and purge nothing, and they never touch the disabled
state. A built-in Extension that is enabled by default can be turned off only by an
explicit `false`, because its default is the lowest-precedence value of the key.
`disable` writes that `false`; clearing a key cannot write it.

`enable` refuses an Extension that is not installed. Either command refuses to write
a key that a higher-precedence scope pins, and names the pinning scope as
`ah config --explain` reports it. Either command also refuses a write that would make
enablement resolution fail for that scope. The refusal reports the exclusive-slot,
contract, `depends_on` or `conflicts` failure with the origins of the keys involved
([Extensions → Slots](../Extensions.md#slots)). To switch the provider of an
exclusive slot, `disable` the current provider at the scope, then `enable` the
new one.

☐ **Category filter.** `ah extensions list --category <CATEGORY>` lists only the
Extensions whose manifest declares that category. The registered category is
`practice` ([Extensions → Categories](../Extensions.md#categories)).

### Operational Notes

- The offered Marketplace catalog is refreshed as part of the general server configuration reload (`ah config reload`).
- Per-task overrides on agent-launch commands use `--with <ext>` and `--without <ext>`.

---

[← Back to CLI Overview](README.md)
