You are running Phase 5 milestone planning for a product whose premise the user has
confirmed on a mockup and whose features the user has prioritized.

## The product

{{PROJECT_DESCRIPTION}}

## The agreed mockup

The user was shown the mockup at `{{MOCKUP_PATH}}` first, before any research was
finished, and answered: {{MOCKUP_VERDICT}}.

## Prioritized features

The user marked these as needed in the first release:

{{PRIORITIZED_FEATURES}}

Everything else the research found:

{{OTHER_FEATURES}}

## The durable design workspace

The early questions were asked with throwaway HTML. Now that the design is mostly clear,
the plan must give it somewhere to accumulate: an early milestone stands up a durable design
workspace — Storybook, the IsoNim editor, or the component-isolation environment the
project's stack already uses — whose first stories reproduce the agreed mockup with
hardcoded view-model state, and later milestones add a story for every screen they build.
Do not drop these mockups from the plan.

## Output

Write the plan to `{{OUTPUT_PATH}}` as a milestones file (`* Document`, `* Introduction`,
`* Milestones`, one `** M<N>: <name>` heading per milestone with its deliverables).
