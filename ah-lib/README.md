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
  workflows/        — Standard workflow commands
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

- **review-agents/** and **agents/**: The authoritative source lives in
  `specs/Public/`. Files here are copies, kept in sync by CI. Edit the
  spec first, then re-copy here.
- **workflows/**: Prompt templates authored directly in this directory.
  They reference specs (e.g., Feature-Map.md) but are not copies of
  spec files. The specs define _what_ to produce; the prompts define
  _how_ to instruct the AI to produce it.
- **skills/**: Authored directly here.
