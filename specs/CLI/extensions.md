# AH CLI: Extensions Management

[← Back to CLI Overview](README.md)

---

## Extensions Management (`ah extensions ...` / `ah extras ...`)

Extensions are named packages grouping skills, MCP servers, plugins, and required credentials into reusable bundles.
The canonical command is `ah extensions`, with `ah extras` supported as an alias for backwards compatibility.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the CLI commands, exit codes, and flag mappings for managing Extensions. For package manifests, security sandboxing, and trust tier validation, see the domain specification: [Extensions.md](../Extensions.md).

### ah extensions list (alias: ah extras list)

```text
ah extensions list [OPTIONS]

DESCRIPTION
  List available, installed, and active Extensions in the current repository or user environment.

OPTIONS
  --installed                  Show only locally installed Extensions
  --active                     Show Extensions enabled for the current repository workspace
  --json                       Output the list in structured JSON format
```

### ah extensions info (alias: ah extras info)

```text
ah extensions info <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Display detailed metadata, dependencies, required credentials, and provided skills for an Extension.

OPTIONS
  --json                       Output metadata as JSON
```

### ah extensions add / remove (alias: ah extras add / remove)

```text
ah extensions add <NAME[@VERSION]> [OPTIONS]
ah extensions remove <NAME> [OPTIONS]

DESCRIPTION
  Enable or disable an Extension for the current workspace by updating `.agents/config.toml`.

OPTIONS
  --scope <SCOPE>              Scope to update (repo [default], user)
```

### ah extensions install (alias: ah extras install)

```text
ah extensions install <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Fetch, build, and verify the binary or script artifacts for an Extension into the local cache.

OPTIONS
  --force                      Re-download and build even if already present in cache
```

---

[← Back to CLI Overview](README.md)
