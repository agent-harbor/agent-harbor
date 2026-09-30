# AH CLI: User Onboarding

[← Back to CLI Overview](README.md)

---

## Onboarding Wizard (`ah onboard`)

Interactive first-run wizard guiding developers through platform setup, daemon autostart configuration, agent CLI discovery, and terminal preferences.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal arguments, non-interactive flags, and return codes. For step sequences, configuration defaults, and onboarding state persistence, see the domain specification: [User-Onboarding.md](../User-Onboarding.md).

### ah onboard

```text
ah onboard [OPTIONS]

DESCRIPTION
  Launch the interactive onboarding wizard. Guides the user through:
  1. Detecting installed agent CLIs (Claude, Codex, Gemini, Cursor, etc.)
  2. Setting default UI preference (TUI vs. WebUI) and terminal multiplexer
  3. Configuring daemon autostart and remote task acceptance
  4. Platform login and optional organization team connection

OPTIONS
  --defaults                   Accept all detected defaults without prompting
  --skip-login                 Skip platform authentication step
  --force                      Re-run onboarding even if already completed
  --non-interactive            Run non-interactively, applying sensible defaults
```

EXIT CODES:

- `0`: Onboarding completed successfully and configuration written.
- `1`: User aborted setup or unrecoverable error during prerequisite verification.

---

[← Back to CLI Overview](README.md)
