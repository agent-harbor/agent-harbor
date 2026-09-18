## Cargo.toml Best Practices (Monorepo Consistency)

This guideline ensures all crates in the monorepo share consistent metadata and dependency versions via the workspace.

---

### 1) Root vs Non-Root Responsibilities

**Root `Cargo.toml` (workspace root) is the source of truth for:**

- Shared package metadata (edition, license, authors, etc.)
- All dependency and dev-dependency version pins (and **all enabled features**)

**Non-root `Cargo.toml` files (crate manifests) should:**

- Define only crate-specific fields (`name`, `description`, crate-local settings)
- Reference workspace-defined package settings and dependencies (no local version pins)

---

### 2) Required Package Inheritance for All Non-Root Crates

Every non-root crate **must** include:

```toml
[package]
name = "..."
description = "..."
version.workspace = true
edition.workspace = true
license.workspace = true
authors.workspace = true
repository.workspace = true
```

**Rules:**

- `name` and `description` are crate-specific and stay local.
- `version`, `edition`, `license`, `authors`, `repository` must be inherited from the workspace.

---

### 3) Dependencies Must Be Defined in the Root Manifest

All dependency versions and feature selections must be centralized in the **root** `Cargo.toml` under `[workspace.dependencies]`.

**Policy:**

- Do not specify `version =`, `features =`, `default-features =`, or similar in non-root crates.
- Any feature enabling happens **only** in the root manifest.

---

### 4) Non-Root Crates Must Reference Workspace Deps

In non-root crates, dependencies and dev-dependencies should be declared only as workspace references:

```toml
[dependencies]
dep_name = { workspace = true }

[dev-dependencies]
test_dep = { workspace = true }
```

**Important:**

- No additional keys (like `features = [...]`) in non-root crates.
- If a crate needs a feature, add/enable it in the root manifest entry for that dependency.

---

### 5) Root Dependency Ordering

Dependencies in `[workspace.dependencies]` must be organized into three groups, separated by blank lines:

1. **Workspace crates** — local crates defined via `path = "..."`
2. **Third-party crates** — dependencies from crates.io
3. **Git dependencies** — forks or unreleased versions via `git = "..."`

---

### 6) Formatting with cargo-sort

[`cargo-sort`](https://crates.io/crates/cargo-sort) enforces consistent ordering of dependencies. It runs automatically via a pre-commit hook defined in `.pre-commit-config.yaml` with the `--grouped` option to preserve the dependency grouping described above.

To manually run the formatter:

```sh
cargo-sort --grouped --workspace
```

The pre-commit hook will reject commits with unsorted `Cargo.toml` files.

---

### 7) Root Layout Example

> [!NOTE]
> [`cargo-sort`](https://crates.io/crates/cargo-sort) is employed to enforce a consistent order of the dependencies

```toml
[workspace]
members = [
  "crates/ah-agents",
  "crates/ah-cli",
  "crates/ah-credentials",
  # ...
]
exclude = ["vendor"]
resolver = "2"

[workspace.package]
version = "0.1.0"
edition = "2021"
license = "AGPL-3.0-only"
authors = ["Schelling Point Labs Inc."]

[workspace.dependencies]
# Workspace crates
ah-agents = { path = "./crates/ah-agents" }
ah-cli = { path = "./crates/ah-cli" }
ah-credentials = { path = "./crates/ah-credentials" }

# Third-party crates
anyhow = "1.0"
serde = { version = "1.0", features = ["derive"] }
tokio = { version = "1.47", features = ["full"] }

# Git dependencies
tui-textarea = { git = "https://github.com/blocksense-network/tui-textarea", branch = "agent-harbor", features = [
  "search",
] }

# Patches for easy switching between git and local versions of forked packages
# [patch."https://github.com/blocksense-network/tui-textarea"]
# tui-textarea = { path = "./vendor/tui-textarea" }
```

And in `crates/foo/Cargo.toml`:

```toml
[package]
name = "foo"
description = "Foo crate"
version.workspace = true
edition.workspace = true
license.workspace = true
authors.workspace = true
repository.workspace = true

[dependencies]
anyhow = { workspace = true }
serde = { workspace = true }
tokio = { workspace = true }
tui-textarea = { workspace = true }
```

---

### 8) What's Allowed Locally in Non-Root Crates

Non-root crates may define crate-local settings as needed:

- `[lib]`, `[[bin]]`
- `[features]` (crate's own features)
- `[lints]` / `clippy` settings (if not centralized)
- Target-specific sections (but dependencies must still be `workspace = true`)

---

### 9) PR Checklist

- [ ] Non-root `Cargo.toml` uses required `*.workspace = true` `[package]` fields
- [ ] No `version`/`features`/`default-features` specified in non-root dependencies
- [ ] New/updated dependencies (and their features) are defined in root `Cargo.toml`
- [ ] Non-root crates reference deps (and dev-deps) via `dep = { workspace = true }`
- [ ] Dependencies are sorted (`cargo-sort --grouped --workspace`)
