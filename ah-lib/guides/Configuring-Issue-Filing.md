<!-- cspell:words beads -->

# Configuring Issue Filing

An agent that finds a defect needs to know where it goes. If nobody has said,
the agent has three bad options — guess a convention, hold the finding in its
own context until the session ends, or ask a question nobody is there to answer
— and all three lose findings.

This guide is for the moment **after** someone has answered. You have asked the
developer how issues should be filed in this workspace, you have an answer, and
now you make the answer persistent so that no agent has to ask again.

The format of the configuration and the behaviour of the commands are specified
in [`Agentic-Issue-Tracking.md`](../../specs/Agentic-Issue-Tracking.md). This
guide is about **choosing** what to write.

> The configuration surface described here is **not implemented yet**. Read this
> as the shape the answer should take; the specification marks what exists.

## Before you configure anything: get an answer

Do not configure from inference alone. The unconfigured error asks you to
**clarify with the developer** first, and that ordering is deliberate: a
configuration you guessed is worse than no configuration, because the next agent
will trust it. Two questions are enough:

1. **Where do issues go?** A directory in the repository, a hosted tracker, or
   something else.
2. **Which repository owns which part of the workspace?** Only matters when the
   workspace has more than one repository, and then it matters a lot.

What follows is how to turn either answer into a persistent configuration, and
— when you cannot get an answer at all — how to make a defensible proposal to
put in front of them.

## What is possible

Four shapes, in the order you should prefer them.

### 1. Agent Harbor's built-in process — the recommended option

One **org file** per issue, in the repository, under `issues/`, closed by
deletion. This is the default and it is what you should propose unless something
in the workspace points elsewhere.

```toml
# <repo>/.agents/config.toml
[issues]
default-tracker = "local"

[[issues.tracker]]
name = "local"
backend = "files"
repo = "."
dir = "issues"
```

Recommend it because of what it costs and what it buys:

- **It needs nothing.** No account, no credential, no network, no binary to
  install. It works in a sandbox with egress denied and on a laptop on a train.
- **It is greppable from a checkout.** An agent working in a file finds the
  issue about that file without being told the issue exists, because the issue
  is a file next to it. That is the single property hosted trackers cannot
  offer at any price, and it is how most issues actually get rediscovered.
- **It is verifiable.** `ah agent issue confirmed` admits a notification only
  against an artifact the substrate can see on disk. A hosted tracker's row is
  not something the substrate can check, so a finding filed there cannot be
  pushed to a supervising agent the same way.
- **The format is specified and machine-checkable**, in
  [`Issue-Files.md`](../specs/Issue-Files.md). An org file is a data format, not
  prose with headings, so `ah lint` can check what an agent wrote through the
  same machinery it already uses on milestone files — which is why "the format
  is specified" is a real guarantee here rather than a style guide.

Its cost, stated honestly so the recommendation is not oversold: the issues live
in the repository, so people without a checkout cannot see them, and there is no
assignee, no label, no board, and no notification to a human who is not reading
commits.

**Where the files live, when there is a choice.** The recommended arrangement is
a **separate repository** for the issue and milestone records, with a `latest`
branch that every change is pushed to immediately, and `repo` above pointing at
it. Two things follow. Claiming an issue becomes a file edit plus a push, so a
race between two agents shows up as a rejected push rather than as two agents
silently working on the same defect. And the code repository's history stays
free of record churn. A single repository with `issues/` inside it is simpler and
perfectly workable — it is what `repo = "."` above configures — but if the team
is choosing now, choose the separate repository.

### 2. `beads`

An agent-oriented issue tracker with its own database and its own CLI.

```toml
[[issues.tracker]]
name = "bd"
backend = "beads"
project = "<beads project>"
```

Choose it when the workspace already has a `.beads` directory, or when the team
wants a dependency graph and a ready-work queue that plain files do not give.
See [`docs/research/Beads-Issue-Tracker-Comparison.md`](../../docs/research/Beads-Issue-Tracker-Comparison.md)
for a capability-by-capability comparison, dated 2026-10-07, including where
`beads` argues for its own choices and why.

### 3. A traditional hosted tracker — GitHub, Linear

```toml
[[issues.tracker]]
name = "upstream"
backend = "github"
project = "owner/name"
```

Choose it when the team already lives there — when the answer to "where do
issues go" is a URL someone reads every morning. Filing somewhere nobody reads
is the one failure this whole exercise exists to prevent, and a tracker the team
uses beats a better-designed one they do not.

Expect the **configured but unreachable** state in a sandboxed session: a
tracker configured here with no credential available produces an error naming
the credential, not an error asking you to configure filing. Those are different
problems with different fixes.

### 4. A custom house guide

For when the team's process is real but is none of the above. See
§ "When nothing is a direct match".

## Guessing what the developer wants, from the workspace

When you cannot get an answer — an unattended session, a developer who is away,
a question that has gone unanswered for long enough that the finding is at risk
— you may **propose** a configuration inferred from the workspace. Propose it;
do not write it silently. Put the evidence and the proposal in your session
report so a human can agree or correct it in one reading.

Look for these, in this order. Earlier evidence beats later evidence, because
earlier evidence is more specific about intent.

| Evidence                                             | Where to look                                               | What it indicates                                                                                                                                                                                        |
| ---------------------------------------------------- | ----------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **A `CONTRIBUTING.md` section about filing issues**  | `CONTRIBUTING.md`, `CONTRIBUTING.rst`, `docs/contributing*` | The strongest signal there is: somebody wrote down the answer on purpose. Follow it, and configure what it says.                                                                                         |
| **An existing `issues/` directory with files in it** | `issues/`, and any `issues/` in a nested repository         | The built-in process is already in use. Read a file to confirm it is defect records, not an exported dump. `.md` rather than `.org` means a corpus predating the org migration, not a different backend. |
| **A `.beads` directory**                             | repository root                                             | `beads` is in use. The database is the source of truth, not any JSONL export beside it.                                                                                                                  |
| **GitHub issue templates**                           | `.github/ISSUE_TEMPLATE/`, `.github/ISSUE_TEMPLATE.md`      | GitHub Issues is in use, and the template tells you what fields the team expects.                                                                                                                        |
| **A tracker URL in the documentation**               | `README*`, `docs/`, `SUPPORT.md`, `.github/`                | A Linear/Jira/Shortcut URL appearing more than once is a tracker somebody reads. One stray link is not evidence.                                                                                         |
| **The git remote's host**                            | `git remote -v`                                             | The **weakest** signal. A GitHub remote means the code is on GitHub; it does not mean issues are.                                                                                                        |

Three rules about using this list:

- **The git remote's host is last for a reason.** Plenty of projects host code
  on GitHub and track work somewhere else entirely. On its own it justifies
  _asking_, not configuring.
- **Absence of evidence is not evidence of the built-in process.** A repository
  with none of the above is **unconfigured**, and the right move is still to ask.
  What you may do is propose option 1 as the default, with the reasoning above.
- **Say which row you matched.** A proposal that reports "found
  `.github/ISSUE_TEMPLATE/bug_report.md`, proposing the `github` backend" can be
  corrected in one sentence. A proposal that reports "GitHub, probably" cannot.

## When nothing is a direct match

Sometimes the team's process is specific and real, and no standard backend
expresses it: issues go in a directory but with a different template; they go to
a tracker through a script that adds fields; two repositories have opposite
conventions; a defect in one subsystem must be filed with a security contact
first.

In that case, write a **house guide**: a document in the workspace that describes
this workspace's filing process, and point the configuration at it.

### Write the guide

Capture what the developer told you, in enough detail that an agent with no
other context can follow it. At minimum:

- **Where the record goes**, exactly — a path, a tracker, a command.
- **What the record must contain** — the sections or fields, and which are
  required.
- **How a record is closed**, and by whom.
- **Which repository or subsystem owns what**, when the workspace has more than
  one.
- **What to do when the destination is unreachable.**

Keep it project-specific. That is the whole point of it: the generic advice is
already in [`Recording-Issues.md`](Recording-Issues.md), and a house guide that
restates generic advice has not recorded anything the next agent needed.

### Persist it appropriately in the workspace

"Appropriately" means two things: **committed**, so it survives the session and
reaches other people; and **where this workspace keeps documents of that kind**,
so a human finds it without being told. In rough order of preference:

1. **Beside the team's other process documents** — next to `CONTRIBUTING.md`, or
   in `docs/`. Best when the team's humans will read it too.
2. **Under `.agents/`** — alongside the configuration that points at it. Best
   when it is genuinely agent-facing and would be noise to a human reader.

Commit it. A guide in an uncommitted working tree is a guide that exists for one
session, and the configuration pointing at it will resolve to a missing file for
everybody else.

### Configure it by path

```toml
[issues]
guide-path = "docs/how-we-file-issues.md"
```

**A direct path to the file.** Not an `ah-lib` overlay: `--ah-lib-overlay` and
the `ah-lib.overlay-path` key replace the whole library with a mirrored
directory tree, which means creating `<overlay>/guides/Recording-Issues.md` and
carrying an overlay directory forever in order to override one document. That is
a heavy mechanism for a single file, and it couples your filing guide to the
layout of Agent Harbor's library — so a future reorganization of `ah-lib/`
silently stops your override from applying. A path points at your file and
nothing else.

### What it replaces

The house guide **replaces Agent Harbor's guide in the filing process**. An
agent filing an issue reads yours instead of
[`Recording-Issues.md`](Recording-Issues.md) — not both, and not yours appended
to the end of ours. Two documents giving different answers about where a file
goes is worse than either alone.

Two consequences to be deliberate about:

- **You inherit the judgement Agent Harbor's guide was carrying.** Searching for
  an existing record before filing, grounding the expectation in a specification
  rather than in your own preference, and not filing work that already has a home
  in a plan are not format rules — nothing checks them — so if your guide does
  not say them, nobody says them. Copy what you want to keep.
- **The artifact format is not replaced.** If your backend is `files`, the
  records still have to conform to [`Issue-Files.md`](../specs/Issue-Files.md),
  because that is what `ah agent issue confirmed` verifies and what any linter
  reads. A house guide changes the process, not the file format. If you need a
  different file format, you need a different backend.

## Checking that it took

A misspelled section name is accepted and ignored, so `[issue]` instead of
`[issues]` configures nothing and reports nothing — and the resulting error says
"ask the developer", which is the wrong remedy for a typo. After writing the
configuration, confirm it resolved: the filing command should no longer return
the unconfigured error, and the resolved tracker set should contain what you
wrote. If the error persists, suspect the spelling of the section and the keys
before suspecting anything else.
