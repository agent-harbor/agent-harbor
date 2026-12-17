# Agent Harbor Specifications and Engineering Guidelines

This directory contains the authoritative specifications for the Agent Harbor system.

The core architecture, processes, executables, long-lived services, and extensibility traits are exhaustively documented in the authoritative architecture reference:
👉 **[Component Architecture](../docs/Component-Architecture.md)**

For high-level conceptual background, see the [Product One-Pager](../docs/Product-One-Pager.md).

## Repository Organization

The repository follows a structured separation between specifications, execution ledgers, contributor guides, and research:

- **`specs/`**: Authoritative specifications defining system behaviors, protocols, CLI interfaces, and data models. Specifications are living documents that reflect current production reality and approved future capabilities.
- **`milestones/`**: Machine-parseable execution ledgers (`.plan.org` and `.milestones.org`) tracking granular tasks, verification criteria, and implementation progress across sessions.
- **`docs/`**: Contributor documentation, architecture overviews (such as [Component-Architecture.md](../docs/Component-Architecture.md)), and operator guides.
- **`docs/research/`**: Exploratory research, proof-of-concept write-ups, and background investigations.
- **`ah-lib/`**: Reusable shared schemas, templates, and Spec-Driven Development guides (such as [Spec-Driven-Development.md](../ah-lib/guides/Spec-Driven-Development.md)).

## Planning the Implementation and Tracking Progress

Implementation work in Agent Harbor follows Spec-Driven Development. Work is broken down into granular milestones, each backed by explicit verification criteria and automated integration tests.

### Milestone and Plan Files

Milestone and plan files track implementation progress and coordinate work between agents and human contributors. All milestone tracking files are maintained in the `milestones/` directory and **MUST use Emacs Org-mode format** (`.milestones.org` or `.plan.org`) for strict structure and machine parseability.

When starting a new initiative or milestone tracking effort, create a `.plan.org` file in `milestones/` following the template and structure defined in [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md). Use `.milestones.org` for documents following the milestone-file spec format.

**Full specification:** See [Milestones-Files.md](../ah-lib/specs/Milestones-Files.md) for the complete milestone file specification, including:

- Document structure and mandatory properties
- Session update patterns (agents MUST update milestone/plan files at session end)
- Test name requirements (greppable, unique, prefixed)
- Linting rules and validation
- Example complete milestone file

### Key Principles

1. **Granular milestones**: Break work into small, testable tasks
2. **Automated verification**: Every deliverable must have automated tests
3. **Session discipline**: Every agent session MUST end by updating the canonical Org plan in `milestones/`
4. **No deviation**: When blocked, document the problem rather than changing goals
5. **Test-first planning**: Define verification criteria before implementation

### When Tasks Are Difficult

When a task proves difficult to complete according to the plan, you should NEVER deviate significantly from the original goal. Instead, you must:

1. Update the milestone's Outstanding Tasks with what was tried
2. Create a detailed problem report if the issue is complex
3. Update the `next_steps` property with recommended approach
4. Set milestone status to `blocked` if unable to proceed

These reports will be forwarded to senior developers and management who may adjust the plan in response. The reports should describe the context of the problem in extreme detail as they may be shared with online AI agents who are not familiar with our project.

### Integration with Long-Horizon Task Execution

Plan and milestone files are the primary coordination mechanism for the [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) supervisor agent. The supervisor:

1. Reads the Org plan to understand current state
2. Launches implementation agents to work on the next milestone
3. Reviews Org plan updates at session boundaries
4. Decides whether to continue, review, or escalate

### Testing Strategy

It is critical that tasks are granular and verified with automated tests. Prefer integration tests over unit tests, testing across real filesystem, process, and network boundaries.

All implementation plans and testing strategies should identify parallel development tracks where applicable. Implement reusable Rust crates with clean boundaries that can be tested in isolation, then integrate them into system daemons and CLI tools.

## Specs Maintenance

- Before committing any change to the `specs/` folder, run `just lint-specs` from the project root. This performs Markdown linting, link checking, spell checking, prose/style linting, and Mermaid diagram validation.

If the pre-commit hook blocks your commit, run `just lint-specs`, address the reported issues, and commit again.

### Front-end independence (operator, 2026-11-03)

Agent Harbor's specs and plans never reference the specs of a product built on Agent Harbor, nor mechanisms specific to one such front-end. Those products may reference Agent Harbor freely. Agent Harbor owns its contracts, such as its test-run event schema. A front-end's own pieces reach Agent Harbor through extensions: its test runners, recorders, replay hosts and its front-end descriptor.

This repository is internal. Its detailed UI inventories, internal paths, UI strings and captured hub or session data do not go into public repositories, including the public libraries that front-ends build on.

## Mermaid Diagram Guidelines (authoring)

- Use descriptive node IDs (e.g., `are_we_inside_repo`) instead of single letters.
- Quote labels with spaces/parentheses: `["Label (with details)"]`.
- Quote decision nodes that include punctuation: `{"Question?"}`.
- Terminal nodes must have no outgoing edges; name them clearly (e.g., `done`, `exit_error`).
- Close code fences correctly: use proper markdown code fence syntax.

## CLI Documentation Guidelines

### Command Parameter Formatting

When documenting CLI commands with multiple parameters, use the following format to improve readability in Git PRs and general maintainability:

**Good Format:**

```
ah command [OPTIONS] [ARGUMENTS]

DESCRIPTION: The precise user-facing brief description of the command

OPTIONS:
  --option1 <value>           Description of option1
  --option2                   Description of option2
  --long-option-name <type>   Description of long option

ARGUMENTS:
  ARGUMENT1                   Description of required argument
  [ARGUMENT2]                 Description of optional argument
```

**Bad Format (hard to review in PRs):**

```
- `ah command [--option1 <value>] [--option2] [--long-option-name <type>] [argument1] [argument2]`
```

**Benefits of the good format:**

- Each parameter appears on its own line, making diffs cleaner in PRs
- Easier to spot additions, removals, or changes to individual parameters
- Better alignment and readability
- Consistent with standard help screen formatting
- Easier to maintain and update parameter descriptions

**When to use this format:**

- Commands with 3+ parameters
- Complex commands where parameter descriptions are important
- Any command where the single-line format becomes unwieldy

**When single-line format is acceptable:**

- Simple commands with 1-2 parameters
- Commands where brevity is more important than detailed formatting
