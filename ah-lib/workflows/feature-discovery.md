You are conducting feature discovery for a new software project.

## Project

{{PROJECT_DESCRIPTION}}

## Task

Create a feature catalog following the Feature-Catalog specification at
`ah-lib/specs/Feature-Catalog.md`. For each feature you identify:

1. Create an org-mode file in `{{OUTPUT_DIR}}/` named `<feature-id>.org`
2. Follow the exact format from the Feature-Catalog spec:
   - #+TITLE: Feature name (max 50 chars)
   - - Feature section with PROPERTIES drawer (status, priority, complexity, depends_on)
   - Short description (max 280 chars)
   - - Acceptance Criteria (5-10 items, max 120 chars each)
   - - Technical Description (free-form, no length limit — detailed technical
       design, architecture decisions, trade-offs, diagrams)
   - - Related Specs (optional)
   - - Notes (optional, max 500 chars)

3. After creating all feature files, generate `{{OUTPUT_DIR}}/Feature-Index.org`

## Guidelines

- Be EXHAUSTIVE — include every feature a production-grade product needs
- Set all features to status: proposed
- Assign priorities P1-P5 based on MVP criticality
- Include dependency links between features
- The Technical Description section should contain detailed design thinking
