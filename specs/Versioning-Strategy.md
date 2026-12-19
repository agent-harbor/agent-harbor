# Versioning Strategy

This document defines the versioning strategy for Agent Harbor, including semantic
versioning rules, version locations, tooling, and release workflow.

## Overview

Agent Harbor follows [Semantic Versioning 2.0.0](https://semver.org/) (SemVer) for all
releases. Version numbers take the form `MAJOR.MINOR.PATCH` where:

- **MAJOR**: Incompatible API changes, breaking changes to CLI, configuration, or behavior
- **MINOR**: New features added in a backward-compatible manner
- **PATCH**: Backward-compatible bug fixes, security patches, documentation updates

Pre-release versions append a suffix: `1.0.0-alpha1`, `1.0.0-beta1`, `1.0.0-rc1`.

## Development vs Release Builds

The CLI distinguishes between release builds and development builds at runtime. This
enables identification of builds in logs, telemetry, and support requests.

### Version String Formats

| Build Type  | Format                                            | Example                                                                           |
| ----------- | ------------------------------------------------- | --------------------------------------------------------------------------------- |
| Release     | `X.Y.Z (profile, date, channel C)`                | `0.1.0 (release, 2026-02-18, channel release)`                                    |
| Development | `X.Y.Z-dev+SHA.branch (profile, date, channel C)` | `0.1.0-dev+a1b2c3d.main (debug, 2026-02-18, channel dev, checkout 0123456789ab)`  |
| Dirty       | `X.Y.Z-dev+SHA.dirty (profile, date, channel C)`  | `0.1.0-dev+a1b2c3d.dirty (debug, 2026-02-18, channel dev, checkout 0123456789ab)` |

The last field is the [build channel](Local-State-Channels.md#build-channels)
(`release` or `dev`), followed for a `dev` build by its checkout id. A build
given neither the profile nor the date reports only the channel fields
(`0.1.0 (channel release)`, `0.1.0-dev (channel dev, checkout 0123456789ab)`).

### Build Identification

The build type is the [build channel](Local-State-Channels.md#build-channels),
fixed at build time (`AH_BUILD_CHANNEL`), never derived from git metadata:

- A **release build** is a `release`-channel build: every packaged build of a
  commit on a release ref, tagged or not (the Nix `-release` outputs, the
  release workflows). Its version is the plain workspace version, `X.Y.Z`,
  in `--version` and in the REST `/api/v1/version` response alike.
- A **development build** is a `dev`-channel build: a Cargo build, a dev
  shell, CI, the default Nix outputs. Its version is `X.Y.Z-dev`, followed by
  `+SHA.branch` (or `+SHA.dirty`) when the build was given git metadata.

So a release workflow's tag run and the Nix `-release` output of the same
commit report the same version without anything injecting git metadata.

### Build Metadata

The following metadata is embedded at compile time via `build.rs`:

| Variable          | Description                                                         | Example             |
| ----------------- | ------------------------------------------------------------------- | ------------------- |
| `GIT_SHA`         | Short commit hash                                                   | `a1b2c3d`           |
| `GIT_BRANCH`      | Current branch name                                                 | `main`              |
| `GIT_DIRTY`       | Whether working tree has uncommitted changes                        | `true`/`false`      |
| `GIT_DESCRIBE`    | Git describe output, in `/api/v1/version` only (not the build type) | `v0.1.0-5-ga1b2c3d` |
| `BUILD_PROFILE`   | Cargo build profile                                                 | `debug`/`release`   |
| `BUILD_TIMESTAMP` | Build date (YYYY-MM-DD)                                             | `2026-02-18`        |

### Build info metric

Every Agent Harbor component that serves Prometheus metrics reports the build
it runs as one gauge sample, always `1`, so a dashboard can mark the moment a
host moved to another build:

| Component       | Series                                          | Where                                        |
| --------------- | ----------------------------------------------- | -------------------------------------------- |
| hub             | `ah_hub_build_info{version}`                    | the `--metrics-listen` listener              |
| per-user daemon | `ah_build_info{component="daemon", version}`    | `GET /metrics` on its REST listener          |
| LLM proxy       | `ah_build_info{component="llm-proxy", version}` | the proxy's `/metrics` (both admin surfaces) |

The `version` label of a packaged (release-channel) build is the workspace
version (`0.6.29`): a packaged build embeds no commit, and every fleet build
bumps the version instead, so each pin reports its own value. A Nix dev build
of a committed tree appends `+` and the first 12 hex digits of its commit
(`0.6.29+0123456789ab`), from `AH_BUILD_SOURCE_REVISION`, which only the dev
outputs set (to the flake's `self.rev`); the build fails when it is set to
anything but a full lowercase git commit hash. A Cargo build, or a build of an
uncommitted tree, reports the bare workspace version. The label never carries the build channel or the checkout
id: those stay in `--version`, the PID file and the handshake.

The daemon's `GET /metrics` route exists only on a server that names its
component (`ServerConfig::build_info_component`, set by the per-user daemon);
it needs no credential, like `/version`, and answers that one series. A hub
does not serve it on its REST listener.

### Reproducible Builds

When `SOURCE_DATE_EPOCH` is set (e.g., by Nix), the build timestamp uses that value
instead of the current time. This ensures reproducible builds while still embedding
version metadata.

## Version Locations

The version is maintained in multiple locations that must be kept in sync:

### Primary Source of Truth

| File         | Field                 | Format  | Notes                  |
| ------------ | --------------------- | ------- | ---------------------- |
| `Cargo.toml` | `[workspace.package]` | `X.Y.Z` | Rust workspace version |

### Synchronized Locations

| File                                      | Field                        | Format    |
| ----------------------------------------- | ---------------------------- | --------- |
| `electron-app/package.json`               | `version`                    | `X.Y.Z`   |
| `apps/agent-harbor.com/package.json`      | `version`                    | `X.Y.Z`   |
| `apps/docs.agent-harbor.com/package.json` | `version`                    | `X.Y.Z`   |
| `webui/app/package.json`                  | `version`                    | `X.Y.Z`   |
| `webui/mock-server/package.json`          | `version`                    | `X.Y.Z`   |
| `webui/shared/package.json`               | `version`                    | `X.Y.Z`   |
| `webui/e2e-tests/package.json`            | `version`                    | `X.Y.Z`   |
| `js-libs/sse-client/package.json`         | `version`                    | `X.Y.Z`   |
| `js-libs/milestones-file/package.json`    | `version`                    | `X.Y.Z`   |
| `js-libs/rest-client/package.json`        | `version`                    | `X.Y.Z`   |
| `packages/loop-driver/package.json`       | `version`                    | `X.Y.Z`   |
| `apps/macos/.../Info.plist`               | `CFBundleShortVersionString` | `X.Y`     |
| `apps/macos/.../Info.plist`               | `CFBundleVersion`            | Build num |
| `adapters/macos/.../Info.plist`           | `CFBundleShortVersionString` | `X.Y`     |
| `adapters/macos/.../Info.plist`           | `CFBundleVersion`            | Build num |
| `Cargo.lock`                              | root workspace crate pins    | `X.Y.Z`   |
| `platform/Cargo.lock`                     | root workspace crate pins    | `X.Y.Z`   |
| `public-repo/api/openapi.json`            | `info.version`               | `X.Y.Z`   |

#### Both lockfiles, always together

`platform/` is a git submodule holding a **separate Cargo workspace** with its
own `Cargo.lock`. It is invisible to the root workspace's `--workspace`, yet its
crates depend on root crates by relative path (`ah-analytics =
{ path = "../../../crates/ah-analytics" }`), and Cargo locks a path dependency
together with its version. The `[workspace.package] version` is therefore
recorded in **both** lockfiles, and `cargo update -w` at the root refreshes only
one of them.

`scripts/bump-version.sh` (and so every `just bump-*` / `just set-version`
command) refreshes both by calling `scripts/refresh-cargo-locks.py`. After any
other change that moves a version or a cross-workspace path dependency, run it
yourself:

```bash
just refresh-cargo-locks
```

It uses `cargo metadata --offline`, so it re-pins only what the manifests
invalidated and cannot bump third-party crates; it is a no-op when the locks
already agree, and it fails (rather than skipping the platform leg) when the
submodule is not checked out. `just check-cargo-lock` — the
`cargo-lock-is-locked` prek hook — is the gate that refuses a commit where the
two have drifted apart.

#### The published OpenAPI contract

`public-repo/api/openapi.json` is generated from
`ah_rest_api_contract::openapi_schema()`, and utoipa fills its `info.version`
from the crate version, which is the workspace version. The golden tests in
`crates/ah-rest-api-contract/tests/public_contract_tests.rs` require the
committed file to equal the generated schema exactly, version included, because
the version is how API consumers tell which release a contract describes.
`scripts/bump-version.sh` therefore regenerates the file after refreshing the
lockfiles, using the crate's `dump_openapi` example (the same output as
`ah server --dump-openapi`), and fails the bump if it cannot.

### Derived Versions

These are computed at build time and don't need manual updates:

- **Git tags**: `vX.Y.Z` format, created via `just create-version-tag`
- **Package versions**: Derived from git tags via `git describe --tags`
- **Server role image tags**: `X.Y.Z`, `X.Y` and `latest` (prereleases `X.Y.Z-<pre>` and
  `next`), with `-<variant>` appended last for an image with variants, pushed by the release
  from the tag ([Packaging.md § Server role images](Packaging.md#server-role-images)).
  Approved by Zahary Karadjov, 2026-11-28 (bpp-answers-2026-11-29-si.md).

## Version Bump Commands

Use the following `just` commands to bump versions:

```bash
# Bump patch version (0.1.0 -> 0.1.1)
# Use for: bug fixes, security patches, documentation
just bump-patch

# Bump minor version (0.1.0 -> 0.2.0)
# Use for: new features, non-breaking enhancements
just bump-minor

# Bump major version (0.1.0 -> 1.0.0)
# Use for: breaking changes, major redesigns
just bump-major

# Create and push a version tag to trigger release
just create-version-tag
```

## Version Bump Workflow

1. **Determine version type** based on changes since last release:
   - Breaking changes → `bump-major`
   - New features → `bump-minor`
   - Bug fixes only → `bump-patch`

2. **Run the appropriate bump command**:

   ```bash
   just bump-minor  # or bump-major, bump-patch
   ```

3. **Review the changes** — in the parent repository _and_ in the submodule,
   since the bump rewrites `platform/Cargo.lock` too:

   ```bash
   git diff && git status
   git -C platform diff && git -C platform status
   ```

4. **Commit the refreshed platform lock inside the submodule**, so the gitlink
   bump in step 5 points at a commit whose lock matches this version:

   ```bash
   git -C platform commit -m "chore(release): refresh Cargo.lock for X.Y.Z" Cargo.lock
   ```

5. **Commit the version bump** (including the updated `platform` gitlink):

   ```bash
   git add -A
   git commit -m "chore(release): Bump version to X.Y.Z"
   ```

6. **Create and push the tag** (triggers release workflow):
   ```bash
   just create-version-tag
   ```

## Release Notes Generation

Release notes are generated automatically by inspecting the git commit history since
the last release tag. The release workflow uses an AI agent to:

1. Fetch commits since the previous version tag
2. Categorize changes (features, fixes, breaking changes, etc.)
3. Generate human-readable release notes
4. Include contributor acknowledgments

_Observed 2026-11-18:_ no agent writes them yet. `.github/workflows/release.yml`
(step "Create GitHub Release") passes `generate_release_notes: true`, so a
release's notes are GitHub's list of the pull requests merged since the
previous tag. [§ Release Manager](#release-manager) replaces that step.

### Commit Message Guidelines

To ensure accurate release notes, follow the [Conventional Commits](https://www.conventionalcommits.org/)
specification:

```
<type>(<scope>): <description>

[optional body]

[optional footer(s)]
```

Types that appear in release notes:

- `feat`: New features (appears under "Features")
- `fix`: Bug fixes (appears under "Bug Fixes")
- `perf`: Performance improvements (appears under "Performance")
- `docs`: Documentation changes (appears under "Documentation")
- `BREAKING CHANGE`: Breaking changes (appears prominently at top)

### Breaking Changes

Breaking changes MUST be documented in the commit message using one of:

```bash
# Footer notation
git commit -m "feat(cli): Change config format

BREAKING CHANGE: Configuration file format changed from YAML to TOML"

# Or with exclamation mark
git commit -m "feat(cli)!: Change config format"
```

## Release Manager

☐ Not implemented. **Operator decision, 2026-11-18** (relayed by
agent-upgrades), answering how breaking changes between hub and client
builds are tracked
([REST-Service/API.md § Hub/client version compatibility](REST-Service/API.md#hubclient-version-compatibility)):

> This work is about tracking breaking changes which is a subset of the work
> we have to do for each release, which is to write proper release notes. We
> need to figure out what would be the process for this. It must be executed
> completely by agents and potentially reviewed by humans with the option to
> incorporate feedback (e.g. a user should be able to tell the agent acting
> as a release manager that certain changes to the release notes are
> necessary or what should be the emphasis in the public messaging).

Decided by those words:

- Every release has proper release notes and public messaging, and agents
  produce them from start to finish: tracking the changes, drafting, revising
  and publishing. No step needs a person.
- One agent acts as the **release manager** for each release.
- A person may review the draft and tell the release manager what to change:
  a correction, something missing, or what the public messaging should
  emphasise. The release manager incorporates it.
- Tracking breaking changes, including the compatibility window and its
  floors (HCC-AREQ1, HCC-AREQ6), is part of this process, not a separate one.

The process below is ☐ Proposed (agent-upgrades / pin-canary-spec, not the operator).

### Tracking changes as they land

A release's notes are only as good as what was recorded when each change was
made, so the change is described by the agent that makes it, while it still
knows why.

- **One entry per user-visible change**, written by the agent that lands the
  change, in the same branch: a file `release-notes/unreleased/<slug>.md` in
  the product repository. One file per change means parallel branches never
  conflict on it (the pattern of
  [Changesets](https://github.com/changesets/changesets) and
  Python's [news fragments](https://towncrier.readthedocs.io/)). Its front matter:

  ```yaml
  kind: breaking | deprecation | feature | fix | performance | security | internal
  audience: users | self-hosted | fleet # who notices it
  components: [cli, daemon, hub, webui, executor, llm-proxy, macos-app]
  api: additive | breaking | none # HCC-AREQ3's classification, for the protocols it covers
  capability: sessions.direct.upgrade-marks # when it adds one (HCC-AREQ2)
  ```

  The body is two to five sentences for a user: what changed, who it
  affects, and what to do, if anything.

- **What forces an entry.** The contract check of HCC-AREQ3 (the candidate's
  OpenAPI document against the window's oldest build) and the `apiRevision`
  bump require an entry with the matching `api` value in the same branch; a
  Conventional Commit marked breaking (`!` or `BREAKING CHANGE:`, above)
  requires a `breaking` entry. The check runs in the gates that branch runs
  before it lands (the local gates on `agents`, CI on `dev`).
- **Fleet pins** consume nothing: entries accumulate until the next release.
  A pin's own rollout record (Live-Upgrades.md § Rollout record) lists the
  `fleet`-audience entries it carries.
- **Floors.** The release manager adds the entries for a floor that the
  release advances (HCC-AREQ6) and for a floor the next minor release will
  advance; no change's author writes those.

### The release manager's run

The release workflow (`release.yml`) starts the release-manager agent when a
version tag is prepared (§ Version Bump Workflow), before the tag is pushed.
For the release it:

1. **Collects** the unreleased entries and the commits since the previous
   tag, and cross-checks them: a breaking commit with no entry, an entry with
   no commit, an `api` value the contract check contradicts. It fixes what
   the record settles and lists what it cannot in the draft's review notes.
2. **Drafts**, in a pull request into the mainline from branch
   `release-notes/v<ver>`:
   - `release-notes/v<ver>.md`, the release notes, in this order: Breaking
     changes; Compatibility (the API revision, the window: the oldest
     release this one still serves and is served by, the floor changes
     announced for the next minor release); Highlights; Features; Fixes;
     Performance; Security; Deprecations; Upgrade notes; contributors.
   - `release-notes/v<ver>.announcement.md`, the public messaging: a short
     announcement for the website and the social channels, leading with
     what most users will notice.
   - the release's compatibility metadata
     ([Packaging.md § Release Metadata](Packaging.md#release-metadata)),
     generated from the same entries, so the notes and the metadata never
     disagree.
     It removes the consumed `release-notes/unreleased/` files in the same pull
     request.
3. **Reviews itself:** the draft names no private specification, internal
   host or private repository (public documentation boundary), states no
   change the entries do not, and uses the Brand Style Guide's wording.
4. **Waits for review.** A patch release proceeds when the pull request's
   checks pass. A minor or major release, or any release that advances a
   floor, waits up to 24 hours for a person's review, and then proceeds if
   nobody asked for a change. A change requested in that time holds the
   release until the release manager has made it.
5. **Publishes** on merge: the notes become the GitHub release's body
   (replacing `generate_release_notes: true`), and the announcement and the
   metadata go to the channels of [Packaging.md](Packaging.md).

### Feedback from people

A reviewer can talk to the release manager in either of two places, and gets
the same result:

- **On the pull request:** a review comment on a line, or a general comment
  ("lead with the WebUI changes", "this fix also affects Windows",
  "too technical for the announcement").
- **To the agent directly:** the release manager runs as an Agent Harbor
  session (`release-manager-v<ver>`), so a person can message it as they would
  any agent.

For each piece of feedback the release manager changes the draft in one
commit, answers the comment with what it changed, and resolves it. It does not
decline a correction of fact; when feedback conflicts with the record (a
reviewer asks to call a change additive that the contract check found
breaking), it says so and asks once, and the reviewer decides. Feedback that
should hold for every release ("always say which platforms a fix covers")
goes, with the reviewer's agreement, into `release-notes/STYLE.md`, which
the release manager reads at the start of every run.

**After publication** a reviewer may still ask for a change. The release
manager edits the release's notes and announcement where they are published,
and records the edit in the notes' history. The compatibility metadata of a
published release is never changed, only added to (a newly found breaking
change), because user fleets act on it (LU-AREQ17).

## Pre-Release Versions

For pre-release testing, use suffixed versions:

| Suffix    | Purpose                        | Example        |
| --------- | ------------------------------ | -------------- |
| `-alpha1` | Early testing, unstable        | `1.0.0-alpha1` |
| `-beta1`  | Feature complete, testing      | `1.0.0-beta1`  |
| `-rc1`    | Release candidate, final tests | `1.0.0-rc1`    |

Create pre-release tags manually:

```bash
git tag -a v1.0.0-rc1 -m "Release candidate 1 for v1.0.0"
git push origin v1.0.0-rc1
```

Pre-release versions are marked as "Pre-release" in GitHub Releases and are not
promoted to the stable package repositories.

## Fleet Builds

☐ Planned. Operator decision of 2026-11-04 (issue
`2026-11-04-a-release-build-embeds-no-commit-so-a-hub-cannot-tell-fleet-pins-apart`),
verbatim: "When we issue fleet builds, we can bump the build number without
going through a full release workflow." A build pinned for the fleet bumps
the build number, so each pin has its own version. A packaged
build embeds no commit, so its version is what tells two pins apart, on each
host (`ah --version`, `ah daemon status`) and on the hub, which shows the
version of the daemon that registered each session
([Fleet-Observability.md](Fleet-Observability.md) FOBS-AREQ5). Proposed
consequence: a fleet pin is not cut at a commit that carries the same
version as an earlier pin. The step belongs to the pin rollout
([Live-Upgrades.md § Fleet Procedure](Live-Upgrades.md#fleet-procedure)).

The build number is the patch version (operator decision, 2026-11-04): each
fleet pin is `just bump-patch`, committed without a tag, and the next release
takes the following patch number.

## macOS Version Numbering

macOS apps require two version fields:

- **CFBundleShortVersionString**: Marketing version shown to users (`X.Y`)
- **CFBundleVersion**: Build number, must increase with each submission

The build number is managed separately and increments with each release:

| Release | ShortVersion | BuildVersion |
| ------- | ------------ | ------------ |
| v0.1.0  | 0.1          | 1            |
| v0.1.1  | 0.1          | 2            |
| v0.2.0  | 0.2          | 3            |
| v1.0.0  | 1.0          | 4            |

## References

- [Semantic Versioning 2.0.0](https://semver.org/)
- [Conventional Commits](https://www.conventionalcommits.org/)
- [Apple Version Numbering](https://developer.apple.com/library/archive/technotes/tn2420/_index.html)
- [Release Checklist](../docs/Release-Checklist.md)
