# AH CLI: Browser Automation and Profiles

[← Back to CLI Overview](README.md)

---

## Browser Automation & Profiles (`ah browser`, `ah browser-profiles`)

Commands for managing agent browser profiles, cookie stores, and driving browser automation tasks.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal arguments, options, and streaming outputs. For browser sandboxing, automation protocols, and profile isolation, see the authoritative domain specifications:
- [Browser-Automation/README.md](../Browser-Automation/README.md)
- [Agent-Browsers/Agent-Browser-Profiles.md](../Agent-Browsers/Agent-Browser-Profiles.md)

### ah browser

```text
ah browser [OPTIONS] <COMMAND> [ARGS...]

DESCRIPTION
  Drive headless or headed browser automation tasks from the command line.

OPTIONS
  --profile <NAME>             Browser profile to use (default: "default")
  --headless                   Run browser in headless mode (default: true)
  --no-headless                Run with visible browser window
  --screenshot <PATH>          Capture screenshot on completion or error
  --timeout <SECONDS>          Execution timeout in seconds
```

### ah browser-profiles

```text
ah browser-profiles <SUBCOMMAND> [OPTIONS]

SUBCOMMANDS
  list                         List configured browser profiles
  create <NAME>                Create a new isolated browser profile directory
  delete <NAME>                Delete an existing browser profile and its storage
  sync <NAME>                  Sync authentication cookies from a host browser (Chrome/Edge/Firefox)

OPTIONS
  --json                       Output profile metadata as JSON
```

---

[← Back to CLI Overview](README.md)
