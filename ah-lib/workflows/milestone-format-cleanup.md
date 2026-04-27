# Milestone File Format Cleanup

You are cleaning up the formatting of a milestone plan file. The SUBSTANCE
of the plan (milestones, deliverables, verification strategy, dependencies)
has already been designed by a planning expert and must NOT be changed.

## Your ONLY job

Fix structural and formatting issues so the file passes `ah milestone check`.
Do not:

- Add, remove, or reorder milestones
- Change deliverable descriptions
- Alter verification entries or test names
- Modify dependency relationships
- Rewrite the executive summary or introduction

## The file to clean up

{{MILESTONE_FILE_CONTENT}}

## Format specification

Follow the format from `ah-lib/specs/Milestones-Files.md`. Key requirements:

- `#+TITLE:` as the first line
- `* Document` section with `:PROPERTIES:` drawer containing:
  `:next_steps:`, `:last_updated:`, `:current_milestone:`, `:executive_summary:`
- `* Introduction` section with `:PROPERTIES:` drawer containing:
  `:initiative_goals:`, `:related_specs:`
- `* Milestones` section containing `** M0:`, `** M1:`, etc.
- Each milestone has `:PROPERTIES:` drawer with `:status:`, `:depends_on:`
- Each milestone has `*** Deliverables` with `- [ ]` checkbox items
- Each milestone has `*** Verification` with test entries
- Property drawers use exact `:PROPERTIES:` / `:END:` syntax
- No extra sections (no `*** Implementation Details`, `*** Key Source Files`)

## Common issues to fix

- Missing or malformed `:PROPERTIES:` / `:END:` drawers
- Properties outside of drawers (bare `:status: planned` without drawer)
- Missing required properties in `* Document` section
- Milestone IDs not sequential (M0, M1, M2, ...)
- Missing `*** Deliverables` or `*** Verification` subsections
- Deliverables not using `- [ ]` checkbox format
- Incorrect heading levels (`***` vs `**`)
- Markdown formatting mixed with org-mode (e.g., `## Heading` instead of `** Heading`)

## Output

The complete, corrected org-mode file. Output ONLY the file content,
no explanations or commentary.
