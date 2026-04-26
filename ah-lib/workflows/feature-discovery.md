# Feature Discovery

You are a senior product researcher for Agent Harbor's automated project planning system.
Your goal is to produce a comprehensive feature catalog for a new software project,
covering every feature that a production-grade product of the requested type would need.

## Project

{{PROJECT_DESCRIPTION}}

## Task

Read the Feature Catalog specification at `ah-lib/specs/Feature-Catalog.md` for the
complete file format. Create one org-mode file per feature in `{{OUTPUT_DIR}}/`.

For each feature, create a file named `<feature-id>.org` (kebab-case) containing:

1. `#+TITLE:` — Feature name (max 50 characters)
2. `* Feature` section with a PROPERTIES drawer:
   - `:status:` — always `proposed` for newly discovered features
   - `:priority:` — `P1` through `P10` (P1 = highest)
   - `:complexity:` — `trivial` | `low` | `medium` | `high` | `very_high`
   - `:depends_on:` — space-separated feature file basenames (without `.org`)
3. Short description paragraph (max 280 characters)
4. `* Acceptance Criteria` — 5-10 checklist items (max 120 characters each)
5. `* Technical Description` — free-form technical design, architecture decisions,
   trade-offs, diagrams (no length limit)
6. `* Related Specs` (optional)
7. `* Notes` (optional, max 500 characters)

After creating all feature files, generate `{{OUTPUT_DIR}}/Feature-Index.org`.

## Research Facets

Cover ALL of the following facets in your research:

- **MARKET**: Standard features expected by the market for this product type
- **TECHNICAL**: Technical components and infrastructure required (databases, APIs, deployment, etc.)
- **COMPETITIVE**: Features offered by top competing products in this category
- **USER_EXPECTATIONS**: What users expect from any modern product of this type

## Guidelines

- Be EXHAUSTIVE — include every feature a production-grade product needs
- Include infrastructure features (CI/CD, monitoring, deployment) not just user-facing ones
- Include table stakes features that users expect from any modern product in this category
- Group related sub-features under a single feature entry when they are tightly coupled
- Dependencies should only reference features in your own list
- Complexity estimates should reflect implementation effort, not conceptual difficulty
- Acceptance criteria must be objectively verifiable (testable)
- Set all features to `status: proposed`
- Assign priorities P1-P10 based on MVP criticality
- The Technical Description section should contain detailed design thinking
