# AH CLI: Open (URL Scheme Handler)

[← Back to CLI Overview](README.md)

---

## Editor & URL Scheme Handler (`ah open`)

Command-line handler for `agentharbor://` deeplinks, editor focus requests, and external application dispatch.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal arguments, OS protocol registration flags, and exit codes. For deeplink routing, token exchange, and multiplexer pane focus algorithms, see the domain specification: [Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md).

### ah open

```text
ah open <URL_OR_PATH> [OPTIONS]

DESCRIPTION
  Dispatch an Agent Harbor URL or file reference to the configured editor, viewer,
  or running desktop session.

ARGUMENTS
  <URL_OR_PATH>                Agent Harbor deeplink (e.g. `agentharbor://session/<id>`)
                               or workspace file path to open in the active editor.

OPTIONS
  --line <N>                   Target line number for file navigation
  --column <N>                 Target column number for file navigation
  --split <MODE>               Split mode override (none, horizontal, vertical, auto)
  --register-scheme            Register `agentharbor://` URL handler with the host OS
```

EXIT CODES:

- `0`: Successfully focused window or dispatched URL.
- `1`: Malformed URL scheme or unrecognized payload.
- `2`: Target editor or session process not found.

---

[← Back to CLI Overview](README.md)
