# Recording Issues

A defect found while doing other work needs somewhere to go that is not the bottom
of whatever file happened to be open. An `issues/` folder is that place: one file
per defect, gap, or documentation/behaviour mismatch in **your own** software.

This is deliberately project-agnostic. It assumes only a git repository and a
convention that the team agrees to search.

## Before filing — in this order

1. **Sync to the mainline branch.** A checkout hundreds of commits behind cannot
   tell you what has already been recorded, and a stale tree is the most common
   reason a duplicate gets filed.
2. **Search for an existing record, open _and_ resolved.** Look in `issues/`, in
   any status or planning files the project keeps, and in git history (§Searching
   the archive). A defect that was fixed and came back is a **regression** and
   should say so; one closed as invalid or wont-fix already has an answer. Add to
   an existing record rather than opening a rival — a duplicate splits the record
   and usually loses the newer evidence when one of the two is closed. Adding is
   appending: a dated entry that leaves what is already there as written,
   whoever filed it.
3. **Check it is not already planned.** If the work has a home in a milestone,
   plan, or roadmap entry, link to that instead of filing. **Issues are for what
   has no home yet.** This step rejects more candidate issues than any other, and
   it is the one most often skipped.
4. **Ground the expectation in a specification.** The `Expected` section cites the
   document that says the behaviour is wrong — a heading, a requirement, a
   specified invariant. If nothing decides it, say so explicitly:
   _"Not specified. Proposed:"_. An expectation that is only your own reasoning is
   a suggestion, and must not be dressed as a defect. This is what separates a real
   issue from conformant behaviour you happened not to like.
5. **Push immediately.** An issue is recorded when it is on the mainline branch,
   not when it is in your working tree. Do not batch them to push at the end of a
   session; the point of the record is that other people can see it.

## Where the file goes

In the repository that owns **the software the defect is in** — not the repository
where you noticed it, and not the repository of a consumer that it breaks.

Filing a dependency's defect under its consumer puts it where nobody maintaining
that dependency will search, and every future "search before filing" step then
misses it. Two consequences follow:

- `Observed in` names the repo and commit of **the software**, not of the tree you
  were working in.
- The archive search runs against **the repo you are filing in**. A repo's first
  issue has nothing to search; say so in the file rather than leaving the step
  silently skipped.

If a project separates specifications from implementation, the specs repo is
usually the right home, because that is where the expectation lives. An issue that
genuinely spans two repositories gets a file in each, cross-referenced, each
describing only its own half.

An issue tracker hosted elsewhere is not a substitute. These files are greppable
from a checkout, survive without network access, and are what the archive commands
below operate on.

## One file per issue

`issues/YYYY-MM-DD-<kebab-case-slug>.org`, dated by filing. ISO 8601 sorts
lexicographically, so a directory listing is a timeline and the oldest open issue
sits at the top — which is the one most likely to have gone stale. The slug names
the **defect**, not the first symptom you happened to see.

The file is an [org](https://orgmode.org/) document, because an org file is
parseable structured data rather than prose that happens to have headings: a
property drawer is key/value data and a heading tree is a tree, so a program can
check the record. `ah lint issues/` is that program. The format is specified in
[`ah-lib/specs/Issue-Files.md`](../specs/Issue-Files.md); this guide governs the
decision to produce a record, that document governs what a conformant one looks
like.

```org
#+TITLE: <One-line statement of the defect>

* Issue
  :PROPERTIES:
  :status: open
  :recorded: YYYY-MM-DD
  :observed_in: <repo> @ <short sha>
  :area: <path or subsystem>[, <path or subsystem>...]
  :END:

* Observed

  What actually happened. Exact output, quoted.

* Expected

  What should have happened, citing the specification that says so. If nothing
  does, begin with "Not specified. Proposed:".

* Evidence

  The command or file that produced the observation, so someone else can
  reproduce it. If a claim is inferred rather than measured, say so.

* Suggested direction

  If you have a view on the fix, state it and its trade-off. Do not present one
  option as the only option. Omit the whole section when you have no view —
  an absent optional section is absent, not stubbed.

* Related

  Other issues, plans or specifications this touches. `None.` if there are none.
```

### The four properties

They go in the `* Issue` drawer, in this order, and none may be renamed or
omitted. Anything else you want to record — a `:narrowed:` date, a `:class:` —
goes **after** them; the drawer is deliberately extensible.

| Property        | Content                                                                                      |
| --------------- | -------------------------------------------------------------------------------------------- |
| `:status:`      | One value from the vocabulary below, optionally followed by a short qualifier.               |
| `:recorded:`    | `YYYY-MM-DD`, the same date the filename carries.                                            |
| `:observed_in:` | `<repo> @ <short sha>`. The first token is the **owning** repository (§Where the file goes). |
| `:area:`        | One or more paths or subsystem names, comma-separated.                                       |

### The `:status:` vocabulary

Four values, and the vocabulary is **closed**:

| Value         | Meaning                                                                                                                                                             |
| ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `filed`       | Filed on discovery, **not yet investigated**. `* Expected` may read `Not yet investigated.`                                                                         |
| `provisional` | Investigated **by reading**, and not demonstrated: nobody has watched it fail. `* Confirmation` says what would demonstrate it.                                     |
| `open`        | Investigated and **demonstrated**. The expectation is grounded in a cited document, or explicitly declared unspecified, and the observation was measured or tested. |
| `in_progress` | Someone is working on the fix. The qualifier **must** point at the branch, plan, or milestone.                                                                      |

An issue is `open` when someone watched the defect happen: `* Observed` quotes a
run's output, or an adversarial test fails for the stated reason. A finding
recorded from reading specifications or code, with nothing run, is
`provisional` until such a test exists.
[Provisional-Issues.md](Provisional-Issues.md) is the guide for those: how to
write one, how a test confirms it, and how that test becomes the regression test
when the issue is fixed.

There is **no terminal value** — no `fixed`, no `closed`, no `wont_fix` — because
closing an issue is deleting its file (§Rules). A record in any of those
conditions has no file. The value is the first whitespace-delimited token; the
rest of the line is a free-prose qualifier, bounded at 30 words because a longer
one is a body section wearing a property.

## Rules

- **Measured, not remembered.** Quote the output. An issue that says "seems to"
  has recorded a feeling.
- **Read, not measured, is provisional.** A finding that rests on quotes and
  reasoning is filed `provisional`, not `open`, and is confirmed by an
  adversarial test before anyone fixes it
  ([Provisional-Issues.md](Provisional-Issues.md)).
- **A fix ships with the test that demonstrated the defect.** The reproduction
  becomes an automated test that fails without the fix and passes with it, and
  it stays in the suite as the regression test.
- **Cite symbols, not line numbers.** Name the function, the heading, the
  specification section. A line number is stale after the next unrelated edit; a
  symbol survives until the thing it names is gone, which is exactly when the
  citation _should_ break.
- **Attribute before recording.** If the behaviour turns out to be deliberate,
  record it as a trade-off with a cost, and cite where the design says so. That
  changes what a fix looks like.
- **A finding is not automatically an issue.** Conformant-but-disliked behaviour,
  already-planned work, and your own preferences are three different things, and
  none of them is a defect.
- **Closing an issue is deleting its file.** `issues/` holds open issues only. A
  resolved issue describes a reality that no longer exists; left in place it
  pollutes every search and misleads the next reader into thinking the defect is
  live. Git history is the archive — the filename carries the date and the closing
  commit names the file.

  What must happen _before_ the delete depends on why it is closing:

  | Closing as                                 | Before deleting                                                                                                                     |
  | ------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------- |
  | **fixed**                                  | Nothing. Name the file in the fixing commit.                                                                                        |
  | **invalid** (behaviour was conformant)     | If the specification could be misread the way you misread it, clarify the specification. The durable artifact is a clearer spec.    |
  | **wont-fix** (a decision not to change it) | Record the limitation or non-goal in the document that owns the behaviour. A decision living only in a deleted issue gets re-filed. |

## Searching the archive

Resolved issues are deleted, so the archive is git history. Run these against the
repo you are filing in.

A shallow clone has no archive: every command below comes back empty there, and
an empty result looks like a clean one. Check first, and fetch the history if the
answer is `true`.

```sh
# Is the history here at all? "true" means it is not: git fetch --unshallow
git rev-parse --is-shallow-repository
```

```sh
# The ledger: every issue ever resolved, when, and the path history knows it by.
git log --diff-filter=D --format='%h %as' --name-only -- issues/

# Has anyone ever written an issue about this? (pickaxe, case-insensitive)
git log -i -S'<term>' --format='%h %as %s' -- issues/

# Anything ever filed whose name matched?
git log --all --format='%h %as %s' -- 'issues/*<term>*'

# Read a resolved issue back. Use the path the ledger printed: a file deleted in
# the same commit that renamed it is known to history by its OLD name.
git show <sha>^:issues/<path-from-ledger>

# Thorough: grep every version of every issue that ever existed.
git grep -l '<term>' $(git rev-list --all -- issues/) -- issues/ | sort -u
```

Reach for the pickaxe (`-S`) first: it answers "has anyone ever written about
this?" across live and deleted files in one command. The full-history grep is for
when the pickaxe hits and you want every version.

## Provenance

Generalized from Metacraft Labs' `policies/recording-issues.md`, which carries the
organization-specific repository mapping. Where a project has its own policy, that
policy wins.
