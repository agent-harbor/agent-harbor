<!-- cspell:ignore Zheng unfavourable untampered -->

# Review-Bench: Leaderboards

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
Serves: [RVB-AREQ14](Requirements.md#rvb-areq14-two-leaderboards-rank-models-by-the-quality-of-their-reviews-the-operators-own-and-a-global-one),
[RVB-AREQ15](Requirements.md#rvb-areq15-the-global-leaderboard-counts-only-contributions-from-attested-untampered-software),
[RVB-AREQ17](Requirements.md#rvb-areq17-every-published-board-links-to-a-dedicated-write-up-of-its-methodology),
[RVB-AREQ9](Requirements.md#rvb-areq9-measurement-never-changes-the-code-under-review-and-never-leaks).

## Two boards on the existing surface

Both boards are categories of the platform leaderboard that Arena mode already
serves ([ArenaMode.md § Leaderboards](../ArenaMode.md#leaderboards),
`GET /api/v1/leaderboard/:category`, UI in
[WebUI-PRD.md § Leaderboard Pages](../WebUI-PRD.md#leaderboard-pages)):

| Board                | Category          | Data source                                                         | Answers                                                              |
| -------------------- | ----------------- | ------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Operator leaderboard | `review-operator` | The operator's own production reviews, plus any panel runs they ran | Which models review best on the operator's projects, in expert hands |
| Global leaderboard   | `review-global`   | Attested contributions from TEE instances only                      | How models review across many users, projects and practices          |

Each board has its own snapshots, and a snapshot counts only judgments from its
own board's source. The operator's own runs reach the global board only as
attested contributions, for example from the operator's own AgentHarborOS
instances, and are then subject to the same per-contributor cap as anyone's.
They are never copied across from the operator board. A model ranked on both
boards links to its entry on the other, so the two answers can be compared
without being blended.

**Columns.** Rank (ties shared, per the ordering rule of
[Scoring](Scoring.md#statistical-caveats-handled-by-construction)), model and
effort, provider, value score with interval, precision (raw and corrected), recall (match or ground truth), unique yield, fix-quality and match ratings, reviews, findings, assignment and, on the
global board, contributors and the largest contributor's share. Each board
links to its [methodology write-up](Methodology-Write-Up.md). Its ratings are
on the Elo scale, like Arena's, but come from the review supervisor's graded
comparisons of competing work ([Match ratings](Match-Ratings.md)), not from
human votes, and the value score comes from adjudicated findings.

## Visibility

**Only the aggregate operator leaderboard is public.** The public
`review-operator` page and its API response carry the aggregate ranking and
the columns above, and nothing broken down further.

**Breakdowns are private to the operator.** The per-project view, and every
other breakdown of the operator board (per reviewer role, per stage position,
per evidence kind, per assignment kind, per data source), are visible only to
the operator, signed in. A project is a repository, or a group of repositories
the operator names in `[review.bench.projects]`. A breakdown ranks models on
its slice alone, under the same evidence thresholds, and shows `insufficient`
below them. Anonymous requests for a breakdown are refused, not filtered, and
project names never appear on a public page or in a public response. Naming a
private project, or how models fared on it, can itself disclose what the
operator works on.

The global board's breakdowns are public, because they carry no project
identity: per reviewer role, and the "in the wild" view below.

## The global board

**Contributions.** An attested instance computes contestant-level aggregates
in the instance: the counts, task IDs from the public corpus or salted hashes
for private tasks, supervisor check results and consumption. It emits these as
a contribution record, signed by a key bound to the instance's attestation
report. The platform verifies the report against a measurement published in
the append-only log that AgentHarborOS already uses
([Sensitive-Store-Key-Custody.md § An AgentHarborOS confidential VM as holder](../Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
That measurement must cover the bench workflow, supervisor-decision fragment, check-judge templates and scoring
code at a released version. Contributions are opt-in per instance, and carry
only what the [score contract](Score-Contract.md) carries. Code and findings
never leave the instance.

### Noise the global board cannot remove

Attestation proves that the software was unmodified, not how well it was used.

- **Task selection.** An instance can review only the subjects that flatter a
  model. The global board's canonical ranking is computed on the public corpus,
  which every contributor runs under the same task identifiers
  ([Data sources § The optional corpus](Data-Sources.md#the-optional-corpus)).
  Contributions from production reviews appear in a separate "in the wild"
  view.
- **Volume.** A contributor's weight in any model's figures is capped (default
  20% of that model's decided findings). Re-runs of the same task by the same
  contributor count once.
- **Configuration and skill.** Contributors' review plans, focus text and
  project instructions vary, and some uses are naive. Every contribution
  records its plan digest and whether its prompts are the shipped defaults.
  The canonical ranking counts only shipped-default plans and prompts.
- **Supervisor configuration.** Only contributions whose supervisors used the
  published decision fragment and ran the published checks count. Their
  calibration is recomputed on the platform from the contributed replay counts,
  not taken from the contributor's summary.

These limits are stated in the global board's methodology write-up. They are
also why the operator board exists as a separate reference: its reviews,
plans and usage are known.

## Integrity rules

Public leaderboards are cheap to game once their judge is known, and selective
private testing has distorted prominent ones
([Zheng 2024](Literature.md#ref-zheng-2024); [Singh 2025](Literature.md#ref-singh-2025)).
Every published board follows these rules:

- **A rotating private split.** On the global board, each period's canonical
  ranking is computed on a held-out set of tasks built from changes made after
  the measured models' training cutoffs. It is not published while it is live.
  A retired split is published with the results it produced. The operator
  board needs no split: its production subjects are new code by construction.
- **Equal exposure.** Every model in the global board's canonical ranking was
  measured on the same tasks. On the operator board, assignment is shown per
  model.
- **Everything tested is shown.** Every model variant measured for a board
  appears on it. A result cannot be withdrawn because it was unfavourable.
- **Ranks as bands.** Ranks are shown with their intervals, and tied models
  share a rank.
- **Live check prompts stay private.** The decision vocabulary and method are
  public in the write-up. The exact live check-judge prompts and canaries are
  published when they retire.

**Publication hygiene.** Both boards show model names and providers as the
launchers report them, with the agent-software version used. A model whose
provider changed behaviour behind an unchanged name is split, as in
[Scoring](Scoring.md#statistical-caveats-handled-by-construction).

**Publishing terms.** Whether each provider's terms allow publishing
comparative results is not yet settled
([Decisions, item 9](../Adversarial-Review-Measurement.md#decisions)). No
board is published publicly until it is.
