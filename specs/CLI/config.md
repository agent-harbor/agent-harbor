# AH CLI: Configuration Management

[← Back to CLI Overview](README.md)

---

## 7) Config (Git-like)

### ah config

```text
ah config [OPTIONS] [KEY [VALUE]]

DESCRIPTION
  Get, set, or list configuration values (Git-style layered scopes).

ARGUMENTS
  KEY                          Configuration key to get or set (optional)
  VALUE                        Value to set for the key (optional)

OPTIONS
  --user                       Target user-level configuration (default)
  --show-origin                Show where each setting comes from (when listing)
  --delete                     Delete the specified configuration key
  --explain                    Explain where configuration comes from: the
                               workspace configuration source (kind, origin,
                               repository, revision, path, trust), every layer's
                               location and load outcome (the DB workspace
                               layer's: this machine's database or the
                               server it came from, and its fragments), unread legacy
                               .ah/config.toml files, and with KEY the layer
                               that set it
  --explain-security           Report every security-critical key's requested
                               value, scope and constrained effective value
```

**Usage Patterns:**

- `ah config` - List all configuration settings
- `ah config <KEY>` - Get the value of a configuration key
- `ah config <KEY> <VALUE>` - Set a configuration key to a value
- `ah config <KEY> --delete` - Delete a configuration key
- `ah config --show-origin [KEY]` - Show value origin information
- `ah config [KEY] --explain` - Explain the configuration sources (and, with a key, its provenance)

The positional set/delete forms currently write user scope. `--user` is accepted for explicitness. Other write scopes are available through the provisional compatibility subcommands below.

`VALUE` is written with the schema type of `KEY` (an integer, a boolean, a number, an inline array or a string), and a value of the wrong type, outside the key's enum or outside its range is refused, naming the key, the scope and what the key accepts — never the value, which may be a secret; see [Configuration.md → Typed values on the command line](../Configuration.md#typed-values-on-the-command-line). A set or delete that a pin from a lower-precedence scope would discard — a pin on the key, on a table containing it, or on a key inside it — is refused with an error naming the pinning scope and the pinned path ([Admin-enforced values](../Configuration.md#admin-enforced-values)).

**Examples:**

### ah config

```text
ah config

DESCRIPTION
  List all configuration settings.
```

### ah config <KEY>

```text
ah config <KEY>

DESCRIPTION
  Get the value of a configuration key.
```

### ah config <KEY> <VALUE>

```text
ah config <KEY> <VALUE>

DESCRIPTION
  Set a configuration key to a value.
```

### ah config <KEY> --delete

```text
ah config <KEY> --delete

DESCRIPTION
  Delete a configuration key.
```

### ah config --show-origin

```text
ah config --show-origin

DESCRIPTION
  Show configuration settings with their origin files.
```

### ah config --user <KEY> <VALUE>

```text
ah config --user <KEY> <VALUE>

DESCRIPTION
  Set a configuration key at user scope.
```

Mirrors [Configuration.md](../Configuration.md) including provenance, precedence, and Windows behavior.

### ah config compatibility subcommands — Provisional

```text
ah config show [KEY] [--show-origin]
ah config get <KEY>
ah config set <KEY> <VALUE> [--scope <user|repo|repo-user|cli-config>]
ah config explain <KEY>
```

DESCRIPTION

These subcommands are implemented compatibility forms around the same configuration loader. They remain provisional while the accepted Git-like positional surface is reviewed. `set --scope cli-config` writes through the file named by the top-level `--config <PATH>`. Every subcommand — `show`, `get`, `explain`, `set`, `--delete`, `--explain-security` — reads and writes the same repository: the global `--repo` when given, otherwise the nearest version-control root above the working directory, the repository `ah task` and `ah agent start` load ([Configuration.md → Repository discovery](../Configuration.md#repository-discovery)). `set --scope repo` / `repo-user` write that repository's `.agents/config.toml` / `.agents/config.user.toml` (outside a repository they are refused, naming `--repo`); a key of the trusted-only `[plugin-host]` table is refused there.

### ah config reload

```text
ah config reload [--subsystem <NAME>...] [--json]

DESCRIPTION
  Admin-gated. Trigger a general, hot server-configuration reload without a
  server restart. By default it reloads every reloadable subsystem; pass one or
  more `--subsystem <NAME>` to scope the reload. The result reports the
  per-subsystem effects. Reduces to `POST /api/v1/config/reload`.

  Reloadable subsystems include `marketplace` (re-scan the signed filesystem
  registry `--marketplace <DIR>` / `AH_EXTENSIONS_MARKETPLACE` + re-read the
  server's offered set) among others. The `marketplace` subsystem's contribution
  to the result is the offered-catalog `added` / `removed` diff versus the
  previous snapshot; a `removed` in-use Extension transitions its enablement rows to
  `disabled` (with remediation) rather than deleting them, and those transitions
  are reported too.

EXAMPLES
  ah config reload --json
  ah config reload --subsystem marketplace --json
```

---

[← Back to CLI Overview](README.md)
