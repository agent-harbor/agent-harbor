# Changelog

All notable changes to Agent Harbor are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Historically the project has relied on conventional-commit messages
as its primary changelog; this file is the consolidated, user-facing
view of the same history going forward.

## Unreleased

### Added

- Phase-command consistency — the workflow phase commands now share one
  shape and one knob vocabulary. `ah research discover` is renamed to
  `ah research new` (with `ah research refine` unchanged), the research
  stopping flag `--until-complete` is unified to `--until-converged`, and
  `ah plan` gains the `new` / `refine` shape (bare `ah plan` == `ah plan
new`; `ah plan refine` drives an existing plan to its coherence gate,
  reusing the `ah implement --loop agentic` runtime). `--auto-answer`
  applies uniformly across all modes, including one-shot generation, via an
  on-demand Manager context. See
  [specs/Public/Phase-Command-Consistency.milestones.org](specs/Public/Phase-Command-Consistency.milestones.org)
  and the "Uniform command shape" note in
  [specs/Public/CLI.md](specs/Public/CLI.md).
- `ah plan` iterative mode — `ah plan` now drives a discovery →
  draft → review → fix loop instead of the prior single-pass
  generation. Architecturally the feature is a _prompt generator_:
  the CLI / TUI / WebUI substitute the goal and the iterations setting
  into the outer-agent prompt template
  (`ah-lib/workflows/iterative-planning/outer-agent.md`) and submit a
  standard task-creation request; the agent then runs the workflow
  itself using its built-in Read / Edit / Write / Bash / Task tools.
  No special REST `mode` discriminator, no TypeScript dispatcher, no
  external orchestrator loop. The behaviour is opt-in via
  `--iterations=auto` (the default) and can be forced back to the
  legacy single-pass behaviour with `--iterations=1`. The setting also
  propagates through `/plan` (workflow command). See
  [specs/Public/Iterative-Planning.md](specs/Public/Iterative-Planning.md)
  for the full surface and
  [specs/Public/Iterative-Planning.milestones.org](specs/Public/Iterative-Planning.milestones.org)
  for the implementation campaign (IP-M0 through IP-M14, plus the
  Architecture revision dated 2026-06-05).
- `ah plan --dry-run` short-circuit that resolves the inferred
  output path and parsed iteration mode without contacting any
  provider.
- TUI and WebUI Plan forms wired to the iterative mode, including
  live phase-transition events on the task detail page.
