# Changelog

All notable changes to Agent Harbor are documented in this file.

The format is loosely based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Historically the project has relied on conventional-commit messages
as its primary changelog; this file is the consolidated, user-facing
view of the same history going forward.

## Unreleased

### Added

- `ah plan` iterative mode — the planner now drives a discovery →
  draft → parallel structural/technical review → fix loop instead of
  the prior single-pass generation. The new mode is opt-in via
  `--iteration=auto` (the default) and can be forced back to the
  legacy single-pass behaviour with `--iteration=1`. The mode also
  propagates through `/plan` (workflow command), the REST
  `taskExecutor.iterativePlanning` property bundle, and the
  TypeScript Loop Driver's `mode = "iterative-planning"` execution
  mode. See [specs/Public/Iterative-Planning.md](specs/Public/Iterative-Planning.md)
  for the full surface and
  [specs/Public/Iterative-Planning.milestones.org](specs/Public/Iterative-Planning.milestones.org)
  for the implementation campaign (IP-M0 through IP-M14).
- `ah plan --dry-run` short-circuit that resolves the inferred
  output path and parsed iteration mode without contacting any
  provider.
- TUI and WebUI Plan forms wired to the iterative mode, including
  live phase-transition events on the task detail page.
