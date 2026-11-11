## Spec-Driven Development

This workspace follows Spec-Driven Development (the `spec-driven-development` practice):

- **Spec-Driven Development**: Software contracts, data models, invariant boundaries, and UI schemas are defined in specifications (`specs/`), not in code comments or milestone task lists. Always consult the governing specification before modifying or implementing code.
- **Living Ground Truth**: When implementation discovers missing or flawed requirements, update the specification first. Specs must describe target reality, never historical narrative.
- **Specs and Milestones Stay Separate**: A specification says what the software is; a `.milestones.org` file says in what order it gets built and how each step is verified. Never record requirements only in a milestone file, and never turn a spec into a task list.
- **Research → Spec → Plan**: Establish a new capability in that order before implementing it: map its features (`ah research new` / `ah research refine`), specify it (`ah spec new` / `ah spec refine`), then plan it (`ah plan new` / `ah plan refine`).

In the execution workflow:

- **Research & Completeness** (when establishing or extending capabilities):
  - Consult `Feature-Catalog.md` or run `ah research refine` to ensure capability completeness before authoring specifications.
- When orienting, before you implement:
  - Read the governing specification in `specs/`.
- Every milestone carries a greppable milestone ID (e.g. `AUTH-M1`); cite it in commits, notes and reviews so the work can be found.

Reference:

- `ah-lib/guides/Spec-Driven-Development.md`: Spec vs milestone separation, wiki organization, glossary conventions, greppable milestone IDs.
