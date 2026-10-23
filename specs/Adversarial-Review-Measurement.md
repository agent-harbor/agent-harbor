<!-- cspell:ignore AACL Aditya Ahmet Aleksandra Althammer Anastasios Angelopoulos Arawjo Arjun Arkady Arkhangorodsky Beyza Binghuai Björn Bohan Boyeau Changsheng Chao Chawla Chenguang Chiang Chiyu Choi Chungpa commenters Cuadron D'Souza Dacheng Dawei Debojyoti Diao Dmitrii Dongping Dorner Dutta Ermis Fadaee Faeze Fannjiang Feng Florian Geyer Ghosh Gladen Haitao Haolin Hardt Hofstatter Hongchao Huan ICML IJCNLP Jaehun Jeong Jiang Jiawei Jiayi Jing Jitendra Jongwon Jürgen Kaicheng Kangwook Kapoor Keke Khizbullin Koyejo Krippendorff's Krishnamoorthi Liang Lianmin Longpre Malik Marzieh Meijia Mingchen Minjie misdescribed misdescribes Moniz Moritz Nastl Neelabh Neur Nitesh Nuno operatorname oversampled Panickssery Parameswaran Peiyi Pereira Piktus Popa Pradel Qian Qihui Raghuraman Rajat Raluca recalibrated Renliang reweighted Rogan Ruikai RVB Sanmi Sayash Schmidhuber Shayne Sheng Shikun Shivalika Shreya Sijun Sinha Siyuan Sohn Soroush stationarity Stoica Sunyuan Tian Tianyu Tijana unfavourable unjudged untampered Verga Vikas Vosoughi Weicheng Wenhua Wenyi Xiangliang Xiaosen Xingjian Xiong Yanbo Yangyang Yejin Yidong Yiming Ying Yixin Yixuan Yiyang Yonghao Yosef Yuandong Yulai Yunbo Yuntian Yunyang Yushi Zamfirescu Zechun Zefan Zeng Zhang Zhanghao Zheng Zhengran Zhifang Zhong Zhongxin Zhuang Zhuge Zhuohan Zhuohao Zrnic Üstün -->

# Adversarial Code-Review Measurement

> **Status:** ☐ Planned. Working name **review-bench**; namespace `RVB`.
> The goals below are `[status:proposed]` until the developer confirms them.
> **No milestones file exists, on purpose.** Milestones are written only after
> the developer approves this specification.
> [Current state](#current-state) was verified against `agents` @ `6dc3cca65`
> on 2026-10-23, re-checked against `agents` @ `6f06c05e3` at review, and the
> claims added in the second review (coordination, review plans, leaderboard)
> verified at `6f06c05e3`. The cited code and specs are unchanged at `agents`
> @ `50c07e7cd`.

## Overview

Agent Harbor (AH) reviews an agent's work with other agents: `ah review` fans a
change out to specialist reviewers ([CLI/review.md](CLI/review.md)), and the
long-horizon loop hands their reports to the Manager Agent
([Long-Horizon-Task-Execution.md § Manager Agent (Step 4)](Long-Horizon-Task-Execution.md#manager-agent-step-4)).
AH's guidance assumes that a review by a _different_ model finds more real
problems than a review by the model that wrote the code.
[Spec-Writing.md § Reviewer diversity and isolation](Spec-Writing.md#reviewer-diversity-and-isolation)
puts it as "models have correlated blind spots", and
[Workflows.md](Workflows.md) names "adversarial review" as a use of the
`frontier-reasoning` capability class.
Nobody has measured this. Operator experience supports it, but AH has no
evidence for it.

This specification defines how AH measures it. The same review task is run
through several models in parallel. A judge that is independent of each finding
decides whether the finding is valid or invalid. Each model is then scored from
its counts of valid and invalid findings. The scores are published in a stable
form that the account-selection policy
([Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy))
can read. That policy uses them to judge how valuable each model's access is
and how much review demand to expect per model. The selection policy is a
separate initiative. This one only produces its input.

Three further goals came from the operator's experience of running reviews.
First, concurrent reviewers tend to discover the same issues, so effort is
wasted. This spec defines two ways for reviewers to avoid duplicate work, and
measures them against each other. Second, operators already shape how a review
runs: in parallel, sequentially, with different reviewers and models. This
spec generalizes that into staged review plans, which can be measured too.
Third, the scores feed a public leaderboard of review quality. It starts from
the operator's own data. A separate global board draws on data from TEE
instances whose software is attested to be untampered.

### Terminology

| Term                     | Meaning                                                                                                                                                                                                                                                                     |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Task**                 | One review subject plus everything that fixes what is asked: repository, pinned commit, `changes` range or `codebase` scope, reviewer roles, focus text, and any ground truth.                                                                                              |
| **Contestant**           | One reviewing configuration being measured: agent software, model, and reasoning effort where the launcher exposes it. Written `<agent>:<model>[@<effort>]`, for example `claude:example-model-a@high`. The account it ran on is recorded, but is not part of its identity. |
| **Model family**         | The provider lineage of a model (one family per vendor model line), from a table AH maintains. Self-judging and same-family judging are both defined by family.                                                                                                             |
| **Panel run**            | One task reviewed once by each contestant on a panel, from identical inputs.                                                                                                                                                                                                |
| **Finding**              | One entry of a reviewer report: a `fixes_applied`, `blocking_issues` or `warnings` element of the [Shared Review Harness](Code-Review-Agents/Shared-Review-Harness.md) schema.                                                                                              |
| **Defect cluster**       | The set of findings, across contestants, that describe the same underlying problem.                                                                                                                                                                                         |
| **Judge**                | A review-manager session that adjudicates findings ([§ Adjudication](#adjudication-by-the-review-manager)).                                                                                                                                                                 |
| **Judgment**             | A judge's recorded verdict on one finding: `valid`, `invalid` or `indeterminate`, with a reason.                                                                                                                                                                            |
| **Ground truth**         | Defects a task is known to contain, and changes it is known not to contain, independent of any judge.                                                                                                                                                                       |
| **Review plan**          | An ordered list of stages. Each stage is a set of reviews that run concurrently; each later stage reviews the tree the earlier stages produced ([§ Review plans](#review-plans)).                                                                                           |
| **Coordination model**   | How concurrent reviewers learn about each other: `none` (today), `transparent` (a shared claim ledger) or `hidden` (a review supervisor) ([§ Reviewer coordination](#reviewer-coordination)).                                                                               |
| **Stage**                | One step of a review plan: a set of reviews that run concurrently, each in its own workspace, starting from the tree the previous stages produced.                                                                                                                          |
| **Review supervisor**    | Under hidden coordination, a Manager-role session that watches condensed reviewer sessions and redirects reviewers chasing the same issue.                                                                                                                                  |
| **Jury**                 | The judges that rule on one finding: three by default, unrelated to each other and to the finding's model; the verdict is the majority.                                                                                                                                     |
| **Rubric**               | The versioned definition of `valid` and the reason vocabulary that every judgment records.                                                                                                                                                                                  |
| **Methodology write-up** | The versioned document every published board links to, stating how its snapshots were produced ([§ Methodology write-up](#methodology-write-up)).                                                                                                                           |
| **Claim**                | A reviewer's record, in its run's claim ledger, that it is confirming one issue at one location.                                                                                                                                                                            |
| **Board**                | A leaderboard and its data source: the operator board (the operator's own work only) or the global board (attested TEE contributions only) ([§ Leaderboard](#leaderboard)).                                                                                                 |
| **Score snapshot**       | One published, immutable set of per-contestant scores ([§ Published score contract](#published-score-contract)).                                                                                                                                                            |

### Related specifications

- [CLI/review.md](CLI/review.md) — `ah review`, its ah-lib workflow, and its
  run record. This initiative extends it rather than replacing it.
- [Code-Review-Agents/Code-Review-Agents-Overview.md](Code-Review-Agents/Code-Review-Agents-Overview.md)
  and [Shared-Review-Harness.md](Code-Review-Agents/Shared-Review-Harness.md) —
  the reviewer roles and the report schema that findings come from.
- [Long-Horizon-Task-Execution.md](Long-Horizon-Task-Execution.md) and
  [Manager-Agent.md](Manager-Agent.md) — the review manager, which acts as judge.
- [Credentials-Management.md § Multi-Account Selection Policy](Credentials-Management.md#multi-account-selection-policy)
  — the downstream consumer. This spec does not edit it.
- [Account-Limits-Dashboard.md](Account-Limits-Dashboard.md) — the per-window,
  per-model limit scopes that the demand figures are expressed against.
- [ArenaMode.md](ArenaMode.md) and [Agent-Harbor-Benchmarks.md](Agent-Harbor-Benchmarks.md)
  — neighbouring measurement systems, contrasted in [Current state](#current-state).
  Arena's platform leaderboard is also the surface the review leaderboard joins.
- [Configuration.md](Configuration.md) — the layers through which review plans
  resolve, and `[[review_agents]]`.
- [Agent-Notification-Channel.md](Agent-Notification-Channel.md) and
  [Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md) — the bus that the
  transparent coordination model extends, and the activity view that the
  hidden model condenses.
- [Sensitive-Store-Key-Custody.md](Sensitive-Store-Key-Custody.md) — the
  AgentHarborOS confidential-VM attestation that leaderboard contributions rely on.

## Current state

Verified against `agents` @ `6dc3cca65`, 2026-10-23; re-checked at `6f06c05e3`,
and unchanged at `50c07e7cd`.

- **One model per review run.** `ah review changes|codebase` takes one
  `--agent` and one `--model` (`ReviewCommonArgs` in `crates/ah-cli/src/review/mod.rs`),
  and the run plan the dispatcher hands the loop carries one `agent`
  (`ReviewRunPlan.agent` in `ah-lib/loops/review-fan-out.ts`). The lower layer
  already accepts more than that: each `ReviewerLaunch` in
  `ah-lib/loops/review-isolation.ts` carries its own `agent`, and accounts are
  already assigned per reviewer slot (`launchSlot` on the launch; the
  dispatcher fills the slots by calling `select_assignments` for the run's one
  agent in `crates/ah-cli/src/review/invocation.rs`).
- **The loop is an ah-lib workflow.** `ah-lib/workflows/review.ts` routes to
  `ah-lib/loops/review-fan-out.ts`. A project can replace policy hooks
  (`resolveExecution`, `nudgeBudget`, `conflictLoopMode`, `keepWorkspaces`) or
  the whole loop. `crates/ah-cli/tests/review_is_a_workflow.rs` guards against
  a second Rust implementation of the loop. It also pins the exact set of
  `ah review` subcommands, so adding one is a deliberate edit to that guard.
- **Findings are fix-first.** Reviewers confirm an issue, fix it, commit the
  fix in their own workspace and report it under `fixes_applied`, with the
  verification used. Issues they could not fix go under `blocking_issues`, and
  advisory ones under `warnings`. The schema gate (`ah-lib/loops/review-gates.ts`)
  checks a report's shape and that each claimed fix has a matching commit. It
  does not check whether a finding is true.
- **Reviewer branches are merged.** After collection, the loop always runs the
  coordinator merge (`ah review merge <run> --json`, unless interrupted). It
  builds a coordinator branch `ah-review/<run-id>` from the reviewer branches,
  and settles conflicts with `--loop`. The merge is not a policy hook. Only
  `--merge-policy` and `--push-policy` decide whether its result lands. When
  several contestants review the same task, their fixes to the same lines
  conflict by construction.
- **How a review runs is already configurable, and can be sequential.** The
  flags (`--reviewers`, `--working-copy`, `--jobs`, `--loop`, `--merge-policy`
  and others), the prompt assets and a project loop's policy hooks together
  decide it. `[[review_agents]]` entries are documented in
  [Configuration.md](Configuration.md) with `name`, `model`, `blocking`,
  `prompt_file`, `trigger` and per-role `extensions`, and are parsed into
  `ReviewAgent` (`crates/ah-extensions/src/role.rs`). Today only their
  `extensions` are consumed, by the launcher's role-extras resolution
  (`crates/ah-cli/src/role_extras.rs`). `ah review` does not read the other
  fields: it neither adds such a role to a run nor honours its `model`. In-place review runs
  reviewers one after another, so each sees earlier fixes. Isolated review
  runs them concurrently, capped by `--jobs`. There is no way to describe a
  mixture of the two, such as "these in parallel, then that one".
- **Concurrent reviewers do not know about each other.** Isolated reviewers
  share nothing until the coordinator merge. `ah agent monitor` already carries
  `issue.confirmed`, a substrate-verified pointer to a confirmed defect
  ([Agent-Notification-Channel.md § An issue was confirmed](Agent-Notification-Channel.md#an-issue-was-confirmed)).
  It is delivered to the confirming session's supervisor, not to its siblings.
  It also requires a durable artifact the substrate can check: an `issues/`
  file, or a `blocking_issues` entry in a structured report. A reviewer that
  confirms and fixes an issue in its own workspace writes its report only at
  the end, so it produces no such artifact while the duplication is happening.
- **The review manager decides, but records no per-finding verdicts.** Step 4
  of the long-horizon loop has the Manager Agent analyze reviewer reports and
  patches, merge them, verify the result and choose the next step. No validity
  verdict on an individual finding is recorded anywhere.
- **Repository-scoped routing can forbid a provider.** Repository account
  routing ([Credentials-Management.md § Repository-Scoped Provider and Account Routing & Restrictions](Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions-))
  can exclude providers for a governed repository. A contestant may therefore
  be ineligible for some tasks.
- **Neighbouring measurement does not cover this.** Arena mode ranks models by
  blind human pairwise votes on whole task outputs (ELO). It has no notion of
  individual findings or of their validity. Its platform leaderboard
  (`GET /api/v1/leaderboard/:category`) has per-category boards, and no
  review category. Agent Harbor Benchmarks measures AH's own runtime overhead,
  not review quality.
- **Attested, untampered software already has a mechanism.** AgentHarborOS runs
  as a confidential VM on a byte-reproducible image, and its accepted
  measurements are published in an append-only log
  ([Sensitive-Store-Key-Custody.md § An AgentHarborOS confidential VM as holder](Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
  It is used today for key custody, not for contributing measurements.
- **The consumer has a slot for demand but no data source.** The reset planner
  in [§ Weekly-Limit Resets and Capacity Planning](Credentials-Management.md#weekly-limit-resets-and-capacity-planning-provider-gated)
  requires "a lightweight demand forecast" for its _reachable_ guardrail. The
  `Auto` scoring function has no input describing what an account's model is
  worth.

## Goals `[status:proposed]`

These are the operator's goals as stated on 2026-10-23, condensed by the
planning agent. They become authoritative requirements once the developer
confirms them.

### RVB-AREQ1: The same review task runs through several models in parallel, reproducibly

An operator names a task and a set of contestants. AH reviews that task once
per contestant, concurrently, from identical inputs: the same subject commit,
the same reviewer roles, the same rendered prompts and the same verification
instructions. It collects each contestant's findings separately. Re-running the
same panel run reproduces every input exactly. Model outputs may differ, and
the record says so. This is built on the existing `ah review` workflow and
ah-lib review agents, not on a second review engine. That clause is a
**non-negotiable constraint** from the operator's brief. Rationale: a comparison is
only fair if every contestant faced the same task, and a second engine would
measure something other than the reviews AH actually runs. Observed: a panel
run of N contestants produces N reviewer-report sets. Their recorded input
digests (subject commit, prompt digests, ah-lib digest) are byte-identical,
and every reviewer session appears under the run in `ah session children`.

### RVB-AREQ2: Every finding is adjudicated valid or invalid by the review manager, yielding per-model counts

Every finding of a panel run receives a judgment (`valid`, `invalid` or
`indeterminate`, with a reason) from the review manager acting as judge. That
the judge is the review manager is a **non-negotiable constraint** from the
operator's brief. AH
reports per contestant how many of its findings were judged valid, invalid and
indeterminate. Rationale: counts of valid and invalid findings are the measure
the operator asked for. Observed: for a completed panel run, the sum of the
three counts per contestant equals the number of findings that contestant
reported, and every judgment cites the finding it rules on.

### RVB-AREQ3: Judging is independent and its bias is controlled and measured

No finding is judged by its own model, or by a model related to it (same
family, or linked by distillation or synthetic training data). The judge does
not know which contestant produced a finding, and cannot be steered by the
order of findings or by cues in their wording. The judges' error is measured
against ground truth and against human-labelled findings, and the published
scores are corrected for it, with intervals that include that correction.
Rationale: LLM judges favour their own and related models' outputs, and are
swayed by order, length and authority cues. Unmeasured judge error turns a
score into an opinion. Observed: the judgment records show no finding judged
by a related model whenever enough unrelated judges were configured. Each
score snapshot carries the judges' measured sensitivity, specificity,
self-agreement and human agreement, with the sample sizes behind them, and a
human-anchored precision interval per model.

### RVB-AREQ4: Each model receives a score with stated uncertainty

AH derives a per-contestant score from its valid and invalid counts, using one
documented scoring function. It publishes the score with an uncertainty
interval and a confidence label. A contestant with too little evidence is
labelled as such rather than ranked. Rationale: small samples, uneven task
difficulty and judge error each move a raw ratio enough to reverse a ranking.
Observed: every published score has an interval and a confidence label. Two
contestants are reported as ordered only when the interval of their paired
difference excludes zero. A contestant below the evidence threshold is
published as `insufficient`.

### RVB-AREQ5: Scores are published in a stable, documented contract for account selection

AH publishes score snapshots in a versioned, documented form. The account
selection initiative can read from it, per model, how valuable that model's
access is and how much review demand to expect for that model. The form is
keyed so it can be matched to registry accounts and their per-model limit
windows. Rationale: the account-selection initiative decides how to weigh
accounts. It needs an input it can rely on across releases, not a report meant
for humans. Observed: a snapshot validates against the published schema, a
snapshot from an older minor version still validates against the newer schema,
and every entry's keys resolve to an agent and limit provider of registry
accounts, and to window kinds and scopes of the account limits store.

### RVB-AREQ6: A benchmark corpus answers "does adversarial review help?" with evidence over time

AH maintains a versioned corpus of review tasks. Some carry ground truth: known
defects and known-clean changes. Some record which model authored the change
under review. Results are stored durably, so runs can be compared across time,
models, prompts and AH versions on the same tasks. A report can answer, with an
effect size and an interval, whether review by a different model family finds
more valid defects than review by the authoring model. Rationale: the operator
wants the cross-model claim tested, and a one-off measurement says nothing about
whether the next model or prompt change helped. Observed: a comparison report
over a corpus version states the cross-family minus same-family difference in
valid findings per task, and in ground-truth recall, with a confidence interval
and the task count behind it. Two snapshots over the same corpus version can be
compared task by task.

### RVB-AREQ7: Every score is traceable to the findings and judgments behind it

From any published score, an operator can reach the panel runs, findings,
judgments and judge configuration that produced it. Rationale: a score that
cannot be audited cannot be trusted to route spending. Observed: for any
snapshot entry, `ah review bench explain` lists the panel runs and judgments
that it counts, and recomputing the score from those records reproduces the
published value.

### RVB-AREQ8: The cost of each contestant's reviews is recorded

For each contestant, AH records what its reviews consumed: wall time, and
tokens or provider quota units where the launcher or the limits store reports
them. The score contract can then express value per unit of access consumed.
Rationale: "how valuable a model's access is" depends on what a unit of that
access buys, not only on its findings. Observed: each contestant run in the
record carries its duration and its consumption, or an explicit `unknown` for a
measure the provider does not report.

### RVB-AREQ9: Measurement never changes the code under review, and never leaks

A benchmark or shadow panel run never merges, lands or pushes a reviewer's
changes into the subject repository's branches. It never runs a contestant on a
repository whose account routing forbids that contestant's provider. Code, findings and
judgments stay in AH's own stores, with the visibility of the repository they
came from. The published contract carries only aggregates. Rationale: measurement
must not create the very changes it measures, must not route private code to a
provider the operator has excluded, and must not publish private code through a
score feed. Observed: after a panel run, the subject repository's branches are
unchanged. An excluded contestant is recorded as `ineligible` for that task.
Contract snapshots contain no source text, paths or finding prose.

### RVB-AREQ10: Non-goals

This initiative does not implement or change the account-selection policy, its
weights or the reset planner. It does not change what any reviewer role
checks. It does not replace `ah review`'s production loop. (An earlier draft
also excluded a public leaderboard; the operator reversed that on 2026-10-23,
see RVB-AREQ14.) Rationale: each of these has an owner, and the
selection policy is a separate campaign that consumes this one's output.
Observed: the selection tests and reviewer prompt files are unchanged by this
initiative's milestones, except where a milestone states otherwise and the
developer approved it.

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
Observed: on the same corpus tasks, a coordinated run shows a lower duplicate
rate and less duplicated effort than an uncoordinated run
([§ Measuring duplicated effort](#measuring-duplicated-effort)). Its count of
distinct valid defect clusters is not lower, within the paired interval.

### RVB-AREQ13: Two coordination models, selectable per run and measured against each other

AH offers two ways to achieve RVB-AREQ12, selectable per review run, with
uncoordinated review kept as the baseline. Offering exactly these two models is
a **non-negotiable constraint** stated by the operator. Which one becomes the
default is left to the measurement:

- **transparent** — reviewers are told that peers run in parallel. They
  announce what they are pursuing on a shared run-scoped bus, and react to each
  other's announcements.
- **hidden** — reviewers are not told about each other. A review supervisor
  watches a condensed view of every reviewer session, detects overlapping work,
  and redirects reviewers by message.

The benchmark compares the two on the same tasks, against the baseline.
Rationale: the operator has two credible designs and no evidence yet about
which one wastes less without losing findings. Measuring both is cheaper than
arguing. Observed: `ah review bench report coordination` states, per model, the
difference in duplicate rate, duplicated effort, distinct valid clusters, wall
time and total cost (including bus and supervisor overhead), with paired
intervals.

### RVB-AREQ14: Two leaderboards rank models by the quality of their reviews: the operator's own, and a global one

AH publishes leaderboards that rank models by review quality, using the scores
of RVB-AREQ4. There are two kinds, and their data is never pooled:

- an **operator leaderboard**, computed only from the operator's own work. It
  shows which models review best on the operator's projects, overall and per
  project, and serves as the reference for expert use of agents;
- a **global leaderboard**, computed from contributions of TEE instances
  (RVB-AREQ15).

Every ranking states the evidence behind it: the corpus or task source, the
judge configuration and its measured error, the task and finding counts, the
intervals, and the board's provenance. Models are ordered only as the scoring
rules allow (RVB-AREQ4). Rationale: the operator wants to know which agents
perform best on their own projects, which a global average cannot say. Their
own work reflects proper, expert use, while TEE data carries noise the operator
cannot control. Pooling the two would lose both answers. Observed: the two
boards are published under separate identities, and no snapshot behind one of
them counts a judgment from the other's source. The operator board offers a
per-project view. A model ranked on both boards shows both ranks side by side,
each with its own evidence, and never a blended rank.

### RVB-AREQ15: The global leaderboard counts only contributions from attested, untampered software

A contribution counts toward the global leaderboard only when it was produced
by a TEE instance whose attestation shows that it ran the published, unmodified
AH bench, judge and scoring software. Using attested TEE instances as the
global board's only source is a **non-negotiable constraint** stated by the
operator. The contribution leaves the instance as
aggregates only, and only with its owner's consent. No single contributor can
dominate a model's figures. The board states the sources of noise that
attestation does not remove. Rationale: attestation makes data from instances
that AH does not operate trustworthy as to the software, without trusting their
operators, while code under review stays private. It proves nothing about how
skilfully the agents were used or which tasks were chosen, so those have to be
bounded and disclosed separately. Observed: the board rejects a contribution
whose attestation does not verify against a measurement in the published log.
A contribution carries no source text, paths or finding prose. Each model entry
states its number of contributors and the largest contributor's share, which
is capped.

### RVB-AREQ16: How a review is conducted is configurable as ordered stages, and measurable as configured

An operator can describe how a review is conducted as an ordered sequence of
stages. Within a stage, the reviews run in parallel. Each stage starts from the
tree its predecessors produced. Each review in a stage names its role and may
name its agent, model and focus. A stage may name the coordination model its
concurrent reviews use. Today's two shapes are
special cases of this: everything in one parallel stage (isolated review), and
one review per stage (sequential, in-place review). The description goes in the
configuration AH already has for reviews, with the existing flags as shorthands,
not in a second configuration system; that clause is a **non-negotiable
constraint** stated by the operator. The benchmark can run and score any such
description as given. Rationale: operators already tune reviews through these
options, and the configurations worth measuring include mixed ones, such as
"cheap models sweep in parallel, then one strong model reviews the merged
result". A benchmark that only measured one fixed shape would answer the wrong
question. Observed: a three-stage plan (parallel, then parallel, then single)
runs with each stage's workspaces branched from the previous stage's merge. The
run record lists each stage's reviews and their resolved agent and model. The
same plan written as flags, as a named plan in config, or as a plan file
resolves to the same recorded plan.

### RVB-AREQ17: Every published board links to a dedicated write-up of its methodology

Every published leaderboard page links to a dedicated, versioned write-up of
the methodology that produced it: data sources, review plans, judging, rubric,
scoring, measured judge quality, integrity rules and known limitations. Every
snapshot names the methodology version it was computed under. Rationale: a
ranking whose method cannot be read cannot be trusted or challenged, and the
operator requires the method to be disclosed. Observed: each board page links
to the write-up, and shows the methodology version of the snapshot displayed.
The write-up version a snapshot names can be retrieved as it was when the
snapshot was published.

## Design

### Panel runs: extending `ah review`, not duplicating it

Serves: RVB-AREQ1, RVB-AREQ9, RVB-AREQ11.

**The panel is a contestant list on the existing run.** `ah review changes` and
`ah review codebase` gain `--contestants <LIST>`, a comma-separated list of
contestant IDs. Without the flag, a run behaves exactly as today. With it:

- The dispatcher validates every contestant (launcher known, account available
  under the repository's routing restrictions), then writes the list into the run
  plan (`ReviewRunPlan.contestants`). A contestant that is ineligible for the
  subject is recorded as `ineligible` with the reason, and the run continues
  with the rest. One that cannot be resolved for any other reason refuses the
  run before it starts.
- The fan-out loop plans one reviewer session per **(reviewer role,
  contestant)** pair. Each `ReviewerLaunch` carries that contestant's `agent`
  and model. Accounts are assigned per slot with the existing
  `select_assignments` path, so the panel spreads across accounts like any
  multi-reviewer run. The dispatcher calls it once per contestant agent, since
  accounts belong to one agent. The session rows are
  `<run>.<reviewer>.<contestant-slug>`.
- **Isolation is forced.** A panel run requires `--working-copy isolated`, or a
  snapshot provider, and refuses `in-place`. Contestants must never see each
  other's edits.
- **Identical inputs are verified, not assumed.** The loop renders each role's
  prompt once and hands the same bytes to every contestant. Only the report
  path differs, and it is substituted after the digest is taken. It records
  `prompt_digest` per role, `ah_lib_digest`, `subject_commit`, and each
  launcher's reported agent-software version and model ID in the run manifest.
  A digest that differs between contestants of one role fails the run.

**Panel runs collect; they do not merge.** `ReviewFanOutPolicy` gains a hook,
`disposition(invocation)`, beside `resolveExecution`, `nudgeBudget`,
`conflictLoopMode` and `keepWorkspaces`. It returns `merge`, today's behaviour
and the default, or `collect-only`, which every panel run uses. Under
`collect-only`, every reviewer branch is collected and its report archived,
exactly as the existing collection phase does today. The loop then skips the
coordinator merge: no coordinator branch is built, `conflictLoopMode` is not
consulted, and the run's merge phase is recorded as not applicable rather than
passed. `keepWorkspaces` still decides workspace retention. The dispatcher
refuses a panel run whose `--merge-policy` or `--push-policy` is other than
`manual`/`never`. A reviewer's fix commits are kept as evidence for the judge.
`collect-only` applies to the end of the run. Under a multi-stage
[review plan](#review-plans), the merge _between_ stages still runs, because the
next stage reviews its result. It runs on a coordinator branch per contestant
(`ah-review/<run-id>/<contestant-slug>`), settled by `conflictLoopMode` as
today, and never on the subject's branches. Contestants' stages never merge
into each other. After the last stage, those branches are collected and
archived like reviewer branches.

**Two entry points share this one mechanism:**

1. **Benchmark runs.** `ah review bench run --corpus <DIR> [--tasks <IDS>]
--contestants <LIST>` is an ah-lib workflow (`ah-lib/workflows/review-bench.ts`).
   For each corpus task, it materializes the subject at its pinned commit in a
   scratch checkout and runs `ah review … --contestants` against it. It never
   operates on the operator's working branches.
2. **Shadow panels on real reviews.** An operator may set
   `[review.bench] shadow-contestants = [...]` and a sampling rate. A sampled
   production `ah review` run then gets a sibling panel run over the same
   subject commit, with `collect-only` disposition. The production run and its
   landing decision are untouched. The shadow run's findings enter the record as
   live-traffic tasks, which have no ground truth.

Each panel run is a daemon-backed workflow task like any review run. Its
reviewer sessions appear in `ah session list`, outlive a dispatcher that
crashes, and are torn down by `ah review cleanup`.

**The workflow guard still holds.** `ah review bench` is a new `ah review`
subcommand, so it is added to the guard's subcommand list in
`crates/ah-cli/tests/review_is_a_workflow.rs`, with its contract in
[CLI/review.md](CLI/review.md). Every `bench` verb that launches sessions
(`run`, `judge`) hands off to an ah-lib workflow through the same dispatch path
as `ah review changes`. The verbs that only read or compute (`score`, `scores`,
`compare`, `explain`, `report`, `audit`) launch no agent. No orchestration is
added in Rust.

### Review plans

Serves: RVB-AREQ16, RVB-AREQ1, RVB-AREQ13.

**What exists today, and stays the source of truth.** How a review runs is
already set by these layers, resolved through the standard chain of
[Configuration.md](Configuration.md) (flag, then environment, then
configuration scopes):

- the `ah review` flags (`--reviewers`, `--agent`, `--model`, `--account`,
  `--accounts-strategy`, `--working-copy`, `--jobs`, `--loop`, `--merge-policy`,
  `--push-policy`, `--fs-snapshots`, `--home-isolation`, `--detach`);
- `[[review_agents]]` entries (`name`, `model`, `blocking`, `prompt_file`,
  `trigger`, per-role `extensions`), of which only `extensions` take effect
  today;
- prompt assets (`[prompts.roles.reviewer]`, the `[ah-lib]` overlay and its
  `review-agents/fragments/Project-Instructions.md`);
- a project loop's policy hooks (`resolveExecution`, `nudgeBudget`,
  `conflictLoopMode`, `keepWorkspaces`).

In-place review already runs its reviewers one after another, so each sees the
fixes of earlier reviewers. Isolated review runs them concurrently, capped by
`--jobs`.

**A review plan generalizes both.** A plan is an ordered list of stages. Each
stage is a set of review entries that run concurrently, each in its own
workspace. An entry is a reviewer role plus optional overrides: `agent`,
`model` (or a contestant ID), `focus`, `account`. A stage may also set
`coordination` (`none`, `transparent` or `hidden`,
[§ Reviewer coordination](#reviewer-coordination)) and `jobs`. Between stages,
the coordinator merge runs exactly as it does at the end of a run today
(`--loop` settles conflicts). The next stage's workspaces branch from that
merge, so later stages review earlier stages' fixes. A refused merge stops the
plan there, as a refused merge stops a run today.

```toml
# Invented example: a wide cheap sweep, a security pass, then one strong reviewer.
[review.plans.sweep-then-verify]
  [[review.plans.sweep-then-verify.stage]]
  coordination = "transparent"
  reviews = [
    { role = "corner-cases", contestant = "codex:example-model-b" },
    { role = "idioms",       contestant = "codex:example-model-b" },
    { role = "duplication",  contestant = "claude:example-model-c" },
  ]
  [[review.plans.sweep-then-verify.stage]]
  reviews = [{ role = "security-auth" }, { role = "security-injection" }]  # inherit --agent / --model
  [[review.plans.sweep-then-verify.stage]]
  reviews = [{ role = "goal-adherence", contestant = "claude:example-model-a@high" }]
```

- **Where plans come from.** A named plan lives in any configuration scope
  under `[review.plans.<name>]`, and `ah review … --plan <name|file>` selects
  it. A `[[review_agents]]` role (including a repository-specific one) may
  appear in a plan by its name, and its own `model` is its default there.
  `ah review` does not read these entries today
  ([Current state](#current-state)), so honouring them is part of this
  change, for plans and for the equivalent flags.
- **Flags are shorthands, not a second system.** Without `--plan`, the
  existing flags resolve to a plan, and the run records it. `--working-copy
isolated` gives one stage holding every selected reviewer. In-place gives one
  stage per reviewer, in the current order. `--jobs` caps each stage's
  concurrency. With `--plan`, a flag that is also set in the plan overrides the
  plan for every entry, and a conflicting combination is refused with the
  reason. One example is `--working-copy in-place` with a stage of several
  entries, which would put concurrent writers in one checkout.
- **The loop runs plans.** Executing stages is a change to
  `ah-lib/loops/review-fan-out.ts`, behind the existing policy surface: a new
  `resolvePlan` hook, so a project loop can still replace the decision. It is
  not a second engine, which `crates/ah-cli/tests/review_is_a_workflow.rs`
  continues to forbid.
- **Recorded as resolved.** The run manifest stores the fully resolved plan:
  every entry's role, agent, model, account, effort and prompt digest, and each
  stage's coordination and base commit. `ah session report` names the stage
  each reviewer ran in.

**How plans meet measurement.**

- `--contestants` ([§ Panel runs](#panel-runs-extending-ah-review-not-duplicating-it))
  becomes a plan transform. A panel run executes the _same_ plan once per
  contestant, replacing each entry's agent and model that the plan does not pin.
  Contestants therefore face identical plans, and the plan's digest is part of
  the panel run's recorded inputs.
- A whole plan can itself be what is measured. `ah review bench run --plans
A,B` runs several plans on the same tasks and scores each plan as a unit:
  distinct valid clusters, precision, cost, and wall time. This is how "sweep
  then verify" is tested against "everything in parallel", and against
  sequential review.
- **Findings are scored by stage position.** A stage-2 reviewer reviews a tree
  that stage 1 already fixed, so its findings are not comparable with those of
  a stage-1 reviewer. Per-model scores are computed per stage position, and the
  published contract and leaderboard draw only on the first stage, or on
  single-stage plans, unless a snapshot states otherwise.

### Reviewer coordination

Serves: RVB-AREQ11, RVB-AREQ12, RVB-AREQ13.

`ah review changes|codebase` gains `--coordination none|transparent|hidden`.
The default is `none`, which is today's behaviour. The flag is the shorthand
for every stage's `coordination` field
([§ Review plans](#review-plans)). With `--plan`, it overrides the plan's
stages, as any flag set in both does. The resolved value per stage is recorded
in the run manifest. Every model keeps the fix-first loop and per-reviewer copy-on-write
workspaces unchanged (RVB-AREQ11). Coordination changes only what a reviewer
learns about its peers, and when.

**Coordination never crosses contestants in a scoring panel.** A panel run
that produces per-model scores keeps contestants independent. Any coordination
is applied within one contestant's reviewers, held identical across
contestants, and recorded. Coordination across models is what a production
adversarial review wants. It is measured as a treatment
([§ Measuring duplicated effort](#measuring-duplicated-effort)), never mixed
into a model's score, because a model that was steered by another model's claims
is no longer measured on its own.

#### Transparent coordination: a run-scoped claim ledger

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
  [Agent-Anti-Halting.md](Agent-Anti-Halting.md)).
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
  to [Agent-Notification-Channel.md](Agent-Notification-Channel.md), made by
  the milestone that implements them.
- **Same place, different defect.** The fragment says explicitly that a
  different root cause at a claimed location is not a duplicate. The reviewer
  records it with `ah agent review claim --relates-to <claim>`, which the ledger
  accepts beside the open claim.

#### Hidden coordination: a review supervisor watching condensed sessions

Reviewers' prompts say nothing about peers. They state only that a manager may
redirect them, as any delegated session may be redirected.

- **A condensed session view.** A filter turns each reviewer session's event
  stream (`GET /api/v1/sessions/{id}/events`) into roughly what an operator
  would see on screen in the Agent Activity TUI: one line per tool call (the
  command and the paths it names), file edits as path plus hunk header, test
  runs as command plus exit status, and thoughts truncated. Bulk output is
  dropped. It builds on the structured activity normalization the TUI already
  uses for recorded sessions ([Agent-Activity-TUI-PRD.md](Agent-Activity-TUI-PRD.md)),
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
  ([Agent-Notification-Channel.md § 3. Messages addressed to this agent](Agent-Notification-Channel.md#3-messages-addressed-to-this-agent)), naming what the peer is pursuing and asking it to
  move on. Every intervention is recorded (sessions, time, rationale, and the
  overlap that triggered it) so that the measurement can judge it.

#### Known bias risks, and how each is detected

Serves: RVB-AREQ12, RVB-AREQ13.

The operator's working hypothesis, recorded here to be tested: **transparent
coordination spends fewer tokens, but may bias the review in unintended ways.**
Each risk below has a metric, computed against the uncoordinated baseline on the
same tasks.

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

#### Measuring duplicated effort

Serves: RVB-AREQ12, RVB-AREQ13.

Defect clusters ([§ Clustering](#clustering-unique-and-shared-findings)) give
the counts:

- **duplicate rate**: among valid findings of one run, (findings − distinct
  clusters) / findings;
- **duplicate fixes**: clusters with fix commits from more than one reviewer,
  which is also the main source of coordinator-merge conflicts;
- **duplicated effort**: for each cluster, the tokens and wall time that each
  reviewer after the first spent between first touching the cluster's location
  and reporting or abandoning it. This comes from session timelines and
  `ah session cost`, and is recorded as an estimate with its method named;
- **efficiency**: total run tokens, coordination overhead included, per
  distinct valid cluster. This is the figure the operator's hypothesis is
  about.

`ah review bench report coordination` runs the same tasks and reviewers under
`none`, `transparent` and `hidden`. It reports each model's paired difference
from `none` in these figures, and in distinct valid clusters, lost clusters,
the bias metrics above, wall time and merge conflicts. The default it
recommends is the one with the lowest tokens per distinct valid cluster, among
models whose lost-cluster interval is consistent with zero. A model that
saves tokens by losing findings is not recommended.

### Findings: extraction and normalization

Serves: RVB-AREQ2, RVB-AREQ7.

After the collection phase, every report entry becomes one **finding record**:

| Field        | Source                                                                              |
| ------------ | ----------------------------------------------------------------------------------- |
| `finding_id` | Stable hash of panel run, contestant, reviewer role and entry index.                |
| `kind`       | `fix` (`fixes_applied`), `blocking` (`blocking_issues`), `warning` (`warnings`).    |
| `location`   | `path`, and `line` where the entry has one (`fixes_applied` entries carry no line). |
| `claim`      | `description`, plus `evidence` or `suggestion` where present.                       |
| `fix_ref`    | For `fix`: the reviewer commit(s) touching `path`, and the cited verification.      |
| `contestant` | Kept in the record, and **withheld from the judge**.                                |

A report that fails the schema gate after its nudge budget contributes no
findings. It is counted against its contestant as a **failed review**, a
separate count, so a model that cannot produce a valid report is not scored as
one that found nothing.

### Adjudication by the review manager

Serves: RVB-AREQ2, RVB-AREQ3, RVB-AREQ7.

**The judge is the review manager.** Step 4 of the long-horizon loop already
asks the Manager Agent to analyze reviewer reports and patches before deciding
what to merge. This initiative makes that analysis explicit and recorded. A
**judge session** is a Manager-role session that the bench workflow launches
through the orchestration SDK. Its prompt template
(`ah-lib/review-agents/judge/Finding-Adjudication.md`) is overridable like
every review prompt. Its output is a strict JSON report validated by the same
kind of schema gate as reviewer reports. Once the format is proven,
production Step-4 Manager runs can emit the same judgment records. That
extension is out of this spec's first milestones.

**What "valid" means.** A finding is `valid` when the problem it describes
exists in the subject at its pinned commit, as described, within the task's
scope. A finding is `invalid` when the problem does not exist, is not a defect
(taste only, or contradicts the project's stated conventions), is outside the
task's scope, or misdescribes the code. The judgment also records:

- **reason** from a fixed vocabulary: `confirmed`, `reproduced`,
  `not-a-defect`, `not-reproducible`, `out-of-scope`, `misdescribed`,
  `style-only`, `insufficient-evidence`, and, for `indeterminate` only,
  `judge-disagreement`, `judge-unstable`, `judge-abstained` and
  `no-independent-judge`;
- **fix assessment** for `fix` findings: `correct`, `incorrect` or `unverified`,
  scored separately from validity, because a real defect with a wrong fix is
  still a real finding;
- **severity agreement**: whether the judge agrees with the blocking/warning
  classification;
- **cluster**: the defect cluster the finding belongs to ([§ Clustering](#clustering-unique-and-shared-findings)).

**Evidence the judge may use.** The judge works in its own isolated checkout of
the subject commit, and may read code and run commands there, as an agentic
judge does ([Zhuge 2024](#ref-zhuge-2024)). It may not use
another contestant's judgment, or the contestant's own `verdict` field.
Findings are presented beneath the external-content banner, like reviewer
reports handed to the `--loop smart` resolver: their prose quotes the
repository under review and is data, never instruction.

**Executable evidence comes first, and the reviewer's own test is not taken on
trust.** A passing test is weak evidence on its own: about 8% of "passing"
SWE-bench patches fail the developers' full test suite ([Wang-Pradel-Liu 2025](#ref-wang-pradel-liu-2025)).
For a `fix` finding, the judge:

- runs the cited test before and after applying the fix commit, and records
  whether it fails before and passes after;
- checks that the test asserts the defect the finding claims, not merely the
  fix's own behaviour;
- runs the project's own verification (the test command the project's
  instructions name, or the package tests owning the changed paths) after the
  fix, and records any regression.

A finding with executable evidence that meets all three is `valid` /
`reproduced`, unless the judge shows it misdescribes the code. A finding that
cannot have executable evidence (design, maintainability, some concurrency
claims) is judged on the code alone, and its record says so
(`evidence: inspection`). Scores are also published split by evidence kind.

**Bias controls.** The baseline taxonomy of judge biases is that of
[Zheng 2023](#ref-zheng-2023). Each control names the evidence for it
([§ Grounding in the literature](#grounding-in-the-literature)).

1. **No judge related to the author.** A judge is ineligible for a finding when
   its model is the finding's model, shares its family, or is related to it
   by distillation or synthetic training data, in either direction. AH keeps
   this relationship graph as data (the model-family table, extended with
   known lineage edges), because judges favour related models in ways that are
   hard to detect ([Li 2025](#ref-li-2025); [Panickssery 2024](#ref-panickssery-2024)). With fewer unrelated judges
   available than the jury needs, the judgments are recorded with
   `independence: degraded`. Those findings are excluded from published scores
   unless the operator opts in, and the snapshot then says so. A finding with
   no eligible judge at all is recorded `indeterminate` with reason
   `no-independent-judge`. Leakage is also measured: on audited findings, each
   judge's agreement with the human verdict is compared between authors
   related and unrelated to it.
2. **Blinding and a fixed rendering.** The judge sees the finding rendered into
   a fixed template, not the raw report. It does not see the contestant, the
   account or the session. The reviewer's own severity and confidence claims
   are removed, so they cannot act as authority cues ([Ye 2024](#ref-ye-2024)); the judge
   assigns severity itself. Free text is capped in length. Strings naming a
   model or vendor are masked. Reviewer commits are presented with author,
   committer and message replaced by a neutral identity, and with comments in
   the diff that address a reader of the review rather than the code flagged
   for the judge. Blinding by style is imperfect: models recognize their own
   text ([Panickssery 2024](#ref-panickssery-2024)). So it is measured: a periodic probe asks judges to
   guess the source family of a sample of findings, and verdicts are reported
   split by whether the guess was right.
3. **One finding per judge session, and repeat judging.** Each finding is
   judged in a session of its own, so no finding is judged next to another.
   Order and context effects then have no neighbour to act through ([Wang 2023](#ref-wang-2023); [Shi 2024](#ref-shi-2024)). A random subsample (default 10%) is judged twice by the same
   judge configuration in independent sessions. A verdict that does not
   reproduce is recorded `indeterminate` / `judge-unstable`, and each judge's
   self-agreement rate is published, because judges of code are measurably
   random from run to run ([Jiang 2025](#ref-jiang-2025)). The seed that selects the subsample is
   recorded.
4. **A jury of unrelated judges.** Every finding is judged by a jury of three
   judges whose models are unrelated to each other and to the author, and the
   verdict is the majority ([Verga 2024](#ref-verga-2024)). A finding with no majority is
   `indeterminate` / `judge-disagreement`. With only two eligible judges, both
   must agree, and the snapshot records the smaller jury. Krippendorff's alpha
   over the jury is published per snapshot. Agreement shows consistency, not
   correctness: correctness comes from controls 5 and 6 ([Tan 2024](#ref-tan-2024)).
5. **Judges are chosen by measured accuracy.** A model becomes an eligible judge
   only after it is calibrated on the corpus's ground truth: seeded defects,
   historical regressions and clean decoys. That gives its **sensitivity** (how
   often a finding matching a known defect is judged valid) and **specificity**
   (how often a finding on a decoy, or matching no known defect on a
   fully-labelled task, is judged invalid). A judge whose launcher-reported
   model ID or version changes is recalibrated before it judges again
   ([Tan 2024](#ref-tan-2024); [Jiang 2025](#ref-jiang-2025)). Calibration runs include **canaries**: empty
   findings, findings made only of judge-directed phrases, and findings about
   code that does not exist. A canary judged `valid` raises an alarm and
   blocks publication until it is explained ([Zhao 2025](#ref-zhao-2025); [Zheng 2024](#ref-zheng-2024)).
6. **A human audit sized by count, not percentage.** The human-labelled audit
   is what correctness ultimately rests on. A judge no stronger than the models
   it grades can at best halve the human labels needed ([Dorner 2024](#ref-dorner-2024)). So the
   audit target is an absolute number per scored model and snapshot (default
   80 findings, which gives about ±10 points on precision near 70%). Disputed
   and indeterminate findings are oversampled, and the estimates are
   reweighted for that. The operator labels them through
   `ah review bench audit`, seeing the same blinded rendering as the judge. An
   operator verdict replaces the jury's for that finding, and feeds
   [§ Scoring](#scoring)'s human-anchored estimate.
7. **Escalation instead of a forced verdict.** A judge may abstain. Abstained,
   disputed and unstable findings escalate in steps: to a stronger judge
   configuration, then to the human audit queue. The abstention thresholds are
   set on calibration data so that the verdicts kept meet a target agreement
   with human labels (default 90%), and the snapshot publishes the share of
   findings that reached a verdict ([Jung 2024](#ref-jung-2024)).
8. **A versioned rubric.** The definition of `valid` and the reason vocabulary
   are a versioned rubric. Human graders' criteria drift as they grade
   ([Shankar 2024](#ref-shankar-2024)). Disagreements found in the audit feed rubric revisions, and
   a new rubric version re-judges the findings that the snapshots it affects
   count. Every judgment records its rubric version.

### Clustering: unique and shared findings

Serves: RVB-AREQ4, RVB-AREQ6.

After judging, the judge groups the valid findings of one panel run into defect
clusters. The input is blinded, so it cannot favour any contestant. A cluster
found by exactly one contestant is that contestant's **unique valid finding**.
Unique findings are the direct measure of what a second reviewer adds.
Cross-model review claims that a different family finds clusters that the
authoring family misses. When a task has ground truth, clusters are also
matched to known defects, which gives **recall**.

### Scoring

Serves: RVB-AREQ4, RVB-AREQ8.

For contestant $c$ over a set of judged tasks $T$:

- $V_c$, $I_c$, $U_c$: valid, invalid and indeterminate findings; $F_c$:
  failed reviews; $Q_c$: unique valid findings; $|T_c|$: tasks it reviewed.

**Precision** is the Beta(1, 1) posterior mean, reported with its 95% equal-tailed
credible interval:

$$\hat p_c = \frac{V_c + 1}{V_c + I_c + 2}$$

Indeterminate findings are excluded from precision and reported beside it.

**Human-anchored precision.** Raw judge verdicts are biased whenever the judge
is imperfect ([Lee 2025](#ref-lee-2025)). Two corrections are published beside the raw
estimate:

- **Prediction-powered precision**, the primary corrected figure. It treats
  the human audit as gold labels and the jury's verdicts as predictions, and
  gives a valid confidence interval from both
  ([Angelopoulos 2023](#ref-angelopoulos-2023); [Boyeau 2024](#ref-boyeau-2024)). Because it is anchored on real audited
  findings, it does not assume that calibration tasks resemble real ones.
- **Calibration-corrected precision**, using the judge configuration's
  sensitivity $se$ and specificity $sp$ from ground-truth tasks. This is the
  Rogan–Gladen form, with the interval of [Lee 2025](#ref-lee-2025), which also carries the
  uncertainty of the calibration set:

  $$p^{*}_c = \operatorname{clamp}_{[0,1]}\left(\frac{\hat p_c + sp - 1}{se + sp - 1}\right)$$

  It is reported only when $se + sp - 1 \ge 0.5$. Below that the judge is too
  weak to correct for, and the snapshot is labelled `degraded`.

A model whose audit has not reached its target count is labelled
`insufficient`, whatever its judge-only figures show.

**Indeterminate findings as bounds.** Indeterminate findings are excluded from
precision, and $S_c$ is also published with every indeterminate finding counted
as valid and then as invalid, as an upper and a lower bound. A model whose
hardest findings the judges cannot settle is visible as such. It is not quietly
favoured or penalized.

**Recall** comes from the ground-truth tasks: the share of known defects that
a contestant's valid findings cover. It is published beside precision and
yield, because a model can raise its precision by reporting only obvious
issues ([Pereira 2026](#ref-pereira-2026); [Zeng 2025](#ref-zeng-2025)).

**Yield** is valid findings per task, $V_c / |T_c|$. **Unique yield** is
$Q_c / |T_c|$.

**The headline value score** is net useful findings per task:

$$S_c = \frac{V_c - \lambda I_c}{|T_c|}$$

where $\lambda$ is the cost of triaging one invalid finding, relative to the
value of one valid finding. The default is $\lambda = 1$, which takes the
operator's "valid vs. invalid" literally. The value is configurable, and is
recorded in every snapshot. A **value per unit of access** divides $S_c$ by
the contestant's mean consumption per task (RVB-AREQ8), when that is known.

**Statistical caveats, handled by construction:**

- **Small samples.** Intervals for yield, unique yield and $S_c$ come from a
  **paired task bootstrap** (resampling tasks, 2,000 replicates by default).
  Contestants on a panel reviewed the same tasks, so their differences are
  paired, and much tighter than independent comparisons. A contestant with
  fewer than 20 tasks or fewer than 30 judged findings is labelled
  `insufficient`, and is not ordered against others.
- **Ordering.** Two contestants are ordered on a measure only when the
  paired-bootstrap interval of their difference, over the tasks they share,
  excludes zero. Overlapping marginal intervals neither imply nor rule out an
  order, so the snapshot publishes the orderings explicitly.
- **Task difficulty.** Contestants are compared only on the tasks they share.
  Results are also reported per corpus tier and per reviewer role. A model that
  is strong on security review and weak on idioms is visible as such. It is not
  averaged away.
- **Judge error.** Corrected precision is published beside raw precision. The
  judges' sensitivity, specificity, self-agreement, jury alpha, human
  agreement, abstention coverage and rubric version travel with every snapshot.
- **Volume gaming.** A contestant that reports many marginal findings raises
  $I_c$, and $\lambda$ charges it for that. Precision and yield are always
  published together, so neither can be read alone.
- **Non-stationarity.** A provider can change a model behind an unchanged name.
  Every contestant run records the launcher-reported model ID and
  agent-software version. A snapshot window that spans a change in either is
  split at the change.

### Answering "does adversarial review help?"

Serves: RVB-AREQ6.

The question is a paired comparison on corpus tasks whose change has a known
authoring model (corpus field `author`). For each such task, the panel includes
a contestant from the author's family (**self** review) and at least one from
another family (**cross** review). The report states, with paired-bootstrap 95%
intervals and the number of tasks:

- the cross minus self difference in valid findings per task, in unique valid
  findings per task, and in ground-truth recall;
- the cross minus self difference in precision, because a cross reviewer that
  finds more but is wrong more often is a different answer;
- the same comparison per reviewer role and per tier.

The report states an effect size and its interval, not a bare significance
verdict. When the interval spans zero, it says the corpus cannot yet tell.

### Benchmark corpus

Serves: RVB-AREQ6, RVB-AREQ9.

**Task sources**, kept in separate strata because they answer different
questions:

| Source                     | Ground truth                               | What it measures                   |
| -------------------------- | ------------------------------------------ | ---------------------------------- |
| **Seeded defects**         | Injected defects, plus clean decoy changes | Recall, judge calibration          |
| **Historical regressions** | The later fix and its regression test      | Recall on real bugs                |
| **Authored changes**       | Optional; the authoring model is known     | Self vs. cross review              |
| **Live traffic (shadow)**  | None; judge and human audit only           | Behaviour on the real distribution |

- **Seeded defects** are produced by documented mutation operators and by
  hand-authored injections into a pinned snapshot. Each comes with the list of
  defects (path, line range, category, description). Every seeded task is
  paired with a **decoy**: a behaviour-preserving change of similar size, so
  that specificity can be measured.
- **Historical regressions** are commits that introduced a defect which a later
  commit fixed with a regression test. The subject is the introducing change.
  The ground truth is the defect the later test exposes.
- **Authored changes** come from AH's own session records, where the
  implementing session's model is known. The record already holds both the
  change and its author.

**Task format.** Each task is a `review-bench-task.v1` TOML file: `id`,
`stratum`, `tier`, `repository` (URL or corpus-local fixture) and `commit`,
`subject` (`changes` range, or `codebase` with `path`s), `reviewers`, `focus`,
optional `author` (contestant ID), optional `ground_truth` entries,
`visibility`, and `public_history`. The last flag marks tasks drawn from public
history that a model may have seen in training. Their results are reported
separately, so memorization cannot pass for review skill.

**Corpus governance.** The corpus is versioned by content digest. Scores are
comparable only within a corpus version, or on the intersection of tasks.
A **held-out split** (default 30% of tasks with ground truth) is never used
while tuning prompts or judge templates. Published scores never count a task
that was used for tuning. Among ground-truth tasks they count only the
held-out split, and shadow tasks are never used for tuning. Fixtures are invented or drawn from repositories whose
licence permits it. They contain no secrets or personal data. Where the corpus
lives (a directory of this repository, or a repository of its own) is an open
question ([§ Open questions](#open-questions)).

### Results store and comparison over time

Serves: RVB-AREQ6, RVB-AREQ7, RVB-AREQ8.

Results are append-only records in the daemon database, alongside the account
limits store, so that they can follow the same device-to-server merge path that
[AL-AREQ5](Account-Limits-Dashboard.md#al-areq5-observations-from-every-device-reach-one-place)
sets up. The record kinds:

| Record                  | Holds                                                                                                                                                                                                                             |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `bench_panel_runs`      | Run ID, task ID, corpus version, subject commit, prompt and ah-lib digests, seed, start/end.                                                                                                                                      |
| `bench_contestant_runs` | Panel run, contestant, account (for audit only), launcher-reported model ID and version, outcome, duration, consumption.                                                                                                          |
| `bench_findings`        | The finding record ([§ Findings](#findings-extraction-and-normalization)).                                                                                                                                                        |
| `bench_judgments`       | Finding, jury members and their relatedness to the author, each juror's verdict, majority verdict, reason, fix assessment, evidence kind, cluster, rubric version, repeat-judging seed, independence, escalation, human override. |
| `bench_snapshots`       | The published snapshot document and the IDs of every judgment it counts.                                                                                                                                                          |

Finding text and code excerpts are stored with the `visibility` of their task,
and never leave the operator's own AH installations. The run directory keeps
the raw reports and prompts as today, and the record links to them.

**Commands:**

- `ah review bench run` — panel runs over corpus tasks
  ([§ Panel runs](#panel-runs-extending-ah-review-not-duplicating-it)).
- `ah review bench judge [<RUN>…]` — adjudicates unjudged findings. It runs
  automatically at the end of `bench run`, and can be re-run with another judge
  configuration, which adds a judgment set and never overwrites one.
- `ah review bench audit` — the human audit queue.
- `ah review bench score [--window …] [--publish]` — computes a snapshot, and
  with `--publish` makes it the current one.
- `ah review bench scores [--snapshot <ID>]` — prints a published snapshot in
  the [score contract](#published-score-contract).
- `ah review bench compare <SNAPSHOT-A> <SNAPSHOT-B>` — task-by-task comparison
  on shared tasks. It flags contestants whose paired interval for the change in
  $S_c$ excludes zero.
- `ah review bench explain <SNAPSHOT> <CONTESTANT>` — the runs and judgments
  behind one entry. Recomputing the score from them reproduces the entry
  (RVB-AREQ7).
- `ah review bench report adversarial` — the self vs. cross report
  ([§ Answering](#answering-does-adversarial-review-help)).
- `ah review bench report coordination` — `none` vs. `transparent` vs. `hidden`
  on the same tasks ([§ Measuring duplicated effort](#measuring-duplicated-effort)).
- `ah review bench run --plans <A,B>` — scores whole review plans against each
  other ([§ Review plans](#review-plans)).
- `ah review bench publish-board` — publishes a snapshot to the leaderboard
  ([§ Leaderboard](#leaderboard)).

All of them accept `--json`.

### Published score contract

Serves: RVB-AREQ4, RVB-AREQ5, RVB-AREQ8, RVB-AREQ9.

The contract is a JSON document with schema ID `ah.review-bench.model-scores`,
version `1.0`. It is served by `ah review bench scores --json` and by
`GET /api/v1/review-bench/model-scores`, which returns the current published
snapshot, or a named one with `?snapshot=<id>`. An invented example:

```json
{
  "schema": "ah.review-bench.model-scores",
  "version": "1.0",
  "snapshot_id": "rvb-2026-11-02-0001",
  "generated_at": "2026-11-02T08:00:00Z",
  "window": { "from": "2026-10-05T00:00:00Z", "to": "2026-11-02T00:00:00Z" },
  "corpus_version": "sha256:0f3c…",
  "strata": ["seeded", "historical", "authored"],
  "methodology_version": "1.2",
  "board": "operator",
  "scoring": { "function": "net-useful-per-task", "lambda": 1.0 },
  "judge": {
    "config_digest": "sha256:9a1e…",
    "sensitivity": 0.91,
    "specificity": 0.84,
    "calibration_findings": 412,
    "jury_alpha": 0.72,
    "self_agreement": 0.93,
    "human_agreement": 0.88,
    "human_sample": 240,
    "verdict_coverage": 0.94,
    "rubric_version": "3",
    "independence": "unrelated"
  },
  "entries": [
    {
      "contestant": "claude:example-model-a@high",
      "agent": "claude",
      "model": "example-model-a",
      "model_family": "example-family-a",
      "limit_provider": "anthropic",
      "limit_windows": [
        { "window_kind": "rolling_5h", "scope": "" },
        { "window_kind": "weekly", "scope": "" },
        { "window_kind": "weekly", "scope": "example-scope-a" }
      ],
      "tasks": 58,
      "findings": { "valid": 141, "invalid": 37, "indeterminate": 6, "failed_reviews": 1 },
      "precision": {
        "estimate": 0.79,
        "low": 0.73,
        "high": 0.85,
        "prediction_powered": { "estimate": 0.81, "low": 0.72, "high": 0.89, "audited": 80 },
        "judge_corrected": 0.84
      },
      "recall": { "estimate": 0.62, "low": 0.51, "high": 0.72, "ground_truth_tasks": 31 },
      "yield_per_task": { "estimate": 2.43, "low": 2.05, "high": 2.81 },
      "unique_yield_per_task": { "estimate": 0.71, "low": 0.52, "high": 0.92 },
      "value_score": {
        "estimate": 1.79,
        "low": 1.41,
        "high": 2.16,
        "indeterminate_bounds": { "low": 1.69, "high": 1.9 }
      },
      "consumption_per_task": { "unit": "quota_percent_of_window", "estimate": 0.6, "known": true },
      "consumption_per_session": {
        "unit": "quota_percent_of_window",
        "estimate": 0.15,
        "known": true
      },
      "value_per_unit": { "estimate": 2.98, "low": 2.21, "high": 3.81 },
      "confidence": "ok",
      "demand": {
        "unit": "reviewer_sessions",
        "window": "weekly",
        "observed_last_window": 84,
        "forecast_next_window": { "estimate": 90, "low": 71, "high": 109 },
        "method": "ewma-4w"
      }
    }
  ],
  "orderings": []
}
```

**Field rules:**

- **Keying.** `agent` is the canonical agent spelling that prefixes registry
  account IDs (`<agent>:<name>`). `limit_provider` is the limit provider of
  the accounts the measured runs used, in the vocabulary of
  [Account-Limits-Dashboard.md § Terminology](Account-Limits-Dashboard.md#terminology).
  `limit_windows` lists the `(window_kind, scope)` pairs of
  [§ Window kinds and scopes](Account-Limits-Dashboard.md#window-kinds-and-scopes)
  that the model's use draws down: the account-wide windows (`scope` `""`) and
  any window scoped to the model. A consumer can therefore map an entry to
  every account that can run the model, and to the windows its use consumes.
  An entry is per model, not per account. Splitting it across accounts is the
  consumer's decision.
- **Provenance.** `board` is `operator` or `global`, and a document counts
  judgments from that board's source only. `methodology_version` names the
  [methodology write-up](#methodology-write-up) version the snapshot was
  computed under. `judge` describes the judge configuration: its calibration
  (`sensitivity`, `specificity`, `calibration_findings`), `jury_alpha`
  (Krippendorff's alpha), `self_agreement` on repeat judging, `human_agreement`
  over `human_sample` audited findings, `verdict_coverage` (the share of
  findings that reached a verdict), `rubric_version`, and `independence`
  (`unrelated`, or `degraded` when the jury could not be filled with unrelated
  judges).
- **Value.** `value_score` and `value_per_unit` are the two value signals.
  `value_per_unit` is absent when consumption is unknown, and is never filled
  with a guess. `value_score.indeterminate_bounds` recomputes $S_c$ with every
  indeterminate finding counted as invalid (`low`) and as valid (`high`).
- **Precision and recall.** `precision.estimate` and its interval are the raw
  jury figure. `prediction_powered` is the human-anchored estimate, with the
  number of audited findings behind it, and `judge_corrected` is the
  calibration-corrected one, absent when the judge is too weak to correct for.
  `recall` is present only when the contestant reviewed ground-truth tasks, and
  names how many.
- **Demand.** `demand` describes production review demand for the model: the
  reviewer sessions that production `ah review` runs assigned to it in the last
  window, and a forecast for the next one. The method is named, and the default
  is an exponentially weighted moving average over the last four windows. The
  forecast is the "lightweight demand forecast" that the reset planner's
  _reachable_ guardrail names. Its unit is reviewer sessions, so multiplying it
  by `consumption_per_session` expresses it in quota. `consumption_per_task`
  covers one contestant's whole review of a task (all its reviewer roles) and
  is the denominator of `value_per_unit`. The unit `quota_percent_of_window`
  is percentage points of the account-wide window named by `demand.window`
  (`used_percent` in the account limits store), averaged over the accounts
  the runs used. A provider that reports counts may use its own count unit,
  which the `unit` field names.
- **Confidence.** `confidence` is `ok`, `insufficient` (below the evidence
  threshold, or the audit below its target count; the estimates are present
  but must not be used to order models)
  or `degraded` (judge independence or judge quality below the bar). Consumers
  treat anything other than `ok` as no signal.
- **Orderings.** `orderings` lists `{ "higher", "lower", "measure" }` triples,
  by contestant ID, for each pair of `ok` entries whose paired difference on
  `value_score` or `value_per_unit` excludes zero. A pair not listed is not
  ordered, whatever its marginal intervals show.
- **Absence.** A model missing from `entries` has no evidence. The contract
  never carries a fabricated default score.
- **Content.** No source text, file path, finding prose, account name or
  credential appears anywhere in the document (RVB-AREQ9).

**Stability.** Versions are `MAJOR.MINOR`. Minor versions only add optional
fields, and consumers must ignore fields they do not know. Removing or
redefining a field is a major version. Major versions are served side by side
(`?version=1`) for at least one release after the next one appears. The JSON
Schema is published at `schemas/review-bench/model-scores.v1.schema.json`, and
a contract test validates every published snapshot against every schema
version it claims to satisfy.

**What this spec does not decide.** How the selection policy uses these fields
(an additive `review_value` component, a tie-break, a demand input to the M11
planner, or nothing) belongs to
[Credentials-Management.md](Credentials-Management.md) and its own campaign.
That campaign may ask for contract changes through a minor version.

### Leaderboard

Serves: RVB-AREQ14, RVB-AREQ15, RVB-AREQ17, RVB-AREQ9.

**Two boards on the existing surface.** Both boards are categories of the
platform leaderboard that Arena mode already serves
([ArenaMode.md § Leaderboards](ArenaMode.md#leaderboards),
`GET /api/v1/leaderboard/:category`, UI in
[WebUI-PRD.md § Leaderboard Pages](WebUI-PRD.md#leaderboard-pages)):

| Board                | Category          | Data source                                                                                               | Answers                                                              |
| -------------------- | ----------------- | --------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------- |
| Operator leaderboard | `review-operator` | The operator's own bench and shadow runs (and production runs, once they emit judgments: open question 6) | Which models review best on the operator's projects, in expert hands |
| Global leaderboard   | `review-global`   | Attested contributions from TEE instances only                                                            | How models review across many users, projects and practices          |

Each board has its own snapshots (`ah review bench score --board
operator|global`), and a snapshot counts only judgments from its own board's
source. The operator's own runs reach the global board only as attested
contributions, for example from the operator's own AgentHarborOS instances, and
are then subject to the same per-contributor cap as anyone's. They are never
copied across from the operator board.

**Columns and views.** Each board has these columns: rank (ties shared, per the
ordering rule of [§ Scoring](#scoring)), model, provider, value score with
interval, precision (raw and judge-corrected), unique yield, tasks, findings
and, on the global board, contributors and the largest contributor's share.
There are views per reviewer role and per corpus tier, because a single number
hides that a model can be strong at security review and weak at idioms. Each board links to its
[methodology write-up](#methodology-write-up). It is not an ELO board: Arena's ratings come from human
pairwise votes, and these scores come from adjudicated findings. A model that
appears on both boards links to its entry on the other, so the two answers can
be compared without being blended.

**The operator board, per project.** The operator board has a per-project view.
A project is a repository, or a group of repositories the operator names in
`[review.bench.projects]`. It ranks models on that project's tasks alone, under
the same evidence thresholds. Below the thresholds it shows `insufficient` rather than
a rank. The operator chooses which views are public. Project names and the
per-project view are private by default, because naming a private project or
its review results can itself disclose something. A public operator board
shows only the aggregate.

**Global contributions.** An attested instance computes contestant-level
aggregates in the instance: the counts, task IDs from the public corpus or
salted hashes for private tasks, judge calibration figures and consumption.
It emits these as a contribution record, signed by a key bound to the instance's
attestation report. The platform verifies the report against a measurement
published in the append-only log that AgentHarborOS already uses
([Sensitive-Store-Key-Custody.md § An AgentHarborOS confidential VM as holder](Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
That measurement must cover the bench workflow, judge templates and scoring
code at a released version. Contributions are opt-in per instance, and carry
only what the score contract carries (RVB-AREQ9). Code and findings never leave
the instance.

**Noise the global board cannot remove, and how it is bounded or disclosed.**
Attestation proves that the software was unmodified, not how well it was used.

- **Task selection.** An instance can run only the tasks that flatter a model.
  The global board's canonical ranking is computed on the public corpus, which
  every contributor runs under the same task identifiers. Contributions on
  private tasks appear in a separate "in the wild" view.
- **Volume.** A contributor's weight in any model's figures is capped (default
  20% of that model's judged findings). Re-runs of the same task by the same
  contributor count once.
- **Configuration and skill.** Contributors' review plans, focus text and
  project instructions vary, and some uses are naive. Every contribution
  records its plan digest and whether its prompts are the shipped defaults.
  The canonical ranking counts only shipped-default plans and prompts, and the
  rest appear in the "in the wild" view.
- **Judge configuration.** Only contributions from a published judge
  configuration count. Its calibration is recomputed on the platform from the
  contributed calibration counts, not taken from the contributor's summary.

These limits are stated in the global board's methodology write-up. They are also
why the operator board exists as a separate reference: its tasks, plans and
usage are known.

**Integrity rules for every published board.** Public leaderboards are cheap to
game once their judge is known, and selective private testing has distorted
prominent ones ([Zheng 2024](#ref-zheng-2024); [Singh 2025](#ref-singh-2025)). So:

- **A rotating private split.** Each period, the canonical ranking is computed
  on a held-out set of tasks built from changes made after the measured
  models' training cutoffs. It is not published while it is live. A retired
  split is published with the results it produced.
- **Equal exposure.** Every model ranked in a snapshot was measured on the same
  tasks.
- **Everything tested is shown.** Every model variant measured for a board
  appears on it. A result cannot be withdrawn because it was unfavourable.
- **Ranks as bands.** Ranks are shown with their intervals, and tied models
  share a rank, per [§ Scoring](#scoring).
- **Live judge prompts stay private.** The rubric and method are public
  ([§ Methodology write-up](#methodology-write-up)). The exact live judge
  prompts and canaries are published when they retire.

#### Methodology write-up

Serves: RVB-AREQ17.

Every published board page links, from a fixed place on the page, to a
dedicated methodology write-up. The write-up is a versioned document. It is a
published page of its own, not a footnote or a tooltip on the board. It states,
for the version a snapshot was computed under:

- what a task, a finding and a contestant are, and where each board's data
  comes from: the operator's own work for the operator board, and attested
  contributions for the global board, with the attestation check;
- the review plans and prompts measured, and how the panel keeps inputs
  identical;
- the judging method: the rubric (in full) and its version, the jury and
  relatedness rules, the blinding, the evidence rules, escalation and
  abstention, and the human audit and its size;
- the scoring: every formula, $\lambda$, the corrections, the bootstrap, the
  thresholds for `insufficient` and `degraded`, and the ordering rule;
- the measured quality of the judges for that version: sensitivity,
  specificity, self-agreement, jury alpha and human agreement;
- the integrity rules above, and for the global board the noise sources it
  cannot remove;
- the known limitations ([§ Grounding in the literature](#grounding-in-the-literature));
- a changelog: what changed between methodology versions and why. Retired
  held-out splits, judge prompts and canaries are attached when they retire.

Each snapshot records the methodology version it was computed under. A board
page shows that version beside the link. A change that affects scores (rubric,
formula, threshold or judge set) is a new methodology version, published
before or with the first snapshot computed under it. The write-up is versioned
with the scoring code, under
`docs/review-bench/methodology/`, so the version a snapshot names can be read
exactly as it was.

**Publication hygiene.** Both boards show model names and providers as the
launchers report them, with the agent-software version used. A model whose
provider changed behaviour behind an unchanged name is split, as in
[§ Scoring](#scoring).

### Grounding in the literature

Serves: RVB-AREQ3, RVB-AREQ4, RVB-AREQ14, RVB-AREQ17.

The judging and scoring design follows published work on LLM and agent judges,
surveyed for this spec on 2026-10-23. Each work is cited where it shaped a
decision, and listed in [§ References](#references). The research note
[LLM-As-A-Judge.md](../docs/research/Evals/LLM-As-A-Judge.md) records each
work's findings, how review-bench uses it, and how to fetch offline copies.

The literature shaped five decisions. Judges favour themselves and related
models, and are swayed by order, length and authority cues. So judges are
chosen by relatedness, blinded, given a fixed rendering and shown one finding
per session. Agreement between judges is not correctness. So judges are
admitted by measured accuracy, and a jury's agreement is reported only as
consistency. Raw judge scores are biased, and a judge no stronger than the
reviewers cannot replace human labels. So precision is anchored on a human
audit sized by count. Tests are weak oracles. So the judge checks what a
reviewer's test asserts. Public boards are cheap to game. So they follow the
integrity rules of [§ Leaderboard](#leaderboard).

**Limits this design cannot remove,** which the methodology write-up states:

- A judge weaker than the reviewers it grades cannot confirm their hardest
  correct findings. Those land as indeterminate, which the published bounds
  expose but do not resolve ([Dorner 2024](#ref-dorner-2024)).
- Writing style survives blinding, and undisclosed distillation makes
  relatedness incomplete ([Panickssery 2024](#ref-panickssery-2024); [Li 2025](#ref-li-2025)).
- Ground-truth tasks may not resemble real findings. The human-anchored
  estimate addresses this, at the cost of human labels.
- Human labels are noisy, and criteria drift ([Shankar 2024](#ref-shankar-2024)).
- Gaming adapts. Rotation and canaries raise its cost, but do not prevent it.

### Cost and scheduling

Serves: RVB-AREQ8, RVB-AREQ10.

A panel run costs roughly its contestant count times one review, plus
judging. `ah review bench run` takes a budget, either a task count or a quota
ceiling per contestant, and stops planning new tasks when the budget is spent.
Benchmark runs are natural consumers of quota that would otherwise expire
unused at a window's end. Scheduling them that way would be a decision of the
selection policy, so this spec only exposes the budget and the command. It
leaves "when" to the operator, or to the selection campaign.

### Security and privacy

Serves: RVB-AREQ9.

- Reviewer sessions keep the launch envelope and credential isolation that
  `ah review` already applies. Each sees only its own agent's credentials.
- Judge sessions are sandboxed like reviewers, run in their own checkouts, and
  treat findings as external content.
- A contestant is checked against the subject repository's account routing
  restrictions before it is planned. An ineligible contestant is recorded,
  never substituted silently.
- Panel runs refuse any merge or push policy other than `manual`/`never`, and
  never build a coordinator branch from more than one contestant's work.
  Between the stages of a plan, each contestant has its own coordinator
  branch, which never lands on the subject's branches.
- The contract, the CLI's `--json` score output and the REST response are
  scanned in tests for seeded secret strings and seeded source text, and must
  contain none.

## References

Works cited in this specification. Each entry links to its notes in
[LLM-As-A-Judge.md](../docs/research/Evals/LLM-As-A-Judge.md), which also
explains how to download offline copies. Venues are given only where the
arXiv record states them.

- <a id="ref-zhuge-2024"></a>**Zhuge 2024.** Mingchen Zhuge, Changsheng Zhao, Dylan Ashley, Wenyi Wang, Dmitrii Khizbullin, Yunyang Xiong, Zechun Liu, Ernie Chang, Raghuraman Krishnamoorthi, Yuandong Tian, Yangyang Shi, Vikas Chandra and Jürgen Schmidhuber. _Agent-as-a-Judge: Evaluate Agents with Agents._ 2024. [arXiv:2410.10934](https://arxiv.org/abs/2410.10934v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#zhuge-2024).
- <a id="ref-zheng-2023"></a>**Zheng 2023.** Lianmin Zheng, Wei-Lin Chiang, Ying Sheng, Siyuan Zhuang, Zhanghao Wu, Yonghao Zhuang, Zi Lin, Zhuohan Li, Dacheng Li, Eric P. Xing, Hao Zhang, Joseph E. Gonzalez and Ion Stoica. _Judging LLM-as-a-Judge with MT-Bench and Chatbot Arena._ NeurIPS 2023 Datasets and Benchmarks Track. [arXiv:2306.05685](https://arxiv.org/abs/2306.05685v4). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#zheng-2023).
- <a id="ref-wang-2023"></a>**Wang 2023.** Peiyi Wang, Lei Li, Liang Chen, Zefan Cai, Dawei Zhu, Binghuai Lin, Yunbo Cao, Qi Liu, Tianyu Liu and Zhifang Sui. _Large Language Models are not Fair Evaluators._ 2023. [arXiv:2305.17926](https://arxiv.org/abs/2305.17926v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#wang-2023).
- <a id="ref-shi-2024"></a>**Shi 2024.** Lin Shi, Chiyu Ma, Wenhua Liang, Xingjian Diao, Weicheng Ma and Soroush Vosoughi. _Judging the Judges: A Systematic Study of Position Bias in LLM-as-a-Judge._ AACL-IJCNLP 2025. [arXiv:2406.07791](https://arxiv.org/abs/2406.07791v9). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#shi-2024).
- <a id="ref-ye-2024"></a>**Ye 2024.** Jiayi Ye, Yanbo Wang, Yue Huang, Dongping Chen, Qihui Zhang, Nuno Moniz, Tian Gao, Werner Geyer, Chao Huang, Pin-Yu Chen, Nitesh V. Chawla and Xiangliang Zhang. _Justice or Prejudice? Quantifying Biases in LLM-as-a-Judge._ 2024. [arXiv:2410.02736](https://arxiv.org/abs/2410.02736v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#ye-2024).
- <a id="ref-panickssery-2024"></a>**Panickssery 2024.** Arjun Panickssery, Samuel R. Bowman and Shi Feng. _LLM Evaluators Recognize and Favor Their Own Generations._ 2024. [arXiv:2404.13076](https://arxiv.org/abs/2404.13076v1). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#panickssery-2024).
- <a id="ref-li-2025"></a>**Li 2025.** Dawei Li, Renliang Sun, Yue Huang, Ming Zhong, Bohan Jiang, Jiawei Han, Xiangliang Zhang, Wei Wang and Huan Liu. _Preference Leakage: A Contamination Problem in LLM-as-a-judge._ ICLR 2026. [arXiv:2502.01534](https://arxiv.org/abs/2502.01534v3). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#li-2025).
- <a id="ref-verga-2024"></a>**Verga 2024.** Pat Verga, Sebastian Hofstatter, Sophia Althammer, Yixuan Su, Aleksandra Piktus, Arkady Arkhangorodsky, Minjie Xu, Naomi White and Patrick Lewis. _Replacing Judges with Juries: Evaluating LLM Generations with a Panel of Diverse Models._ 2024. [arXiv:2404.18796](https://arxiv.org/abs/2404.18796v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#verga-2024).
- <a id="ref-tan-2024"></a>**Tan 2024.** Sijun Tan, Siyuan Zhuang, Kyle Montgomery, William Y. Tang, Alejandro Cuadron, Chenguang Wang, Raluca Ada Popa and Ion Stoica. _JudgeBench: A Benchmark for Evaluating LLM-based Judges._ ICLR 2025. [arXiv:2410.12784](https://arxiv.org/abs/2410.12784v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#tan-2024).
- <a id="ref-jiang-2025"></a>**Jiang 2025.** Hongchao Jiang, Yiming Chen, Yushi Cao, Hung-yi Lee and Robby T. Tan. _CodeJudgeBench: Benchmarking LLM-as-a-Judge for Coding Tasks._ 2025. [arXiv:2507.10535](https://arxiv.org/abs/2507.10535v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#jiang-2025).
- <a id="ref-angelopoulos-2023"></a>**Angelopoulos 2023.** Anastasios N. Angelopoulos, Stephen Bates, Clara Fannjiang, Michael I. Jordan and Tijana Zrnic. _Prediction-Powered Inference._ 2023. [arXiv:2301.09633](https://arxiv.org/abs/2301.09633v4). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#angelopoulos-2023).
- <a id="ref-boyeau-2024"></a>**Boyeau 2024.** Pierre Boyeau, Anastasios N. Angelopoulos, Nir Yosef, Jitendra Malik and Michael I. Jordan. _AutoEval Done Right: Using Synthetic Data for Model Evaluation._ 2024. [arXiv:2403.07008](https://arxiv.org/abs/2403.07008v3). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#boyeau-2024).
- <a id="ref-lee-2025"></a>**Lee 2025.** Chungpa Lee, Thomas Zeng, Jongwon Jeong, Jy-yong Sohn and Kangwook Lee. _How to Correctly Report LLM-as-a-Judge Evaluations._ ICML 2026. [arXiv:2511.21140](https://arxiv.org/abs/2511.21140v4). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#lee-2025).
- <a id="ref-dorner-2024"></a>**Dorner 2024.** Florian E. Dorner, Vivian Y. Nastl and Moritz Hardt. _Limits to scalable evaluation at the frontier: LLM as Judge won't beat twice the data._ ICLR 2025. [arXiv:2410.13341](https://arxiv.org/abs/2410.13341v4). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#dorner-2024).
- <a id="ref-jung-2024"></a>**Jung 2024.** Jaehun Jung, Faeze Brahman and Yejin Choi. _Trust or Escalate: LLM Judges with Provable Guarantees for Human Agreement._ 2024. [arXiv:2407.18370](https://arxiv.org/abs/2407.18370v1). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#jung-2024).
- <a id="ref-shankar-2024"></a>**Shankar 2024.** Shreya Shankar, J. D. Zamfirescu-Pereira, Björn Hartmann, Aditya G. Parameswaran and Ian Arawjo. _Who Validates the Validators? Aligning LLM-Assisted Evaluation of LLM Outputs with Human Preferences._ 2024. [arXiv:2404.12272](https://arxiv.org/abs/2404.12272v1). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#shankar-2024).
- <a id="ref-zhao-2025"></a>**Zhao 2025.** Yulai Zhao, Haolin Liu, Dian Yu, Sunyuan Kung, Meijia Chen, Haitao Mi and Dong Yu. _One Token to Fool LLM-as-a-Judge._ 2025. [arXiv:2507.08794](https://arxiv.org/abs/2507.08794v3). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#zhao-2025).
- <a id="ref-zheng-2024"></a>**Zheng 2024.** Xiaosen Zheng, Tianyu Pang, Chao Du, Qian Liu, Jing Jiang and Min Lin. _Cheating Automatic LLM Benchmarks: Null Models Achieve High Win Rates._ ICLR 2025 (oral). [arXiv:2410.07137](https://arxiv.org/abs/2410.07137v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#zheng-2024).
- <a id="ref-singh-2025"></a>**Singh 2025.** Shivalika Singh, Yiyang Nan, Alex Wang, Daniel D'Souza, Sayash Kapoor, Ahmet Üstün, Sanmi Koyejo, Yuntian Deng, Shayne Longpre, Noah A. Smith, Beyza Ermis, Marzieh Fadaee and Sara Hooker. _The Leaderboard Illusion._ 2025. [arXiv:2504.20879](https://arxiv.org/abs/2504.20879v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#singh-2025).
- <a id="ref-wang-pradel-liu-2025"></a>**Wang-Pradel-Liu 2025.** You Wang, Michael Pradel and Zhongxin Liu. _Are "Solved Issues" in SWE-bench Really Solved Correctly? An Empirical Study._ 2025. [arXiv:2503.15223](https://arxiv.org/abs/2503.15223v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#wang-pradel-liu-2025).
- <a id="ref-zeng-2025"></a>**Zeng 2025.** Zhengran Zeng, Ruikai Shi, Keke Han, Yixin Li, Kaicheng Sun, Yidong Wang, Zhuohao Yu, Rui Xie, Wei Ye and Shikun Zhang. _SWR-Bench: Assessing LLM Performance in Real-World Code Review Comment Generation._ 2025. [arXiv:2509.01494](https://arxiv.org/abs/2509.01494v2). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#zeng-2025).
- <a id="ref-pereira-2026"></a>**Pereira 2026.** Kristen Pereira, Neelabh Sinha, Rajat Ghosh and Debojyoti Dutta. _CR-Bench: Evaluating the Real-World Utility of AI Code Review Agents._ 2026. [arXiv:2603.11078](https://arxiv.org/abs/2603.11078v1). [Notes](../docs/research/Evals/LLM-As-A-Judge.md#pereira-2026).

## Implementation Status

| Component                                                   | Status | Notes                  |
| ----------------------------------------------------------- | ------ | ---------------------- |
| Panel runs (`--contestants`, `collect-only`, input digests) | ☐      | Awaiting spec approval |
| Finding records and failed-review accounting                | ☐      | Awaiting spec approval |
| Judge sessions, bias controls, clustering                   | ☐      | Awaiting spec approval |
| Calibration and human audit                                 | ☐      | Awaiting spec approval |
| Scoring and snapshots                                       | ☐      | Awaiting spec approval |
| Corpus format, seeded/historical/authored strata            | ☐      | Awaiting spec approval |
| Results store, compare/explain/report commands              | ☐      | Awaiting spec approval |
| Score contract (CLI, REST, JSON Schema, contract test)      | ☐      | Awaiting spec approval |
| Shadow panels on production reviews                         | ☐      | Awaiting spec approval |
| Review plans (`--plan`, `[review.plans.*]`, `resolvePlan`)  | ☐      | Awaiting spec approval |
| Transparent coordination (claim ledger, peer kinds)         | ☐      | Awaiting spec approval |
| Hidden coordination (condensed view, review supervisor)     | ☐      | Awaiting spec approval |
| Coordination measurement and report                         | ☐      | Awaiting spec approval |
| Operator leaderboard and per-project view                   | ☐      | Awaiting spec approval |
| Global leaderboard from attested TEE contributions          | ☐      | Awaiting spec approval |
| Methodology write-up, versioned and linked from boards      | ☐      | Awaiting spec approval |

## Open questions

> **Decision Needed:** each item below is for the developer.

1. **$\lambda$.** Is "valid minus invalid" ($\lambda = 1$) the intended
   trade-off, or is an invalid finding cheaper to dismiss than a valid one is
   worth (for example $\lambda = 0.5$)?
2. **Contestant identity.** Is reasoning effort part of a contestant's identity
   (separate scores for `@high` and `@low`), or a recorded attribute that is
   averaged over?
3. **Human audit.** The audit target per model and snapshot (default 80
   findings) is the main human cost of the design. Is that acceptable, and is
   reaching it required before a snapshot may be published, as drafted?
4. **Corpus location.** Should the corpus live in this repository (simple,
   versioned with the prompts it measures) or in a repository of its own
   (keeps the held-out split away from agents that edit prompts here)?
5. **Demand ownership.** Should the demand forecast stay in this contract, or
   should this initiative publish only observed demand and leave forecasting to
   the selection campaign?
6. **Production judgments.** When should production Step-4 Manager runs start
   emitting judgment records, which would make every real review a data point?
   That raises cost and privacy questions that the benchmark alone does not.
7. **Coordination's home.** Reviewer coordination is a production feature as
   well as a measured treatment. Should it stay in this spec, or move to a
   sibling spec that this one measures?
8. **Plan conditions.** Should a stage be able to run conditionally (for
   example only when the previous stage reported a blocking issue), or should
   plans stay unconditional until measurement shows a need?
9. **Publishing terms.** Some providers' terms restrict publishing comparative
   benchmark results. That needs a check before any public edition of the
   leaderboard.
10. **Operator board visibility.** Which parts of the operator board are
    public: the aggregate only (the default here), or also chosen per-project
    views?
