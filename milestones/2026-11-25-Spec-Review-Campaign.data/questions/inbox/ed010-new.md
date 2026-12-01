<!-- cspell:ignore PHPREC -->

# New questions (confirm-ed010)

## NQ-1 (from Q-961): does the example-recordings lane also call codetracer's reusable workflow at `@dev`?

`Cross-Repo-CI-Integration.md` § "example-recordings downstream lane" makes codetracer's 40-hex revision both the `@` ref of `example-recordings-downstream.yml` and the default of its `codetracer-revision` input, which Q-961 cited as the alternative to `@dev`. Q-961's answer ("@dev, record resolved commit…") was applied to the eight catalog lanes in § "Reusable lane workflows"; whether it also overturns the example-recordings rule (where the workflow's repository is the consumer the lane pins) is not clear from the answer.

- **Options.** (1) Leave example-recordings pinned: the `@` ref is the consumer revision under test, so pinning it is the tuple, not the gate. (2) Convert it to `@dev` with `lane-revision`/`lane_workflow_revision`, taking codetracer's revision from a pin file as XRC-PHPREC-01 does.
- **Evidence.** Cross-Repo-CI-Integration.md "At which revisions" bullet (codetracer-pm `latest` d50041a67); the lane is not yet pushed (its status note); Q-961 drop text.
