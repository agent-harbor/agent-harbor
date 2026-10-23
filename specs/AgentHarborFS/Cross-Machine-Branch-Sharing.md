---
title: Cross-Machine Branch Sharing
status: proposed
last_updated: 2026-10-14
---

# Cross-Machine Branch Sharing

## Summary

Extends AgentHarborFS so that **branches and snapshots can be addressed by stable, content-verifiable identifiers and shared between machines**. A URL like `agent-harbor://fs/branch/<bid>?host=<host>` resolves to a locally materialized view of a branch that originated on a different machine, with the heavy lifting (blob deduplication, lazy fetch, integrity verification) handled by the AgentHarborFS daemon. The same content-addressed blob store underpins an extension to [AHR files](../ah-agent-record.md): an AHR can optionally carry a snapshot's contents — either a _slim_ delta against the merge-base for VCS-tracked files only, or a _full_ snapshot of everything in the branch — so an agent session can be replayed on a recipient machine with the exact filesystem state the original agent saw.

This is the design substrate for several user-visible features that other specs reference:

- The editor extensions' [`agentharborfs://` virtual FileSystemProvider](../Editor-Support/VS-Code-Extension-PRD.md#task-to-workspace-coupling) (Model C) becomes a cross-machine read mechanism, not just a single-machine preview.
- "Share this task" gestures in the WebUI and editors produce a URL that a colleague can open in their own editor.
- AHR-based artifacts (bug reports, reproductions, archival recordings) can carry just enough filesystem state to be replayed faithfully.

## Goals

- A branch or snapshot has a **stable, globally-unique identifier** with a built-in content fingerprint. Two machines computing the identifier for the same content arrive at the same value; tampering is detectable. [status:proposed]
- A URL identifies a branch/snapshot and tells the resolver where to find its content. The URL is small enough to paste into chat / GitHub comments / email. [status:proposed]
- The receiver materializes the branch lazily: only blobs the user actually opens get fetched, deduplicated against blobs the receiver already has. [status:proposed]
- AHR files can optionally carry the content (slim or full mode) so the URL is not required for replay if the recipient has the AHR. [status:proposed]
- All transport flows through the existing `ah webui` daemon's REST API; no new transport, no new daemon, no protocol fork. [status:proposed]
- Works between machines that don't share storage and are not on the same LAN, given an existing AH account-level relationship between the two users (or a public-share token). [status:proposed]

## Non-Goals

- **Real-time live syncing of two writable branches across machines.** Branches sync from a single authoritative source (the originating daemon or a captured AHR); divergent writes on the receiver create a new local branch, they do not propagate back. Multi-master live sync is a separate, larger problem. [status:proposed]
- **A new file-sync product.** This is a sharing primitive for agent-harbor's existing branch model — not a replacement for git, rsync, or Dropbox. [status:proposed]
- **End-to-end encryption of branch contents at rest on intermediary servers.** Phase 1 assumes the AH backend (when used as a rendezvous) is trusted. E2E encryption with sealed-sender semantics is a Phase 2 stretch. [status:proposed]
- **Replicating snapshots to public CDNs.** Hosts serve their own blobs; an AH-operated rendezvous service may proxy/cache by policy, but content does not get pushed to anonymous storage. [status:proposed]

## Related Documents

- [AgentHarborFS Snapshots and Branching](AgentHarborFS-Snapshots-and-Branching.md) — current local snapshot/branch model. This spec extends the identifier scheme and blob store; the local model is unchanged.
- [AgentHarborFS Backing Storage Lifecycle](AgentHarborFS-Backing-Storage-Lifecycle.md) — defines when blobs are materialized to disk vs kept in memory. The CAS blob index plugs in alongside.
- [AgentHarborFS Control Messages](AgentHarborFS-Control-Messages.md) — gains new messages for sync (`blob.fetch`, `branch.import`, etc., see [Daemon API](#daemon-api)).
- [ah agent record (AHR)](../ah-agent-record.md) — file format that gains the two new carrying modes documented [below](#ahr-extension-snapshot-carrying-modes).
- [Handling AH URL Scheme](../Handling-AH-URL-Scheme.md) — registration of `agent-harbor://` at the OS level. The new path forms documented [below](#url-scheme) extend that handler.
- [REST API](../REST-Service/API.md) — gains a small `/agentharborfs/blobs/...` and `/agentharborfs/branches/<bid>/manifest` surface.
- [Editor Support — overview](../Editor-Support/Editor-Support.md), [VS Code](../Editor-Support/VS-Code-Extension-PRD.md), [Emacs](../Editor-Support/Emacs-Extension-PRD.md), [Vim](../Editor-Support/Vim-Extension-PRD.md) — the user-visible consumers of cross-machine URLs.
- [Composable Branch / Agent Workflow](../Composable-Branch-Agent-Workflow.md) — the task ↔ branch mapping.
- [Remote Mode](../Remote-Mode.md) — how a client talks to a remote `ah webui`. Cross-machine sharing reuses the same auth path.

## Identifier Scheme

### Snapshots — content-addressed

A **snapshot identifier** is a self-describing string of the form:

```
ah1s:<algo>:<root-hash>[:<size>]
```

- `ah1s` — versioned prefix ("AgentHarborFS v1 snapshot").
- `<algo>` — content-hash algorithm. Initial: `b3` (BLAKE3); reserved: `s256` (SHA-256) for compatibility footprints. [status:proposed]
- `<root-hash>` — base32 (RFC 4648 no-pad, lower-case) encoding of the snapshot's **Merkle root**. The Merkle tree is computed bottom-up over a canonicalized serialization of the snapshot's directory tree (see [Merkle structure](#snapshot-merkle-structure) below).
- `<size>` — optional approximate uncompressed payload size in bytes, base-10. Used for fetch progress estimation; not authenticated.

Example: `ah1s:b3:k5j7n2r4x8q9w3t6m1f0z2p5l7v9b8d4c6a1e0g3h5i7j9k2`

This identifier is the **canonical name** for the snapshot. It is:

- **Globally unique** by construction (BLAKE3 collision resistance).
- **Stable**: any party computing it from the same content arrives at the same string.
- **Verifiable**: anyone holding the snapshot's content can recompute it and check against the received identifier; any tampered blob fails the check at fetch time.
- **Deduplication-friendly**: two snapshots that contain identical file blobs share blobs at the CAS layer regardless of how they were created.

### Branches — stable identity + content fingerprint

A **branch identifier** is:

```
ah1b:<branch-uuid>:<base-snap-id>:<delta-root-hash>
```

- `ah1b` — versioned prefix.
- `<branch-uuid>` — UUIDv7 (time-ordered) generated at branch creation. Stable across the branch's lifetime. Identifies the branch as a _logical_ object (i.e., distinguishes two branches that happen to contain the same content at one point in time).
- `<base-snap-id>` — the snapshot ID the branch was forked from. Carries the merge-base for delta computation.
- `<delta-root-hash>` — Merkle root over the _delta_ (set of files added/modified/deleted relative to `<base-snap-id>`). Recomputed whenever the branch is mutated; advertised externally only when the branch is being _shared_ (during a `sandbox-retarget` response, an AHR export, or a `share` action).

A branch identifier with a frozen `<delta-root-hash>` denotes a specific point-in-time view of the branch. The branch's owning daemon issues a new identifier whenever it advertises a fresh view — the same UUID, a new delta hash. Receivers that pull the branch by UUID always receive the latest advertised view, modulo the host's `branch.manifest` cadence.

### Snapshot Merkle structure

Snapshots are hashed as a Merkle tree, mirroring AgentHarborFS's directory tree:

- **Blob node** (one per file content): `h_blob = H(file-bytes)`. Files larger than 1 MiB are chunked into 1 MiB pieces (Rabin-fingerprint boundaries are a Phase 2 optimisation; fixed chunks are fine for Phase 1) and hashed as a length-prefixed list of chunk hashes — call this a _chunked-blob_ node.
- **Inode node** (one per file/dir entry): `h_inode = H(kind || mode || uid || gid || mtime || xattr_root || data_root)` where `data_root` is the blob/chunked-blob root for files, and the directory-tree root for directories. POSIX xattrs are hashed via their own sub-Merkle to keep blob hashes content-only.
- **Directory node**: `h_dir = H(sort-by-name([h_inode_1, h_inode_2, ...]))`. Sorting by raw UTF-8 byte sequence — case sensitivity tracked at the inode level, not the directory hash level.
- **Snapshot root**: `h_dir` for `/`.

This is essentially Git's tree+blob model with a deeper inode layer to capture filesystem metadata (mode, xattrs, mtime) that Git ignores. The choice of BLAKE3 over SHA-1 gives stronger collision resistance, hardware acceleration, and built-in chunk-tree mode that aligns with chunked-blob storage.

### Branch delta hash

The delta hash is computed by:

1. Walking the branch's CoW overlay and collecting the set of paths that differ from `<base-snap-id>`.
2. For each differing path, emitting one of:
   - `(path, "added", h_inode)`
   - `(path, "modified", h_inode_old, h_inode_new)`
   - `(path, "deleted")`
3. Sorting by `path`.
4. Hashing the resulting canonical byte stream.

This is the same diff manifest the [editor refresh protocol](../Editor-Support/Editor-Support.md#the-retarget-protocol) consumes — sharing one canonical form between the snapshot-diff use case and the branch-sync use case.

## URL Scheme

Extends the existing `agent-harbor://` registration ([Handling-AH-URL-Scheme.md](../Handling-AH-URL-Scheme.md)).

### Path forms

```
agent-harbor://fs/branch/<bid>[/<path>][?host=<host>]
agent-harbor://fs/snapshot/<sid>[/<path>][?host=<host>]
agent-harbor://fs/task/<task-id>[/<path>][?host=<host>]
```

- `<bid>` — branch identifier as defined above (`ah1b:...`). Phase 1 may also accept a bare UUIDv7 with `host=` providing the namespace.
- `<sid>` — snapshot identifier (`ah1s:...`).
- `<task-id>` — opaque task id; the daemon resolves it to the task's current head branch.
- `<path>` — optional file or directory within the branch/snapshot. URL-encoded. The trailing slash is meaningful (directory vs file disambiguation only matters for the OS-level handler's choice of "reveal in finder" vs "open file").
- `host` (query, optional) — hint about where to fetch content. Three forms:
  - Omitted: assume the local daemon has the branch.
  - `host=<host-id>`: the AH directory-server-issued host identifier (DNS-like). The local daemon performs a lookup via its configured rendezvous (typically the user's organization's AH backend) to find a reachable endpoint.
  - `host=https://example.com:8443`: explicit endpoint URL. Bypasses rendezvous.
- Capability bearer tokens are intentionally not carried in URL query parameters for multi-tenant deployments. When a share token is issued, clients pass it out of band and the receiver attaches it as `Authorization: Bearer <token>` to manifest, AHR, and blob requests. Query-token URLs are legacy single-user compatibility only.

### Rendezvous directory lookup

The Phase 3 daemon implementation resolves host IDs with:

```
GET {rendezvous.url}/hosts/{host-id}
```

The response is JSON. A direct response returns an `endpoint` (aliases `baseUrl` /
`base_url`) and may include `bearerToken` (aliases `bearer_token`, `authToken`,
`auth_token`, or `token`). A NAT/proxy response may instead return `proxy` with
`endpoint`, `mode`, optional `sourceHostId`, and optional bearer token. The
receiving daemon uses the selected endpoint as the AgentHarborFS source base URL,
attaches the returned bearer token to manifest/blob requests, and, for proxy
responses, sends `X-Agent-Harbor-Source-Host` and `X-Agent-Harbor-Proxy-Mode`
headers so a relay can route to the source host.

### Examples

```
# A branch on the user's own machine, no host hint needed
agent-harbor://fs/branch/ah1b:01HZQT…:ah1s:b3:k5j7…:ah1d:b3:m2p4…

# A specific file in that branch
agent-harbor://fs/branch/ah1b:01HZQT…:ah1s:b3:k5j7…:ah1d:b3:m2p4…/src/lex/parser.rs

# A colleague's branch, resolved via the org's rendezvous
agent-harbor://fs/branch/ah1b:01HZRN…/?host=acme.ah.example.com

# A public capability link to a snapshot for a bug report
agent-harbor://fs/snapshot/ah1s:b3:n7m4…?host=share.ah.example.com&token=ZWY3M2I5Yz...
```

### URL-handler behaviour

When the OS routes an `agent-harbor://fs/...` URL to the AH URL handler:

1. Parse and validate the identifier.
2. Determine the local materialization strategy from the URL's path component:
   - No `<path>`: the goal is to make the whole branch/snapshot available at a stable local mount path (`/mnt/agentharborfs/imports/<bid>/` or platform equivalent) and open the user's default agent-harbor surface (WebUI Task Details if a task is known; otherwise a "Browse Branch" view).
   - With `<path>` ending in `/`: reveal the directory in the user's file manager (or in the editor's file explorer if invoked from an editor).
   - With `<path>` ending in a file name: open the file in the user's default editor for that file type.
3. Ask the local daemon to ensure the branch/snapshot is _mounted_ (this triggers the daemon's import flow — see [Sync protocol](#sync-protocol)).
4. Forward the resulting local path to the editor/file-manager.

The URL handler is intentionally thin; all heavy lifting is in the daemon.

## Sync Protocol

Pull-based, blob-level, lazy. The daemon never _pushes_ blobs unsolicited.

### Initial import (lightweight)

When a client first encounters a foreign identifier (`ah1b:...` or `ah1s:...`):

1. Local daemon contacts the host (directly or via rendezvous) and calls `GET /api/v1/agentharborfs/branches/<bid>/manifest` (or `/snapshots/<sid>/manifest`).
2. Host returns the **manifest**: a JSON or Cap'n Proto document listing every inode in the branch with `(path, kind, h_inode, h_data, size)` tuples plus the base-snapshot reference. The manifest is itself content-hashed and the manifest hash is cross-checked against the URL's `<delta-root-hash>` (for branches) or `<root-hash>` (for snapshots).
3. Local daemon registers the branch as a _lazy_ import: a virtual directory tree where inodes are populated from the manifest but file content blobs are not yet fetched.
4. The receiver's view of the branch becomes accessible at its local mount path immediately. `ls`, `stat`, directory traversal all return the right answers from the manifest. Reads of file content block until the relevant blob is fetched.

Manifest size: dominated by `(path, hashes, size)` — roughly 200 bytes per file. A 50 000-file workspace's manifest is about 10 MB, gzip-compressible to ~2 MB. Acceptable for the initial transfer.

### Lazy blob fetch

On the first `read(2)` against a not-yet-fetched file (or chunk of a chunked file):

1. Daemon checks its local CAS blob store; serves locally if present.
2. Otherwise issues `GET /api/v1/agentharborfs/blobs/<algo>/<hash>` against the host. Response body is the blob bytes (Brotli- or zstd-compressed by Accept-Encoding negotiation).
3. Daemon verifies the response by recomputing `H(bytes) == hash`; rejects mismatches.
4. Stores the blob locally (CAS-keyed) and serves the read.

Subsequent reads of the same blob hit the local CAS — no network. Storage deduplication is automatic because blobs are content-keyed.

**A hash in a manifest is a claim, not a capability.** A manifest is written by whoever sent it, so it can name the hash of content its sender never had. Where the receiver's blob store holds one user's content (a single-user daemon), a blob already present is that user's and step 1 reuses it, whichever import or work stored it. Where the store is shared by several organizations (a hosted server), an import reuses only the blobs it holds: those its own AHR upload carried and those it fetched from its source and verified itself. Any other blob is fetched from the source as in step 2, even when the store already holds the bytes, or refused for an offline AHR import ("not carried"). The same holds for everything an import hands out as its own: the blob route, a share of the import, its AHR export, and the fetch status and prefetch counts, which never report another organization's blob as present ([Hosted-Tenant-Isolation.md](../Hosted-Tenant-Isolation.md#design-rules-for-hosted-data-access), design rule 12).

### Snapshots a hosted session's executor holds

A hosted session's workspace is on its organization's executor, and so are its
snapshots: the executor takes them in its own AgentHarborFS snapshot service,
and the hosted server keeps only a registry entry naming the session, and so
the executor, that holds each one
([Hosted-Tenant-Isolation.md §The server's own filesystem](../Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).
The manifest of such a snapshot is served by its executor through the hosted
server, and so is a blob, read with the snapshot it belongs to
(`GET /api/v1/agentharborfs/blobs/{algorithm}/{hash}?snapshot={id}`): the
executor releases the blob only if that snapshot's manifest names it, so a
content hash alone is still not a capability (design rule 12). A seek view and
a branch's fork are materialized on the executor, beside the workspace. The
hosted server's own blob store never holds that content. The generic snapshot
routes (`GET /api/v1/snapshots`, a snapshot, a diff, a deletion and the reclaim
route) resolve such a snapshot through its registry entry too: the list and the
snapshot from the registry, the diff and the deletion on the executor
([Hosted-Tenant-Isolation.md §The server's own filesystem](../Hosted-Tenant-Isolation.md#the-servers-own-filesystem)).

### Prefetch and warm-up

A `POST /api/v1/agentharborfs/branches/<bid>/prefetch` request (with optional path-glob filters) tells the daemon to eagerly fetch matching blobs. The editor extensions issue this when the user focuses an imported branch, scoped to the manifest's "likely to be opened soon" set — i.e. all files that are not in `.gitignore`, plus the top 200 most-recently-modified files. This makes the first-open experience feel responsive without warming up node_modules or build artifacts.

### Garbage collection

Imported blobs and manifests have a TTL (default 30 days, configurable). The daemon periodically GCs CAS entries whose only references are expired imports. Imports referenced by saved bookmarks or open editor windows are pinned.

### Daemon API

```
GET  /api/v1/agentharborfs/branches/<bid>/manifest        → manifest JSON, ETag = manifest hash
GET  /api/v1/agentharborfs/snapshots/<sid>/manifest       → manifest JSON
GET  /api/v1/agentharborfs/blobs/<algo>/<hash>            → blob bytes
POST /api/v1/agentharborfs/branches/<bid>/prefetch        → kicks off background fetch
GET  /api/v1/agentharborfs/branches/<bid>/status          → fetch progress, % materialized
POST /api/v1/agentharborfs/imports                         → ad-hoc import from an `agent-harbor://` URL
DELETE /api/v1/agentharborfs/imports/<import-id>          → drop a local import (frees CAS refs)
```

The daemon's existing [AgentHarborFS control message](AgentHarborFS-Control-Messages.md) channel grows matching local-side operations (`blob.fetch`, `branch.import`, `branch.list_imports`) so that other AH binaries can drive imports without going through the REST loopback.

## AHR Extension: Snapshot-Carrying Modes

[AHR files](../ah-agent-record.md) today record PTY bytes and instructions. The extension adds optional **payload sections** that carry the workspace state — keyed off the same CAS blob store used by sync.

### File layout (extension)

AHR's existing append-only sectioned format gains two new section kinds:

- `0x10 SNAPSHOT_MANIFEST`: a manifest as defined in [Sync protocol](#sync-protocol). Up to one per snapshot the AHR references.
- `0x11 SNAPSHOT_BLOB`: a single CAS blob (header: `algo`, `hash`, `compressed_size`, `uncompressed_size`; body: compressed bytes). Many per file.
- `0x12 SNAPSHOT_INDEX`: an index of `(hash → offset_within_ahr)` for O(1) blob lookup when reading from the AHR. Written once at session end (the AHR's finalization pass).

Sections are written interleaved with the existing PTY/instruction sections — payload bytes do not block the recording loop.

### Two carrying modes

Both modes are content-deduplicating: an unchanged file is referenced from the manifest by hash but its bytes are not duplicated inside the AHR if some prior section already carried them, and chunked-blob mode shares chunks across multiple files.

#### Slim — `vcs-delta`

Only carries blobs for files that are:

- VCS-tracked on the branch and differ from the branch's merge-base, OR
- Currently dirty in the working tree (unsaved changes the agent was iterating on), OR
- Listed in a configurable allowlist (`record.snapshot.include` in [Configuration](../Configuration.md)).

Excludes everything covered by `.gitignore` plus a default exclusion list (`node_modules/`, `target/`, `.cache/`, `__pycache__/`, etc., overridable). The manifest still lists every file in the workspace (with hashes) — only the _blob payloads_ are omitted. A receiver opening a slim AHR sees all the right paths and metadata; opening an excluded file triggers a `404` style error ("blob not carried; if the source host is reachable, the daemon will lazy-fetch") and falls back to remote fetch when available. On a store shared by several organizations an omitted blob stays "not carried" even if the store holds those bytes for someone else (see [Lazy blob fetch](#lazy-blob-fetch)).

An imported manifest must describe a tree. Every path names one entry, and every entry's ancestors are directories: an entry under a file or symlink entry is refused before anything is stored or materialized. Otherwise a manifest naming `a` as a symlink to a directory outside the import, then `a/x` as a file, would make a receiver without FUSE, which materializes the tree on disk, write `a/x` through the link. A materialized file is created exclusively, never through a link already at its path, and every directory above it is created one component at a time and refused if it already exists as anything but a directory, so a filesystem that resolves two spellings to one entry (a case-insensitive one) cannot route a write through a link either.

Typical size: a few MB for a normal feature-branch session (the actual touched files plus the patches). Suitable for pasting into a bug report.

#### Full — `full-snapshot`

Carries every blob in the manifest. No exclusions. The resulting AHR is a fully self-contained recording: it can be imported on a machine with no network access to the source host and the recipient sees the exact workspace state the agent operated in, including build artifacts, generated code, and any non-VCS files that influenced the agent's decisions.

Typical size: highly variable; a Rust project with a warm `target/` is tens of GBs, a Python project with `venv/` is hundreds of MBs. Recommended for archival reproduction and post-incident forensics, not for casual sharing.

#### Hybrid (Phase 2)

A third mode, `vcs-delta-plus-pointers`, carries the slim payload _plus_ every excluded file's hash with the source-host URL embedded. Opening an excluded file falls back to lazy fetch from the original host transparently. This is the most-shareable mode for environments where the source host is expected to remain reachable.

### CLI surface

```
ah agent record export <session-id> --include-snapshot=slim   --out session.ahr
ah agent record export <session-id> --include-snapshot=full   --out session.ahr
ah agent record export <session-id> --include-snapshot=none                       # current behaviour
ah agent record import session.ahr                                                 # registers as a local import
```

The default for `ah agent record export` remains `--include-snapshot=none` for backwards compatibility; users opt into payload-carrying explicitly.

## Trust, Authentication, and Authorization

Three trust regimes, picked per URL by the issuer:

### 1. Account-linked

The URL omits `token`; the receiver's daemon authenticates to the host using the receiver's existing AH credentials. The host's authorization layer (organizations, RBAC) decides what the receiver may access. Standard pattern for intra-team sharing.

### 2. Capability token

The share response returns a URL and a separate short-lived bearer token. The host issued the token with a specific identifier scope (this branch, this snapshot, optionally a path subset) and an expiry. A receiver that has both values can fetch within that scope until expiry by sending the token in the `Authorization` header. Use case: bug-report links, "share this snapshot with a non-AH user."

Tokens are issued by `POST /api/v1/agentharborfs/share` with `{ identifier, scope, ttl }` and returned alongside a shareable URL. Revocable.

### 3. Local-only

The URL has no `host=`; the receiver's daemon will only honour it if it already has the manifest locally (i.e. the URL is essentially a permalink to a local import). The OS URL handler refuses to perform a remote fetch.

### Integrity

In every regime, the receiver's daemon verifies every blob's hash on receipt. The manifest's hash is independently verified against the URL's identifier. A compromised host can DoS (refuse to serve) but cannot serve corrupted content without immediate detection. End-to-end encryption against the rendezvous server is a Phase 2 enhancement; in Phase 1, the trust boundary is the host that originated the manifest.

## Editor Integration

The editor PRDs ([VS Code](../Editor-Support/VS-Code-Extension-PRD.md), [Emacs](../Editor-Support/Emacs-Extension-PRD.md), [Vim](../Editor-Support/Vim-Extension-PRD.md)) already describe single-machine `agentharborfs://` preview via a custom FileSystemProvider / read-only buffer / floating window. The cross-machine extension is small:

- The editor's URI handler accepts `agent-harbor://fs/...` URLs and routes them to the daemon's `POST /api/v1/agentharborfs/imports` endpoint. The daemon returns a local mount path; the editor opens it.
- The editor's "Open in new window/frame/pane" action (per editor) sets the workspace folder to the local mount path. From the editor's perspective, the foreign branch is now indistinguishable from a local one — same file watchers, same LSP, same git plugin behaviour.
- Cross-task preview (Model C in the VS Code spec) for _remote_ tasks fetches via the daemon rather than reading a local path, but the in-editor URI scheme can stay the same — the daemon hides the locality difference.

This spec does not add a macOS FSKit current-branch volume teardown or live-retarget path. The macOS Model B question is resolved by the shared M36 decision record in [Editor Support milestones](../../milestones/Editor-Support/Editor-Support.milestones.org): macOS opens imported or focused branches via Model A (window-per-task) and does not support live in-window retarget.

The change manifest used by the [retarget protocol](../Editor-Support/Editor-Support.md#the-retarget-protocol) is the same diff format used by branch sync: editor extensions implement one consumer of the manifest, regardless of whether the diff came from a local mount swap or a remote branch advertisement.

## "Share This" Gestures

Several surfaces in agent-harbor expose a _Share_ action that produces an `agent-harbor://fs/...` URL:

- **WebUI Task Details page**: a _Share_ button on the focused-task header — the user picks a scope (the head snapshot, the current branch, a specific file), a TTL, and whether to issue a capability token or rely on org-membership; the resulting URL is copied to the clipboard.
- **Editor sidebars**: a row action on each task — the same picker, scoped to the task's branch.
- **CLI**: `ah branch share <bid> [--expires <duration>] [--token]` prints the URL.

This is a usability layer over `POST /api/v1/agentharborfs/share`. The picker and the surfaces are scoped in the appropriate UI spec; this spec only defines the URL the picker produces.

## Implementation Phases

| Phase | Scope                                                                                                                                                                                          | Notes                                                                       |
| ----- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------- |
| 1     | CAS blob store inside the existing AgentHarborFS daemon; snapshot identifier scheme; local-only URL handling (`agent-harbor://fs/branch/<bid>` resolving to an already-imported local branch). | Foundation. No remote fetch yet.                                            |
| 2     | Daemon `GET /agentharborfs/blobs/...`, `GET /agentharborfs/branches/<bid>/manifest`, lazy fetch with verification. AHR `--include-snapshot=slim`.                                              | First end-to-end cross-machine import via a local file (no rendezvous yet). |
| 3     | Rendezvous via the user's configured AH backend (`host=<host-id>` resolution). Capability tokens.                                                                                              | Enables URL-only sharing.                                                   |
| 4     | AHR `--include-snapshot=full` and `vcs-delta-plus-pointers` hybrid.                                                                                                                            | Archival + the most-shareable mode.                                         |
| 5     | E2E encryption against the rendezvous server.                                                                                                                                                  | Phase 2 stretch.                                                            |
| 6     | "Share this" UX in WebUI, editors, CLI.                                                                                                                                                        | Surfaces the underlying primitives.                                         |

Phases 1 and 2 unlock the editor-extension cross-machine preview use case for users who can hand-carry an AHR; Phase 3 unlocks frictionless URL sharing.

## Risks

| Risk                                                                                        | Likelihood | Impact | Mitigation                                                                                                                                                                 |
| ------------------------------------------------------------------------------------------- | ---------- | ------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Manifest size grows past ~10 MB for huge workspaces (monorepos), making first-open laggy.   | Medium     | Medium | Phase 1 supports manifest pagination by path prefix. Editors fetch top-level manifest first, sub-tree manifests on demand.                                                 |
| Receivers warm up `node_modules`/`target/` accidentally and waste bandwidth.                | Medium     | Medium | The default `vcs-delta` mode excludes these. The lazy-fetch path treats blobs in default-excluded dirs as "fetch only on explicit read", not prefetch.                     |
| BLAKE3 is not yet ubiquitous in libraries the daemon links against on Windows.              | Low        | Low    | The `blake3` Rust crate is ~stable; the daemon can statically link.                                                                                                        |
| A misbehaving host serves the wrong blob for a hash.                                        | Low        | High   | Verification on receipt always — the daemon never serves unverified bytes to clients.                                                                                      |
| Capability tokens leak via copied URLs.                                                     | High       | Medium | Short default TTL (24 h). Token revocation list. Audit logging on every share-token issuance and use.                                                                      |
| Cross-machine fetch latency stalls the editor's first `read(2)`.                            | High       | Medium | Editors issue `prefetch` for the "likely-needed" set on focus. The blocking read falls back to a streaming UI ("Fetching foo.rs from host…" in the timeline / status bar). |
| Phase 1's local-only mode confuses users who expect remote fetch to "just work" from a URL. | Medium     | Low    | Document scope clearly; the URL handler produces a precise error toast ("This URL references a remote branch but cross-machine sync is not yet enabled in this build").    |

## Open Questions

1. [status:open] Should the daemon use Rabin-fingerprint chunking from day one, or fixed-size chunking with FastCDC as a Phase 2 upgrade? Fixed-size is simpler; content-defined chunking gives much better deduplication on modified files.
2. [status:open] Where does the canonical CAS store live on disk? Two options: alongside the existing AgentHarborFS backstore (sharing the eviction policy), or in a dedicated `~/.local/share/agent-harbor/cas/` directory (simpler eviction, independent of session lifecycle). Probably the latter.
3. [status:open] Rendezvous protocol: is "configurable AH backend URL" enough, or do we need a discovery protocol (mDNS for LAN, signed DNS records for WAN)? Phase 1 ships configurable URL only.
4. [status:open] When two users share the same branch UUID but with different delta hashes (i.e. they've diverged), how does the UI surface this? Probably as "branch fork detected; importing as a new branch" with a banner pointing at the original.
5. [status:open] How does this interact with [Remote Mode](../Remote-Mode.md)? Remote-mode already proxies REST through an AH backend; cross-machine sharing essentially adds a _content_ layer. The two specs need to converge on a single auth pathway.
6. [status:open] AHR slim mode's exclusion default list — should it be a per-language sensible-default (Rust ⇒ exclude `target/`; Node ⇒ exclude `node_modules/`) detected from the workspace, or a single global default? Per-language detected from the manifest's top-level files is friendlier; global is simpler.
7. [status:open] On Windows, the `\Device\AgentHarborFS-<id>` mountpoint per import will need to be cleaned up reliably even after crashes; the daemon needs a startup-time GC pass.
8. [status:open] BLAKE3 vs SHA-256: BLAKE3 is faster and has chunk-tree mode, but SHA-256 is what GitHub, Sigstore, and most enterprises trust. Do we ship both, or pick BLAKE3 and add SHA-256 only if a deployment requires it?
