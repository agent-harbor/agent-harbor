# AH CLI: Workspace Management

[← Back to CLI Overview](README.md)

---

### 19) Workspace (`ah workspace`)

Commands for managing [Workspaces](../Workspaces.md). Workspaces are typically auto-detected, but these commands allow explicit management.

#### ah workspace list

```text
ah workspace list [OPTIONS]

DESCRIPTION
  List workspaces registered with the server.

OPTIONS
  --format <text|json>       Output format (default: text)
```

#### ah workspace show

```text
ah workspace show [NAME]

DESCRIPTION
  Show details about a workspace (repos, manager status, memory files).
```

#### ah workspace create

```text
ah workspace create <PATH> [OPTIONS]

DESCRIPTION
  Explicitly create a workspace at the given directory path.

OPTIONS
  --name <NAME>              Friendly name for the workspace
```

#### ah workspace delta apply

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
