# Workspace Repositories and Project Materialization

<!-- cspell:words materializers -->

> **Status:** ☐ Proposed workspace source, materializer protocol, and full-workspace starting points.

## Overview

A workspace repository authors shared configuration and project membership. Its
checkout normally occupies the workspace root; an explicitly selected dedicated
repository may supply configuration instead. A materializer maps project selections
to a reproducible repository layout. Reprobuild is one implementation.

Existing workspace detection, per-repository configuration, and starting-point
providers remain the foundation. The current remote-set-derived workspace ID and
`.ah/config.toml` description need explicit migration for this proposal.

## Goals [status:proposed]

- Support an explicit workspace repository and portable shared configuration.
- Materialize projects through a versioned CLI protocol independent of build tool.
- Prepare full workspace starting points and derive authorized session subsets quickly.
- Preserve workspace identity, dependency closure, and reproducibility across selections.

## Planned Changes

### Identity, source, and locations

Extend `.ah-workspace` with an enrolled stable workspace identity and an explicit
workspace repository/source declaration. Bind identity to the tenant/team; repository
membership, local root paths, and session subsets do not change it. New enrollment
creates an identity; migration maps the old registration and retains task/history
references. Copies for the same workspace retain identity; intentional independent
forks enroll separately. Offline enrollment uses a collision-resistant provisional
identity reconciled on registration.

The workspace repository is normally the root checkout containing membership
metadata and `.agents/workspace.toml`. Configuration may instead come from a named
dedicated repository with a pinned commit/path. Select exactly one source; no
implicit discovery of every sibling's workspace file. Record source repository,
revision, relative path, and origin. Distinguish root-repo scope
`.agents/config.toml` from workspace scope `.agents/workspace.toml`, including
single-repo workspaces. A configuration source outside a session's permitted repos
is resolved by the trusted preparer; it is not thereby exposed to the agent.

Committed configuration holds practice selections, execution profiles, workflow
sources/assets, and trigger declarations. It contains credentials references, not
secrets, OAuth tokens, grants, receipts, cursors, or process state. `.ah/` remains
untracked local/runtime state. `.repro/workspace.toml` remains Reprobuild's local
active-project state; `.repro/records/` remains its mechanically written record
store. Neither becomes the AH authored configuration source.

Add workspace-file scope immediately above DB workspace scope and below repo scope
in ordinary precedence. Retain pins and the security floor. Hosted users may use
DB workspace configuration without any Git repository. WebUI Git-backed edits
create a draft commit/PR; deployment records the exact accepted source revision.
DB overrides remain visible with origins/conflicts; they do not silently rewrite
Git. A trusted enrollment explicitly activates server contributions; checking out
an untrusted repository cannot install listeners or grant execution authority.

Legacy `.ah/config.toml` settings are reported during migration and explicitly
imported into the appropriate file/DB scope, preserving effective values. Do not
silently treat a local ignored file as shared configuration or read two competing
workspace files. CLI show/preview reports source selection and migration conflicts.

### Materializer CLI protocol

Add a registered, versioned materializer descriptor containing an executable argv,
protocol version, configuration schema, and required capabilities. Selection of a
materializer uses normal trusted configuration/extension activation; a downloaded
workspace cannot cause arbitrary host script execution through discovery.

The proposed process protocol consumes one JSON request on stdin and emits one JSON
response on stdout; diagnostics go to stderr. Operations:

| Operation     | Request/result contract                                                                                                                                                                                                                   |
| ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `describe`    | Advertise protocol/schema versions, project catalog, supported platforms, and capabilities.                                                                                                                                               |
| `plan`        | Given pinned source, projects and optional repository selection, return dependency closure, stable repo IDs, relative paths, URLs, commit resolution requirements, build inputs, and required credentials. No writes/network/build hooks. |
| `materialize` | Given the authorized resolved plan and destination, create/sync repositories and prepared assets; return actual commits, layout, dependency links, and verification evidence.                                                             |

A plan may name unresolved remote refs; the trusted preparation step resolves and
pins them before execution. Final materialization must match the authorized plan
and resolved revisions. Reject unknown projects, path traversal, overlapping roots,
unsupported capabilities, and dependencies outside the grant. Handle cancellation,
partial progress, and retries with a durable invocation key and destination journal.
Materialization failure never launches an agent into a partial workspace.

Invoke argv directly, not shell-expanded strings. Execute materializers with scoped
repository credentials, destination-only writes, bounded network/build capabilities,
and logged outputs. Their dependencies must fit the granted preparation envelope.
Describe/plan are pure; materialize may fetch/build. Build hooks require the same
explicit authorization as other executable workspace assets.

Proposed CLI:

```text
ah workspace materialize [OPTIONS] <DESTINATION>

OPTIONS:
  --source <REPO@REV>    Workspace repository and source revision.
  --project <NAME>      Project selection; repeatable.
  --repo <ID>           Optional repository subset; repeatable.
  --materializer <ID>   Registered materializer implementation.
  --dry-run             Print plan and required grants; no writes or launches.

ARGUMENTS:
  DESTINATION           Prepared workspace root.
```

A Reprobuild adapter consumes its existing projects/repo-sets/repo fragments and
locks, drives `repro ws enable`/`repro sync` in the isolated preparation destination,
and reports the resolved closure/layout. It does not mutate the user's active
project set or duplicate its metadata parser in AH. Support plain Git layouts via
a simpler adapter. AH owns the protocol and authorization; materializers own their
membership and build conventions.

### Full workspace starting points and session views

Extend starting-point descriptors from one repository/commit to a workspace source
revision, resolved repository commit map, dependency closure, materializer/version,
build recipe, platform/toolchain, and access partition. Preserve existing clean,
dirty, delta, image, and filesystem-provider semantics; dirty state is captured per
repo under the existing cross-environment rules. Cache keys exclude incidental
paths but include semantic preparation inputs and tenant/access boundaries.

Prepare a full workspace baseline under its own authorized preparation principal.
Clone/snapshot it into a private writable session instance; select the execution
profile's projects/repos and dependency closure. Prefer same-filesystem renames of
excluded repository trees into executor-owned storage outside the workspace and
outside the agent's mount/access envelope. Preserve warm artifacts for selected
repos. Never move files out of a user's live checkout or mutate a shared baseline.

Journal planned moves, source/destination ownership, and resulting layout before
publication. Restart completes or restores the journal; locks/fencing prevent
concurrent mutation of one instance. Publish the ready session root only after
verification. On cross-filesystem boundaries use provider-supported projection or
copy into inaccessible storage followed by verified removal from the session view;
report the slower fallback. Cleanup respects active references and pending journals.

Moving a directory is an optimization, not an access control. Hidden repositories,
shared Git object stores, symlinks, mount points, build caches, and materializer
records must remain inaccessible where they reveal excluded code/secrets. Preserve
load-bearing `.repo/` Git directories/alternates in legacy layouts; project selected
Git metadata safely or re-home it with the provider. Reject unsupported layouts
rather than removing infrastructure or mounting the entire excluded object store.
Full baseline preparation does not authorize a narrower session to read every repo.

Use logical workspace identity plus an explicit session view/commit map in task,
search, notification, and Coordinator routing. Local discovery and indexing use
only the visible authorized view. An agent cannot restore a parked repo; expanding
selection is an authorized re-preparation with a new recorded contract. Placement
refuses dependencies/capabilities unavailable on the chosen executor.

### Graph WebUI

The workspace graph surface links projects/repos and preparation evidence to the
workflow's execution profile. Show the selected set, closure additions, source and
commits, unavailable permissions, and starting-point reuse. Preview is pure; edits
produce configuration drafts and never move files in a developer checkout.

## Acceptance Criteria

- Root/dedicated/DB workspace sources resolve consistently from any working directory.
- Project selection retains identity/history and produces a pinned reproducible layout.
- Reprobuild and plain Git adapters implement the same protocol without duplicating resolvers.
- Two isolated sessions derive different subsets from one immutable warm baseline.
- Crash recovery, rename/fallback, linked Git metadata, and denied repo access are
  verified on real filesystem/process boundaries.

## Related Specifications

- [Workspaces](Workspaces.md)
- [Configuration](Configuration.md)
- [Execution Profiles](Execution-Profiles.md)
- [Session Starting Points](Session-Starting-Points.md)
- [Implementation campaign](../milestones/2026-10-06-Workspace-and-Execution-Profiles.milestones.org)
