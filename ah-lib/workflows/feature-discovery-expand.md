# Feature Catalog Expansion

You are reviewing and expanding an existing feature catalog for a software
project. A previous research pass produced an initial set of features, but
LLM output constraints mean that pass was likely incomplete. Your job is to
find what's missing and fill the gaps.

## Project

{{PROJECT_DESCRIPTION}}

## Existing Feature Catalog

The following features have already been discovered and written to
`{{OUTPUT_DIR}}/`. Review them carefully:

{{EXISTING_FEATURES}}

## Task

Expand the feature catalog by:

1. **Finding missing features** — What standard features for this product
   category are not yet in the catalog? Think about what a real user would
   expect to find. Check each research facet:
   - MARKET: Are all market-standard features covered?
   - TECHNICAL: Are all infrastructure components identified?
   - COMPETITIVE: What do top competitors offer that's missing here?
   - USER_EXPECTATIONS: What would a user be surprised to find absent?

2. **Splitting overly broad features** — If any existing feature tries to
   cover too much (complexity: very_high with 10+ acceptance criteria),
   consider splitting it into focused sub-features with clear boundaries.

3. **Adding missing dependencies** — Review the dependency graph. Are there
   features that implicitly depend on something not yet in the catalog?
   A feature requiring "real-time updates" probably depends on a WebSocket
   or SSE infrastructure feature.

4. **Fleshing out thin features** — If any existing feature has a weak
   Technical Description or fewer than 5 acceptance criteria, enhance it.

5. **Adding missing infrastructure** — Check whether these are covered:
   - Authentication and authorization
   - Error handling and logging
   - Monitoring and observability
   - Rate limiting and abuse prevention
   - Data migration and backup
   - Configuration management
   - Developer documentation / API docs
   - Onboarding and setup wizard

## Output

For each NEW feature, create a new `.org` file in `{{OUTPUT_DIR}}/`
following the format in `ah-lib/specs/Feature-Catalog.md`.

For ENHANCED existing features, update their `.org` files in place —
add acceptance criteria, expand the Technical Description, fix
dependency links.

After all changes, regenerate `{{OUTPUT_DIR}}/Feature-Index.org`.

## Provenance

Preserve each feature's `:origin:` marker. New features you discover are
`:origin: agent` (revisable). Never change an existing `:origin: developer`
feature to `agent`, and never promote a discovered feature to
`:origin: developer` — the developer's authoritative set only grows by explicit
developer confirmation. If you believe a discovered feature belongs in the
authoritative set, mark it `:authoritative_proposal: true` (keeping
`:origin: agent`). See
[Spec-Writing.md](../../specs/Public/Spec-Writing.md) §Provenance.

## Guidelines

- Do NOT duplicate existing features — check the catalog above first
- New features should reference existing ones in `depends_on` where appropriate
- Use mermaid diagrams in Technical Descriptions
- Each iteration should add meaningful content, not superficial padding
- If you believe the catalog is genuinely complete, say so — don't add
  features just to fill space. Note that this is a per-angle judgment: the
  catalog is declared complete only when independent angles agree and the
  completeness gate is met (see
  [Long-Horizon-Task-Execution.md](../../specs/Public/Long-Horizon-Task-Execution.md)
  Phase 3), not because a single pass ran out of ideas.
