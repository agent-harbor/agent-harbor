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
  5. Naming the Manager and, optionally, setting up voice

OPTIONS
  --defaults                   Accept all detected defaults without prompting
  --skip-login                 Skip platform authentication step
  --force                      Re-run onboarding even if already completed
  --non-interactive            Run non-interactively, applying sensible defaults
  --step <STEP>                Run one step alone instead of the whole wizard.
                               STEP: manager-name (name the Manager and set up
                               voice). ☐ Planned.
  --manager-name <NAME>        Name the Manager without asking, for scripts
                               that know the name. Used with
                               --non-interactive or --defaults. ☐ Planned.
```

`--step manager-name` (☐ planned, MN-Q11, approved 2026-11-03 by Zahary
Karadjov) runs the
[Manager Name and Voice Setup](../User-Onboarding.md#manager-name-and-voice-setup)
step alone: choosing the name with the Category and Name dropdowns (MN-Q18)
and where it is saved, then the optional say-it check, voice enrollment and
always-on offer. It needs an interactive terminal,
works whether or not onboarding has completed, and does not change
`[onboarding].completed`. Run inside a workspace, it offers to save the name
for that workspace only.

`--non-interactive`, `--defaults` and `--manager-name <NAME>` (☐ planned,
MN-Q15, decided 2026-11-04 by Zahary Karadjov; the details below beyond that
answer's words, from the user scope to the usage error, were written
2026-11-05 and approved 2026-11-15 by Zahary Karadjov): `voice.desktop.leader` has no
configuration default, and the naming step's default selection (MN-Q18) is
saved only when a person confirms it, so a run without a person to answer
never writes a name of its own choosing. Without
`--manager-name` it finishes every other step and leaves the Manager unnamed;
the next interactive run offers the naming step once. With
`--manager-name <NAME>` it saves NAME as the Manager's name for every
workspace (the user scope). NAME is checked against the vetting rules: a rule
it fails is printed as a warning on stderr and the name is still saved; it is
not ranked on synthetic voices. A NAME another workspace already uses is
refused before any step runs, with exit code `1`. Neither form runs the
say-it check or voice enrollment, or switches always-on voice on: always-on
voice stays unavailable until a name is chosen and, for a name given this
way, until the user runs the say-it check (`ah onboard --step manager-name`).
`--manager-name` without `--non-interactive` or `--defaults` is a usage error
(exit `1`): an interactive run asks for the name. The behaviour is specified
in
[User-Onboarding.md → Onboarding without a person to answer](../User-Onboarding.md#manager-name-non-interactive).

EXIT CODES:

- `0`: Onboarding completed successfully and configuration written. A run
  without a person to answer and without `--manager-name` also exits `0`,
  leaving the Manager unnamed.
- `1`: User aborted setup or unrecoverable error during prerequisite verification.

---

[← Back to CLI Overview](README.md)
