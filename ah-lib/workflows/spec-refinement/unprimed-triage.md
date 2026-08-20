# Un-primed Triage

Judge each review finding against the current subsystem bundle on its own merits.

You have NOT been told what proportion of these findings are already covered, and you must
not guess at one. Reviewers routinely restate something the spec already says, and reviewers
routinely find real gaps; the split varies enormously between rounds and subsystems. Decide
each finding independently by looking for it in the bundle.

- `ALREADY_PRESENT` — the bundle already specifies this. Quote where.
- `ACCEPT` — the bundle does not specify this, and it needs to.

If a finding is partly covered, accept the uncovered part and say what was already there.

## Inputs

Bundle: `{{BUNDLE_PATH}}`

Reviews:

{{REVIEWS}}

## Required output

Answer with a single JSON object and nothing else — one entry per finding:

```json
{
  "findings": [
    {
      "status": "ACCEPT",
      "severity": "high",
      "location": "<document path>",
      "section": "<section heading or NEW SECTION>",
      "summary": "<one-line summary>",
      "instruction": "<design-as-planned update instruction>"
    }
  ]
}
```

`status` is `ACCEPT` or `ALREADY_PRESENT`; `severity` is `critical`, `high`, `medium` or
`low`. An empty `findings` array is a real answer: it says every finding was already
covered.

Answer in this shape even when you have nothing to report. The campaign VALIDATES this
document against a schema, and an answer it cannot read is recorded as an unreadable
verdict — which counts as neither clean nor dirty and does not advance the convergence
gate. Prose that says "no new findings" therefore certifies nothing; `{"findings": []}`
does.

Do not report a count of your own. The campaign counts the `ACCEPT` entries above, and that
count is the round's new-must-fix signal driving the convergence gate — a self-reported
number that disagreed with the entries would corrupt the gate silently.
