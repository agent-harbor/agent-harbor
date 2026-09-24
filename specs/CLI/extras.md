# AH CLI: Extras Management

[← Back to CLI Overview](README.md)

---

## Extras Management (`ah extras ...`)

Extras are named packages grouping skills, MCP servers, plugins, and required credentials into reusable bundles.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the CLI commands, exit codes, and flag mappings for managing Extras. For package manifests, security sandboxing, and trust tier validation, see the domain specification: [Extras.md](../Extras.md).

### ah extras list

```text
ah extras list [OPTIONS]

DESCRIPTION
  List available, installed, and active Extras in the current repository or user environment.

OPTIONS
  --installed                  Show only locally installed Extras
  --active                     Show Extras enabled for the current repository workspace
  --json                       Output the list in structured JSON format
```

### ah extras info

```text
ah extras info <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Display detailed metadata, dependencies, required credentials, and provided skills for an Extra.

OPTIONS
  --json                       Output metadata as JSON
```

### ah extras add / remove

```text
ah extras add <NAME[@VERSION]> [OPTIONS]
ah extras remove <NAME> [OPTIONS]

DESCRIPTION
  Enable or disable an Extra for the current workspace by updating `.agents/config.toml`.

OPTIONS
  --scope <SCOPE>              Scope to update (repo [default], user)
```

### ah extras install

```text
ah extras install <NAME[@VERSION]> [OPTIONS]

DESCRIPTION
  Fetch, build, and verify the binary or script artifacts for an Extra into the local cache.

OPTIONS
  --force                      Re-download and build even if already present in cache
```

---

[← Back to CLI Overview](README.md)
