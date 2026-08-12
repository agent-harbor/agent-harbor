# Specification Consolidation

Run a removal / simplification / contradiction-resolution pass over the `{{SUBSYSTEM}}`
subsystem. Its current review pack is `{{BUNDLE_PATH}}`.

Do **NOT** add new requirements. Rounds of review add material; this pass is the
counterweight that keeps the suite readable. Your job is to make the documents leaner and
internally consistent:

- Remove redundant and superseded text; state each fact exactly once.
- Establish a **SINGLE SOURCE OF TRUTH** per concept. When the same authority, limit, mode,
  or schema is defined in two places, keep one authoritative definition and delete the
  duplicate — or replace it with a reference.
- Resolve internal contradictions. When a value is specified two mutually-exclusive ways,
  pick one consistent value and make every document agree.
- Question whether sections can be simplified or merged, and whether the subsystem itself
  has grown a seam that should not be there.

Write in design-as-planned voice. Never use history or changelog wording — no "previously",
"now", "changed from", "fixed", "updated", "removed".

If nothing needs consolidating, change nothing and say so.

## Required output

Edit the documents in place, then write `{{OUTPUT_PATH}}`:

```json
{ "contradictionsIntroduced": <count>, "notes": ["<what you merged, removed, or resolved>"] }
```

Report honestly. A consolidation pass that _introduces_ a contradiction is a **regression**,
and the campaign needs to know about it — a hidden one is far more expensive than an
admitted one.
