---
title: Halt Mechanisms
status: Draft
last_updated: 2026-10-30
---

<!-- cspell:words rmdir passphrase pwd -->

# Halt Mechanisms

## What this list is for

A session halts when it stops making progress and nothing it is waiting for
will arrive. [Agent-Anti-Halting.md](Agent-Anti-Halting.md),
[Agent-Safety-Prompts.md](Agent-Safety-Prompts.md) and
[Halt-Discovery.md](Halt-Discovery.md) each describe detectors for some of
them, spread over a dozen sections. This file is the single list those
sections add up to: **the halting mechanisms Agent Harbor covers today**.

It exists because of one decision an investigating agent has to make
([Halt-Discovery.md § Investigation of silent sessions](Halt-Discovery.md)):
when a session has gone silent and the investigator has worked out why, is
that cause something Agent Harbor already knows about, or is it new? The
answer is this list, and nothing else. A cause that matches an entry here is
a `known:<mechanism-id>` verdict, and the investigator reports which detector
should have caught it and why it did not. A cause that matches none of them
is `novel`, and becomes a bug report.

So the list is **closed and normative**, not illustrative:

- `known:<mechanism-id>` is accepted only for an ID in this file. A verdict
  naming an ID that is not here is rejected as malformed, because a verdict
  that can invent its own vocabulary cannot be read by anything.
- Duplicate folding keys on the ID too, so two occurrences of one mechanism
  reach one issue.
- An accepted `novel` issue **adds an entry here when its fix lands** — the
  entry is part of the fix, not a follow-up.

## The ID scheme

An ID is `<family>.<slug>`, both over `[a-z0-9_]`, with exactly one dot. The
family says which detector family would catch it, and is also the grain at
which the catalogue is kept honest:

| Family       | What it covers                                                        | Kept in sync with                                                     |
| ------------ | --------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `hang.`      | a command the agent ran stopped making progress, by what it blocks on | `ah_hang_diag::BlockedCategory`                                       |
| `prompt.`    | a command the agent ran is waiting for a person to type               | `ah_hang_diag::interactive::PromptFamily`                             |
| `behaviour.` | the agent itself repeats, oscillates or deliberates without acting    | `ah_hang_diag::evidence::BehaviourPattern`                            |
| `safety.`    | the agent's own confirmation screen, which no flag clears             | [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md) and its catalogue  |
| `command.`   | the substrate's own limits on a command: its deadline and its output  | [Agent-Anti-Halting.md](Agent-Anti-Halting.md)                        |
| `provider.`  | the LLM provider ended the turn and a retry will not get past it      | [Halt-Discovery.md](Halt-Discovery.md) § Provider overload absorption |

**Granularity is the family, not the spelling.** `[y/n]` and `(Y/N)` are one
mechanism with two spellings; `rm -rf /` and `rm -rf ~` are one mechanism with
two targets. An entry is added when a _new reason a session stops_ is found,
never when an existing reason is seen written differently. That is what makes
`known:` stable: a verdict must not change because a tool capitalised its
prompt differently.

**Three families are generated from closed Rust enums**, and
`crates/ah-hang-diag/src/halt_mechanisms.rs` fails its tests if this file and
those enums disagree — in either direction. Adding a `BlockedCategory`, a
`PromptFamily` or a `BehaviourPattern` without adding its row here breaks the
build, and so does a row here that no variant backs. The other three families
have no closed enum to generate from and are maintained by hand against the
specs named above.

## The catalogue

### `hang.` — a command stopped making progress

The Anti-Halting Monitor's diagnostic ladder classifies a command that has
passed its deadline by what its threads are blocked on
([Agent-Anti-Halting.md § "Blocked-On-What" Detection (L0/L1)](Agent-Anti-Halting.md),
§ Multi-Sample Stack Classification (L2), § Network Hang Diagnosis (L3)). The
classification is the mechanism.

| ID                            | Signature                                                                                                         | Detector                                                                                |
| ----------------------------- | ----------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| `hang.interactive`            | a thread blocked in `read` on a file descriptor that is a TTY: the command wants a person to type                 | [Agent-Anti-Halting.md § "Blocked-On-What" Detection (L0/L1)](Agent-Anti-Halting.md)    |
| `hang.deadlock_or_contention` | threads blocked in `futex`/mutex waits with no progress across samples, possibly a cycle                          | [Agent-Anti-Halting.md § Multi-Sample Stack Classification (L2)](Agent-Anti-Halting.md) |
| `hang.network`                | a thread blocked reading a socket: an unanswered request, a dead peer, a missing timeout                          | [Agent-Anti-Halting.md § Network Hang Diagnosis (L3)](Agent-Anti-Halting.md)            |
| `hang.waiting_for_event`      | a thread parked in `poll`/`epoll_wait`/`select` with no event ever arriving                                       | [Agent-Anti-Halting.md § "Blocked-On-What" Detection (L0/L1)](Agent-Anti-Halting.md)    |
| `hang.file_io`                | a thread blocked reading or writing a regular file: slow or wedged storage, a FIFO nobody opens                   | [Agent-Anti-Halting.md § "Blocked-On-What" Detection (L0/L1)](Agent-Anti-Halting.md)    |
| `hang.resource_wait`          | a thread blocked on a semaphore, message queue or other IPC object another process never releases                 | [Agent-Anti-Halting.md § "Blocked-On-What" Detection (L0/L1)](Agent-Anti-Halting.md)    |
| `hang.busy_loop`              | a runnable thread burning a core with no syscalls and no output: a spin that will not end on its own              | [Agent-Anti-Halting.md § Multi-Sample Stack Classification (L2)](Agent-Anti-Halting.md) |
| `hang.unknown`                | the command is past its deadline and the ladder could not say why: the residual class, never a satisfying verdict | [Agent-Anti-Halting.md § Diagnostic Escalation Ladder](Agent-Anti-Halting.md)           |

`hang.unknown` is catalogued deliberately. A silence it explains is not a new
halting mechanism — it is a diagnosis that did not finish — so a verdict of
`known:hang.unknown` is a defect against the ladder, filed as such, rather
than a `novel` mechanism.

### `prompt.` — a command is waiting for a person

A command that halts at a prompt is recognised from its output
([Agent-Anti-Halting.md § Detection Mechanisms](Agent-Anti-Halting.md),
"Output Pattern Analysis", and
§ [Interactive Process Background Management](Agent-Anti-Halting.md)). The
patterns are in `ah_hang_diag::interactive`; the family, not the regex, is
the mechanism.

| ID                            | Signature                                                                                      | Detector                                                                                   |
| ----------------------------- | ---------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| `prompt.yes_no`               | a bracketed or parenthesised yes/no choice: `[y/n]`, `[Y/N]`, `(y/N)`                          | [Agent-Anti-Halting.md § Detection Mechanisms](Agent-Anti-Halting.md)                      |
| `prompt.password`             | a password, passphrase or PIN prompt, including SSH's `Enter passphrase for`                   | [Agent-Anti-Halting.md § Secret Input Path for Interactive Prompts](Agent-Anti-Halting.md) |
| `prompt.privilege_escalation` | `[sudo] password for …`: a privilege escalation waiting on a secret the session does not hold  | [Agent-Anti-Halting.md § Secret Input Path for Interactive Prompts](Agent-Anti-Halting.md) |
| `prompt.continuation`         | a pager or pause: `Press … to continue`, `Press any key to continue`, `Type … to continue`     | [Agent-Anti-Halting.md § Proactive Non-Interactive Defaults](Agent-Anti-Halting.md)        |
| `prompt.confirmation`         | a free-form confirmation: `Are you sure`, `Continue?`, `Proceed?`, `Do you want to continue?`  | [Agent-Anti-Halting.md § Detection Mechanisms](Agent-Anti-Halting.md)                      |
| `prompt.commit_message`       | a version-control tool waiting for a commit message, usually in an editor it opened on the TTY | [Agent-Anti-Halting.md § Proactive Non-Interactive Defaults](Agent-Anti-Halting.md)        |
| `prompt.destructive_action`   | a confirmation before overwriting, deleting or replacing: `Overwrite?`, `Delete?`, `Replace?`  | [Agent-Anti-Halting.md § Detection Mechanisms](Agent-Anti-Halting.md)                      |
| `prompt.configured`           | a prompt matched only by a pattern an operator added in `[anti_halting] interactive_patterns`  | [Agent-Anti-Halting.md § Configuration](Agent-Anti-Halting.md)                             |

### `behaviour.` — the agent itself is not getting anywhere

Nothing about the process tree shows these: every command exits cleanly. The
loop detector and the thinking-stall detector watch the agent's own actions
instead.

| ID                             | Signature                                                                                                  | Detector                                                                       |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `behaviour.command_loop`       | the same command run over and over, more than the repeat threshold, with almost no difference between runs | [Agent-Anti-Halting.md § Agent Loop Detector](Agent-Anti-Halting.md)           |
| `behaviour.read_loop`          | the same file read over and over with no edit between the reads                                            | [Agent-Anti-Halting.md § Agent Loop Detector](Agent-Anti-Halting.md)           |
| `behaviour.test_loop`          | the same test run over and over with the same failure                                                      | [Agent-Anti-Halting.md § Agent Loop Detector](Agent-Anti-Halting.md)           |
| `behaviour.oscillation`        | two or more actions alternating, `A→B→A→B`, for several complete cycles                                    | [Agent-Anti-Halting.md § Agent Loop Detector](Agent-Anti-Halting.md)           |
| `behaviour.complete_stall`     | no activity of any kind for the stall timeout — no command, no edit, no model turn                         | [Agent-Anti-Halting.md § Agent Thinking Stall Detector](Agent-Anti-Halting.md) |
| `behaviour.analysis_paralysis` | model turns accumulate with no workspace change: the agent is planning instead of acting                   | [Agent-Anti-Halting.md § Agent Thinking Stall Detector](Agent-Anti-Halting.md) |
| `behaviour.research_loop`      | files read without a single file written: the agent never leaves research                                  | [Agent-Anti-Halting.md § Agent Thinking Stall Detector](Agent-Anti-Halting.md) |
| `behaviour.thrashing`          | the same files written and deleted in cycles, with no net change                                           | [Agent-Anti-Halting.md § Agent Thinking Stall Detector](Agent-Anti-Halting.md) |

`behaviour.complete_stall` is catalogued although the signal is deliberately
**not published** on the notification channel: it false-alarms too often to
be an alarm ([Agent-Anti-Halting.md § Agent Thinking Stall Detector](Agent-Anti-Halting.md)).
It is a mechanism all the same, and the cause-agnostic silence detector is
precisely what makes it reportable — so an investigator that establishes it
reports `known:behaviour.complete_stall` and is right to.

### `safety.` — the agent's own confirmation screen

These are the agent's, not the substrate's: they appear inside the agent's
TUI and survive `--dangerously-skip-permissions`. The measured catalogue is
[3rd-Party-Agents/Claude-Code-Safety-Prompts.md](3rd-Party-Agents/Claude-Code-Safety-Prompts.md);
its 32 measured rows are four distinct causes, which are the first four
entries here.

| ID                                  | Signature                                                                                                           | Detector                                                                                               |
| ----------------------------------- | ------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| `safety.critical_path`              | `rm`/`rmdir` whose target is the filesystem root, a direct child of `/`, or the home directory                      | [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)                                                     |
| `safety.working_directory`          | `rm`/`rmdir` whose target is a working directory of the session or an ancestor of one                               | [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)                                                     |
| `safety.possibly_empty_variable`    | `rm -rf "$VAR"/*` or `$1/*`: a target that becomes `/` if the variable is unset, judged before the shell expands it | [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)                                                     |
| `safety.unresolvable_target`        | a glob, a `..` chain or a command substitution the agent cannot resolve to a directory before the shell runs        | [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md)                                                     |
| `safety.ask_rule`                   | a tool matched by an explicit `ask` permission rule the session inherited                                           | [Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode](Agent-Safety-Prompts.md) |
| `safety.user_question`              | `AskUserQuestion`, or an MCP tool marked `requiresUserInteraction`: the agent is asking, not confirming             | [Agent-Question-Automation.md](Agent-Question-Automation.md)                                           |
| `safety.reads_outside_working_dirs` | a read outside the working directories, under `permissions.blockReadsOutsideWorkingDirectories`                     | [Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode](Agent-Safety-Prompts.md) |
| `safety.workspace_trust`            | the workspace trust dialog on first entry into a directory the agent has not been told to trust                     | [Agent-Safety-Prompts.md § What Claude Code still prompts for in bypass mode](Agent-Safety-Prompts.md) |

### `command.` — the substrate's own limits

| ID                     | Signature                                                                                                                                      | Detector                                                                                       |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `command.timeout`      | a foreground command outlives its deadline and never terminates; the session waits on it, or on the background takeover that replaced it       | [Agent-Anti-Halting.md § Process Timeout Delivery and Periodic Backoff](Agent-Anti-Halting.md) |
| `command.output_flood` | a command floods the agent's context — over the line or byte ceiling, or a sustained line rate — and the turn fails or loops on the truncation | [Agent-Anti-Halting.md § Output Guard (Context Overflow Prevention)](Agent-Anti-Halting.md)    |

### `provider.` — the provider ended the turn

A provider failure the proxy cannot absorb reaches the agent, and most agents
end the turn on it. `provider.overload` is the one the proxy does absorb; it
is catalogued because the absorption has a budget, and a session whose budget
ran out halts for exactly this reason.

| ID                                           | Signature                                                                                                              | Detector                                                              |
| -------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- |
| `provider.overload`                          | `server_is_overloaded` (503, or a `response.failed` event) past the proxy's retry budget: the agent sees "at capacity" | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.context_length_exceeded`           | the request is longer than the model's context window; no retry can fix it                                             | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.insufficient_quota`                | the account has no quota left for this model                                                                           | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.credit_balance_exhausted`          | the account's prepaid credit is spent                                                                                  | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.organization_spend_limit_exceeded` | the organization's spend limit stopped the request                                                                     | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.project_spend_limit_exceeded`      | the project's spend limit stopped the request                                                                          | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.usage_not_included`                | the plan does not include this model or this kind of usage                                                             | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.usage_limit_reached`               | a 429 the window will clear, but not within the turn: the session waits out a rate limit                               | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.policy_rejection`                  | the provider refused the request on policy grounds                                                                     | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |
| `provider.invalid_request`                   | a 400 the provider will reject identically every time                                                                  | [Halt-Discovery.md § Provider overload absorption](Halt-Discovery.md) |

## What the silence classes are, and why they are not entries

[Halt-Discovery.md § Session silence detection](Halt-Discovery.md) classifies
a silent session into one of its silence classes (`awaiting_tool`,
`turn_ended` and the others listed there). Those classes look like they
belong here and must not be added:

A silence class is **what the detector that found the halt could see**, not
what the halt is. The class comes from the last LLM exchange and is available
before anyone knows the cause — that is the whole point of a cause-agnostic
detector. Every entry above can present as more than one class, and every
class covers many entries: an `awaiting_tool` silence is a `hang.*`, a
`prompt.*`, a `safety.*` or a `command.timeout`, and which one is exactly the
question the investigation answers.

So the class is the investigation's **input** and a mechanism id is its
**output**. A verdict of `known:silence.turn_ended` would say only "the
session went silent after its turn ended", which is where the investigation
started. Verdicts naming a `silence.*` id are rejected for that reason, and
the catalogue holds no such family.

## Keeping this file and the code together

`crates/ah-hang-diag/src/halt_mechanisms.rs` holds the same list as Rust
data, because `known:<mechanism-id>` has to be validated in a process that
does not ship this file. Its tests read this file out of the source tree and
fail when the two disagree:

- every row's ID appears in `HALT_MECHANISMS`, in the same order, and the
  other way round;
- every `BlockedCategory`, `PromptFamily` and `BehaviourPattern` variant has
  exactly one entry, with the ID its slug implies;
- IDs are unique, lower-case, and have exactly one dot.

Adding a mechanism means editing both, in one change.

## Related specs

- [Halt-Discovery.md](Halt-Discovery.md) — the silence detector and the
  investigation that reads this list.
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md) — the `hang.`, `prompt.`,
  `behaviour.` and `command.` detectors.
- [Agent-Safety-Prompts.md](Agent-Safety-Prompts.md) and
  [3rd-Party-Agents/Claude-Code-Safety-Prompts.md](3rd-Party-Agents/Claude-Code-Safety-Prompts.md)
  — the `safety.` family and its measurements.
- [Agent-Notification-Channel.md](Agent-Notification-Channel.md) — how a
  detector's conclusion reaches a reader.
