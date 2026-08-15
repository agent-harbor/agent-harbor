# Rephrase History-Voice Lines Into Design-as-Planned Voice

The specification file below is almost complete, but a few lines you added use
history/changelog wording. Rewrite ONLY those specific lines so they read as
timeless design — describing what the system IS and DOES, not what changed.

## Target File (edit this file in place)

{{DOCUMENT_PATH}}

## Absolute rules

- Change ONLY the flagged lines below. Preserve every other line exactly.
- Do NOT delete content or drop any requirement. Keep the same meaning; only the framing
  changes from "this was changed/updated/previously X" to a plain present-tense statement
  of the design.
- Do NOT use history/changelog wording (previously, was updated, we fixed, changed from,
  addresses issue, per the review, changelog, …). State each fact as if it were always the
  plan.
- Do NOT commit; leave the edited file in the working tree. The campaign delivers it.

> A single changelog slip must not discard an otherwise-complete apply, which is why this
> is a bounded repair pass rather than a fatal lint. It is bounded because a model that
> will not comply after two passes will not comply after ten.

## Flagged lines (rephrase each in place)

{{FLAGGED_LINES}}
