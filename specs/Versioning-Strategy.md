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
(`release` or `dev`), followed for a `dev` build by its checkout id. The
channel is independent of the build type above: every packaged build of a
commit on a release ref is `channel release`, tagged or not. A build given
neither the profile nor the date reports only the channel fields
(`0.1.0-dev (channel dev, checkout 0123456789ab)`).

### Build Identification

A **release build** is identified when:

- The git working tree is clean (no uncommitted changes)
- `git describe --tags` returns exactly `vX.Y.Z` (no commits after tag)

A **development build** is any build that doesn't meet release criteria:

- Commits exist after the last version tag
- Working tree has uncommitted changes ("dirty" build)
- Built from a non-release branch

### Build Metadata

The following metadata is embedded at compile time via `build.rs`:

| Variable          | Description                                  | Example             |
| ----------------- | -------------------------------------------- | ------------------- |
| `GIT_SHA`         | Short commit hash                            | `a1b2c3d`           |
| `GIT_BRANCH`      | Current branch name                          | `main`              |
| `GIT_DIRTY`       | Whether working tree has uncommitted changes | `true`/`false`      |
| `GIT_DESCRIBE`    | Git describe output (includes tag info)      | `v0.1.0-5-ga1b2c3d` |
| `BUILD_PROFILE`   | Cargo build profile                          | `debug`/`release`   |
| `BUILD_TIMESTAMP` | Build date (YYYY-MM-DD)                      | `2026-02-18`        |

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
- **Docker image tags**: Same as git tag version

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

> **Decision Needed:** What the build number is. Options: (a) a patch bump
> per pin (`just bump-patch`, committed, no tag), so a later release takes the
> next patch number; (b) a pre-release suffix, `X.Y.Z-fleet.N`, which sorts
> before the `X.Y.Z` release it leads to; (c) SemVer build metadata,
> `X.Y.Z+fleet.N`, which tools ignore when comparing versions, so the daemon's
> strict version check could not tell two pins apart either.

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
