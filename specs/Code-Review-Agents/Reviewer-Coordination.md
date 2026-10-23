<!-- cspell:ignore commenters -->

# Reviewer Coordination

> **Status:** ☐ Planned, awaiting approval of
> [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md),
> which measures it. Namespace `RVB`.

Concurrent reviewers of one subject tend to discover the same issues, so
effort is wasted and fixes conflict. This spec defines two ways for reviewers
to avoid duplicate work, keeps uncoordinated review as the baseline, and
defines how the three are measured against each other. It is a production
feature of `ah review`, set per run or per [review plan](Review-Plans.md)
stage. The flag is in
[CLI/review-bench.md](../CLI/review-bench.md#flags-added-to-ah-review-changescodebase).

## Requirements

`[status:proposed]` until the developer gives final approval.

### RVB-AREQ11: Reviewers keep the fix-first loop, in isolated writable workspaces

**Non-negotiable constraint**, stated by the operator. Every reviewer keeps
discovery, confirmation and fixing in one session. It has write access to a
workspace of its own, provisioned by AH's copy-on-write branching. No
coordination model introduced by this initiative may turn reviewers into
read-only commenters, or make them share a working copy. Rationale: combining
discovery with confirmation and fixes is what makes AH reviews valuable, and
cheap isolated branches are what make that affordable. Observed: under every
coordination model, each reviewer session runs in its own provisioned
workspace, and its confirmed findings carry fix commits as they do today.

### RVB-AREQ12: Concurrent reviewers do not spend effort chasing an issue another reviewer already has

When several reviewers run concurrently on one subject, a reviewer learns, early
enough to change course, that a peer is already confirming or fixing the issue
it is looking at. It then moves on to other work. Moving on costs no valid
finding that the run would otherwise have produced. Rationale: concurrent
reviewers today tend to discover the same issues, and the duplicated
confirmation and fixing is wasted effort, and a source of conflicting fixes.
Observed: on the same subjects, a coordinated run shows a lower duplicate rate
and less duplicated effort than an uncoordinated run
([§ Measuring duplicated effort](#measuring-duplicated-effort)). Its count of
distinct valid defect clusters is not lower, within the paired interval.

### RVB-AREQ13: Two coordination models, selectable per run and measured against each other

AH offers two ways to achieve RVB-AREQ12, selectable per review run, with
uncoordinated review kept as the baseline. Offering exactly these two models is
a **non-negotiable constraint** stated by the operator. Which one becomes the
default is left to the measurement:

- **transparent**: reviewers are told that peers run in parallel. They
  announce what they are pursuing on a shared run-scoped bus, and react to each
  other's announcements.
- **hidden**: reviewers are not told about each other. A review supervisor
  watches a condensed view of every reviewer session, detects overlapping work,
  and redirects reviewers by message.

The benchmark compares the two on the same subjects, against the baseline.
Rationale: the operator has two credible designs and no evidence yet about
which one wastes less without losing findings. Measuring both is cheaper than
arguing. Observed: `ah review bench report coordination` states, per model, the
difference in duplicate rate, duplicated effort, distinct valid clusters, wall
time and total cost (including bus and supervisor overhead), with paired
intervals.

## Coordination per run and per stage

Serves: RVB-AREQ11, RVB-AREQ12, RVB-AREQ13.

A run's coordination is `none`, `transparent` or `hidden`. The default is
`none`, which is today's behaviour. The run-level setting is the shorthand for
every stage's `coordination` field ([Review plans](Review-Plans.md#stages)),
and overrides the plan's stages when both are set. The resolved value per
stage is recorded in the run manifest. Every model keeps the fix-first loop
and per-reviewer copy-on-write workspaces unchanged (RVB-AREQ11). Coordination
changes only what a reviewer learns about its peers, and when.

**Coordination never crosses contestants in a scoring panel.** A
[panel run](../Review-Bench/Panel-Runs.md) that produces per-model scores keeps
contestants independent. Any coordination is applied within one contestant's
reviewers, held identical across contestants, and recorded. Coordination across
models is what a production adversarial review wants. It is measured as a
treatment ([§ Measuring duplicated effort](#measuring-duplicated-effort)), and
a production finding made under cross-model coordination is scored with its
coordination recorded, so per-model figures can be split by it.

## Transparent coordination: a run-scoped claim ledger

Serves: RVB-AREQ12, RVB-AREQ13.

The reviewer prompt gains a fragment
(`ah-lib/review-agents/fragments/Concurrent-Reviewers.md`, overridable like
every fragment). It states that peers run in parallel, and the protocol below.

- **Claims are check-and-set, at the decision point.** Before a reviewer starts
  _confirming_ a suspected issue (writing a reproduction, a test or a fix), it
  runs `ah agent review claim --path <P> --lines <A-B> --category <C>
--summary <TEXT>`. The substrate holds the run's claim ledger and orders
  claims. If an open claim from another reviewer already overlaps the location,
  the command does not record a new claim. It returns the overlapping claims
  instead, synchronously. A reviewer therefore learns of a duplicate at the
  moment it matters, without waiting for a notification to be delivered. That
  matters because some agents cannot act on `ah agent monitor` events while a
  foreground command is running (`acts_during_foreground_command` in
  [Agent-Anti-Halting.md](../Agent-Anti-Halting.md)).
- **Lifecycle.** `ah agent review confirm|fixed|release <claim>` advance or
  drop a claim. A claim that is neither confirmed nor released within a
  configured time expires, so an abandoned claim cannot block an area.
  Locations are mechanical (path plus line range, capped at a configured span),
  so a claim reserves one issue, never a whole file.
- **Push only what is relevant.** A run-scoped peer kind (`review.claimed`,
  `review.confirmed`) goes on `ah agent monitor` only to sibling reviewer
  sessions of the same run that have read or edited a file the claim touches.
  The substrate knows run membership from the run's session rows, so it never
  takes a caller's word for who its peers are. Like `issue.confirmed`, the event
  is a pointer: the substrate validates the path, line range, category and the
  reviewer's role. The summary prose stays behind `follow_up`
  (`ah agent review claims show <id>`), because it quotes the subject and is
  external content. Adding these kinds to the channel's allowlist is a change
  to [Agent-Notification-Channel.md](../Agent-Notification-Channel.md), made by
  the milestone that implements them.
- **Same place, different defect.** The fragment says explicitly that a
  different root cause at a claimed location is not a duplicate. The reviewer
  records it with `ah agent review claim --relates-to <claim>`, which the ledger
  accepts beside the open claim.

## Hidden coordination: a review supervisor watching condensed sessions

Serves: RVB-AREQ12, RVB-AREQ13.

Reviewers' prompts say nothing about peers. They state only that a manager may
redirect them, as any delegated session may be redirected.

- **A condensed session view.** A filter turns each reviewer session's event
  stream (`GET /api/v1/sessions/{id}/events`) into roughly what an operator
  would see on screen in the Agent Activity TUI: one line per tool call (the
  command and the paths it names), file edits as path plus hunk header, test
  runs as command plus exit status, and thoughts truncated. Bulk output is
  dropped. It builds on the structured activity normalization the TUI already
  uses for recorded sessions ([Agent-Activity-TUI-PRD.md](../Agent-Activity-TUI-PRD.md)),
  not on the PTY passthrough. Each line carries a source marker
  (`[<reviewer-role> <session>]`). The combined view is presented beneath the
  external-content banner, because it quotes the subject.
- **A substrate pre-filter wakes the supervisor.** A cheap detector notices when
  two reviewers read or edit overlapping locations. Only then is the review
  supervisor, a Manager-role session launched by the review loop, woken with
  the recent condensed view of the sessions involved. It does not read every
  stream continuously, which would make its own cost grow with the run's
  length.
- **Intervention is a message.** When the supervisor judges two reviewers to be
  chasing the same issue, it tells the later one, through the durable inbox. The
  reviewer receives a `manager.corrected` delivery
  ([Agent-Notification-Channel.md § 3. Messages addressed to this agent](../Agent-Notification-Channel.md#3-messages-addressed-to-this-agent)),
  naming what the peer is pursuing and asking it to move on. Every intervention
  is recorded (sessions, time, rationale, and the overlap that triggered it) so
  that the measurement can judge it.

## Known bias risks, and how each is detected

Serves: RVB-AREQ12, RVB-AREQ13.

The operator's working hypothesis, recorded here to be tested: **transparent
coordination spends fewer tokens, but may bias the review in unintended ways.**
Each risk below has a metric, computed against the uncoordinated baseline on the
same subjects.

| Risk                                                                                                                                                                 | Model       | Detected by                                                                                               |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- | --------------------------------------------------------------------------------------------------------- |
| **Anchoring and herding.** Peers' claims steer attention, so the reviewers converge on one framing. That erodes the independence that cross-model review exists for. | transparent | Location and category diversity across reviewers (entropy), and overlap with peers' first claims          |
| **Displacement.** A reviewer avoids a claimed area that holds a second, distinct defect.                                                                             | transparent | Clusters found in claimed regions in the baseline but missed under coordination ("lost clusters")         |
| **Claim squatting.** Early, vague claims block others' confirmations.                                                                                                | transparent | Claims expired or released unconfirmed, and the reviewers they turned away                                |
| **Protocol overhead.** The protocol spends prompt and turns, and distracts from the role.                                                                            | transparent | Tokens and turns spent on claim commands, and role-specific yield against the baseline                    |
| **False redirection.** The supervisor stops a reviewer that was pursuing a different defect.                                                                         | hidden      | Lost clusters attributable to an intervention (the redirected session had touched the cluster's location) |
| **Late detection.** Overlap is detected only after both reviewers have paid for it.                                                                                  | hidden      | Duplicated effort before the intervention, against the effort saved after it                              |
| **Supervisor cost.** The supervisor's own spend exceeds what it saves.                                                                                               | hidden      | Supervisor tokens, included in total run cost                                                             |

Mitigations are part of the design rather than afterthoughts. Claims are made at
the confirmation decision point, so a reviewer forms its own candidate list
before it can see its peers' work. Pushes go only to sessions already touching
the same files. Claims are capped in span and expire. And a different root cause
at the same place is explicitly allowed.

## Measuring duplicated effort

Serves: RVB-AREQ12, RVB-AREQ13.

Defect clusters ([Scoring § Clustering](../Review-Bench/Scoring.md#clustering-unique-and-shared-findings))
give the counts:

- **duplicate rate**: among the valid and `duplicate` findings of one run,
  (findings − distinct clusters) / findings;
- **duplicate fixes**: clusters with fix commits from more than one reviewer,
  which is also the main source of coordinator-merge conflicts;
- **duplicated effort**: for each cluster, the tokens and wall time that each
  reviewer after the first spent between first touching the cluster's location
  and reporting or abandoning it. This comes from session timelines and
  `ah session cost`, and is recorded as an estimate with its method named;
- **efficiency**: total run tokens, coordination overhead included, per
  distinct valid cluster. This is the figure the operator's hypothesis is
  about.

Production reviews give these counts for whichever model each run used.
Comparing the models fairly needs the same subjects under each, which only
panel runs or rotation provide. `ah review bench report coordination` uses
production runs where an operator rotates the coordination model across runs
(`[review.bench] rotate-coordination`), and panel runs of the same subjects
and reviewers under `none`, `transparent` and `hidden` where they exist. It
reports each model's difference from `none` in these figures, and in distinct
valid clusters, lost clusters, the bias metrics above, wall time and merge
conflicts. The default it recommends is the one with the lowest tokens per
distinct valid cluster, among models whose lost-cluster interval is consistent
with zero. A model that saves tokens by losing findings is not recommended.
