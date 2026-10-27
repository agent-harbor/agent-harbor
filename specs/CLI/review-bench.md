# AH CLI: Review Measurement (ah review bench)

[← Back to CLI Overview](README.md) · [ah review](review.md)

> **Status:** ☐ Planned, awaiting approval of
> [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
> This page is the terminal interface. Semantics live in the linked domain
> pages.

## Flags added to `ah review changes|codebase`

```text
--contestants <LIST>
    Comma-separated contestant IDs, <agent>:<model>[@<effort>]. Runs each
    reviewer role once per listed contestant, so several models review the
    same subject in the same role. The run merges and lands as it would
    otherwise: this is a review configuration chosen for the review, and
    measurement adds no session. See Review-Bench/Contestants.md.

--plan <NAME|FILE>
    Run a review plan: a named [review.plans.<NAME>] from any configuration
    scope, or a plan file. A flag also set in the plan overrides it for every
    entry; a combination that cannot run (for example --working-copy in-place
    with a multi-entry stage) is refused with the reason.
    See Code-Review-Agents/Review-Plans.md.

--coordination none|transparent|hidden
    How concurrent reviewers learn about each other. Default: none. Shorthand
    for every stage's coordination field; overrides the plan's.
    See Code-Review-Agents/Reviewer-Coordination.md.
```

## `ah review bench`

```text
ah review bench <COMMAND> [OPTIONS]

COMMANDS
  check [<RUN>…] [--since <DATE>]
      Run the supervisor checks on recorded decisions: the mechanical re-run
      of each finding's test, and the later-outcome re-runs. Launches no agent.
      Runs automatically after each measured run in check mode; never changes
      a supervisor decision.

  correct <FINDING> --verdict valid|invalid [--reason <REASON>]
  correct --sample [--count <N>]
      Record an optional gold label. --sample offers randomly drawn findings,
      the only corrections prediction-powered precision counts. Never required.

  score [--board operator|global] [--window <RANGE>] [--lambda <X>] [--publish]
      Compute a snapshot; --publish makes it the current one.

  scores [--snapshot <ID>] [--version <MAJOR>]
      Print a published snapshot in the score contract.

  compare <SNAPSHOT-A> <SNAPSHOT-B>
      Compare two snapshots on shared reviews; flags contestants whose interval
      for the change in value score excludes zero.

  explain <SNAPSHOT> <CONTESTANT>
      The runs and decisions behind one entry; recomputing from them
      reproduces it.

  report adversarial | coordination | lambda | supervisor-family
      Self vs. cross review; none vs. transparent vs. hidden coordination; the
      empirical cost ratio behind lambda and the orderings' sensitivity to it;
      the supervisor's family-match effect, randomized or observational.

  publish-board [--board operator|global] [--snapshot <ID>]
      Publish a snapshot to its leaderboard category.

All commands accept --json. None launches an agent session: check re-runs
tests, and the others read or compute only.

EXIT CODES
  0  success
  1  refused (invalid contestant, plan conflict, withheld snapshot)
  2  usage error
```

Domain pages: [Data sources](../Review-Bench/Data-Sources.md),
[Contestants](../Review-Bench/Contestants.md),
[Adjudication](../Review-Bench/Adjudication.md),
[Supervisor checks](../Review-Bench/Supervisor-Checks.md),
[Scoring](../Review-Bench/Scoring.md),
[Match ratings](../Review-Bench/Match-Ratings.md),
[Score contract](../Review-Bench/Score-Contract.md),
[Leaderboards](../Review-Bench/Leaderboards.md).

Configuration keys under `[review.bench]`: `production` (`off`, `record`,
`check`), `pending-timeout`, `rotate`, `rotate-supervisor`,
`rotate-coordination`, `lambda`, and `[review.bench.projects]`; and `[review] supervisor`, which gives
a standalone run a Manager-role supervisor. Each is defined on the domain page
that uses it.
