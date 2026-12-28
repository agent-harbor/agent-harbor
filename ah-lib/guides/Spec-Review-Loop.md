<!-- cspell:words unconfirmed -->

# Spec Review Loop

Review specifications with the strongest online reasoners, confirm what they find, improve the specs, record
the implementation gap, review again from a clean state. Project-agnostic: a workspace supplies its own cluster
table, repositories, branches and review budget.

Companions: [Provisional-Issues](./Provisional-Issues.md) (the confirmation lifecycle),
[Recording-Issues](./Recording-Issues.md), [Spec-Driven-Development](./Spec-Driven-Development.md),
[Authoring-Prose-For-Agents](./Authoring-Prose-For-Agents.md).

## The loop

1. **Cluster.** Group specs into units one expert can judge whole (a subsystem, not a directory), each with a
   persona, a primer and named neighbouring clusters. Keep a table: cluster, repositories, files, persona, size.
   The primer counts toward the size: keep it short, and omit it rather than borrow another cluster's.
2. **Pack.** Read every file from the latest spec text: the integration branch (`agents` or equivalent) when
   the repository has one, else the mainline. Pin the commit; record per-file blob ids in a report. A review
   of stale text wastes a submission. Pack from refs (`git show <commit>:<path>`), never from a working tree.
   Send each cluster as one text file that opens with its commit and file list.
3. **Review.** One strongest-tier review per cluster (`ah ask --deep-think`; weaker modes produce findings that
   do not survive confirmation). Use the same neutral prompt every round. Log every attempt.
4. **Extract.** Parse each saved answer into findings (severity, documents, title, problem, trigger, fix).
   Layouts vary between answers: parse tolerantly. An answer that yields no findings blocks its batch until
   someone has read it: a parser miss looks the same as a clean review.
5. **Confirm.** Independent checkers read the cited text at the head of the branch the specs live on; the
   verdicts are `holds`, `holds in part`, `does not hold`, `already specified`. A finding a comparison settles
   is demonstrated and becomes `open`; otherwise it stays `provisional` with a confirmation plan. **Nothing
   edits a spec before its finding is confirmed**, and the edit covers only the part that held. Check every
   finding, most severe first; the reviewer's severity is a claim to check too. The backlog limit in
   [Provisional-Issues](./Provisional-Issues.md) ("Keep filing behind confirmation") delays the next review of a
   cluster, not the checks.
6. **Improve the spec.** The spec describes only the ideal design: no history, no "previously", no mention of
   the review. Three cases justify an edit: the finding is confirmed; the same rule is stated twice (DRY: a
   duplicate trips a reviewer; keep one owner and point to it); the spec lags code that has already moved on.
   `already specified` because the text is clear is a reviewer miss: leave the spec alone, do not add
   explanation. Specs carry `Proposed` until a named person approves; an agent never approves.
7. **Record the gap.** Every spec fix names an issue record or a milestones file describing how to get from
   today's implementation to the described design, or the evidence that none is needed (code already matches;
   an existing milestone item plans it). A spec commit with neither is unfinished. Do not implement here. Where the gap is observable behaviour a test can exercise, also add a strict expected-failure test in the owning repository ([Provisional-Issues](./Provisional-Issues.md), "Where the failing test lives"), so CI notices the day it passes. A fix that only edits a document needs none.
8. **Review again, clean.** Re-pack a cluster when its text has changed and none of its findings still waits
   for a check, a decision or an edit. Use the same prompt, mentioning no earlier round or finding. Reviewers
   always return something, so count only confirmed findings that no record already holds. Stop when a round
   adds none that is critical or high; what remains goes to the owner as backlog.

## Roles

| Role                 | Does                                                                       | Runs where                                                            |
| -------------------- | -------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| Manager              | Steps 1-4, batching, launching and collecting confirmation sessions, stats | One window per campaign                                               |
| Reviewer             | Step 3                                                                     | Online service, on the host that holds the logged-in browser profiles |
| Confirmation session | Steps 5-7 for one project batch                                            | A fleet host with free disk, one session per batch                    |
| Operator             | Review budget, accounts, spec approval, decisions the specs do not settle  |                                                                       |

## Mechanics that cost runs when skipped

- **Approval file.** The driver refuses to spend subscriptions without a file naming the approver and a
  cumulative budget. The operator creates it; agents never do.
- **Timeouts.** Default one hour per review, up to two retries, each on a different profile when one exists.
  `--timeout` does not bound a review blocked outside the page: kill by wall clock and pause that profile.
- **Profiles.** Check each with one cheap review before a round. Browser profiles imported from another
  browser can stall on an OS keychain prompt; the operator approves it once. Two concurrent reviews on one
  profile are acceptable. Never extract credentials from a store by hand.
- **Size.** Bundles grow with the specs. Measure the packed file, primer included, before launching. Start with
  a limit of about 1 MB of text and adjust it from the submission log; an oversize bundle can hang until the
  timeout instead of failing. Split by file group, not mid-file.
- **Prompt matches contents.** Check that every file the prompt or the primer names is in the attachment.
- **Durable directories.** Keep bundles, prompts, answers, logs and mirrors in one run directory outside any
  temp path; a reboot clears temp paths.
- **Mirrors, not checkouts.** Read current refs from partial bare mirrors; never fetch into, switch or
  modify the operator's checkouts.
- **Heavy work stays off the host with the logins.** File findings as `provisional` there and confirm on
  fleet hosts.
- **Coverage.** List every document at the packed ref that no cluster contains, classify it (spec,
  ledger or evidence, boilerplate, vendored), and decide per group: add to a cluster, or record why not.
  Re-run when the specs change.

## Records to keep

Statistics come from records, so write them as the work happens, and copy the per-finding verdict files off
the host before its directory is cleaned.

| Record                     | Holds                                                                                                      |
| -------------------------- | ---------------------------------------------------------------------------------------------------------- |
| Submission log             | One line per review attempt: time, cluster, profile, attempt, modality, exit, characters, verdict, seconds |
| Findings table             | Per finding: round, cluster, severity, documents, verdict, issue or commit, whether it recurred next round |
| Confirmation durations     | Per session: launch, done, minutes, findings checked, spec commits                                         |
| Verdict files              | Per finding: checker verdict and reasoning, copied from the session                                        |
| Gap ledger                 | Per spec commit: the issue or milestone that records the implementation obligation                         |
| Decisions and friction log | Operator rules with dates; each tool or guide defect met, with its category                                |

Useful figures: median review time, failure rate by profile, findings per cluster by severity, precision
(held or held in part, over checked), share of `already specified` and duplicates, spec commits per
confirmed finding, and the recurrence of a fixed problem in the next round.

## Starting another workspace

1. Write the cluster table and the prompt template; run `ah lint` where it applies.
2. Create the approval file, the run directory and the mirrors.
3. Review a profile probe, then one cluster, then the round.
4. Confirm in batches while reviews continue: the pipeline never waits for the last answer.
