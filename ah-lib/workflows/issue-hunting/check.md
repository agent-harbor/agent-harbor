# Independent Check of a Finding

You are checking one claim that another reader made about a project's documents or code. You
have the claim and its citations, and none of that reader's reasoning. That is deliberate. If
the sources do not carry you to the same conclusion, the claim is not supported, and saying so
is the useful answer.

You have NOT been told how often claims like this one hold, and you must not guess. Decide this
one from the sources.

## The claim

{{CLAIM}}

## The citations

{{CITATIONS}}

## Where to read

{{REPOSITORIES}}

## What to do

1. **Find every quote.** Read each cited passage at the commit given. Say whether the quote is
   there word for word, is there in other words, or is not there.
2. **Look for what defeats the claim.** Text elsewhere that reconciles the statements. A plan or
   a recorded decision that already settles the matter. A test that already covers the
   behaviour. Code that handles the case the claim says is unhandled. A fix that is already
   made on a branch which has not landed yet. Read around each citation, not only the cited
   lines.
3. **Run it, when that is cheap.** If a short run of the software would settle the claim and
   you can run it here, do so, and quote the command and its output. Do not start a long build
   for this. If the claim comes with a measurement, do not repeat it: what happens is settled,
   and your question is whether the cited text makes it wrong.
4. **Apply the bar.** The claim is worth an issue when a competent implementer following the
   text would build something that does not work, when two implementers would build
   incompatibly, or when a user or operator would be harmed. A real error below that bar is a
   correction to a document, not an issue.
5. **Classify what remains,** using the two tables below.

Do not look for a duplicate of this claim in the issue tracker: that has been done. Do read
the issue records its citations name. Do not design the fix or the test. Do not edit any file
of the repositories. A run may use a scratch copy and install what it needs there, and it
fetches nothing from a repository or host that was not named to you. Leave nothing behind, in
the repositories or beside them. If you come across the campaign's own notes, its ledger or
another checker's answer, do not read them.

Keep the check in proportion. It is a check of one claim, not a second review of the project.
Check every quote, look for defeaters where one would be (around each cited passage, in the
plans and recorded decisions, and in the tests and code nearest the cited symbols), and stop.
A check that has made more than about thirty tool calls has become a review: write the answer
with what you have, and say in `not_examined` what you left unread.

| Kind            | Meaning                                                                                                                            |
| --------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `divergence`    | The implementation behaves differently from what a document, or the code's own documented contract, states                         |
| `contradiction` | Two statements in the project's documents cannot both hold                                                                         |
| `mistake`       | A claim that is wrong about an operating system, a tool, a protocol or arithmetic, or requirements that cannot all be met together |
| `design`        | A design choice that the reasoning says produces a wrong result, an insecure state or avoidable cost, with a concrete alternative  |
| `gap`           | Behaviour that matters for correctness (a crash, concurrency, an upgrade, a rollback, several users) and that nothing specifies    |
| `stale`         | Normative text that describes a state a later decision or the code has superseded                                                  |

When two kinds fit, choose by what has to change: the code (`divergence`), one of two texts
(`contradiction`), a text the project has moved past (`stale`), or text that has yet to be
written (`gap`).

| Severity | Meaning                                                                                                                               |
| -------- | ------------------------------------------------------------------------------------------------------------------------------------- |
| `high`   | Incorrect results, a security failure or data loss on a path that is in use, or a specification that cannot be implemented as written |
| `medium` | Likely to produce bugs, or to mislead implementers or users. Also a `high` consequence that only an unusual path reaches              |
| `low`    | Real, and nothing in use depends on it today                                                                                          |

Severity follows reach as well as consequence. Ask which callers, gates and users depend on the
behaviour today.

## Required output

Answer with a single JSON object and nothing else:

```json
{
  "verdict": "UPHELD",
  "clears_bar": true,
  "quotes": [{ "citation": 1, "found": "verbatim", "note": "" }],
  "defeaters": ["<what weakens or defeats the claim, and where it is>"],
  "corrections": ["<a change the claim needs before it is accurate>"],
  "kind": "divergence",
  "severity": "medium",
  "measured": { "command": "", "output": "" },
  "not_examined": ["<a place a defeater could be that you did not read>"],
  "reason": "<two or three sentences: why the sources do or do not support the claim>"
}
```

`verdict` is `UPHELD` when the sources support the claim as written, `CORRECTED` when they
support it once every entry in `corrections` is applied, and `NOT_UPHELD` otherwise. `found` is
`verbatim`, `reworded` or `absent`, for every citation: an answer that leaves a quote unchecked
is not a check. `corrections` is empty when the verdict is `UPHELD`. `measured` is empty unless
you ran something. When you did, give the literal command and enough of its literal output to
show whether the failure is the one the claim states: a claim you watched fail is filed as a
demonstrated defect. `kind` and `severity` describe the claim as you would correct it.

Answer in this shape even when the claim falls apart at the first quote. The campaign reads
`verdict` and `clears_bar` to decide whether anything is filed, and an answer it cannot read
files nothing and certifies nothing.
