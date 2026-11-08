## Spec-Driven Development

This workspace follows Spec-Driven Development (the `spec-driven-development` practice):

- **Spec-Driven Development**: Software behavior is governed by authoritative specifications. Never implement speculative features without consulting or updating the owning specification in `specs/` or `ah-lib/specs/`.
- **Spec First, Target Reality**: When work uncovers a missing or flawed requirement, update the specification first. Specs describe target reality, never historical narrative; requirements live in specs, never only in a milestone file.
- **Research → Spec → Plan**, in that order:
  - Map the capability's features (`ah research new <brief>` / `ah research refine`).
  - Draft or harden specifications before writing code (`ah spec new <brief>` / `ah spec refine`).
  - Generate or update `.milestones.org` execution plans with greppable milestone IDs (`ah plan new <brief>` / `ah plan refine <file>`).
- **Spec & Milestone Architecture**: `ah-lib/guides/Spec-Driven-Development.md`
