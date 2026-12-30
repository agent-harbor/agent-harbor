# ah-lib — Agent Harbor Standard Library

This directory contains the runtime assets that Agent Harbor provides to
agents: review agent prompts, skill files, agent system prompts, and
workflow commands.

## Directory Layout

```
ah-lib/
  AGENTS.md         — Root topic index and routing table for agents
  review-agents/    — Shared harness + reviewer prompts (12 reviewers)
    fragments/      — Optional prompt fragments injected by commands
  skills/           — Skill files (e.g. Desktop-Automation.md)
  extensions/       — Built-in Extensions (e.g. figma-wireframing/: extra.toml + payload)
  world-data/       — World data, schema-versioned (providers/<provider>.toml: each provider's models, prices and the models filling the fast/balanced/strongest tiers)
  agents/           — System prompts (Implementation-Agent, Manager-Agent)
    manager/        — Overridable Manager decision prompts
      design/       — Per-target design campaign playbooks (logo, website)
  workflows/        — Prompt templates for workflow commands (see workflows/README.md)
    fragments/      — Shared prompt fragments composed into other templates
    spec-refinement/ — Per-step prompts for the `ah spec refine` round
    milestone-execution/ — Per-step prompts for `ah implement --loop=rigid`
    design/         — `ah design` step prompts + per-target guardrail fragments
  loops/            — TypeScript loop drivers (compiled to loops/../dist)
  specs/            — Format specifications (Feature-Catalog, Milestones-Files)
  guides/           — Development guides (spec-driven development, AI development, authoring prose, testing, visual design, AWS account adoption)
```

Loop drivers under `loops/` contain no prompt text. Every prompt they send is loaded from
`workflows/` at run time, so overriding a prompt never requires rebuilding the binary — see
[`workflows/README.md`](workflows/README.md) for the template catalog and the variables each
one takes.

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

## Review Prompt Overrides

`ah review` loads its shared harness, reviewer role prompts, and optional
fragments through this same ah-lib resolution order. Built-in review prompts
must stay project-agnostic: do not put repository-specific test commands,
directory names, services, or workflow rules in `ah-lib/review-agents/*.md`.

Use an overlay for project-specific guidance. The optional fragment
`review-agents/fragments/Project-Instructions.md` is appended to generated
reviewer prompts when present. It is the right place for repository-specific
verification commands, platform notes, environment requirements, and local
process conventions.

The generated review invocation context includes `ah review` completion
policies such as `--merge-policy` and `--push-policy`. Prompt templates and
project fragments may explain how those policies interact with local process,
but they must not override the operator-selected policy or instruct reviewers
to push from reviewer workspaces. Landing and pushing are coordinator-owned
post-completion steps.

For example, a repository can provide
`.ah/ah-lib-overlay/review-agents/fragments/Project-Instructions.md`, and the
person working in it names that overlay with
`--ah-lib-overlay .ah/ah-lib-overlay`, or with `[ah-lib] overlay-path` in their
user configuration. A repository's own configuration does not choose the
overlay: set there, the value is not used
([Configuration](../specs/Configuration.md#ah-lib-section)).
Full prompt templates can also be replaced in the overlay, such as
`review-agents/Shared-Review-Harness.md` or
`review-agents/Security-Reviewer.md`.

## Relationship to specs/

This directory is the **authoritative source** for all files it contains.
The `specs/` directory has symlinks pointing here — not copies.
Edit files here directly; `specs/` follows automatically.

**Exception — Manager Agent.** The Manager's _behavioral specification_ is a standalone spec
at `specs/Manager-Agent.md` (a real file, **not** a symlink). `agents/Manager-Agent.md`
here holds only the Manager's **shared system-prompt prefix**, and the per-situation Manager
prompts live in `agents/manager/`. This keeps the spec (behavior/system-fit) separate from the
prompts (overridable assets) — see `specs/Manager-Agent-Invocations.md`.

This ensures:

- No duplication — every file exists in exactly one place
- Files ship with the binary (via `rust-embed`) and are available at runtime
- Workflow prompts can reference spec files (e.g., `ah-lib/specs/Feature-Catalog.md`)
  that are guaranteed to be available on the user's machine
