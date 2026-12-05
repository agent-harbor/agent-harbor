# Working with Forked Cargo Packages

This guide explains how to properly integrate forked Cargo dependencies in the Agent Harbor
workspace so they work correctly with both local development and Nix package builds.

## The Problem

When using Nix's `buildRustPackage`, the build system needs to fetch all dependencies listed
in `Cargo.lock`. For dependencies from crates.io, this works automatically. However, for
dependencies from git repositories, Nix requires:

1. The git URL to be present in the lockfile (via `source = "git+..."`)
2. A SHA256 hash of the fetched content, which `importCargoLock` receives as
   `cargoLock.outputHashes` (Step 7)

If you use a **path dependency** (e.g., `fuser = { path = "./vendor/fuser" }`), the
`Cargo.lock` will not contain a `source` URL, and Nix will fail to build the package
because it cannot fetch the dependency.

## The Correct Pattern

The solution is to use **git dependencies** in `Cargo.toml` while keeping the submodule
available for optional local development via `[patch]` sections.

### Step-by-Step Guide

#### 1. Fork the Upstream Repository

Fork the repository to your organization (e.g., `blocksense-network/fuser`) and create
a branch for your changes (e.g., `agent-harbor`).

#### 2. Add as Git Submodule (Optional)

If you want to keep a local copy for development:

```bash
git submodule add git@github.com:blocksense-network/fuser.git vendor/fuser
git submodule update --init --recursive
```

Add to `.gitmodules`:

```ini
[submodule "vendor/fuser"]
    path = vendor/fuser
    url = git@github.com:blocksense-network/fuser.git
```

#### 3. Add Workspace Git Dependency

In the **workspace** `Cargo.toml`, add the dependency in the `[workspace.dependencies]`
section as a git dependency:

```toml
[workspace.dependencies]
# ... other deps ...

# Git dependencies
fuser = { git = "https://github.com/blocksense-network/fuser", branch = "agent-harbor" }
```

#### 4. Reference from Crate Cargo.toml

In the crate that uses the dependency, reference the workspace dependency:

```toml
[target.'cfg(target_os = "linux")'.dependencies]
fuser = { workspace = true, optional = true, features = ["abi-7-40"] }

[target.'cfg(target_os = "macos")'.dependencies]
fuser = { workspace = true, optional = true, features = ["libfuse"] }
```

#### 5. Update Cargo.lock

Run `cargo generate-lockfile` or `cargo update` to update the lockfile. Verify the
dependency has a proper git source:

```bash
grep -A5 'name = "fuser"' Cargo.lock
```

Expected output:

```
name = "fuser"
version = "0.16.0"
source = "git+https://github.com/blocksense-network/fuser?branch=agent-harbor#342cb46..."
```

#### 6. Get the SHA256 Hash

Calculate the hash for the git repository at the specific commit:

```bash
nix shell nixpkgs#nix-prefetch-git -c nix-prefetch-git --url https://github.com/blocksense-network/fuser --rev 342cb464cb9a66453467207d46593b26fd3bd8e8
```

The output will include a `hash` field like:

```json
{
  "hash": "sha256-zZplfN9wwBaxrwhrUmDR8RarW7fFpopvMdyv5GCowNY=",
  ...
}
```

If `nix-prefetch-git` is unavailable or stalls, compute the same value directly.
`importCargoLock` fetches a git dependency with a plain `fetchgit`, so the hash
is the hash of the checkout with `.git` removed:

```bash
git clone https://github.com/blocksense-network/fuser t
git -C t checkout 342cb464cb9a66453467207d46593b26fd3bd8e8
git -C t submodule update --init --recursive
rm -rf t/.git && nix hash path --sri --type sha256 t
```

Check the method before you trust its answer: run it against a revision whose
hash you already have and confirm it reproduces that hash exactly.

#### 7. Update nix/packages.nix

Add the revision **and** its hash to the shared `gitDeps` set in
`nix/packages.nix`:

```nix
gitDeps = {
  "fuser-0.16.0" = {
    rev = "342cb464cb9a66453467207d46593b26fd3bd8e8";
    hash = "sha256-zZplfN9wwBaxrwhrUmDR8RarW7fFpopvMdyv5GCowNY=";
  };
  # ... other dependencies ...
};
```

The key is `<name>-<version>` as `importCargoLock` spells it, and the revision is
the one after `#` in that package's `source` in `Cargo.lock`. `gitDepHashes`
below the set projects out the hashes, after asserting that every declared
revision is the revision `Cargo.lock` names and that the two key sets are
identical. So a bump that moves a fork in `Cargo.lock` and forgets this file
stops evaluation everywhere, naming the entry left behind.

That assertion exists because the failure is otherwise invisible: a
fixed-output derivation is named by its hash, so a stale entry does not fail
where the old path is already in the store or a binary cache. Nix never
fetches, never compares, and **builds the previous source** — a green check on
the wrong code. It fails only on the first host that has to fetch.

Note: All workspace package builds share this one set, so a single update keeps
their `cargoLock.outputHashes` values in sync.

#### 8. Add Patch Section (Optional, for Local Development)

Add a commented `[patch]` section for developers who want to work with the local submodule:

```toml
# NOTE: Use vendored copies of dependencies to keep versions in sync and enable offline builds
# [patch."https://github.com/blocksense-network/fuser"]
# fuser = { path = "./vendor/fuser" }
```

Developers can uncomment this section to use their local changes during development.

## Updating a Forked Dependency

When you need to update the fork:

1. Push your changes to the fork's branch
2. Update the submodule (if used): `git submodule update --remote vendor/fuser`
3. Run `cargo update -p fuser` to update the lockfile
4. Recalculate the hash for the new revision (Step 6)
5. Update that package's `rev` and `hash` in `gitDeps` in `nix/packages.nix`
   (Step 7), in the same commit as the `Cargo.lock` change

## Common Mistakes to Avoid

### Using Path Dependencies Directly

**Wrong:**

```toml
[dependencies]
fuser = { path = "../../vendor/fuser" }
```

This causes the lockfile to have no `source` URL, breaking Nix builds.

**Correct:**

```toml
[workspace.dependencies]
fuser = { git = "https://github.com/blocksense-network/fuser", branch = "agent-harbor" }

# In crate Cargo.toml:
[dependencies]
fuser = { workspace = true }
```

### Updating the Revision Without the Hash

Evaluation refuses a `gitDeps` revision that differs from `Cargo.lock`, but it
cannot check the hash beside it. A new revision with the old hash builds the
previous source wherever that source is already in the store (Step 7). Compute
the hash for the new revision every time, and check the method against a known
revision (Step 6).

### Using SSH URLs in Workspace Dependencies

**Wrong:**

```toml
fuser = { git = "git@github.com:blocksense-network/fuser", branch = "agent-harbor" }
```

**Correct:**

```toml
fuser = { git = "https://github.com/blocksense-network/fuser", branch = "agent-harbor" }
```

SSH URLs may work locally but will fail in CI environments without SSH key access.

### Cargo.lock Regeneration Breaking Unrelated Dependencies

When you run `cargo generate-lockfile` or `cargo update`, Cargo may resolve dependencies
differently than before. This can cause unrelated build failures if feature flags were
previously enabled transitively but are no longer.

For example, if a struct uses `url::Url` with serde derives:

```rust
#[derive(Serialize, Deserialize)]
pub struct Config {
    pub url: Url,
}
```

This requires the `url` crate to have the `serde` feature enabled. If the lockfile
regeneration changes how dependencies are resolved, you may see errors like:

```
error[E0277]: the trait bound `Url: serde::Serialize` is not satisfied
```

**Solution:** Explicitly enable required features in workspace dependencies:

```toml
[workspace.dependencies]
url = { version = "2.5", features = ["serde"] }
```

**Best practice:** After regenerating `Cargo.lock`, always test the nix build locally
before committing:

```bash
just ci-build-package
```

## Existing Forked Dependencies

The following forked dependencies are already configured in this pattern:

| Package                 | Fork URL                                             | Branch         |
| ----------------------- | ---------------------------------------------------- | -------------- |
| `tui-textarea`          | `https://github.com/blocksense-network/tui-textarea` | `agent-harbor` |
| `vt100`                 | `https://github.com/blocksense-network/vt100-rust`   | `agent-harbor` |
| `agent-client-protocol` | `https://github.com/blocksense-network/acp-rust-sdk` | `agent-harbor` |
| `fuser`                 | `https://github.com/blocksense-network/fuser`        | `agent-harbor` |

## See Also

- [Nix buildRustPackage documentation](https://nixos.org/manual/nixpkgs/stable/#rust)
- [Cargo git dependencies](https://doc.rust-lang.org/cargo/reference/specifying-dependencies.html#specifying-dependencies-from-git-repositories)
