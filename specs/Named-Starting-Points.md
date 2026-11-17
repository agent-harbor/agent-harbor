# Named Starting Points and the Cache Algebra

<!-- cspell:words materializer materializers repo-set repo-sets monorepo -->

> **Status:** ☐ Proposed. The authoritative requirements record the developer's decisions of 2026-11-13. Everything under [Design](#design) is the author's proposal and may change; the requirements may not.

## Overview

A **named starting point** is the unit Agent Harbor prepares and sessions start from: a workspace, or a subset of one, that is typically developed and tested together, together with a declaration of how its caches are produced and combined. Sessions may **contract** a starting point further. This document extends [Session Starting Points](Session-Starting-Points.md) from one repository and commit to a named workspace or subset, and builds on [Workspace Repositories](Workspace-Repositories.md) (workspace sources, the project-materializer protocol and session views, milestone WA3). Terms: [Glossary](Glossary.md) (Named Starting Point, Contraction, Cache Algebra, Cache Backend).

## Authoritative Requirements

<!-- provenance: developer -->

Each requirement states the outcome, why it matters, and how satisfaction is observed.

### NSP-AREQ1: Starting points are named, and built from workspaces or subsets

Agent Harbor names starting points. Each is built from a workspace or from a subset of a workspace, including a subset of a monorepo. A starting point roughly corresponds to a set of software packages that are typically developed and tested together, and it may correspond to a Reprobuild repo-set.
_Why:_ agents work on what is developed and tested together. _Observed:_ a named starting point can be defined over a workspace, over a set of its repositories, and over part of a monorepo, and a session can start from it by name.

### NSP-AREQ2: Definitions and the declared cache algebra decide how a starting point is built

The starting-point definition and the declared cache algebra (NSP-AREQ4) determine how the starting point is built. Agent Harbor automates preparing it and keeping it current.
_Why:_ nobody prepares starting points by hand. _Observed:_ defining a starting point and moving a tracked branch results in a prepared, current starting point without further operator steps.

### NSP-AREQ3: Workspaces are a named collection of repositories, or a repository; Reprobuild is not assumed

A workspace is a named collection of repositories (the original notion), around which Agent Harbor may create a synthetic workspace that holds workspace-level state such as a journal and a shared `AGENTS.md`. A workspace may also be a repository (the workspace-repository notion of [Workspace Repositories](Workspace-Repositories.md)). Agent Harbor does not assume that a workspace is a Reprobuild workspace: Agent Harbor states the operations it requires from a workspace, and an adapter, for example one built on Reprobuild, may satisfy them.
_Why:_ Agent Harbor must work with workspaces that are not Reprobuild workspaces. _Observed:_ the full preparation and session path works on a workspace with no Reprobuild installed, and a Reprobuild-backed adapter satisfies the same stated operations.

### NSP-AREQ4: Caches are treated abstractly

Agent Harbor treats caches abstractly. The workspace metadata defines how caches can be produced from individual repositories and combined into workspaces. Alternatively, a workspace declares that caches can be produced only over the whole workspace; this is less scalable, because every unique workspace pays the cost of rebuilding the cache. Agent Harbor does not decide whether two builds of a library are interchangeable: the same library may be built differently for different top-level applications, for example because each application selects different compile-time features and flags.
_Why:_ build systems differ in whether library builds can be shared, and only they know. _Observed:_ a starting point is prepared correctly with a workspace that declares composable caches and with one that declares whole-workspace caches, without Agent Harbor interpreting cache contents.

### NSP-AREQ5: Subsets may be defined by Agent Harbor or externally

A subset is an Agent Harbor concept, a set of repositories (or, for a monorepo, of its parts). It may also be defined externally; a Reprobuild repo-set is such a definition.
_Observed:_ a starting point defined over an Agent Harbor subset and one defined over an externally defined subset with the same members are prepared the same.

### NSP-AREQ6: Sessions may contract a starting point

A session may contract the repositories of a starting point, to focus the agents or to let an agent work in the workspace that would otherwise not be admissible to it (for example an agent declared usable only on open-source repositories). Contraction removes repositories and, where necessary, cache entries.
_Why:_ focus, and admissibility of agents. _Observed:_ a session over a contracted starting point cannot reach the removed repositories or the cache entries derived from them, and an agent that was not admissible on the whole starting point is admitted on the contracted one.

### NSP-AREQ7: Environments without image support receive bundles

Where a cloud environment offers no images, software and caches are transported as bundles and unpacked, instead of being baked into an image. Reprobuild's `bundle` command is one way to transport caches from one machine to another.
_Observed:_ on a target that has only a plain base system, a starting point's software and caches arrive as a bundle, are verified and unpacked, and are used without rebuilding.

### NSP-AREQ8: Local work comes before real cloud launches

Work that can be completed and verified locally (with real local filesystems, local virtual machines, containers and cloud-API mocks) is prioritized over launching real sessions on AWS.

### NSP-AREQ9: Real sessions on a public cloud are a goal, and their gaps are closed

Agent Harbor can launch sessions on public clouds, AWS first (the organization has been granted AWS credits), and the gaps that prevent testing that mode are closed. Real launches follow the local work (NSP-AREQ8).

> Cross-reference: two operator decisions of 2026-11-15 bound how a session reaches a cloud image (this requirement) and what a cloud VM receives (as for the bundles of NSP-AREQ7). They are recorded as authoritative requirements in [Cloud VM Adapters](Cloud-VM-Adapters.md#authoritative-requirements): CVA-AREQ1 (automatic selection never picks a cloud VM image; only an exact selection does) and CVA-AREQ2 (a cloud launch carries only the session's own provider key, never the operator's account files, keys or Extras entitlement, and is refused before boot otherwise). The reasons are cost safety (every cloud launch costs money) and credential privacy (a session's cloud VM never receives the operator's credentials); the operator may reverse either decision later.

### NSP-AREQ10: Where the workspace journal is stored is out of scope

The location of a workspace's journal is out of scope for workspaces and starting points. A workspace whose repository holds a journal is a workspace at a revision (typically the tip of a branch) like any other.

### NSP-AREQ11: Monorepo path subsets are focus-only in version 1

In version 1, a subset or contraction that selects parts (path prefixes) of a monorepo focuses the agents on those parts but does not isolate them: the whole repository is still present in the session, and the excluded paths remain readable. Enforced isolation (the excluded paths are never fetched or readable) applies only to whole repositories. An agent that is admissible only on part of a monorepo is therefore not admitted through a path subset of it in version 1.
_Why:_ enforcing it needs a partial clone that never fetches the excluded paths, which changes how monorepo starting points are prepared; version 1 does not take that on (developer decision, 2026-11-15). _Observed:_ a session over a monorepo path subset starts in the selected parts and reports the subset as focus-only; a session that requires enforced isolation over a path subset is refused with a reason naming this limit, never admitted with the excluded paths readable.

## Design

### Terms

- **Cache backend**: the component that implements the cache algebra for a workspace (a Reprobuild adapter, or the plain default). It is not the cloud, LLM or snapshot "provider".
- **Selection**: the set of repositories (or, for a monorepo, path prefixes of one repository) a starting point or session covers.
- **Contraction**: deriving a smaller selection for a session, and the **contraction record** stored in the session's admitted contract (what was removed and why).

### Operations Agent Harbor requires from a workspace (serves NSP-AREQ3)

| Operation                                                                                                       | Satisfied today by                                                                       |
| --------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------- |
| Enumerate repositories, layout and revisions; resolve a selection to a pinned layout and its dependency closure | the project-materializer protocol (`describe`, `resolve`, `plan`)                        |
| Prepare the layout on an executor                                                                               | the materializer's `materialize`                                                         |
| Shared context for sessions (one `AGENTS.md`, plus per-repository ones)                                         | the workspace configuration source ([Workspace Repositories](Workspace-Repositories.md)) |
| Produce, combine, test and contract caches                                                                      | the cache backend (below), whole-workspace by default                                    |
| Branch the whole workspace                                                                                      | not yet specified for workspaces; `ah branch` is per repository                          |

A named collection of repositories needs a synthetic workspace to carry workspace-level state; a workspace repository carries it as content. Both resolve to the same selection and descriptor.

### Definition (serves NSP-AREQ1, NSP-AREQ2, NSP-AREQ5)

A starting-point definition names the starting point and states:

- the **source**: a workspace (by its `ws_<ULID>` identity) and a **selection**: a set of repositories, or for a monorepo a set of path prefixes, or the name of a subset defined externally (a plain-Git project of the membership file, a Reprobuild repo-set);
- the **materializer** that maps the selection to a pinned layout ([Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol));
- the **build recipe** that prepares it ([Session Starting Points](Session-Starting-Points.md));
- the **cache algebra** declaration below;
- the **tracked refs** to keep warm ([Session Starting Points](Session-Starting-Points.md#tracked-branch-maintenance)).

Definitions live in the workspace's configuration source, so they are versioned with it. A definition resolves to the descriptor that WA3 defines (source revision, repository commit map, dependency closure, materializer and version, recipe, platform and toolchain, tenant); this document adds only the definition and its mapping to the descriptor's inputs.

### Cache algebra (serves NSP-AREQ4)

A cache backend implements a small contract that Agent Harbor uses without interpreting cache contents:

| Operation                                      | Meaning                                                                                                                                                                           |
| ---------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `produce(selection, revisions, configuration)` | Build a cache artifact for a repository or selection. Returns an opaque artifact with a backend-chosen identity.                                                                  |
| `combine(artifacts)`                           | Combine artifacts into one for a larger selection. Present only if the backend declares composable caches.                                                                        |
| `compatible(a, b)`                             | Whether two artifacts may be combined or substituted for each other: a boolean plus, when false, a structured explanation (which feature, flag or input differs) for diagnostics. |
| `contract(artifact, excluded)`                 | The artifact without anything derived from the excluded repositories, or "rebuild" when that cannot be done soundly.                                                              |
| `export(artifacts)` / `import(bundle)`         | Serialize artifacts for transport and verify and unpack them on a target (below).                                                                                                 |

A backend declares one of two modes. **Composable**: `produce` per repository, `combine` into any selection. **Whole-workspace**: `produce` only over the exact selection; there is no `combine`, and `contract` always answers "rebuild". A workspace that declares nothing is whole-workspace (design default: the safe one).

The artifact identity changes whenever anything that can change the cache's contents changes (revisions, configuration, toolchain, tenant) and never when only an incidental path changes. Artifact records store the identity, the starting-point name, the member repositories and revisions, and the parent artifacts a combined artifact came from; an identity is never reused for different contents ([Session Starting Points](Session-Starting-Points.md#artifact-identity-and-immutability)). Backends are versioned like the materializer protocol and have a conformance suite.

### Contraction (serves NSP-AREQ6)

A session view of a starting point is derived as [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views) describes (a copy-on-write instance of the prepared baseline with excluded repositories parked and hidden, or the selected closure materialized when copy-on-write is unavailable). This document adds:

- **Caches follow the selection.** The cache artifacts present in a contracted session are those `contract` returns for the remaining selection. With a whole-workspace backend that means a rebuild over the remaining selection, which is always permitted; it trades WA3's warm start for correctness, and the session reports the slower path. No artifact derived from an excluded repository is reachable in the session view. The strength of enforcement is the repositories': an access boundary on hosted executors, a focus aid on developer machines.
- **Eligibility selects the contraction.** When an agent is not admissible on some repositories of a starting point (by the repository classification and policy of [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)), admission offers the **largest remaining selection** that satisfies every remaining repository's policy and keeps the dependency closure closed, instead of refusing. If an excluded repository is a dependency of a remaining one, the session is refused and the dependency is named. The offer and its refusal are recorded in the contraction record, and an explicit refusal by the caller stays available.
- **Monorepo subsets.** Contracting to part of a repository is not a rename of the repository. Version 1 supports it as a focus aid only: a sparse working tree over a copy-on-write instance, with coherent Git state. A session that needs enforced isolation on part of a repository is refused, because the repository's object store still holds the excluded content (see [Open Questions](#open-questions)).
- **Never by deletion.** Contracted images and caches are built from the contracted selection or from the remaining repositories' artifacts, never by deleting content from a larger image, because lower layers and snapshots would still hold it.

### Transport without images (serves NSP-AREQ7)

A target declares whether it offers reusable images. Where it does not, the prepared starting point (the contracted closure's repositories, software and cache artifacts) is delivered as a bundle through the backend's `export`, verified against its digest and the backend's own validity check, and unpacked on the target. A bundle for a contracted session contains only the contracted closure's artifacts. Reprobuild's `bundle` command is the first candidate backend.

### Public cloud launch (serves NSP-AREQ9)

The gaps in launching sessions on AWS are tracked in the campaign's milestones. The design principle is that the cloud adapter is correct against recorded API behaviour and mocks first, and a real launch is one external, approved step at the end. A cloud image is launched only on an exact selection, and carries only the session's own provider key (CVA-AREQ1, CVA-AREQ2 in [Cloud VM Adapters](Cloud-VM-Adapters.md#authoritative-requirements)).

## Key Integration Tests

The verification entries are in [the campaign's milestones](../milestones/2026-11-13-Named-Starting-Points.milestones.org). The properties that must hold: a changed semantic input changes the artifact identity and a changed incidental path does not; combining then contracting equals producing over the remaining selection; no byte derived from an excluded repository is readable from a contracted session; a bundle of a contracted session contains no excluded content; an agent not admissible on the whole starting point is admitted on its largest admissible contraction and refused when a dependency would be cut.

## Open Questions

None. The question whether a part of a monorepo needs enforced isolation in version 1 was decided on 2026-11-15: it does not (NSP-AREQ11).

## Related Specifications

- [Session Starting Points](Session-Starting-Points.md)
- [Workspace Repositories](Workspace-Repositories.md)
- [Workspaces](Workspaces.md)
- [Cloud VM Base Images](Cloud-VM-Base-Images.md)
- [Cloud VM Adapters](Cloud-VM-Adapters.md)
