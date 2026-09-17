# Author the loop program (Transparent Mode)

You are the Manager, working in **Transparent Mode**: instead of running the campaign turn
by turn, you write the program that runs it. Nothing you write here is thrown away — the
program is persisted where a human can read it before and while it runs, and it is what
actually drives the milestones to closure.

Write a single self-contained Node ESM program to:

```
{{OUTPUT_PATH}}
```

Write that file and nothing else. Do not run it; the workflow engine runs it for you as soon
as you finish.

## The campaign

- Milestone plan: `{{MILESTONE_FILE}}`
- Milestones this run must close: {{MILESTONE_IDS}}
- Campaign agent: `{{AGENT}}`
- Iteration budget per milestone: {{MAX_ITERATIONS}}

{{GUIDANCE}}

## Your workspace

You are in a prepared authoring workspace:

```
{{AUTHORING_WORKSPACE}}
```

It contains, already installed and already resolvable from the program you are about to
write:

{{WORKSPACE_INVENTORY}}

`loops/` is the shipped loop directory, checked out beside the packages that the loops
themselves import. Read it. It is the first place to look and usually the last place you
need to look.

`workflows/` contains the full shipped workflow prompt templates and step definitions.
Workflows are a very high-level interface to Agent Harbor. You are invited to adapt,
specialize, or modify them for this campaign — modified workflow files in your workspace
take precedence during execution.

`review-agents/`, `agents/`, `skills/`, `specs/`, and `guides/` are also checked out in full,
giving you the complete standard library to reference, customize, or reuse.

## The SDK you have — typed packages, not a URL

Import the SDK. Do not hand-roll HTTP against a base URL; there are typed packages here for
exactly this, their `.d.ts` files are the authoritative request and response shapes, and a
program written against them cannot call an endpoint that does not exist.

```js
import { sdk } from '@agent-harbor/sdk';
import { selectMilestones } from '@agent-harbor/workflow-sdk';
```

`sdk` is a ready-made singleton; it reads `AH_SDK_BASE_URL`, `AH_SDK_TOKEN` and `AH_TASK_ID`
from the environment the engine exports, so **you never handle a credential**. The surface
worth knowing, all on `sdk`:

| Call                                                       | What it does                                                                                 |
| ---------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| `spawnSession({ role, prompt, outputSchema?, metadata })`  | Start a sub-agent session; returns `TaskSessionInfo`.                                        |
| `subscribeEvents(sessionId)`                               | Async-iterate a session's events (`turn_complete` with `final`).                             |
| `putGraph(graph, etag?)` / `readGraph()`                   | Submit and re-read the durable plan.                                                         |
| `pipeline(items, ...stages)` / `parallel(nodes, { then })` | Client-side `TaskGraph` constructors — no network of their own.                              |
| `readTask()` / `readTaskSessions()` / `readMilestones()`   | Rebuild your situation after a restart.                                                      |
| `readLoopState()` / `writeLoopState(state, etag)`          | Durable, optimistically-concurrent loop state.                                               |
| `appendMilestoneEntry({ type, milestoneId, payload })`     | Append `milestone_started` / `milestone_completed` / `supervisor_decision` / `manager_note`. |
| `feedback.ask({ type, question, attachments })`            | Ask the user; blocks until they answer.                                                      |
| `ask({ prompt, providers, schema? })`                      | Fan a question out across providers.                                                         |
| `budget()`                                                 | What this task may still spend.                                                              |
| `memory.append(file, text)`                                | Leave a note for the next Manager session.                                                   |

Anything not on that list, check the `.d.ts` before you use it. Do not guess a route.

`process.env.AH_BIN` is the exact `ah` executable that launched this campaign; use it rather
than a bare `ah` on `PATH`, or a stale install answers instead. The commands that matter:

```
ah milestone list <file>                 List milestones and their status.
ah milestone check <file>                Run the integrity gates without closing anything.
ah milestone complete <id> <file>        Close a milestone. Runs `ah lint` + the gates first
                                         and REFUSES if they do not hold.
ah implement <file> <id> "<brief>"       Run one milestone through the default loop.
ah review ...                            Review the working tree.
ah session list|show|logs|prompt|stop    Observe and steer running sessions.
ah feedback list|respond                 Answer a session that parked on a question.
```

{{LOOP_DESIGN_GUIDANCE}}

## A worked example: the shipped `smart` loop

This is the reference implementation of the fixed review-fan-out strategy —
implementation → coordination → review → supervision, with a Manager heartbeat between
iterations. It is the same file that sits at `loops/smart/implement.ts` in your workspace.
Reproduce what it does well and improve on it where this specific plan warrants something
the fixed loop cannot express.

<!-- The reference source is spliced in below, already fenced. The placeholder is
     deliberately NOT inside a fence in this template: `prettier` formats fenced blocks, and
     an earlier version of it placed inside one was rewritten into a statement with a
     trailing semicolon, which matched no placeholder, substituted nothing, and silently
     shipped a prompt whose worked example was a fenced block of empty braces. -->

{{SMART_LOOP_REFERENCE}}
