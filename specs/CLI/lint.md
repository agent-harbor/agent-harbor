# AH CLI: Specification and Milestone Linting

[← Back to CLI Overview](README.md)

---

### 15) Linting (`ah lint`)

Unified linting for AH-specific file formats. Dispatches to the appropriate linter based on file extension. When invoked without arguments, discovers and lints all known AH file types in the current project.

#### ah lint

```text
ah lint [OPTIONS] [FILE...]

DESCRIPTION
  Lint AH-specific files for structural validity. When FILE arguments are provided,
  each file is routed to the appropriate linter by extension. When no arguments are
  given, discovers and lints all known AH file types in the project.

  Currently supported formats:
    .milestones.org    Milestone file linter (structure, properties, test/path verification)

OPTIONS
  --fix                      Auto-fix issues where possible (passed to sub-linters)
  --check-tests              Only validate test name references (milestone files)
  --check-paths              Additionally verify that every Key Source Files path
                             exists (milestone files). Opt-in for the same reason
                             as `--check-tests`: the pre-commit hook runs plain
                             `ah lint`, which validates structure and vocabulary
                             only, so a path check that walks the tree stays off
                             the commit path and runs where it is asked for.
  --status-gate              Run ONLY the evidence-derived milestone status gate:
                             fail when a milestone whose `:status:` is `completed`
                             has any linked verification test that is not passing.
                             A status must be derived from evidence, not hand-set;
                             this is the CI gate job's flag, kept separate from the
                             structural lint so its report is not diluted by
                             unrelated findings. (Durable-Execution-State-and-HA M8.)
                             It was accepted by the binary and undocumented here
                             until M32's flag-parity test found it.
  --format <text|json>       Output format (default: text)
```

EXAMPLES:

```bash
# Lint all AH-specific files in the project
ah lint

# Lint a specific milestone file
ah lint specs/MVP.milestones.org

# Lint with auto-fix
ah lint --fix specs/MVP.milestones.org

# Lint multiple files (extension determines linter)
ah lint specs/MVP.milestones.org specs/TUI.milestones.org
```



---
[← Back to CLI Overview](README.md)
