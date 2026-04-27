# ah-lib — Agent Harbor Standard Library

This directory contains the runtime assets that Agent Harbor provides to
agents: review agent prompts, skill files, agent system prompts, and
workflow commands.

## Directory Layout

```
ah-lib/
  review-agents/    — Shared harness + reviewer prompts (12 reviewers)
  skills/           — Skill files (e.g. Desktop-Automation.md)
  agents/           — System prompts (Implementation-Agent, Manager-Agent)
  workflows/        — Prompt templates for workflow commands
  specs/            — Format specifications (Feature-Catalog, Milestones-Files)
  guides/           — Development guides (AI development, testing, visual design)
```

## Usage

By default, `ah` embeds this directory in the binary (via `rust-embed`)
and uses it automatically. Two CLI flags allow customization:

- `--ah-lib <PATH>` — Use a fully custom ah-lib directory (replaces the
  built-in one entirely).
- `--ah-lib-overlay <PATH>` — Overlay a directory on top of the built-in
  ah-lib. Files found in the overlay take precedence; everything else
  falls back to the built-in copy.

These flags are useful for:

- Testing modified prompts without rebuilding the binary.
- Organizations that want to ship custom reviewer prompts or skill files.
- Plugin authors who extend the standard library.

## Relationship to specs/

This directory is the **authoritative source** for all files it contains.
The `specs/Public/` directory has symlinks pointing here — not copies.
Edit files here directly; `specs/` follows automatically.

This ensures:

- No duplication — every file exists in exactly one place
- Files ship with the binary (via `rust-embed`) and are available at runtime
- Workflow prompts can reference spec files (e.g., `ah-lib/specs/Feature-Catalog.md`)
  that are guaranteed to be available on the user's machine
