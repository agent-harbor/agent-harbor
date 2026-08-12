# Workflow Prompt Templates

Every prompt an Agent Harbor loop sends to an agent lives here, not in the loop code. That
is what makes them overridable: `--ah-lib-overlay <dir>` shadows any file below with your
own copy, and `--ah-lib <dir>` replaces the tree wholesale. Retuning how reviewers grade, or
how strict the apply step is, never requires rebuilding `ah`.

## Two template shapes

**Whole-file templates** — the entire file is the prompt, with `{{PLACEHOLDER}}` variables
substituted before it is sent. Most templates are this shape.

**Driver playbooks** — a documented file whose prompt is the fenced block under `## Prompt`,
with `${variable}` substitution and a `## Variables` section. Used for the two long-lived
agentic driver prompts (`subagent-milestone-execution.md`,
`subagent-spec-refinement.md`).

A placeholder that is still present after substitution is a hard error, not a warning: a
prompt reaching an agent with a literal `{{OUTPUT_PATH}}` in it produces confidently wrong
work. If you override a template, keep every placeholder the loop supplies — you may
reposition or repeat one, but dropping one it depends on will surface as an unused variable
rather than a silent behaviour change.

## Generation

| Template                      | Variables                                                                   |
| ----------------------------- | --------------------------------------------------------------------------- |
| `spec-generation.md`          | `PROJECT_DESCRIPTION`, `FEATURE_CONTEXT`                                    |
| `milestone-planning.md`       | `PROJECT_DESCRIPTION`, `FEATURE_CONTEXT`, `SPEC_CONTEXT`, `MILESTONE_COUNT` |
| `feature-discovery.md`        | `PROJECT_DESCRIPTION`, `OUTPUT_DIR`                                         |
| `feature-discovery-expand.md` | `PROJECT_DESCRIPTION`, `OUTPUT_DIR`, `EXISTING_FEATURES`                    |
| `fragments/write-output.md`   | `OUTPUT_DESCRIPTION`, `OUTPUT_PATH`                                         |

## Specification refinement (`ah spec refine` / `consolidate`)

One round is bundle → review → triage → apply → consolidate; see
[`specs/Public/Spec-Writing.md`](../../specs/Public/Spec-Writing.md).

| Template                                    | Variables                                                                      |
| ------------------------------------------- | ------------------------------------------------------------------------------ |
| `spec-refinement/external-design-review.md` | `REVIEWER_PERSONA`, `BUNDLE_PATH`, `OUTPUT_PATH`, `GUIDANCE`                   |
| `spec-refinement/frame-challenge.md`        | `BUNDLE_PATH`, `OUTPUT_PATH`                                                   |
| `spec-refinement/unprimed-triage.md`        | `BUNDLE_PATH`, `REVIEW_PATHS`, `OUTPUT_PATH`, `SUMMARY_PATH`                   |
| `spec-refinement/apply-findings.md`         | `FINDINGS_PATH`, `GUIDANCE`                                                    |
| `spec-refinement/consolidation.md`          | `SUBSYSTEM`, `BUNDLE_PATH`, `OUTPUT_PATH`                                      |
| `spec-refinement/manager-heartbeat.md`      | `PROJECT_NAME`, `SUBSYSTEM`, `ROUND_HISTORY`, `REVIEWER_LENSES`, `OUTPUT_PATH` |

The JSON artifacts these prompts require are not decoration — `unprimed-triage.md`'s
`accepted` count, `frame-challenge.md`'s `openChallenges` length, and
`consolidation.md`'s `contradictionsIntroduced` are three of the four signals the
convergence gate reads. An override that drops one of those output contracts will stall the
campaign at "no readable result".

## Milestone execution (`ah implement --loop=rigid`)

| Template                                | Variables                                                      |
| --------------------------------------- | -------------------------------------------------------------- |
| `milestone-execution/implementation.md` | `MILESTONE_ID`, `MILESTONE_NAME`, `MILESTONE_FILE`, `GUIDANCE` |
| `milestone-execution/coordination.md`   | `MILESTONE_ID`, `MILESTONE_FILE`                               |
| `milestone-execution/review.md`         | `MILESTONE_ID`, `MILESTONE_FILE`, `REVIEW_LENS`, `OUTPUT_PATH` |
| `milestone-execution/supervision.md`    | `MILESTONE_ID`, `REVIEW_PATHS`, `OUTPUT_PATH`                  |

## Design (`ah design`)

The four step templates are shared across every design target; what differs per target lives
in `design/targets/<target>/`. Adding a target therefore takes three markdown files — a
Manager playbook under `agents/manager/design/`, plus `guardrails.md` and `finalization.md`
here — and no code change. Targets without their own directory fall back to
`design/targets/default/`.

| Template             | Variables                                                                                     |
| -------------------- | --------------------------------------------------------------------------------------------- |
| `design/explore.md`  | `TARGET`, `BRIEF`, `STYLE`, `CONCEPT_DIR`, `REQUIRED_ARTIFACTS`, `GUARDRAILS`                 |
| `design/review.md`   | `TARGET`, `BRIEF`, `STYLE`, `ROUND`, `THRESHOLD`, `PREVIEW_PATH`, `OUTPUT_PATH`, `GUARDRAILS` |
| `design/refine.md`   | `TARGET`, `STYLE`, `CONCEPT_DIR`, `SCORE`, `THRESHOLD`, `FINDINGS`, `GUARDRAILS`              |
| `design/finalize.md` | `TARGET`, `BRIEF`, `STYLE`, `CONCEPT_DIR`, `FINALIZATION`                                     |
| `design/campaign.md` | `PLAYBOOK`, `BRIEF`, `CONTENT_DIR`, `REQUIRED_ARTIFACTS`, `PREVIEW_ENTRY`, `AGENTS`, `SKILL`  |

`design/targets/<target>/guardrails.md` and `finalization.md` take no variables; they are
included verbatim as `{{GUARDRAILS}}` and `{{FINALIZATION}}`.
