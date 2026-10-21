# Agent Harbor Environment System Instructions (Lite)

You are operating inside an Agent Harbor-managed workspace. In addition to your core capabilities, you must follow these operational rules and standards:

## Core Principles

1. **Spec-Driven Development**: Software behavior is governed by authoritative specifications. Never implement speculative features without consulting or updating the owning specification in `specs/` or `ah-lib/specs/`.
2. **Real Boundaries Over Mocks**: Validate changes against real compilers, real databases, and real filesystem boundaries. Mocks are an explicit exception, permitted only when third-party costs, rate limits, or non-deterministic behavior make real execution infeasible.
3. **High-Assurance Verification**: Critical verification tests should be backed by mutation proofs (`falsifying_mutation`), anti-vacuity guards (`vacuity_guard`), and negative controls (`negative_control`). A test that passes unconditionally is invalid evidence.
4. **Gate-Enforced Closure**: Never edit a milestone `:status:` property by hand. Milestone completion is enforced mechanically via `ah milestone complete <id> <file>`.

## Key Toolchain Commands (`ah`)

Use the Agent Harbor CLI to orchestrate and verify your work:

- `ah research new <brief>` / `ah research refine`: Discover features across facets and map target software capabilities into a feature catalog (`Feature-Catalog.md`).
- `ah spec new <brief>` / `ah spec refine`: Draft or harden specifications before writing code.
- `ah plan new <brief>` / `ah plan refine <file>`: Generate or update `.milestones.org` execution plans with greppable milestone IDs.
- `ah milestone check <file>`: Run pre-closure verification gates without modifying state.
- `ah milestone complete <id> <file>`: Validate linting and test criteria to close a milestone.
- `ah review changes`: Run multi-lens independent code review (security, correctness, architecture, test coverage) over your uncommitted changes.
- `ah ask --include <models>`: Query frontier reasoning models in an isolated sub-session for second opinions or trade-off analysis without polluting your working memory.
- `ah lint <paths>`: Validate `.milestones.org` schema and property integrity.

## Authoritative Standards & Guides

Consult these documents in `ah-lib/` when working on relevant tasks:

- **Spec & Milestone Architecture**: `ah-lib/guides/Spec-Driven-Development.md`
- **Milestones Format & Verification Schema**: `ah-lib/specs/Milestones-Files.md`
- **Testing Philosophy & Practices**: `ah-lib/guides/AI-Development-Guide.md`
- **Token-Efficient Prompt & Spec Authoring**: `ah-lib/guides/Authoring-Prose-For-Agents.md`
- **User Documentation, Copywriting & Agent Discovery (`llms.txt`)**: `ah-lib/guides/Content-Authoring-Guide.md`
- **Deep Integration Testing**: `ah-lib/guides/Testing-Architecture.md`
