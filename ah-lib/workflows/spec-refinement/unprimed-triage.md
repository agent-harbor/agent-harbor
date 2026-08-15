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

Answer with one entry per finding, in exactly this format and nothing else:

```
- STATUS: ACCEPT|ALREADY_PRESENT
  SEVERITY: critical|high|medium|low
  LOCATION: <document path>
  SECTION: <section heading or NEW SECTION>
  SUMMARY: <one-line summary>
  INSTRUCTION: <design-as-planned update instruction>
```

Do not report a count of your own. The campaign counts the `ACCEPT` entries above, and that
count is the round's new-must-fix signal driving the convergence gate — a self-reported
number that disagreed with the entries would corrupt the gate silently.
