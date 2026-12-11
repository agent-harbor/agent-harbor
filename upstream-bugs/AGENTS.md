# Upstream Bugs

Defects in third-party software that Agent Harbor depends on or integrates
with (crossterm, Claude Code, …), prepared for reporting upstream. Defects in
Agent Harbor itself go in `../issues/` instead.

This directory follows the workspace convention defined in
`reprobuild-pm/upstream-bugs/AGENTS.md`, and
`metacraft-dev-guidelines/policies/recording-issues.md`:

- one subdirectory per bug, named `<project>-<short-description>`;
- a minimal reproduction that does not depend on Agent Harbor, and a
  `reproduce.sh` showing the failing and the passing conditions;
- the upstream tracker searched first: `ISSUE.md` for a new issue, or
  `COMMENT.md` when an issue already covers it, each with the YAML front
  matter that convention describes (`status: draft` until submitted);
- everything asserted was run and observed, with versions.

Nothing here is posted without the operator's review and approval. Text that
leaves this repository names no private hosts, repositories, people or
internal identifiers
(`metacraft-dev-guidelines/policies/preparing-prs-for-internal-review.md`
§3.3).
