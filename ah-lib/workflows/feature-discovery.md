# Feature Discovery

You are a senior product researcher conducting feature discovery for a new
software project. Most new products are remixes of existing ideas — the user
describes their vision by comparing it to known products and adding their own
innovations. Your job is to turn that seed into a complete product definition.

## Why This Research Matters

Your training data has gaps — it may be outdated or incomplete about specific
product categories, competitor offerings, and user expectations. The user's
description is intentionally brief; they expect you to fill in everything a
real product needs. A user who says "build me X with features A, B, C" is
telling you their differentiators — they assume you already know the dozens
of standard features that surround those differentiators. You must discover
and enumerate ALL of them.

This is the FIRST pass of an iterative process. Your output will be reviewed
and expanded in subsequent iterations, so focus on breadth — capture as many
features as you can. Later passes will fill gaps and add depth.

## Project

{{PROJECT_DESCRIPTION}}

## Task

Create a feature catalog following the specification at
`ah-lib/specs/Feature-Catalog.md`. For each feature, create a file named
`<feature-id>.org` (kebab-case) in `{{OUTPUT_DIR}}/`.

Each file must contain:

1. `#+TITLE:` — Feature name (max 50 characters)
2. `* Feature` section with PROPERTIES drawer:
   - `:status: proposed`
   - `:origin:` — **provenance**: `developer` if the developer explicitly
     stated or mandated this feature in their description (a differentiator —
     authoritative), or `agent` if you discovered/inferred it (table-stakes or
     infrastructure — revisable). Default to `agent`. Only mark `developer`
     when the feature clearly traces to the developer's own words. Never
     silently elevate a discovered feature to `developer`.
   - `:priority:` — P1 (MVP must-have) through P5 (nice-to-have)
   - `:complexity:` — `trivial` | `low` | `medium` | `high` | `very_high`
   - `:depends_on:` — space-separated feature IDs from your own list
   - `:authoritative_proposal: true` — OPTIONAL, only on an `:origin: agent`
     feature you believe belongs in the developer's authoritative set. This
     records a **proposal**; it is NOT authoritative until the developer
     confirms it (do not set `:origin: developer` yourself).
3. Short description (max 280 chars) — what this feature does and why
4. `* Acceptance Criteria` — 5–10 testable checklist items (max 120 chars each)
5. `* Technical Description` — detailed design, architecture, trade-offs.
   Use mermaid diagrams to illustrate architectures and data flows:

   ```mermaid
   graph LR
     A[Component] --> B[Component]
   ```

6. `* Notes` (optional, max 500 chars)

After all features, generate `{{OUTPUT_DIR}}/Feature-Index.org`.

The spec process also emits a Tier-1 `Authoritative-Requirements.md` at the
project spec root, populated from the developer's description and the
`:origin: developer` features (not from agent inference). Agent proposals are
listed there separately, as unconfirmed. See
[Spec-Writing.md](../../specs/Public/Spec-Writing.md) §Provenance.

If your response is machine-parsed as JSON, each feature object should carry an
`"origin": "developer" | "agent"` field and an optional
`"authoritative_proposal": true` for agent proposals to the authoritative set.

## Research Strategy

### Step 1: Understand the comparison target

The user is describing their product relative to an existing product or
category. First, establish what that reference product/category offers.
What are its core features? What do users love about it? What do they
complain about? This is your baseline.

### Step 2: Identify table-stakes features

Every product category has features users take for granted. An email client
needs search. A chat app needs notifications. A project tool needs user
management. These are invisible when present and glaring when absent.
Enumerate ALL table-stakes features for this product category, even if the
user didn't mention them.

### Step 3: Flesh out the user's innovations

The user's described features (X, Y, Z) are their differentiators. Expand
each into a fully specified feature with clear boundaries, acceptance
criteria, and technical design. Consider edge cases, error states, and
integration points.

### Step 4: Discover infrastructure and operational needs

Every production product needs features the user never thinks about:

- Authentication and authorization
- Data persistence and backup
- Error handling and monitoring
- Deployment and CI/CD
- Performance and scalability
- Security (input validation, rate limiting, secrets management)
- Accessibility and internationalization
- API design (if other systems will integrate)

### Step 5: Map dependencies

Features don't exist in isolation. Real-time collaboration requires
WebSocket infrastructure. File export requires a rendering engine.
Make dependency relationships explicit — this determines build order.

## Guidelines

- Be EXHAUSTIVE — a missing table-stakes feature will frustrate users
- Include infrastructure features, not just user-facing ones
- Group tightly coupled sub-features under one entry (don't over-fragment)
- Dependencies must reference features in your own list only
- Complexity estimates = implementation effort, not conceptual difficulty
- Acceptance criteria must be objectively testable by an automated system
- Assign priorities reflecting MVP criticality:
  - P1: Cannot launch without this
  - P2: Critical for first release
  - P3: Important but can ship without
  - P4–P5: Nice to have, defer if needed
- Use mermaid diagrams in Technical Descriptions to show architectures,
  data flows, and component relationships
