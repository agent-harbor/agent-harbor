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

| Board                | Category          | Data source                                    | Answers                                                              |
| -------------------- | ----------------- | ---------------------------------------------- | -------------------------------------------------------------------- |
| Operator leaderboard | `review-operator` | The operator's own production reviews          | Which models review best on the operator's projects, in expert hands |
| Global leaderboard   | `review-global`   | Attested contributions from TEE instances only | How models review across many users, projects and practices          |

Each board has its own snapshots, and a snapshot counts only judgments from its
own board's source. The operator's own runs reach the global board only as
attested contributions, for example from the operator's own AgentHarborOS
instances, and are then subject to the same per-contributor cap as anyone's.
They are never copied across from the operator board. A model ranked on both
boards links to its entry on the other, so the two answers can be compared
without being blended.

**Columns.** Rank (ties shared, per the ordering rule of
[Scoring](Scoring.md#statistical-caveats-handled-by-construction)), model and
effort, provider, value score with interval, precision (raw), match recall, unique yield, fix-quality and match ratings, reviews, findings, assignment and, on the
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
identity: per reviewer role.

## The global board

**Contributions.** An attested instance computes contestant-level aggregates
in the instance: the counts, salted hashes of task IDs, the counts behind its supervisor checks, comparisons and
consumption. It emits these as
a contribution record, signed by a key bound to the instance's attestation
report. The platform verifies the report against a measurement published in
the append-only log that AgentHarborOS already uses
([Sensitive-Store-Key-Custody.md § An AgentHarborOS confidential VM as holder](../Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
That measurement must cover the bench workflow, supervisor-decision fragment, the supervisor checks and scoring
code at a released version. Contributions are opt-in per instance, and carry
only what the [score contract](Score-Contract.md) carries. Code and findings
never leave the instance.

### Noise the global board cannot remove

Attestation proves that the software was unmodified, not how well it was used.

- **Task selection.** Contributions come from contributors' own production
  reviews, so an instance can review only the subjects that flatter a model.
  A canonical ranking on shared public tasks would bound this, and was
  considered and rejected for now
  ([Rejected for now § A calibration corpus](Rejected-For-Now.md#a-calibration-corpus)).
  The board shows, per model, its contributors, their share and the reviewer
  roles behind its figures, so a ranking resting on few contributors or one
  kind of review is visible as such.
- **Volume.** A contributor's weight in any model's figures is capped (default
  20% of that model's decided findings). Re-runs of the same task by the same
  contributor count once.
- **Configuration and skill.** Contributors' review plans, focus text and
  project instructions vary, and some uses are naive. Every contribution
  records its plan digest and whether its prompts are the shipped defaults.
  The board's ranking counts only contributions with shipped-default plans
  and prompts.
- **Supervisor configuration.** Only contributions whose supervisors used the
  published decision fragment and ran the published checks count. Their check
  rates are recomputed on the platform from the contributed counts, not taken
  from the contributor's summary.

These limits are stated in the global board's methodology write-up. They are
also why the operator board exists as a separate reference: its reviews,
plans and usage are known.

## Integrity rules

Public leaderboards are cheap to game once their judge is known, and selective
private testing has distorted prominent ones
([Zheng 2024](Literature.md#ref-zheng-2024); [Singh 2025](Literature.md#ref-singh-2025)).
Every published board follows these rules:

- **Fresh subjects.** Both boards rank reviews of production changes, which
  are new code written after the measured models' training cutoffs, so
  memorized public history cannot pass for review skill. A rotating held-out
  task split, which a public task set would need, is not used because there is
  no public task set.
- **Exposure is shown.** Models are not measured on the same tasks. Each entry
  shows its assignment (rotated or operator-chosen) and, on the global board,
  its contributors.
- **Everything tested is shown.** Every model variant measured for a board
  appears on it. A result cannot be withdrawn because it was unfavourable.
- **Ranks as bands.** Ranks are shown with their intervals, and tied models
  share a rank.
- **The method is public.** The decision vocabulary, the supervisor-decision
  fragment and every formula are published in the write-up. No check relies on
  a secret prompt.

**Publication hygiene.** Both boards show model names and providers as the
launchers report them, with the agent-software version used. A model whose
provider changed behaviour behind an unchanged name is split, as in
[Scoring](Scoring.md#statistical-caveats-handled-by-construction).

**Publishing terms.** Whether each provider's terms allow publishing
comparative results is not yet settled
([Decisions, item 9](../Adversarial-Review-Measurement.md#decisions)). No
board is published publicly until it is.
