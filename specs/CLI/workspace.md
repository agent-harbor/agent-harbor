# AH CLI: Workspace Management

[← Back to CLI Overview](README.md)

---

## 19) Workspace (`ah workspace`)

Commands for managing [Workspaces](../Workspaces.md). Workspaces are typically auto-detected, but these commands allow explicit management.

### ah workspace list

```text
ah workspace list [OPTIONS]

DESCRIPTION
  List workspaces registered with the server.

OPTIONS
  --format <text|json>       Output format (default: text)
```

### ah workspace show

```text
ah workspace show [NAME]

DESCRIPTION
  Show details about a workspace: root, ID and whether it is enrolled or
  path-derived, detection method, configuration source (kind, origin,
  repository, revision, path, and the workspace file's load outcome and
  trust tier), unread legacy .ah/config.toml files, repos and memory files.
```

### ah workspace import-legacy-config

```text
ah workspace import-legacy-config [OPTIONS]

DESCRIPTION
  Import a legacy .ah/config.toml, which is never loaded, into the root
  configuration source's .agents/workspace.toml, then rename it to
  config.toml.imported. A key the workspace file already sets to a different
  value is reported by name and nothing is written. Refused when the
  workspace's configuration source is not the root checkout.

OPTIONS
  --from <PATH>              The legacy file to import (default: the only one)
  --dry-run                  Report what would be imported; write nothing
```

### ah workspace create

```text
ah workspace create <PATH> [OPTIONS]

DESCRIPTION
  Explicitly create a workspace at the given directory path.

OPTIONS
  --name <NAME>              Friendly name for the workspace
```

### ah workspace delta apply

```text
ah workspace delta apply --workspace <PATH> --file <DELTA_JSON>

DESCRIPTION
  Apply a serialized `ah-workspace-delta` payload to a git workspace.
  This is used by VM/devcontainer Layer-4 dirty starting-point stages
  and is also useful for debugging cross-environment workspace
  provisioning.
```

---

[← Back to CLI Overview](README.md)
