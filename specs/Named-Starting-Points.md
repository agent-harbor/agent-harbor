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
# backend = "reprobuild"              # a registered cache backend; absent, the one Agent Harbor ships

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
- **Cache algebra.** `mode` is `composable` or `whole-workspace`; any other value is refused (`unknown-cache-mode`). Absent, the mode is whole-workspace (the safe default below). `backend` (✓ NSP8) names the registered cache backend that implements the algebra for this starting point; it is 1 to 64 lowercase letters, digits, `.`, `_` or `-`, starting with a letter, and another spelling is refused (`invalid-cache-backend`). Absent, the backend Agent Harbor ships for the mode is used. Whether the id is registered is decided when the starting point is prepared, not when the definition is parsed (a registry is a property of the program that prepares), and an id nobody registered is refused naming the registered ids ([Selecting a backend](#selecting-a-backend--nsp8)). A backend that registers under an id must report that id as its `name`, and a preparer refuses a definition whose declared backend is not the one it runs.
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

The contract below is implemented by `crates/ah-cache-algebra` (✓ NSP2). Backends from other projects (the Reprobuild backend of NSP8, [below](#the-reprobuild-backend--nsp8)) are held to the same wire form and conformance suite.

#### The backend contract (✓ NSP2)

The Rust form is the trait `ah_cache_algebra::CacheBackend`, one method per operation, each taking the operation's parameters and returning its result or a protocol error. The **wire form** is one JSON request on a backend process's stdin and one JSON response on its stdout, as for the materializer protocol: a request is `{ "protocol_version": 1, "operation": <name>, "params": {...} }`, a response is `{ "protocol_version": 1, "operation": <name>, "result": {...} }` or the same envelope with `"error"` in place of `"result"`. A backend process's state lives under a store directory it is given on its command line; the suite opens fresh backends over empty stores. The JSON Schema is [`Schemas/cache-backend.v1.schema.json`](Schemas/cache-backend.v1.schema.json), one definition per operation and direction plus the error response, with one golden document per definition in `Schemas/cache-backend.v1.golden/`; both sides validate every document against exactly its own definition (`ah_cache_algebra::schema`) before reading it.

| Operation    | Parameters                                                           | Result                                                                                        |
| ------------ | -------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `describe`   | none                                                                 | `name`, `version`, `protocol_versions`, `schema_version`, `mode`                              |
| `produce`    | `tenant`, `members`, `configuration`, `toolchain`, `workspace_root`  | an artifact                                                                                   |
| `combine`    | `artifacts` (identities, at least one)                               | an artifact; refused with `not-composable` by a whole-workspace backend                       |
| `compatible` | `left`, `right` (identities)                                         | `compatible` and `explanation` (a list of differences, empty exactly when compatible)         |
| `contract`   | `artifact`, `excluded` (repository ids), `paths` (schema revision 2) | `{ "outcome": "contracted", "artifact": … }` or `{ "outcome": "rebuild", "reason": … }`       |
| `export`     | `artifacts`, `destination` (an absolute path that must not exist)    | `bundle` (the path written), `digest` (`sha256:<hex>` of its bytes), `artifacts` (identities) |
| `import`     | `bundle`, `digest`                                                   | `artifacts`: the artifacts the bundle made available in this backend's store                  |

- **Members** map a repository id to its `revision` and its `path` relative to the workspace root (the layout, as in the WA3 descriptor). The selection is the set of member ids.
- **Configuration** is an object Agent Harbor passes through without interpreting it (the recipe's commands and environment, a backend's own settings). **Toolchain** maps a name to an identity, as the descriptor's toolchain. `workspace_root` is the absolute path of the materialized layout: an incidental path.
- **An artifact** is `identity`, `members`, `content_digest` (`sha256:<hex>`, the backend's digest of its contents) and `parents`: for a combined artifact the per-repository artifacts it is made of (each `identity`, `members`, `content_digest`), and empty otherwise. Parents are the leaves, not the intermediate artifacts of the calls that built it, so the same combination reached by any grouping has the same parents, and an artifact produced over a selection by a composable backend has the parents its per-repository productions have.
- **An identity** is backend-chosen and opaque, 1 to 200 characters of letters, digits, `.`, `_`, `:`, `+` and `-`, starting with a letter or digit, so it is safe as a file name and in logs.
- **A difference** is `input` (`tenant`, `toolchain.<name>`, `selection`, `revision`, `path`, `configuration.<key>`, or a backend's own input name), the `repository` it concerns when there is one, and the `left` and `right` values. A build system that resolves its own settings per repository (Cargo's feature unification, a library built for a particular application) reports them under `configuration.<key>`: a library built with feature `fast` for one application and `verbose` for another differs in `configuration.features`. Agent Harbor never decides interchangeability itself; it shows the backend's explanation.
- **Error codes**: `unsupported-protocol-version` (with `supported_versions`), `unknown-operation`, `invalid-request`, `unknown-artifact`, `unknown-repository`, `not-composable`, `incompatible` (with the `explanation` that `compatible` gives for the conflicting pair), `bundle-invalid`, `identity-conflict`, `build-failed`, `internal`.

- **Paths** (schema revision 2, NSP6): `contract` may carry `paths`, `{repository, keep}`: keep, of one remaining repository of the artifact, only what derives from the directories `keep` (sorted, unique, relative, `/`-separated) and, by Git's cone rule, the files directly in the repository's root and in each directory leading to a kept one ([Monorepo path subsets](#monorepo-path-subsets-nsp6)). A repository the artifact does not cover is `unknown-repository`; one that is also excluded, or malformed directories, `invalid-request`. A composable backend answers an artifact whose part for that repository is cut to the paths, with an identity of its own (the reference backend keys the cut entry by the entry it was cut from and `keep`, and `compatible` reports a cut and an uncut part of one repository as differing in `paths`); a whole-workspace backend answers `rebuild`.

**Versioning.** The envelope carries `protocol_version`; version 1 is the only one, and a request or response in any other version (an older `0` or a newer `2`) is refused with `unsupported-protocol-version`, a message naming the version found and the versions spoken. An operation the version does not define is refused with `unknown-operation`, naming the operation and the protocol version. `describe` also reports `schema_version`, the revision of the version-1 schema, so that additive revisions can be added the way the materializer protocol added path prefixes ([Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol)): when a later revision exists, a request needing it is refused by Agent Harbor for a backend that reports an earlier one; the conformance suite's `describe-conforms` refuses a backend reporting a revision it does not know. Revision 2 (NSP6) adds `contract`'s `paths`; the shipped backends report 2, and Agent Harbor never sends `paths` to a backend reporting 1: a path subset of such a backend's artifact takes the rebuild path, naming the revision. The suite knows revisions 1 and 2.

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

Without `--fixture` the suite generates a synthetic fixture: three plain directories, not Git repositories, with made-up 40-hex revisions, which suits a backend whose build copies its sources' bytes into its outputs. A backend that builds real sources (NSP8's) passes its own fixture file, a JSON object with `workspace_root` and `relocated_root` (absolute paths of two identical layouts), `repositories` (repository id → `path`, `revision`, `alternate_revision`, `marker`), `configuration` and `alternate_configuration` (objects), `toolchain` and `alternate_toolchain` (name → identity), and `tenant` and `alternate_tenant`. The repositories must be independent of each other, and the marker scan reads the imported store's files as they are, so a backend that compresses or encodes its store cannot pass the content checks as they stand. (NSP8's backend keeps what it builds as the files themselves, so it passes them; a backend that did not could not, and widening the scan to such a store would be a change to this suite, not to the backend.) The suite runs the backend process once per request with `{store}` replaced by a store directory, and exits 0 when every check of the backend's mode passed, 1 otherwise, 2 on a usage error.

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

#### Selecting a backend (✓ NSP8)

A definition declares its backend (`cache.backend`, above). Backends of other projects are **registered** by the program that composes Agent Harbor with them (`ah_cache_algebra::registry::BackendRegistry`: an id and a factory that opens the backend of a mode over a store directory), and `ah_named_starting_points::prepare::select_backend` picks, for a definition, the registered backend it names over `backends/registered/<id>/<mode>/` of the preparation state, or, when it names none, the shipped backend of its mode. Nothing in Agent Harbor's own crates names Reprobuild: a program that registers no backend runs every definition on the shipped backends (NSP-AREQ3; `e2e_nsp3_prepare_with_plain_git_and_no_reprobuild` is the other direction), registering a backend changes nothing for a definition that declares none, and a definition that declares a backend nobody registered is refused naming the registered ids (`e2e_nsp8_backend_is_selected_by_declaration`).

#### The Reprobuild backend (✓ NSP8)

`crates/ah-reprobuild-cache` implements the contract over `repro` (Reprobuild 0.2.29 or newer: `repro cache key`, `explain` and `sharing`), as the backend process `ah-reprobuild-cache-backend serve --store <dir> --mode <mode>` and as a library (`ah_reprobuild_cache::register` puts it in a registry under the id `reprobuild`). It is the shipped backends' store and laws (`ah_cache_algebra::reference::StoreBackend`) with a Reprobuild **builder**; it computes no Reprobuild key and parses no build file.

- **What a repository is.** A member of the selection is a Reprobuild project. The builder works in a **working copy** of the member under the backend's store, never in the materialized layout (a build leaves state there): `<store>/work/<digest of the workspace root>/<repository id>/`. The copy's place is a function of the workspace root, so a relocated layout is built at another path, as it would be in place; the copy persists between requests, so a project's provider is compiled once per place. The configuration Agent Harbor passed is written to the copy's root as `ah-configuration.json`; a build file that takes a configuration reads it and declares the read (`providerFileInput`), as Reprobuild's own fixtures read their data files. The builder runs `repro build` there (a store root and an action cache of the backend's own, no remote cache), and takes the declared outputs of the actions it ran.
- **What an artifact holds and how it is keyed.** An entry is the repository's declared outputs, and beside them, under `.reprobuild/keys/`, the `reprobuild.action-key.v1` document (`repro cache key`) of every action, normalized: the checkout's path and this host's record of the key are removed, so the document is the same bytes in any place and survives a bundle to another host. The builder reports as the repository's configuration the one it was given and, under `reprobuild`, for every action its weak key and a digest of the identities of its declared inputs and its producers' evidence. In composable mode the entry identity is therefore the shipped one over Agent Harbor's inputs (revision, path, toolchain, tenant, configuration) and Reprobuild's own keys (a whole-workspace entry is keyed by Agent Harbor's inputs over the exact selection alone, as the default backend's is, and carries the same documents for `compatible`): a flag, a define, a compiler, a source file or a generated input that changes any action's key changes the identity, and the checkout's path alone does not (unless the project's keys depend on it, below).
- **`compatible`.** The backend's own differences (tenant, builder, toolchain, selection, revision, path, `configuration.<key>`) are given with, for every action whose documents differ, `repro cache explain`'s causes (`reprobuild.<kind>`: `flag`, `define`, `toolchain`, `dependency`, `input`, `environment`, …, RBC4's classification; `left` and `right` carry the action, the cause's subject and its value on each side). The causes are Reprobuild's, read from the stored documents, so they are available for an artifact that arrived by `import`. When `repro` cannot explain (it is not installed on this host), the difference `reprobuild.explanation-unavailable` says so and the backend's own differences stand.
- **Declaring a project composable** (`ah_reprobuild_cache::declaration::declare_cache_mode`, also `ah-reprobuild-cache-backend declare`). Whole-workspace is always allowed. Composable is allowed for a project only when (1) `repro cache sharing` (RBC5, `reprobuild.cache-sharing.v1`) says `per-library`, and (2) its keys do not depend on its path: the key documents of every action, planned in two copies at different paths and depths, have equal weak keys and equal input identities. `none` and `per-build` are whole-workspace: as RBC5 measures them, a typed `cargo` build and a CMake project through the Reprobuild generator are `none` (on Linux, and the declaration is computed from the planned graph on the host it runs on), so they are declared whole-workspace; a C library built by a build file under a store-realized toolchain is `per-library`. A project that fails (2) is refused with the conformance law it would break, `identity-ignores-incidental-paths`, and the actions that differ; the suite fails the same law on that project, so the refusal is not a claim the suite cannot check. The declaration is a check made by whoever selects the mode; the backend process serves the mode it is started with and is held to the laws of that mode either way.
- **Limits.** The backend does not need a Reprobuild record to travel between checkouts (on macOS it does not, RBC6): it needs the keys to be path-independent and configuration-keyed, which `repro cache key` shows without running the action. Building copies the member's tree (without `.git` and `.repro`), which is proportional to the member's size. Two requests of one store build one after the other (a lock on the working copies).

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
- **Eligibility selects the contraction.** When an agent is not admissible on some repositories of a starting point (by the repository classification and policy of [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)), admission offers the **largest remaining selection** that satisfies every remaining repository's policy and keeps the dependency closure closed, instead of refusing. If an excluded repository is a dependency of a remaining one, the session is refused and the dependency is named. The offer and its refusal are recorded in the contraction record, and an explicit refusal by the caller stays available.
- **Monorepo subsets.** Contracting to part of a repository is not a rename of the repository. Version 1 supports it as a focus aid only (NSP-AREQ11): a sparse working tree over a copy-on-write instance, with coherent Git state. A session that needs enforced isolation on part of a repository is refused, because the repository's object store still holds the excluded content. [Monorepo path subsets (NSP6)](#monorepo-path-subsets-nsp6) below specifies it.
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

A session over the full selection records an **empty contraction**: nothing removed, no artifact removed or rebuilt, no reason. Sealing refuses a record that is not of this shape, and one whose remaining selection does not hold every repository of the contract's closure. The preparation refuses a record that does not match the key's current publication (another artifact, another closure or backend mode, or a remaining selection whose dependency closure the materializer's `plan` widens beyond it: a cut dependency is never prepared, and is named). The closure check runs on the composable and the rebuild path alike, before anything is prepared: the remaining selection is planned (not materialized) from the publication's recorded resolution snapshot, and the refusal names each cut edge as `repository → dependency`. A publication that records no resolution snapshot, or whose snapshot is no longer recorded, cannot be checked and is refused (fail closed) for any session that removes a repository. Until NSP5 wires admission to it, a caller computes the record with `plan_contraction` and seals it with `SealInputs::contraction`; a sub-session's contract carries none, because it works in its parent's already-prepared workspace.

**Caches follow the selection.** The session's cache artifact is delivered into the session view at `<session-root>/.ah-cache/`, a store of the publication's backend that holds exactly that artifact: the preparer `export`s it from the executor's backend store and the session store `import`s the bundle (verified against its digest and the backend's own check). Nothing else of the executor's backend store is in the view.

- _Composable._ The artifact is `contract(publication artifact, removed repositories)`. Its members must be exactly the remaining selection; any other answer (including one that keeps a removed repository) is refused, and a backend that answers `rebuild` takes the whole-workspace path below, reported as such. The contracted artifact is recorded like any other ([Artifact records](#artifact-records--nsp2)), naming the starting point. The session's working tree is WA3's copy-on-write instance of the publication's baseline with the removed repositories parked and hidden: by the composable declaration (NSP-AREQ4) each repository's build outputs derive from that repository alone, so the remaining repositories' in-tree outputs are theirs, and the session starts warm. That holds only for content inside repository directories; when the baseline holds anything outside every closure repository's directory (a workspace-level output a recipe wrote at the root), it may derive from a removed repository, and the session takes the rebuild path instead, reporting that reason.
- _Whole-workspace_ (and the rebuild path of either mode). The publication's artifact and baseline are not used: a **contracted baseline** is prepared from the remaining selection itself, with the same pipeline as the starting point's (the remaining selection's closure materialized from the publication's recorded resolution snapshot, `produce` over it, the records registered, the recipe run, the baseline captured), under an updater lock of its own (the key with the reference `contracted-<digest of the remaining selection>`), and reused by a later session with the same remaining selection while it exists. The session view is an instance of it with nothing to park. The session reports the slower path (`cachePath = rebuilt`, with the reason) and the record lists the original artifact as rebuilt. This is always permitted; it is the price of a cache that cannot be contracted soundly.
- A session over the full selection gets the publication's artifact and baseline unchanged (`cachePath = unchanged`).

**What the session can reach.** The view has WA3's enforcement strengths (`selection_isolation`, [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)). On a hosted executor (`enforced`) the session's hidden paths add, to WA3's, every directory of the executor's preparation that can hold a removed repository or anything derived from it: the whole preparation state directory (backend stores, artifact records, member index, baseline roots, instance store) and the materializer's cache and state; the session's own root, below one of them, stays reachable. A copy-on-write instance whose clone holds more than the session root (a ZFS clone is a clone of the whole dataset the baseline was captured from) also hides the rest of its clone, wherever the provider mounts it (WA3 amendment, [Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views)). On a developer machine (`focus`) only the parking directory is hidden, as in WA3.

**Contracted images.** A contracted starting point's image is built from the remaining repositories, never from a larger image: one layer per remaining repository (its directory, as the contracted session's working tree holds it: from the publication's baseline on the composable path, from the contracted baseline on the rebuild path), then one layer holding the session cache store of the contracted artifact. `Preparer::contracted_image_layers` returns that layer plan; the local image adapter's OCI image-layout builder (`ah_starting_point::local_image_adapter::OciLayoutImageBuilder`, [Session Starting Points](Session-Starting-Points.md#image-backed-starting-point-layers)) writes it. No layer of the result holds a removed repository's bytes, so there is nothing a lower layer could still expose.

#### Monorepo path subsets (NSP6)

A session may be focused on **path prefixes of one remaining repository** (a monorepo path subset). It serves NSP-AREQ1, NSP-AREQ5 and NSP-AREQ6 under NSP-AREQ11: the subset focuses the agents and does not isolate them.

**The record.** The contraction record carries the focus as `focus`: `repository` (one of `remainingRepositories`), `prefixes` (sorted, unique paths inside the repository, as a definition's `paths` prefixes) and `isolation`, which is always `focus-only`. `plan_path_contraction` computes it from the caller's focus; without one, a publication of a definition that selects `paths` focuses its sessions on its own prefixes (the publication records them as `focus`), and a caller's focus on such a starting point must lie within them. A focus removes no repository, so it needs no reason (one may be given). With a whole-workspace backend the record lists the publication's artifact as rebuilt (`rebuiltArtifacts`), as for a removal. Sealing (`contraction_refusals`) refuses a focus on a repository the session does not keep, without prefixes, with prefixes that are not sorted, unique paths inside the repository, and a focus whose `isolation` is anything but `focus-only`: asking for enforced isolation of part of a repository is refused with a reason naming NSP-AREQ11 and the object store, which is how an admission rule requiring `enforced` over a path subset is refused.

**Refused before preparation.** A session that needs `enforced` isolation (a hosted executor) is never given a path subset: `Preparer::start_session` refuses a record with a focus at a hosted placement before it reads or prepares anything, and WA3's session-view store refuses a focused request whose isolation is `enforced` before it records an instance (`SessionViewError::EnforcedPathIsolation`, naming NSP-AREQ11 and that the repository's object store holds every path). The same session over whole repositories is admitted and reports `enforced`.

**What the view holds.** The remaining selection is planned from the publication's recorded snapshot with the focus as the plan's path selection; the materializer answers its build inputs (`path_selection.inputs`, [Workspace Repositories](Workspace-Repositories.md#project-materializer-protocol)), and the repository's **sparse directories** are the prefixes and those inputs. The session view is WA3's copy-on-write instance with the focused repository's working tree restricted to the sparse directories by Git's sparse checkout in cone mode ([Workspace Repositories](Workspace-Repositories.md#full-workspace-starting-points-and-session-views), "Path subsets of a repository"): the sparse directories in full, the files directly in the repository's root and in each directory leading to one (manifests, lock files and build scripts a build of the subset reads), Git's state coherent (`git status` reports nothing; no file shows as deleted), and every other directory absent from the working tree. The session records `selection_isolation = "focus"`, and the record's focus says `focus-only`.

**Caches follow the prefixes.**

- _Composable._ The session's artifact is `contract(publication artifact, removed repositories, paths = {repository, keep: sparse directories})`: the focused repository's part cut to the subset, the other remaining repositories' parts whole. The answer is checked as for a removal (exactly the remaining selection), and the part covering the focused repository must not be the publication's uncut member artifact. The cut artifact is recorded like any other and delivered into `.ah-cache`. The view is the warm clone of the publication's baseline, sparse. Two cases take the rebuild path instead, reporting why: a backend reporting schema revision 1, and a baseline whose focused repository holds untracked files (build outputs) directly in its root or in a directory leading to a sparse directory, which the cone keeps but which may derive from any path of the repository (`untracked_on_cone_levels`; NSP4's check for content outside every repository directory applies as well).
- _Whole-workspace_ (and the rebuild path of either mode). A **contracted baseline** is prepared over the subset: the remaining selection's closure is materialized from the publication's snapshot, the focused repository is made the same sparse working tree before anything is produced or built, `produce` runs over that layout with the subset in the configuration (`ah.paths` = `{repository, keep}`, so its identity differs from the whole repository's), the recipe runs in it and the baseline is captured, under the updater key `contracted-<digest of the remaining selection and the focus>`. The session view is an instance of it, sparse in the same way, and reports `cachePath = rebuilt` with the reason. The selected package's build in the session therefore finds only the subset's outputs.
- No cache artifact the session receives holds build output of a path outside the subset. Its Git object store holds every path of the repository at the pinned commit, and the excluded paths' sources stay readable through Git: that is the focus-only limit of NSP-AREQ11, not a defect.

**Not in version 1.** Enforced isolation of part of a repository (it needs a partial clone that never fetches the excluded paths); a focus on more than one repository of a session; contracted images of a path subset: `Preparer::contracted_image_layers` gives the focused repository's layer as the baseline holds the directory, a full checkout with the build outputs of every path, not the sparse view (focus-only, like the view's object store; accepted on 2026-11-20 as following from NSP-AREQ11); eligibility-driven focus at admission, which is NSP5's admission offer extended to paths.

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
