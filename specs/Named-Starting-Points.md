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

### NSP-AREQ12: On hosted executors, contraction is decided from the server's accounts and lineage

On a hosted executor, admission of a launch from a named starting point decides the contraction from the accounts the session's agent can actually use, as the server or executor determines them (the credentials the executor will release to the session), not from the caller's description of itself. Caller-supplied account labels (`configuredAccounts`) can only narrow that set (they are intersected with it); a caller-declared inherited session (`inheritsFromSession`) can only add history. Neither can widen the view or hide history. The history rule reads the server's own record of the session's lineage (what the session forks from or continues), not only the caller's declaration. Until the executor's credential selection is wired into admission, a hosted launch from a named starting point whose accounts the server cannot determine is refused with a reason, never admitted on the full selection. Developer-machine contraction (focus only) and the client-side enforcement at credential selection of [Execution Profiles](Execution-Profiles.md) § "Admission" (RAR6) are unchanged.
_Why:_ on a hosted executor the contraction is an access boundary, and the view is prepared by the server's executor; a boundary decided from what the caller reports about itself can be widened by any caller that omits or misstates its accounts, or omits the session it inherits (developer decision, 2026-11-20, relayed by the manager). _Observed:_ a hosted launch whose accounts the server cannot determine is refused with a stable diagnostic and nothing is prepared; a caller that reports a permissive account the server does not hold is admitted on the contracted view (or refused), and the excluded repository is unreadable in the session; a fork or continuation the server records of a session that saw an excluded repository is refused by the history rule whether or not the launch declares it.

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

#### Schema (✓ NSP1)

A definition is one `[starting-points.<name>]` table. Its JSON form is defined by [`Schemas/starting-point-definition.v1.schema.json`](Schemas/starting-point-definition.v1.schema.json), with golden documents in `Schemas/starting-point-definition.v1.golden/`; the Rust type is `ah_config_types::starting_point_definitions::StartingPointDefinitionBody`, validated by `ah_named_starting_points::definition`.

```toml
[starting-points.web]
description = "The web application and what it needs"   # optional
materializer = "plain-git"            # a registered materializer id; default plain-git

[starting-points.web.source]
workspace = "ws_01JC0000000000000000000000"   # the workspace whose configuration holds it
repositories = ["app"]                # exactly one of: repositories, paths, subset
# paths = { repository = "mono", prefixes = ["services/api", "libs/core"] }
# subset = "web"                      # a plain-Git project of the membership file

[starting-points.web.recipe]          # optional; empty means a clean clone
commands = [["make", "-j8"]]
environment = { CC = "clang" }
toolchain = { rustc = "1.94.1" }      # identities the recipe's outputs depend on

[starting-points.web.cache]           # optional
mode = "composable"                   # or "whole-workspace" (the default)

[starting-points.web.track]           # optional: repository id -> branches kept warm
app = ["main"]
```

- **Name.** The table key: 1 to 128 letters, digits, `.`, `_` or `-`, starting with a letter or digit. The name is not part of the descriptor: two definitions that differ only in their name resolve to the same descriptor.
- **Source.** `workspace` is a `ws_<ULID>` identity and must be the workspace whose configuration holds the definition; a definition naming another workspace is reported and never resolved, so one workspace's configuration cannot select another's repositories. Exactly one selection form is given; naming two is refused (`two-sources`), and an empty list or name is refused (`empty-selection`).
  - `repositories`: repository ids of the workspace.
  - `paths`: path prefixes of **one** repository (`repository`, `prefixes`). A prefix is relative to that repository's root, `/`-separated, with no empty, `.` or `..` component, no leading `/` and no `.git` component; one that could name a path outside the repository is refused (`path-outside-repository`), and one that names no directory of the repository at the resolved commit is refused when the selection is planned. A path-prefix selection is **focus-only** (NSP-AREQ11): the whole repository is present and the excluded paths stay readable. `paths.isolation` may be written only as `"focus-only"`; `"enforced"` is refused (`enforced-path-isolation`) with a reason naming this limit, because enforced isolation applies to whole repositories only.
  - `subset`: the name of an externally defined subset. The plain Git adapter's projects (`[projects.<name>]` of the membership file) are the first source; the name is looked up in the catalog the materializer's `plan` reports at the resolved revision, so renaming a project in the file changes what the definition resolves to without editing it, and a name the catalog lacks is refused with the available names listed.
- **Materializer.** The id of a registered materializer ([Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol)); an id the registry does not hold is refused (`unknown-materializer`).
- **Recipe.** `commands` (each an argv, run in order), `environment` and `toolchain`. They become the descriptor's recipe and the toolchain of its platform.
- **Cache algebra.** `mode` is `composable` or `whole-workspace`; any other value is refused (`unknown-cache-mode`). Absent, the mode is whole-workspace (the safe default below).
- **Tracked refs.** A map from repository id to branch names, each checked by the rules of the membership file's `track`. Absent, a definition keeps warm the branches the materializer's plan reports as each closure repository's `track`.
- Any other key is refused, naming it. Each refusal names the field it concerns (`source.subset`, `cache.mode`, …) and its reason; a structural error (a wrong type) is reported as a schema violation of that field.

**Where definitions are read.** Definitions are collected from two configuration layers only: the workspace file (the workspace's configuration source, [Workspace Repositories](Workspace-Repositories.md#configuration-source-and-precedence)) and the DB workspace layer. A definition is taken whole from the highest-precedence of those layers that defines its name (the DB workspace layer above the workspace file); its fields are not merged across layers, because a definition decides what is built and a partial override would build something no layer states. A `[starting-points]` table in any other layer (system, user, repository scopes, the environment) is reported and ignored. The REST server reads the DB workspace layer (it has no checkout of the workspace file); the workspace file's definitions are read where the checkout is. Each definition carries whether its layer is trusted: every tier but `Untrusted` is (the DB workspace layer is `Configured`; `config_core` gives an in-tree workspace file the `Untrusted` tier until it is proven to be the enrolled revision). Preparation does not run the recipe of a definition from an untrusted layer (below). Whether a workspace file's definitions may ever run their recipe from a layer that is not the enrolled revision is an open question with the manager (`issues/2026-11-17-the-starting-point-catalog-takes-definitions-from-a-workspace-file-layer-of-any-trust-tier.org`); the implementation takes the safe answer, and the other answer changes one check.

#### Resolution to the descriptor (✓ NSP1)

`ah_named_starting_points::resolve` maps a definition to WA3's descriptor through the materializer's operations, never by reading the membership itself:

1. `describe` gives the materializer's version (and, for a path-prefix selection, its schema version; below).
2. A resolution snapshot of the workspace source: `resolve` where the caller may fetch (the CLI in a checkout), or the snapshot the preparer recorded for the enrolled commit (the REST server, which never fetches; a commit nobody resolved yet is reported as unresolved).
3. `plan` with no project gives the catalog. The selection then becomes the plan request: `subset` selects that project; `repositories` selects the catalog projects that hold them, narrowed to them; `paths` selects its repository the same way and passes the prefixes (below).
4. The descriptor: the tenant (the organization), the source (`ws_<ULID>` and the snapshot's commit), the commit map and closure of the plan, the materializer's id, `describe` version and protocol version, the definition's recipe, and the host's OS and architecture with the definition's toolchain. A path-prefix selection is reported beside the descriptor as its **focus** (repository, prefixes, `isolation: focus-only`) and is not part of the descriptor: the prepared baseline holds the whole repository either way.

#### Staleness (✓ NSP1)

A prepared starting point records a **preparation stamp**: the definition's content digest (the canonical JSON of its body without `description`), the materializer id and version, the commit and path of every closure repository, and the commit of every tracked ref. A starting point is **stale** when the stamp of its current resolution differs from the recorded one, and the report names what changed (definition, materializer, repository commits, tracked refs). The workspace source's own commit is not part of the stamp: a commit that changes only files outside the selected repositories (a README of the membership repository) does not make a starting point stale, while editing a definition's selection or moving one of its tracked refs makes that starting point, and no other, stale. Stale is what triggers preparation ([Preparation](#preparation-serves-nsp-areq1-nsp-areq2-nsp-areq3--nsp3)). Where the caller has a checkout's network access (the CLI) the heads of tracked refs are read with `git ls-remote` against each repository's URL, bounded and credential-safe (✓ NSP3): Git runs with no terminal prompt and no askpass helper and is killed after a deadline (30 s by default); an error names the repository id and branch, never the URL, and Git's own diagnostics are passed on only with any `scheme://user:password@` user information replaced by `***`. A server never runs Git against a tenant URL to decide staleness: it reads the heads the workspace feed's commit sweep recorded (`workspace_feed_refs`), and a head it has no record of is an error naming the ref, never a guess (`RecordedRefHeads`). The server's maintenance worker ([Preparation](#preparation-serves-nsp-areq1-nsp-areq2-nsp-areq3--nsp3), "What triggers maintenance") decides staleness that way.

#### Command line and REST (✓ NSP1)

The existing `ah starting-points` group serves named definitions when given `--workspace <ws_ULID>`; no second command group is added:

```text
ah starting-points list --workspace <WS> [--json]          # the definitions of a workspace
ah starting-points show <NAME> --workspace <WS> [--json]   # one definition
ah starting-points resolve <NAME> --workspace <WS> [--json] # its descriptor and cache key
```

They read through the REST server (the `--server`/`--remote-server` target options), whose read endpoints are scoped by the caller's team: another team's workspace is not found.

| Endpoint                                                        | Answers                                                                                        |
| --------------------------------------------------------------- | ---------------------------------------------------------------------------------------------- |
| `GET /api/v1/workspaces/{id}/starting-points`                   | every definition of the workspace, with its origin and diagnostics                             |
| `GET /api/v1/workspaces/{id}/starting-points/{name}`            | one definition                                                                                 |
| `GET /api/v1/workspaces/{id}/starting-points/{name}/resolution` | its descriptor, cache key and focus, planned from the recorded snapshot of the enrolled commit |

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

The contract below is implemented by `crates/ah-cache-algebra` (✓ NSP2). Backends from other projects (the Reprobuild backend of NSP8) are held to the same wire form and conformance suite.

#### The backend contract (✓ NSP2)

The Rust form is the trait `ah_cache_algebra::CacheBackend`, one method per operation, each taking the operation's parameters and returning its result or a protocol error. The **wire form** is one JSON request on a backend process's stdin and one JSON response on its stdout, as for the materializer protocol: a request is `{ "protocol_version": 1, "operation": <name>, "params": {...} }`, a response is `{ "protocol_version": 1, "operation": <name>, "result": {...} }` or the same envelope with `"error"` in place of `"result"`. A backend process's state lives under a store directory it is given on its command line; the suite opens fresh backends over empty stores. The JSON Schema is [`Schemas/cache-backend.v1.schema.json`](Schemas/cache-backend.v1.schema.json), one definition per operation and direction plus the error response, with one golden document per definition in `Schemas/cache-backend.v1.golden/`; both sides validate every document against exactly its own definition (`ah_cache_algebra::schema`) before reading it.

| Operation    | Parameters                                                          | Result                                                                                        |
| ------------ | ------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `describe`   | none                                                                | `name`, `version`, `protocol_versions`, `schema_version`, `mode`                              |
| `produce`    | `tenant`, `members`, `configuration`, `toolchain`, `workspace_root` | an artifact                                                                                   |
| `combine`    | `artifacts` (identities, at least one)                              | an artifact; refused with `not-composable` by a whole-workspace backend                       |
| `compatible` | `left`, `right` (identities)                                        | `compatible` and `explanation` (a list of differences, empty exactly when compatible)         |
| `contract`   | `artifact`, `excluded` (repository ids)                             | `{ "outcome": "contracted", "artifact": … }` or `{ "outcome": "rebuild", "reason": … }`       |
| `export`     | `artifacts`, `destination` (an absolute path that must not exist)   | `bundle` (the path written), `digest` (`sha256:<hex>` of its bytes), `artifacts` (identities) |
| `import`     | `bundle`, `digest`                                                  | `artifacts`: the artifacts the bundle made available in this backend's store                  |

- **Members** map a repository id to its `revision` and its `path` relative to the workspace root (the layout, as in the WA3 descriptor). The selection is the set of member ids.
- **Configuration** is an object Agent Harbor passes through without interpreting it (the recipe's commands and environment, a backend's own settings). **Toolchain** maps a name to an identity, as the descriptor's toolchain. `workspace_root` is the absolute path of the materialized layout: an incidental path.
- **An artifact** is `identity`, `members`, `content_digest` (`sha256:<hex>`, the backend's digest of its contents) and `parents`: for a combined artifact the per-repository artifacts it is made of (each `identity`, `members`, `content_digest`), and empty otherwise. Parents are the leaves, not the intermediate artifacts of the calls that built it, so the same combination reached by any grouping has the same parents, and an artifact produced over a selection by a composable backend has the parents its per-repository productions have.
- **An identity** is backend-chosen and opaque, 1 to 200 characters of letters, digits, `.`, `_`, `:`, `+` and `-`, starting with a letter or digit, so it is safe as a file name and in logs.
- **A difference** is `input` (`tenant`, `toolchain.<name>`, `selection`, `revision`, `path`, `configuration.<key>`, or a backend's own input name), the `repository` it concerns when there is one, and the `left` and `right` values. A build system that resolves its own settings per repository (Cargo's feature unification, a library built for a particular application) reports them under `configuration.<key>`: a library built with feature `fast` for one application and `verbose` for another differs in `configuration.features`. Agent Harbor never decides interchangeability itself; it shows the backend's explanation.
- **Error codes**: `unsupported-protocol-version` (with `supported_versions`), `unknown-operation`, `invalid-request`, `unknown-artifact`, `unknown-repository`, `not-composable`, `incompatible` (with the `explanation` that `compatible` gives for the conflicting pair), `bundle-invalid`, `identity-conflict`, `build-failed`, `internal`.

**Versioning.** The envelope carries `protocol_version`; version 1 is the only one, and a request or response in any other version (an older `0` or a newer `2`) is refused with `unsupported-protocol-version`, a message naming the version found and the versions spoken. An operation the version does not define is refused with `unknown-operation`, naming the operation and the protocol version. `describe` also reports `schema_version`, the revision of the version-1 schema (1 today), so that additive revisions can be added the way the materializer protocol added path prefixes ([Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol)): when a later revision exists, a request needing it is refused by Agent Harbor for a backend that reports an earlier one; the conformance suite's `describe-conforms` refuses a backend reporting a revision it does not know.

#### Laws (✓ NSP2)

Every backend:

- `produce` is deterministic: the same inputs give the same identity and content digest.
- The identity changes when a member's revision, the configuration (any key, including a compile-time feature set), the toolchain or the tenant changes, and does not change when only `workspace_root` changes.
- An identity is never reused for different contents: across everything a backend produces, combines, contracts and imports, one identity has one content digest and one set of parents.
- The parents a combined artifact reports are artifacts of the backend (and of a backend that imported it), accepted by every operation. The suite checks this for a composable backend in `produce-equals-combined-productions`, and after an import in the content step of `contract-equals-produce-over-remaining`; a whole-workspace artifact has no parents.
- `compatible(a, a)` is true with an empty explanation; `compatible` is symmetric; two artifacts of one repository built with different configurations are not compatible, and the explanation names the configuration key.
- `export(artifacts)` produces a bundle that holds exactly the requested artifacts (with their parents' contents) and nothing else; `import` verifies the bundle against its digest and the backend's own validity check (each artifact's identity and content digest recomputed) before unpacking anything, refuses a bundle that fails either check with `bundle-invalid`, and makes exactly the exported artifacts available.

A composable backend, additionally:

- `combine` is independent of order and grouping: `combine([a, b])`, `combine([b, a])`, `combine([combine([a, b]), c])` and `combine([a, combine([b, c])])` have the identity of `combine([a, b, c])`.
- `produce` over a selection equals `combine` over the per-repository productions (same identity, same content digest).
- `contract(combine(…), excluded)` equals `produce` over the remaining selection, and no content derived from an excluded repository is in the contracted artifact.
- `combine` of artifacts that are not compatible is refused with `incompatible` and the explanation.

A whole-workspace backend, instead: `combine` is refused with `not-composable` and `contract` answers `rebuild`, always.

#### Backends Agent Harbor ships (✓ NSP2)

Both keep their artifacts in a store directory as **entries**: a directory of build outputs with a manifest of the inputs that keyed it (members, configuration, toolchain, tenant, builder). An artifact is one entry or a set of entries. The build itself is a pluggable **builder** (`ah_cache_algebra::reference::Builder`), so the backend never interprets what is built; the builder reports, per repository, the configuration it actually built with.

- **Whole-workspace (the default)**: one entry per exact selection, keyed by the members, the configuration, the toolchain, the tenant and the builder. Its production builder (`RecipeBuilder`) copies the selected repositories' layout and runs the recipe's `commands` with its `environment` in the copy; the artifact is the result.
- **Composable reference**: one entry per repository, keyed by that repository's revision and path and the configuration its builder reports for it; an artifact over several repositories is the set of their entries, and its identity is the digest of that set. The builder writes each repository's outputs under a directory named by the repository.

Bundles of both are one file: a header naming the format, a JSON index of entries and files with their digests, then the files' bytes unencoded.

#### Artifact records (✓ NSP2)

Agent Harbor records each artifact it registers (`ah_cache_algebra::records`): the `identity`, the backend (`name`, `version`, `mode`), the `members`, the `content_digest`, the `parents` (identities, sorted) and the `starting_points` that use it. Everything but `starting_points` is immutable. Registering an identity the store lacks records it; registering one it holds with the same immutable fields succeeds without change, or adds the starting-point name when it is new (two starting points that differ only in their name have the same artifacts); registering one with a different content digest, different parents, different members or another backend is refused with the differing fields named, and the stored record is left byte-for-byte unchanged. The record store keeps one JSON file per identity and serializes registrations with a lock. In production (✓ NSP3) the record store lives in the preparation state directory of the executor that produced the artifacts, beside the backend store that holds their content (`<state>/artifacts/` and `<state>/backends/<mode>/`, [Preparation](#preparation-serves-nsp-areq1-nsp-areq2-nsp-areq3--nsp3)): a record's guarantee (an identity is never reused for different contents) is about one backend store, and keeping record and content on one filesystem lets crash recovery check one against the other without a transaction across systems. A shared, server-side registry of records is not part of version 1.

#### Conformance suite (✓ NSP2)

`ah_cache_algebra::conformance::run` checks a backend through the wire form, whether it runs in-process or as a process (`ah-cache-conformance -- <argv with {store}>`), against a fixture: at least three repositories each holding a unique marker string that its build outputs carry, an alternative revision of one, two configurations that differ in one key, two toolchains, two tenants and a relocated copy of the workspace root. Every law above is a named check; each is reported on its own, and a backend passes only when every check of its mode passes. Content properties are checked by content: the bundle of an artifact is imported into a fresh backend over an empty store, and every byte of that store is scanned for the excluded repositories' markers, with the requested repositories' markers required to be present (the vacuity guard).

Without `--fixture` the suite generates a synthetic fixture: three plain directories, not Git repositories, with made-up 40-hex revisions, which suits a backend whose build copies its sources' bytes into its outputs. A backend that builds real sources (NSP8's) passes its own fixture file, a JSON object with `workspace_root` and `relocated_root` (absolute paths of two identical layouts), `repositories` (repository id → `path`, `revision`, `alternate_revision`, `marker`), `configuration` and `alternate_configuration` (objects), `toolchain` and `alternate_toolchain` (name → identity), and `tenant` and `alternate_tenant`. The repositories must be independent of each other, and the marker scan reads the imported store's files as they are, so a backend that compresses or encodes its store cannot pass the content checks as they stand (open for NSP8). The suite runs the backend process once per request with `{store}` replaced by a store directory, and exits 0 when every check of the backend's mode passed, 1 otherwise, 2 on a usage error.

| Check                                    | Mode            |
| ---------------------------------------- | --------------- |
| `describe-conforms`                      | both            |
| `unknown-protocol-version-refused`       | both            |
| `unknown-operation-refused`              | both            |
| `produce-is-deterministic`               | both            |
| `identity-covers-semantic-inputs`        | both            |
| `identity-ignores-incidental-paths`      | both            |
| `identity-not-reused`                    | both            |
| `compatible-explains-differences`        | both            |
| `export-holds-exactly-the-requested`     | both            |
| `import-verifies-the-bundle`             | both            |
| `combine-is-order-independent`           | composable      |
| `produce-equals-combined-productions`    | composable      |
| `contract-equals-produce-over-remaining` | composable      |
| `combine-refuses-incompatible`           | composable      |
| `combine-refused-whole-workspace`        | whole-workspace |
| `contract-answers-rebuild`               | whole-workspace |

The suite is held to a standing set of deliberately broken variants of the composable reference backend, each of which it must reject naming the law it breaks: an order-dependent `combine` (`combine-is-order-independent`), a `contract` that keeps the excluded repository's entry (`contract-equals-produce-over-remaining`), an identity that omits the configuration (`identity-covers-semantic-inputs`, and as consequences the two laws that need two configurations told apart, `compatible-explains-differences` and `combine-refuses-incompatible`: the backend's store refuses the second configuration's build as an `identity-conflict`), and an `export` that includes artifacts not asked for (`export-holds-exactly-the-requested`; the content scan of `contract-equals-produce-over-remaining` transports an artifact, so it is reported as not run). A check that cannot run because a check it depends on failed is reported as not run, which is not a pass.

### Preparation (serves NSP-AREQ1, NSP-AREQ2, NSP-AREQ3) (✓ NSP3)

Agent Harbor prepares a named starting point and keeps it current without operator steps (NSP-AREQ2), with the plain Git materializer and the whole-workspace backend and no Reprobuild installed (NSP-AREQ3). `ah_named_starting_points::prepare` implements it on the local executor; [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views) owns the baseline and session-view mechanics it publishes through.

**Updater key.** Every preparation runs under the exclusive updater lock of its key, `(workspace, starting point, execution environment, ref)`: the rule of [Session Starting Points](Session-Starting-Points.md#tracked-branch-maintenance) ("only one updater may own a (project, execution-environment, ref) at a time") generalised from a repository to a starting point. A maintenance loop uses the ref `tracked`: every tracked ref of the definition moves the one starting point it keeps current. A second updater of a held key either returns at once with the key's current publication (the previous valid artifact, which sessions keep starting from) or waits for the holder, as its caller chooses; it never builds the same key concurrently.

**The pipeline.** Under the lock:

1. Resolve the definition to its descriptor and stamp it ([Staleness](#staleness--nsp1)). When the key's current publication has the same stamp, the same tenant and the same backend identity (`describe`'s name, version and mode), and its baseline, its artifact record and the backend's artifact all still exist, nothing is rebuilt: the preparation reports the publication as reused.
2. Materialize the selection's closure through the definition's materializer (its `plan`, the preparer's authorization, `materialize`) into the key's baseline root. The definition must name the materializer the preparer runs; another is refused, so a definition never silently gets another materializer than it names.
3. Run `produce` through the declared backend over the freshly materialized sources, before the recipe writes into the root: `produce` is deterministic only over its inputs, and the root after the recipe holds build outputs that are not among them. The configuration passed is the recipe's `commands` and `environment`; the toolchain is the definition's plus the host platform (`ah.platform` = `<os>-<arch>`). A whole-workspace backend produces once over the exact selection. A composable backend produces each member on its own and then `combine`s them; a member whose inputs (backend name and version, tenant, repository, revision, path, configuration and toolchain, which by the laws decide its identity) were produced before, and whose artifact the backend still holds, is reused by identity instead of produced again.
4. Check that the artifact covers exactly the closure at the descriptor's revisions and paths, then register the artifact records: the artifact, and for a combined one each of its parts, each naming the starting point.
5. Run the recipe in the baseline root and capture it as an immutable baseline (WA3's `build_baseline`, then `publish_built_baseline`: a baseline can only be captured from a root whose recipe finished).
6. Publish: replace the key's publication record (`<state>/publications/<key>.json`: the baseline, the cache key, the closure, the artifact and the members' artifacts, the backend, the stamp) atomically, then record the preparation stamp (`<state>/stamps/<environment>/<ref>/`, NSP1's `StampStore`). Sessions start from the publication's baseline; until the rename they start from the previous one.
7. Retire the key's earlier baselines that no session instance uses, with their roots; one still in use is kept and retried on a later pass.

A definition from an untrusted configuration layer whose recipe has commands is refused before anything is fetched, materialized or run, naming its layer.

**Tracked-ref maintenance.** A maintenance pass takes the key's lock, resolves the workspace source again (which picks up every moved tracked ref: the plain Git materializer pins each repository at its `ref`) and prepares; with nothing moved the stamp is unchanged and the pass reuses the publication. A pass whose key is held builds and fetches nothing.

**What triggers maintenance (✓ NSP3).** The REST server's named starting-point maintenance worker (`ah_rest_server::named_starting_point_maintenance`) runs the passes, so a starting point that is defined, or whose tracked branch moves, is prepared with no operator step (NSP-AREQ2). It is started beside the tracked-branch maintenance worker of [Session Starting Points](Session-Starting-Points.md#tracked-branch-maintenance) and, like it, only when configured: the server's `[named-starting-points]` section names the preparation state root (`state-dir`, one `<state-dir>/<organization>/` per tenant, on the filesystem the snapshots daemon captures baselines from) and optionally the `environment` (default `local`) and `refresh-cadence-secs`. A multi-tenant server does not start it (a definition's recipe runs as the server's account, and version 1 confines only the fetches), nor does a server without a project materializer directory or without its `ah` executable; each logs why.

- _When._ After every sweep of the workspace feed (`[workspace-feed]`, every 60 s by default), which wakes the worker once the sweep has recorded what moved, and every `refresh-cadence-secs` (15 minutes by default) when no sweep wakes it. The first pass waits for the first sweep, so it reads recorded heads.
- _What a pass looks at._ Every valid definition of every enrolled workspace's DB workspace layer (the definitions the REST endpoints list) whose accepted commit the server holds a recorded resolution of (the one the workspace feed plans from); a workspace nobody resolved yet is reported as waiting.
- _Deciding, without Git._ A key is due when it has no publication (the definition is new), when the definition's content digest differs from the one its publication's stamp carries, or when a ref the stamp tracks has a recorded head (`workspace_feed_refs`) other than the stamped one; a stamped ref the feed no longer records counts as moved, so the preparer runs and reports it. Otherwise nothing runs: no fetch, no materialization, no preparer. In particular a ref the starting point does not track moving (another repository's, or another branch) causes no work.
- _Preparing._ A due key runs one maintenance pass of the preparer with the recorded heads (`RecordedRefHeads`) and `ServePrevious`: the trust rule and the materializer check refuse before anything is fetched, a held key builds nothing and the previous publication keeps serving, and the workspace source is re-resolved at the accepted commit (the membership the workspace was enrolled at, each member re-pinned at its ref). The server runs only the built-in plain Git materializer here, as its executor's contract preparation does; a definition naming another is refused (`MaterializerMismatch`). `resolve` and `materialize` run confined in the session sandbox with no repository credential released; a single-tenant server lets them read its membership's local remotes. Preparations run one at a time, each on a thread of its own, so a build never blocks the server's request handling.
- _Failure._ Nothing is published by a failed preparation, so sessions keep starting from the previous publication. The key is retried after a backoff of one minute, doubled per further consecutive failure up to thirty minutes (the tracked-branch maintenance policy); a success resets it. The failure's diagnostic (a materializer's or Git's, which may quote a remote URL) is logged and recorded in the status with any `scheme://user:password@` user information replaced by `***`, as the tracked-ref reader's errors are.
- _Status._ After every pass the worker replaces `<state-dir>/maintenance-status.json`: the number of passes and, per key, the last outcome (`idle`, `prepared`, `reused`, `in-flight`, `failed`, `backing-off`, `waiting-for-snapshot`), the pass it was decided in, the consecutive failures, the next retry, the published baseline, and how many preparations the worker published for the key since it started, with the reason the last one was due.

**Reuse.** An unchanged descriptor and backend identity is not rebuilt (step 1). With a composable backend an unchanged member's artifact is reused when another member moves (step 3), and the starting point's artifact is the `combine` of the reused and the new members' artifacts.

**Crash recovery.** Test builds stop preparation at four abort points, after the existing ones of WA3 and with the same control and the same release-build guarantee: `produced` (the backend's `produce` returned), `before-record` (the artifact is complete; no record is written), `recorded` (the records are written; the baseline is not captured) and `before-publication` (the baseline is captured and recorded; the publication still names the previous one). A crash at any of them leaves the previous publication and the previous stamp in place, so the starting point stays stale and the next pass prepares it again. No baseline is captured before the artifact is recorded and the recipe has finished, so none is published from a partial build. No record is written before its content exists in the backend store. Content a crashed attempt left without a record (an artifact produced but not recorded) is the content the next attempt records, because `produce` is deterministic and the next attempt has the same inputs; a baseline captured but not published is the one the next attempt publishes (the baseline id is a function of the key, the cache key and the backend identity); and a materialized root no baseline record owns is discarded by the next attempt of its key before it materializes.

**State.** One directory per executor and tenant, on the filesystem the copy-on-write provider captures baselines from: `locks/` (updater locks), `publications/`, `artifacts/` (the artifact record store), `member-artifacts/` (a composable member's inputs → its artifact), `backends/<mode>/` (the shipped backends' stores), `stamps/`, `views/` (the session-view store) and `roots/<baseline id>/`. The shipped backends are the whole-workspace default (the recipe over the exact selection) and, for `cache.mode = "composable"`, the composable reference backend building each repository by the same recipe in a workspace that holds only that repository at its layout path (`RepositoryRecipeBuilder`, `recipe-per-repository@1`). A backend from another project (NSP8's) is passed to the preparer in their place.

**Not in version 1.** Maintenance on a multi-tenant server, releasing repository credentials to maintenance (a member that needs one fails visibly and is retried), and choosing which definition's materializer a workspace defaults to when it names another than `plain-git` (an open question with the manager; definitions default to `plain-git`, and the server's maintenance refuses another) are left to later milestones.

### Contraction (serves NSP-AREQ6)

A session view of a starting point is derived as [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views) describes (a copy-on-write instance of the prepared baseline with excluded repositories parked and hidden, or the selected closure materialized when copy-on-write is unavailable). This document adds:

- **Caches follow the selection.** The cache artifacts present in a contracted session are those `contract` returns for the remaining selection. With a whole-workspace backend that means a rebuild over the remaining selection, which is always permitted; it trades WA3's warm start for correctness, and the session reports the slower path. No artifact derived from an excluded repository is reachable in the session view. The strength of enforcement is the repositories': an access boundary on hosted executors, a focus aid on developer machines.
- **Eligibility selects the contraction** ([NSP5](#eligibility-at-admission-nsp5)). When an agent is not admissible on some repositories of a starting point (by the repository classification and policy of [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)), admission offers the **largest remaining selection** that satisfies every remaining repository's policy and keeps the dependency closure closed, instead of refusing. If an excluded repository is a dependency of a remaining one, the session is refused and the dependency is named. The offer and its refusal are recorded in the contraction record, and an explicit refusal by the caller stays available.
- **Monorepo subsets.** Contracting to part of a repository is not a rename of the repository. Version 1 supports it as a focus aid only: a sparse working tree over a copy-on-write instance, with coherent Git state. A session that needs enforced isolation on part of a repository is refused, because the repository's object store still holds the excluded content (see [Open Questions](#open-questions)).
- **Never by deletion.** Contracted images and caches are built from the contracted selection or from the remaining repositories' artifacts, never by deleting content from a larger image, because lower layers and snapshots would still hold it.

#### A contracted session (NSP4)

`ah_named_starting_points::contraction` implements the two bullets above for the whole-repository case (a path subset is focus-only, NSP-AREQ11, and is NSP6's). A session starts from a published starting point (its key's [publication](#preparation-serves-nsp-areq1-nsp-areq2-nsp-areq3--nsp3)) and a **remaining selection**: the repositories it keeps, a subset of the publication's closure.

**The contraction record.** Contraction is decided before anything is prepared and recorded in the session's admitted execution contract (`ExecutionContract.contraction`, [Execution Profiles](Execution-Profiles.md) § "Admission"); the preparation reads it from there and prepares exactly what it says. The record names:

- `startingPoint` and `artifact`: the starting point and the identity of the artifact its publication serves (the one the session would get without contraction);
- `cacheMode`: the publication's backend mode (`composable` or `whole-workspace`);
- `remainingRepositories` and `removedRepositories`: the remaining selection and the closure repositories it removes, sorted, disjoint, their union the publication's closure;
- `removedArtifacts`: with a composable backend, the removed repositories' own artifacts (the publication's member artifacts), which are not in the session;
- `rebuiltArtifacts`: with a whole-workspace backend, the publication's artifact, which the session does not get and which is rebuilt over the remaining selection;
- `reason`: why the repositories were removed (the caller's or, from NSP5, admission's), required exactly when something is removed.

A session over the full selection records an **empty contraction**: nothing removed, no artifact removed or rebuilt, no reason. Sealing refuses a record that is not of this shape, and one whose remaining selection does not hold every repository of the contract's closure. The preparation refuses a record that does not match the key's current publication (another artifact, another closure or backend mode, or a remaining selection whose dependency closure the materializer's `plan` widens beyond it: a cut dependency is never prepared, and is named). The closure check runs on the composable and the rebuild path alike, before anything is prepared: the remaining selection is planned (not materialized) from the publication's recorded resolution snapshot, and the refusal names each cut edge as `repository → dependency`. A publication that records no resolution snapshot, or whose snapshot is no longer recorded, cannot be checked and is refused (fail closed) for any session that removes a repository. Admission computes the record for a launch from a named starting point (NSP5, below); a library caller may still compute it with `plan_contraction` and seal it with `SealInputs::contraction`. A sub-session's contract carries none, because it works in its parent's already-prepared workspace.

**Caches follow the selection.** The session's cache artifact is delivered into the session view at `<session-root>/.ah-cache/`, a store of the publication's backend that holds exactly that artifact: the preparer `export`s it from the executor's backend store and the session store `import`s the bundle (verified against its digest and the backend's own check). Nothing else of the executor's backend store is in the view.

- _Composable._ The artifact is `contract(publication artifact, removed repositories)`. Its members must be exactly the remaining selection; any other answer (including one that keeps a removed repository) is refused, and a backend that answers `rebuild` takes the whole-workspace path below, reported as such. The contracted artifact is recorded like any other ([Artifact records](#artifact-records--nsp2)), naming the starting point. The session's working tree is WA3's copy-on-write instance of the publication's baseline with the removed repositories parked and hidden: by the composable declaration (NSP-AREQ4) each repository's build outputs derive from that repository alone, so the remaining repositories' in-tree outputs are theirs, and the session starts warm. That holds only for content inside repository directories; when the baseline holds anything outside every closure repository's directory (a workspace-level output a recipe wrote at the root), it may derive from a removed repository, and the session takes the rebuild path instead, reporting that reason.
- _Whole-workspace_ (and the rebuild path of either mode). The publication's artifact and baseline are not used: a **contracted baseline** is prepared from the remaining selection itself, with the same pipeline as the starting point's (the remaining selection's closure materialized from the publication's recorded resolution snapshot, `produce` over it, the records registered, the recipe run, the baseline captured), under an updater lock of its own (the key with the reference `contracted-<digest of the remaining selection>`), and reused by a later session with the same remaining selection while it exists. The session view is an instance of it with nothing to park. The session reports the slower path (`cachePath = rebuilt`, with the reason) and the record lists the original artifact as rebuilt. This is always permitted; it is the price of a cache that cannot be contracted soundly.
- A session over the full selection gets the publication's artifact and baseline unchanged (`cachePath = unchanged`).

**What the session can reach.** The view has WA3's enforcement strengths (`selection_isolation`, [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)). On a hosted executor (`enforced`) the session's hidden paths add, to WA3's, every directory of the executor's preparation that can hold a removed repository or anything derived from it: the whole preparation state directory (backend stores, artifact records, member index, baseline roots, instance store) and the materializer's cache and state; the session's own root, below one of them, stays reachable. A copy-on-write instance whose clone holds more than the session root (a ZFS clone is a clone of the whole dataset the baseline was captured from) also hides the rest of its clone, wherever the provider mounts it (WA3 amendment, [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)). On a developer machine (`focus`) only the parking directory is hidden, as in WA3.

**Contracted images.** A contracted starting point's image is built from the remaining repositories, never from a larger image: one layer per remaining repository (its directory, as the contracted session's working tree holds it: from the publication's baseline on the composable path, from the contracted baseline on the rebuild path), then one layer holding the session cache store of the contracted artifact. `Preparer::contracted_image_layers` returns that layer plan; the local image adapter's OCI image-layout builder (`ah_starting_point::local_image_adapter::OciLayoutImageBuilder`, [Session Starting Points](Session-Starting-Points.md#image-backed-starting-point-layers)) writes it. No layer of the result holds a removed repository's bytes, so there is nothing a lower layer could still expose.

#### Eligibility at admission (NSP5)

A launch names a starting point of its workspace in `executionProfile.namedStartingPoint` (`LaunchNamedStartingPoint`: `name`, `contraction` = `accept` (the default) or `decline`, optionally `inheritsFromSession` and the launching client's `configuredAccounts`, reported as labels as a preview reports them). The server's executor prepares the session on a hosted placement, so the contraction is an access boundary, and NSP-AREQ12 governs which accounts and which history admission decides it from:

- **The accounts are the server's.** The server's executor starts the agent without a credential of the launch's own, and the agent's launcher selects one of the stored accounts of the daemon's credential registry (`ServerConfig::credential_registry`) for its agent software. Admission therefore takes the registry's accounts of the launch's agent with status `active`, each labelled by the server (`ConfiguredAccount::from_account`: its provider is the agent software's, never a caller's). The caller's `configuredAccounts` (or the launch's RAR6 labels) only **narrow** that set: an account is kept when a label names it by agent and name; a reported provider is ignored, and a label the server does not hold adds nothing.
- **An undeterminable launch is refused** (`session-accounts-undetermined`, on `executionProfile.namedStartingPoint`), never admitted on the full selection: the launch brings its own LLM credential (`llmProvider`, whose account the server cannot name), it does not name exactly one agent or names one the server does not know, the server holds no credential registry, its registry cannot be read, or it holds no active account of the agent. Reported labels none of which the server holds are refused as `reported-accounts-not-held`.
- **The history is the server's lineage plus the declaration.** The server records a task launched with `parentSessionId` as a fork of that session (its session's `forked_from` and parent). Its history is inherited whether or not the launch declares it; `inheritsFromSession` adds the declared session's history to it and cannot remove any. The lineage is followed **transitively** through what the server records of each session (the sessions it was spawned by, `parent_session_ids`; the session it forks from, `forked_from_session_id`; the session it continues, `continues_from`), each session read once (a shared ancestor or a cycle is not followed twice) and at most 256 sessions, so a fork of a fork carries what the first session saw. Each session's exposure is what the server recorded of it: the union of its admitted contract's repository LLM policy's governed repositories, the repositories its contraction kept and its dependency closure (the workspace repositories an ordinary task session was admitted on), and its row's `history_exposed_repositories`, which only adds. It is a union, not the first of them that is present: the governed set leaves out a kept repository outside the contract's `repositories` grant, which the session's view still holds, and a contracted session's closure lies within what its contraction kept, so no removed repository is added.
- **An undeterminable history is refused** (`session-history-undetermined`, on `executionProfile.namedStartingPoint`), never read as empty: a session of the lineage that is absent or cannot be read, has no admitted contract, or whose contract records none of policy, contraction and closure (for example an ordinary task whose profile names no workspace projects and that works in a checkout of its own), a recorded parent list that cannot be decoded, or a lineage longer than the limit. Forks and continuations the server creates through other paths name no starting point, so they do not reach this admission: branching a session works in a snapshot of its parent's workspace, and an SDK continuation or sub-session (or a task-graph node or operation session) whose ancestry includes a session prepared from a named starting point is refused (see "Sub-sessions under a named starting-point session" below).
- **The view is the session's only starting point.** A launch from a named starting point that also selects another starting point (`fromSnapshot`, or an execution profile's `starting-point`, which normalization folds into the same field; any value, `auto`, `clean` and `dirty` included) is refused (`named-starting-point-conflicts-with-starting-point`, on `executionProfile.namedStartingPoint`) before anything is prepared: the executor would otherwise start the session from that starting point (an image-backed record's workspace, or a filesystem snapshot branched over the view), which can hold the repositories the contraction removed and another session's work. A launch that names a repository (`repo.url`) is not refused, but the executor runs no starting-point selection, explicit or automatic, for a session prepared from a named starting point: its view is its workspace.

Admission (`ah_rest_server::admission::admit`) then:

1. **Reads the publication.** The key is `(workspace, name, the server's [named-starting-points] environment, tracked)`; a launch naming a starting point with no current publication (not defined, not prepared yet, or a server that keeps none) is refused (`unknown-starting-point`). The dependency edges of the publication's closure are planned (nothing is materialized) from its recorded resolution snapshot (`Preparer::closure_dependencies`).
2. **Computes the offer** (`ah_execution_profiles::contraction_offer::offer_contraction`). Admissibility is the repository LLM policy decision of RAR3 ([Execution Profiles](Execution-Profiles.md) § "Admission"; `resolve_session_llm_policy`), called, not reimplemented: a selection is admissible by policy when the resolver, with every other closure repository parked, binds an account of the launch's agent. If the whole closure is admissible nothing is removed. Otherwise, for each configured account `a` of the agent, `C(a)` is the set of closure repositories whose policy admits `a` on its own; the offer is the largest `C(a)` the resolver also admits as a whole (ties: the account configured first), and each removed repository's reason names the account and the resolver's refusal. Every admissible selection binds some account `b` and lies within `C(b)`, so no admissible selection strictly contains the offer (the **largest remaining selection**). The policy layers are the closure repositories' `[repo.llm-policy]` tables in the resolved configuration (a workspace layer's `[repositories.<id>.llm-policy]`, or a layer's `[repo.llm-policy]`) and the trusted `[[credentials.routing.rules]]`. The configured accounts are the server's (NSP-AREQ12, below), never the caller's description of itself.
3. **Refuses a cut dependency.** If a repository the offer keeps depends on one it removes, nothing is offered: no dependent is dropped to close the selection (no silent partial view), and the launch is refused (`contraction-cuts-dependency`) naming each `repository → dependency` edge.
4. **Honours an explicit refusal.** A caller that sends `contraction = "decline"` and is offered a contraction is refused (`contraction-declined`); the refusal carries the offered contraction record as JSON. A full selection is admitted either way.
5. **Applies the history rule.** The repository LLM policy is then resolved (RAR3, `apply_repo_llm_policy`) over the offered selection with the removed repositories parked and the history the launch inherits: the exposure of every session of the lineage the server records from the session the launch forks from (`parentSessionId`) and from a declared `inheritsFromSession` (a fork or a seeded continuation), followed transitively as above, united. A transcript that has seen a removed repository keeps it governed, so a fork of a session that read it is refused by RAR3 (`disjoint-repository-llm-policy`) on the contracted view, while a fork of a session that never saw it, and a fresh session, are admitted. When no selection is admissible at all, RAR3's own refusal of the full closure is the diagnostic.
6. **Records the contraction.** The record of [A contracted session](#a-contracted-session-nsp4) is sealed into the contract with `reason` (a summary naming the removed repositories, the kept ones and the account) and `removalReasons` (removed repository → why); sealing refuses reasons that do not name exactly the removed repositories.

At dispatch the executor prepares the session through `Preparer::start_session` from the record stored in the admitted contract (`ah_rest_server::named_starting_point_sessions`), and selects no other starting point for it (a session that still carries one is refused) — also for a session the server records under a parent (`parentSessionId`), which works in a view of its own contraction, never in its parent's workspace; a child contract narrowed from its parent's records no contraction and is never prepared from a starting point, and under a session prepared from a named starting point it is refused (see "Sub-sessions under a named starting-point session" below); the view is prepared on a hosted placement (`enforced`); the session root of the prepared view becomes the session's workspace, and releasing the session ends the view (`Preparer::end_session_of`). A starting point that moved since admission fails the launch (admit it again).

**Credential selection and admission (NSP-AREQ12).** Admission decides the view from the set of accounts the executor's agent can select from; the executor does not yet pin the session's credential to the account admission bound (`llmPolicy.associatedAccount`). The agent's launcher selects its account under the repository LLM policy of the repositories present in the prepared view (RAR6's enforcement at credential selection), so it can only select an account admitted on that view, and an agent with no such account does not start. Pinning the released credential to the admitted account, and admitting a launch that brings its own credential or runs on an executor whose accounts the server does not hold (a hosted bring-your-own executor), need the executor's credential selection to report to admission; until then those launches are refused (`session-accounts-undetermined`).

**Sub-sessions under a named starting-point session (interim refusal).** On a hosted executor, admission refuses every child launch whose ancestry includes a session prepared from a named starting point: an SDK sub-session (`POST /api/v1/tasks/{id}/sub-sessions`), a task-graph node (`PUT /api/v1/tasks/{id}/graph`) and a GW1 session operation (`POST /api/v1/tasks/{id}/operations`, kind `session`, and its execution sessions), all of which are admitted through the one sub-session admission path. The refusal is `named-starting-point-sub-sessions-unsupported` (on the field `(lineage)`), and it comes before the child's spend reservation, contract, session row or workspace exist: nothing is placed, the child does not fall through to the task's request directory, and no starting-point selection runs for it. The ancestry is read from the server's own records: the task's contract, the task's first session and the sessions the spawn names (`parentSessionIds`, `continuesFrom`), followed transitively through what the server records of each session (the sessions that spawned it, the one it forks from, the one it continues) with the bound and the once-only reading of the history rule above. A session is prepared from a named starting point when its admitted contract, or its task's, records a `contraction` (a full selection included); a session with no admitted contract never was. An ancestry the server cannot determine (a session of it absent or unreadable, a contract that cannot be read, a parent list that cannot be decoded, more sessions than the bound) is refused with the same code, never taken for an ordinary one. Every contraction the server records was sealed by its own admission and prepared by its executor on a hosted placement, so the presence of the record is the hosted test; developer-machine contraction (focus only, computed by the client) records none and is unchanged. Sub-sessions with no such ancestor are admitted and placed exactly as before.
_Why:_ a child is admitted under a contract narrowed from its parent's, which records no contraction, so the executor would place it where any sub-session is placed (the task's request directory, which can hold the repositories the contraction removed) and could run a starting-point selection of its own from a `vcs.repo_url` copied from its parent; the parent's agent, the restricted party, can spawn such a child itself and read its results. Confining descendants to the parent's view decides where a sub-session of a prepared task works, which is the open WA3 placement decision, so until then they are refused (manager decision, 2026-11-21, Option R). Task-graph nodes and operations report the refusal as a node failure and as a `dispatch_failed` operation error whose detail carries the code.

**Not in version 1.** Sub-sessions, task-graph nodes and GW1 session operations under a session prepared from a named starting point on a hosted executor are refused (above) until descendants are confined to their ancestor's contracted view: each works in that view or in a sub-session workspace derived from it, and runs no starting-point selection of its own. Confinement is taken up together with the WA3 sub-session placement decision (`issues/2026-11-15-a-sub-session-of-a-prepared-task-works-in-the-tasks-request-path-not-its-parents-prepared-workspace.org`).

**Where the record is shown.** The REST representation of a session's contraction is its admitted contract's `contraction` (`GET /api/v1/sessions/{id}/execution-contract`; the task's at `GET /api/v1/tasks/{id}/execution-contract`), with `removedRepositories`, `removalReasons` and `reason`. The CLI (`ah session contract <id>`), the TUI session view and the WebUI session view render the same record: each removed repository with its reason, the remaining repositories, the removed or rebuilt artifacts, or "full selection" when nothing was removed.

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
