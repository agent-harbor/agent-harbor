# Away-Hours Policy: {{WORKSPACE_OR_OWNER}}

> What this fleet does while the operator is away, and what it must not do.
> The fleet manager reads this file on every wake (`.ah/manager/away-hours.md`)
> and follows it. Write it with
> [Away-Hours-Work.md](../guides/Away-Hours-Work.md). Mark any section the
> operator has not confirmed as **Proposed**.

## The evidence

<!-- What `ah fleet away --span 7d` showed when this policy was written: away
hours, unused compute and inference, the pools and accounts involved. -->

## The hours

<!-- When the operator is away on a normal day and week; the quiet hours set;
holidays and travel. -->

## Machines and accounts

<!-- Which machines may run at night and which may not (and why); which
accounts away work may use, the share of each weekly window it may spend,
and any account reserved for the operator. -->

## The work

<!-- What runs, in order: fixing ready issues, confirmation and hunting
campaigns, milestones of approved plans, dreaming, compute-only jobs, custom
work. For each, which projects and how it is chosen. -->

## Mechanisms

<!-- What was set up: trigger binding ids on `fleet.away_spare`, scheduled
task ids, execution profiles and their budgets, or "the manager acts on its
wake". -->

## Guards

<!-- Budgets, concurrency caps, what away work may never do (merge, publish,
deploy, pay, write externally), what it parks for the operator, when it stops. -->

## On return

<!-- `on-clear` behaviour, what is drained or paused, where review items go. -->

## The morning report

<!-- Where it goes, what it contains, how long it is. -->

## Decision log

<!-- Dated entries: what the operator decided, verbatim where possible, and
what changed in this policy because of it. -->
