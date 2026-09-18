# AH CLI: Configuration Management

[← Back to CLI Overview](README.md)

---

### 7) Config (Git-like)

#### ah config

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
```

**Usage Patterns:**

- `ah config` - List all configuration settings
- `ah config <KEY>` - Get the value of a configuration key
- `ah config <KEY> <VALUE>` - Set a configuration key to a value
- `ah config <KEY> --delete` - Delete a configuration key
- `ah config --show-origin [KEY]` - Show value origin information

The positional set/delete forms currently write user scope. `--user` is accepted for explicitness. Other write scopes are available through the provisional compatibility subcommands below.

**Examples:**

#### ah config

```text
ah config

DESCRIPTION
  List all configuration settings.
```

#### ah config <KEY>

```text
ah config <KEY>

DESCRIPTION
  Get the value of a configuration key.
```

#### ah config <KEY> <VALUE>

```text
ah config <KEY> <VALUE>

DESCRIPTION
  Set a configuration key to a value.
```

#### ah config <KEY> --delete

```text
ah config <KEY> --delete

DESCRIPTION
  Delete a configuration key.
```

#### ah config --show-origin

```text
ah config --show-origin

DESCRIPTION
  Show configuration settings with their origin files.
```

#### ah config --user <KEY> <VALUE>

```text
ah config --user <KEY> <VALUE>

DESCRIPTION
  Set a configuration key at user scope.
```

Mirrors [Configuration.md](../Configuration.md) including provenance, precedence, and Windows behavior.

#### ah config compatibility subcommands — Provisional

```text
ah config show [KEY] [--show-origin]
ah config get <KEY>
ah config set <KEY> <VALUE> [--scope <user|repo|repo-user|cli-config>]
ah config explain <KEY>
```

DESCRIPTION

These subcommands are implemented compatibility forms around the same configuration loader. They remain provisional while the accepted Git-like positional surface is reviewed. `set --scope cli-config` writes through the file named by the top-level `--config <PATH>`.

#### ah config reload

```text
ah config reload [--subsystem <NAME>...] [--json]

DESCRIPTION
  Admin-gated. Trigger a general, hot server-configuration reload without a
  server restart. By default it reloads every reloadable subsystem; pass one or
  more `--subsystem <NAME>` to scope the reload. The result reports the
  per-subsystem effects. Reduces to `POST /api/v1/config/reload`.

  Reloadable subsystems include `marketplace` (re-scan the signed filesystem
  registry `--marketplace <DIR>` / `AH_EXTRAS_MARKETPLACE` + re-read the
  server's offered set) among others. The `marketplace` subsystem's contribution
  to the result is the offered-catalog `added` / `removed` diff versus the
  previous snapshot; a `removed` in-use Extra transitions its enablement rows to
  `disabled` (with remediation) rather than deleting them, and those transitions
  are reported too.

EXAMPLES
  ah config reload --json
  ah config reload --subsystem marketplace --json
```



---
[← Back to CLI Overview](README.md)
