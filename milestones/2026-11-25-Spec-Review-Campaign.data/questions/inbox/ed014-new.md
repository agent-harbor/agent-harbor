# New questions (confirm-ed014)

## NQ-1 (from Q-101): do local stores of a production release count as production databases?

The ruling outlaws flattens "once we reach production", and the session applied it to hosted deployments, whose
environment `ah-migrate` now reads (DBISO-AREQ21). A flatten also resets the SQLite stores (`daemon.sqlite`,
`state.db`) on every machine running a released build, so the question is whether those stores, once a production
release ships, are also never flattened.

- Options:
  1. **Hosted only (as applied).** Production is a hosted deployment's declared environment; the SQLite root can
     still be flattened, with the reset and import of DBISO-AREQ17, after the product is in production.
  2. **Every released build's store.** Once a production release ships, the SQLite root is listed in
     `production_geneses.toml` as well, and local stores also move only by forward migrations.
- Evidence: agent-harbor `specs/Local-State-Isolation.md` DBISO-AREQ21 (spec-review/ed014 `726755de5e8`, "The
  flatten of DBISO-AREQ17 stays available only for lineages that no production deployment runs");
  `specs/Database-Promotion-Gates.md` § The flatten, Scope table (the SQLite row: "the daemon and state databases");
  `docs/Database-Migrations.md` rule 4 ("Both backends move together"), which option 1 relaxes for a root that a
  production deployment runs (DBISO-M10's forward-path deliverable).

## NQ-2 (from Q-004): does platform's in-repo `issues/` move to agent-harbor-pm too?

Q-004 moves agent-harbor's issue records to `agent-harbor-pm/issues/`; the answer did not cover the platform
repository's own `issues/`, and answers-for-sessions says to ask before the plan covers it. The milestones file for
the move leaves platform out until this is answered.

- Options:
  1. **Move platform's records to agent-harbor-pm too** (one tracker for the family; the `platform` tracker entry in
     `[[issues.tracker]]` points at agent-harbor-pm).
  2. **Keep platform's in-repo `issues/`** and record it in the agent-harbor-pm deviation register with its reason.
  3. **Give platform its own pm repository.**
- Evidence: agent-harbor `specs/Agentic-Issue-Tracking.md` § Configuration (the `platform` tracker, `repo =
"platform"`, `dir = "issues"`); `ah-lib/specs/Issue-Files.md` § Repository Ownership; metacraft-dev-guidelines
  `policies/project-management-repositories.md` PM-14; agent-harbor
  `milestones/2026-11-30-Issue-Records-To-PM-Repository.milestones.org` (Introduction, "Not in scope").
