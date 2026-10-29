# Agent Harbor Roles (Index)

Every session Agent Harbor starts has a **role**: the job its prompt prepares it for.
Read the entry for your role, and the model below, before acting. Behaviour is
specified in [`specs/Manager-Agent.md`](../../specs/Manager-Agent.md) and
[`specs/Long-Horizon-Task-Execution.md`](../../specs/Long-Horizon-Task-Execution.md);
these files are the prompts.

## The model

- **Work is planned in milestones files.** A spec says what the software is; a
  milestones file says how the work gets there and how it is verified, and links to
  the spec ([`guides/Spec-Driven-Development.md`](../guides/Spec-Driven-Development.md),
  [`specs/Milestones-Files.md`](../specs/Milestones-Files.md)).
- **Managers own goals and dispatch work across the fleet.** A manager works from
  milestones files and starts fleet agents — implementers, reviewers, investigators —
  placed on the executors by what the work requires.
- **Managers start managers and know each other.** A manager whose context is spread
  over several goals starts a manager per goal and keeps the coordination. Every
  manager is listed by `ah manager list` and reachable by its alias, so managers
  organize themselves to keep each context on one goal.
- **The fleet manager is a session given that role.** It is the operator's point of
  contact for new initiatives: specs first, approved by the operator; then a
  milestones plan; then a campaign manager assigned to drive it.
- **Active work is a tree.** Managers start fleet agents, which start sub-agents;
  `ah session tree --observed` shows it down to the sub-agents third-party agents
  start for themselves.

## Roles

| Role                 | Job                                                                                         | Prompt                                                                                                                                           |
| -------------------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| `manager` (fleet)    | The operator's point of contact; initiatives, fleet operations, conflicts between campaigns | [`agents/Manager-Agent.md`](../agents/Manager-Agent.md) + [`agents/manager/`](../agents/manager/) + [`default-autonomy.md`](default-autonomy.md) |
| `manager` (campaign) | Drive one milestones campaign to completion across the fleet                                | [`agents/Manager-Agent.md`](../agents/Manager-Agent.md) + [`agents/manager/`](../agents/manager/) + [`default-autonomy.md`](default-autonomy.md) |
| `planning`           | Turn approved specs into a milestones plan                                                  | [`planning/`](planning/)                                                                                                                         |
| `research`           | Feature discovery and investigation                                                         | [`research/`](research/)                                                                                                                         |
| `implementation`     | Make one milestone's deliverables and verification true; keep its review record             | [`implementation/`](implementation/)                                                                                                             |
| `auditor`            | Check deliverables against evidence and select reviewers                                    | [`auditor/`](auditor/)                                                                                                                           |
| `reviewer`           | Review one lens of the work, fix what it confirms, report the rest                          | [`reviewer/`](reviewer/)                                                                                                                         |
| `supervisor`         | Read the reviews and decide continue / review again / complete                              | [`supervisor/`](supervisor/)                                                                                                                     |

Shared fragments every role includes are in [`fragments/`](fragments/): what a session
can do (`session-capabilities*.md`) and how a sub-session reports
(`sub-session-reporting.md`).
