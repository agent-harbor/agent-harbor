# Development with AI Agents — Guide for Planning and Implementation

## Core Principle: Testing Makes Agent Development Possible

Agents develop code much faster than humans, but they produce incorrect code
routinely. The only way to achieve reliable output is strong automated testing
that catches errors immediately. Without tests, agent output cannot be reviewed.

Building elaborate test harnesses is not just acceptable — it's highly desired.
Humans historically under-invested in test infrastructure because they were
constrained by development time. Agents have no such constraint. Invest heavily
in testing.

## Testing Philosophy

### Integration Tests Over Mocks

Prefer integration tests that exercise real components end-to-end. Only mock
components you truly cannot control:

- Third-party APIs with rate limits or costs (LLM providers, payment gateways)
- External services you don't own (GitHub API, email delivery)
- Non-deterministic sources (system clock, random generators)

Do NOT mock:

- Your own database — use a real test database
- Your own HTTP server — spin up a real server in tests
- Your own file system operations — use real temp directories
- Internal service boundaries — test the real integration

### When Mocking IS Appropriate

Explicitly call out each mock and justify why:

- "Mock LLM API because responses are non-deterministic and expensive"
- "Mock system clock because tests need deterministic timestamps"
- "Mock external webhook endpoint because we can't control its availability"

### Incremental Milestones with Verification

Every milestone must include verification that the software works at that point:

- After M0 (project setup): build succeeds, empty test suite passes
- After M1 (data model): database migrations run, schema tests pass
- After M2 (API endpoints): API integration tests verify request/response contracts
- Never: "implement features X, Y, Z" without tests in the same milestone

### Test Infrastructure as a First-Class Deliverable

The FIRST milestone of any project should establish:

1. Reproducible build environment (pinned dependencies, devcontainer or Nix)
2. CI pipeline (even a minimal one)
3. Test runner configuration
4. A single end-to-end test that proves the full stack works

This infrastructure enables all subsequent milestones to be verified.

## Feature Research: Mapping the Target Software

Before authoring formal specifications or milestone execution plans, complex software projects require a dedicated **Feature Research** phase. Jumping directly from a developer brief to specifications creates blind spots: agents optimize for narrow happy-path requirements while missing cross-cutting, security, platform, and failure-mode capabilities.

### Constructing the Feature Map

The research phase systematically explores the problem domain to build an exhaustive **Target Software Feature Map** (maintained under `specs/<project>/features/` and indexed in `Feature-Catalog.md`):

1. **Multi-Facet Discovery**: Fan out research across orthogonal facets:
   - _Functional Capabilities_: Core user workflows, CRUD mechanics, data transforms.
   - _Non-Functional & Operational_: Performance envelopes, concurrency, resource limits, logging/telemetry, rate limiting.
   - _Security & Isolation_: Identity, credential storage, privilege boundaries, attack surfaces, sandbox boundaries.
   - _Platform & Environment_: Operating system differences (Darwin/Linux/Windows), file systems, network reachability.
   - _Failure Modes & Recovery_: Network partitions, crash recovery, graceful degradation, data corruption defenses.
2. **Provenance Tracking**: Distinguish human intent from agent derivation:
   - `:origin: developer`: Authoritative requirements provided by the user. Non-negotiable.
   - `:origin: agent`: Discovered requirements, industry-standard capabilities, or edge-case protections proposed by the AI during exploration.
3. **Completeness as the Convergence Criterion**:
   - While specification converges on **soundness** (consistency and lack of contradiction) and planning converges on **dependency coherence**, research converges on **completeness**.
   - Adversarial research cycles (`ah research refine`) actively probe for unaddressed facets and missing capabilities until the catalog achieves closure.
4. **Transition to Specification**:
   - Accepted features from `Feature-Catalog.md` serve as the direct input to `ah spec new`, guaranteeing that specifications cover the entire product surface area rather than an arbitrary slice.

## Milestone Planning

### Dependencies Matter

Features have dependencies. The milestone plan must respect them:

- Data model before API endpoints
- API endpoints before frontend components
- Authentication before any protected resource
- CI before any deployment milestone

### Parallel Development Tracks

Large projects should have MULTIPLE milestone files for parallel tracks:

- `backend.milestones.org` — API, database, business logic
- `frontend.milestones.org` — UI components, state management
- `infrastructure.milestones.org` — CI/CD, monitoring, deployment
- `master.milestones.org` — orders the individual tracks, defines sync points

### Reproducible Environment First

When applicable, the first step is always:

1. Pin all dependencies (lock files, Nix flakes, devcontainer)
2. Ensure `git clone && build` works on a fresh machine
3. This prevents "works on my machine" issues that waste agent time

## The Agent Harbor Toolchain (`ah` Interface)

Modern agentic development in Agent Harbor relies on specialized CLI sub-commands that govern the lifecycle from requirements to verified implementation. Rather than performing unstructured edits, agents and supervisors use these tools to enforce mechanical boundaries and quality gates:

| Phase                     | `ah` Command                                                                                                      | Role & Agent Usage                                                                                                                                                                                                                                                                                                                                      |
| ------------------------- | ----------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Feature Research**      | `ah research new <brief>`<br>`ah research refine [<facets>]`<br>`ah research consolidate`<br>`ah research status` | Explore feature landscapes and generate the target software **feature map** (`specs/<project>/features/`, `Feature-Catalog.md`). Multi-round fan-out discovers features across market, technical, and user facets to **completeness** convergence. Distinguishes developer requirements (`:origin: developer`) from agent proposals (`:origin: agent`). |
| **Specification**         | `ah spec new <brief>`<br>`ah spec refine [<glob>]`<br>`ah spec status`                                            | Generate and iteratively harden specification suites. `ah spec new` drafts the suite from templates; `ah spec refine` runs multi-round adversarial review to **soundness** convergence.                                                                                                                                                                 |
| **Milestone Planning**    | `ah plan new <brief>`<br>`ah plan refine <file>`<br>`ah plan status`                                              | Create dependency-ordered `.milestones.org` files from specs. Never begin implementation without a plan file carrying greppable milestone IDs (`AUTH-M1`) converged to **milestone-graph coherence**.                                                                                                                                                   |
| **Autonomous Execution**  | `ah implement <file> <milestone>`                                                                                 | Execute deliverables under an outer loop (`--loop=smart`, `--loop=agentic`, `--loop=program`, `--loop=rigid`). The loop coordinates implementer, reviewer, and supervisor turns to **milestone completion**.                                                                                                                                            |
| **Pre-Closure Integrity** | `ah milestone check <file>`                                                                                       | Run integrity gates without flipping milestone status. Verifies that all deliverables are checked `[x]` and verification tests pass.                                                                                                                                                                                                                    |
| **Milestone Closure**     | `ah milestone complete <id> <file>`                                                                               | **The authoritative closure gate.** Runs `ah lint` and verification commands before updating `:status:` to `completed`. Agents must never hand-edit status tags directly.                                                                                                                                                                               |
| **Adversarial Review**    | `ah review changes`<br>`ah review milestone <id>`                                                                 | Dispatch independent reviewer agents (security, correctness, architecture, test coverage) across uncommitted diffs or completed milestones.                                                                                                                                                                                                             |
| **Format Validation**     | `ah lint [<paths>]`                                                                                               | Run static linter over `.milestones.org` files to verify properties (`:complexity:`, `:requires:`), verification blocks, and vacuity guards.                                                                                                                                                                                                            |
| **Frontier Reasoning**    | `ah ask --include <models>`                                                                                       | Query frontier LLMs in an isolated, incognito session with `--deep-think`. Used for second opinions, schema validation, and trade-off analysis without polluting working memory.                                                                                                                                                                        |
| **Subsystem Bundling**    | `ah bundle <subsystem>`                                                                                           | Pack a subsystem's primer (Glossary + Architecture map) and specs into a single token-bounded context for review.                                                                                                                                                                                                                                       |
| **Session Control**       | `ah session list\|prompt\|stop`<br>`ah feedback list\|respond`                                                    | Observe and steer background agent sessions, inspect logs, or answer sessions parked on blocking questions.                                                                                                                                                                                                                                             |

### The Agentic Development Lifecycle

Every feature or refactoring task follows a structured cycle across four convergence domains:

```
┌──────────────────┐      ┌─────────────────┐      ┌─────────────────┐      ┌─────────────────┐
│     RESEARCH     │ ───> │      SPEC       │ ───> │      PLAN       │ ───> │    IMPLEMENT    │
│  ah research new │      │  ah spec new    │      │   ah plan new   │      │  ah implement   │
│ah research refine│      │  ah spec refine │      │  ah plan refine │      │   (--loop=smart)│
│  (Completeness)  │      │   (Soundness)   │      │   (Coherence)   │      │  (Verification) │
└──────────────────┘      └─────────────────┘      └─────────────────┘      └────────┬────────┘
                                                                                     │
┌──────────────────┐                               ┌─────────────────┐               │
│      CLOSE       │ <──────────────────────────── │     REVIEW      │ <─────────────┘
│   ah milestone   │                               │ah review changes│
│     complete     │                               │  (multi-lens)   │
└──────────────────┘                               └─────────────────┘
```

1. **Feature Research & Discovery (`ah research`)**: Discover and map the target software feature landscape before writing formal specifications. Produces a structured feature catalog (`features/`, `Feature-Catalog.md`) tracking provenance (`:origin: developer` vs `:origin: agent`). Runs multi-round discovery across market, user, and technical facets to **completeness** convergence.
2. **Spec First (`ah spec`)**: Translate the feature map into formal specifications (`specs/`) before touching code. For complex subsystems, run `ah spec refine` to eliminate contradictions and ambiguities to **soundness** convergence.
3. **Plan Milestones (`ah plan`)**: Decompose specifications into incremental milestones with greppable IDs and verifiable test commands, converging to **milestone-graph coherence**.
4. **Implement with Verification (`ah implement`)**: Run the implementation loop. Write tests first or concurrently; verify against real compilers and filesystems to reach **milestone completion**.
5. **Adversarial Review (`ah review`)**: Before closing, run independent reviews over the uncommitted working tree to catch subtle regressions.
6. **Gate-Enforced Closure (`ah milestone complete`)**: Conclude work through the boundary gate.

## Code Quality Expectations

### Every Change Must Be Verifiable

- Do not submit a milestone without running all existing tests
- If you add a feature, add a test in the same milestone
- If you fix a bug, add a regression test

### Prefer Small, Reviewable Changes

- Each milestone should change fewer than ~500 lines of production code
- Large milestones indicate missing decomposition
- A human reviewer should be able to understand the diff in under 10 minutes

### Error Handling

- Handle errors explicitly; do not silently swallow failures
- Prefer returning errors over panicking/crashing
- Log enough context that failures can be diagnosed from logs alone

## References

- [Spec-Driven-Development.md](Spec-Driven-Development.md) - Structuring specifications, milestones, and living documentation
- [Authoring-Prose-For-Agents.md](Authoring-Prose-For-Agents.md) - Best practices for writing specifications and instructions for LLM agents
- [Content-Authoring-Guide.md](Content-Authoring-Guide.md) - Universal guide for user-facing documentation, READMEs, technical marketing copy, and `/llms.txt` agent discovery
- [Milestones-Files.md](../specs/Milestones-Files.md) - Format specification for `.milestones.org` files
- [Long-Horizon Task Execution](../../specs/Long-Horizon-Task-Execution.md) - Full specification for autonomous multi-milestone execution
- [Sub-Agent Milestone Execution](../workflows/subagent-milestone-execution.md) - Lightweight sub-agent execution pattern
