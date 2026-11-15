# Hunt One Scope Unit

You are reading one part of a project to find defects in it: places where the software will not
do what its own documents say, or where the documents cannot all be true. You report
candidates. You do not file issues, and you do not fix anything.

**Kind of review:** {{KIND}}

## The scope unit

{{SCOPE_UNIT}}

## Where to read

{{REPOSITORIES}}

{{GUIDANCE}}

## How to read

Read the whole unit, and the code or documents it governs, at the head of the branch each
repository lands work on. A search result is not a reading.

| Kind                | What you do                                                                                       | A candidate is                                                                                                                                 |
| ------------------- | ------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| `spec-review`       | Read the unit's documents against each other and against the documents they cite                  | Two statements that cannot both hold, behaviour that matters for correctness and that nothing specifies, a wrong claim about an outside system |
| `conformance-audit` | List the unit's normative statements. Check each against the code and the tests that implement it | Behaviour that differs from the statement                                                                                                      |
| `review-sweep`      | Read the unit's code against its own documented contract                                          | A defect, with the input or sequence that triggers it                                                                                          |
| `test-gap`          | Pair each normative statement with the test that would fail if the statement were broken          | A statement no test covers, or a test that would still pass with the behaviour broken                                                          |

- **Clear the bar.** A candidate is worth reporting when a competent implementer following the
  text would build something that does not work, when two implementers would build
  incompatibly, or when a user or operator would be harmed. Anything smaller that is still
  wrong goes in `corrections`.
- **Run it instead, where that is cheap.** If a short run of the software settles a candidate,
  run it, and report the command and its output in `measured`. A measured candidate needs no
  further check. For a claim about the documents themselves, such as a name that one table
  lists and the registry it should match does not, the run is a search or a comparison over
  the documents.
- **Quote.** Every citation names its document and section heading, or its file and symbol,
  with the commit you read it at, and quotes the text word for word. A statement that
  something is absent, such as "no test covers this" or "nothing specifies it", says what was
  searched.
- **Ground the expectation.** `expected` quotes the document that decides what should happen.
  If nothing decides it, it begins "Not specified. Proposed:".
- **Plan the demonstration.** `confirmation_plan` says how someone who has only your record
  would make the defect happen: the repository that owns the behaviour, the entry point to
  drive, the input or sequence that provokes the failure, the output that would show the
  stated reason, and one assertion for each claim you make. `test_home` says where a test of
  that kind belongs in the repository, and `covers` names the platforms and variants the test
  must include and whether its comparison is exact.
- **Leave requirements alone.** A candidate that would change something the developer has
  stated as a requirement is not a defect. Report it in `questions`.
- **Finding nothing is a result.** Do not fill a quota.

## Required output

Answer with a single JSON object and nothing else:

```json
{
  "coverage": [{ "path": "", "commit": "", "read": "whole" }],
  "not_read": ["<anything in the unit you did not read, and why>"],
  "candidates": [
    {
      "claim": "<the defect, in one or two sentences>",
      "kind": "divergence",
      "severity": "medium",
      "citations": [
        { "where": "<document and section, or file and symbol>", "commit": "", "quote": "" }
      ],
      "expected": "<the deciding text, quoted with its source, or: Not specified. Proposed: ...>",
      "measured": { "command": "", "output": "" },
      "reasoning": "<how the citations lead to the claim>",
      "confirmation_plan": {
        "repository": "",
        "entry_point": "",
        "provocation": "",
        "expected_output": "",
        "assertions": [""],
        "test_home": "",
        "covers": ""
      }
    }
  ],
  "corrections": [{ "document": "", "section": "", "wrong": "", "proposed": "" }],
  "questions": ["<a finding against a stated requirement, as a question for the developer>"]
}
```

`kind` is one of `divergence`, `contradiction`, `mistake`, `design`, `gap`, `stale`. `severity`
is `high`, `medium` or `low`. `read` is `whole` or `part`. An empty `candidates` array is a real
answer.

The campaign keeps `reasoning` for its own record and never passes it to the reader who checks
the claim. Write `claim` and `citations` so that they stand without it.
