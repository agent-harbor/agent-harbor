## Multi-Repository Support

### Purpose

Defines how the AH CLI discovers and processes multiple repositories when executing commands that support multi-repo mode. This document specifies the discovery algorithm, output formatting, and workspace integration.

### Scope

Applies to commands that:

- Can operate on multiple repositories simultaneously (e.g., `ah agent get-task`, `ah agent get-setup-env`)
- Support the `--workspace` flag for local multi-repo enumeration
- Need to enumerate VCS roots in a parent directory

### Supported VCS Types

The following Version Control Systems are supported for multi-repo discovery:

| VCS       | Marker Directory/File     | Default Branch | Notes                                          |
| --------- | ------------------------- | -------------- | ---------------------------------------------- |
| Git       | `.git/`                   | `main`         | Most common VCS                                |
| Jujutsu   | `.jj/`                    | `main`         | Git-compatible DVCS with first-class conflicts |
| Mercurial | `.hg/`                    | `default`      | Also known as Hg                               |
| Bazaar    | `.bzr/`                   | `master`       | Legacy VCS                                     |
| Fossil    | `_FOSSIL_` or `.fslckout` | `trunk`        | Self-contained SCM                             |

**Note:** Jujutsu repositories also contain a `.git/` directory. When both `.jj/` and `.git/` exist, the repository is treated as Jujutsu.

### Multi-Repository Discovery Algorithm

#### Single Repository Mode (Default)

When the current working directory is inside a VCS repository:

1. Walk up parent directories until a VCS marker is found
2. Return the single repository root
3. Execute the command for that repository only

#### Multi-Repository Mode

When the current working directory is NOT inside a VCS repository:

1. Scan immediate subdirectories for VCS markers
2. For each subdirectory containing a VCS marker:
   - Create a repository handle
   - Record the subdirectory name as the repository label
3. Process each discovered repository
4. Prefix output with repository labels

```rust
/// Discover repositories in the current working directory.
/// Returns a list of (optional_name, repository) tuples.
/// - If CWD is inside a repo, returns [(None, repo)] (single-repo mode)
/// - If CWD is not inside a repo, scans subdirs and returns [(name, repo), ...]
fn discover_repos(cwd: &Path) -> VcsResult<Vec<(Option<String>, VcsRepo)>> {
    // First try current directory
    if let Ok(repo) = VcsRepo::new(cwd) {
        return Ok(vec![(None, repo)]);
    }

    // Scan subdirectories for VCS roots
    let mut repos = Vec::new();
    let entries = fs::read_dir(cwd)?;

    for entry in entries {
        let entry = entry?;
        let path = entry.path();

        if !path.is_dir() {
            continue;
        }

        // Check for VCS markers
        let has_vcs = path.join(".jj").exists()
            || path.join(".git").exists()
            || path.join(".hg").exists()
            || path.join(".bzr").exists()
            || path.join("_FOSSIL_").exists()
            || path.join(".fslckout").exists();

        if has_vcs {
            if let Ok(repo) = VcsRepo::new(&path) {
                let name = path.file_name()
                    .map(|n| n.to_string_lossy().to_string());
                repos.push((name, repo));
            }
        }
    }

    // Sort by name for deterministic output
    repos.sort_by(|a, b| a.0.cmp(&b.0));

    Ok(repos)
}
```

### Output Formatting

#### get-task Multi-Repository Output

When multiple repositories are discovered, output is prefixed with section headers:

```text
=== repo-alpha ===
Task content for repo-alpha...
Description of work to be done.

=== repo-beta ===
Task content for repo-beta...
Another task description.

=== repo-gamma ===
Task content for repo-gamma...
Yet another task.
```

#### get-setup-env Multi-Repository Output

Environment variables are prefixed with the repository name:

```text
repo-alpha: AH_REPO_ROOT=/path/to/repo-alpha
repo-alpha: AH_BRANCH=feature-branch
repo-alpha: AH_VCS_TYPE=git
repo-beta: AH_REPO_ROOT=/path/to/repo-beta
repo-beta: AH_BRANCH=main
repo-beta: AH_VCS_TYPE=jj
repo-gamma: AH_REPO_ROOT=/path/to/repo-gamma
repo-gamma: AH_BRANCH=trunk
repo-gamma: AH_VCS_TYPE=fossil
```

### Command-Line Flags

#### --single-repo

Forces single-repository mode even when not inside a repository root.

```text
ah agent get-task --single-repo

OPTIONS:
  --single-repo    Force single-repo mode; error if not inside a repository
```

When `--single-repo` is specified and the current directory is not inside a repository, the command fails with:

```text
Error: Repository required. Run inside a supported VCS repository or pass --repo <PATH>.
```

#### --workspace

Enables workspace-based repository enumeration for local mode.

```text
ah agent get-task --workspace

OPTIONS:
  --workspace    Enumerate repositories defined by workspace configuration
```

See [Workspace Configuration](#workspace-configuration) for details.

### Workspace Configuration

#### Explicit Workspace Definition

Create an `.ah-workspace.toml` file to explicitly define workspace members:

```toml
[workspace]
members = [
    "services/api",
    "services/worker",
    "libs/common",
    "libs/utils",
]

# Optional: exclude patterns
exclude = [
    "archived/*",
]
```

#### Auto-Detection

When `--workspace` is specified and no `.ah-workspace.toml` exists, AH attempts to auto-detect workspace roots:

1. **Rust workspaces**: Look for `Cargo.toml` with `[workspace]` section
2. **JavaScript/Node workspaces**: Look for `package.json` with `workspaces` field
3. **Nix flakes**: Look for `flake.nix` with outputs defining multiple packages

Auto-detection parses the workspace configuration and enumerates member paths.

### Jujutsu VCS Integration

Jujutsu (jj) is a Git-compatible DVCS with first-class conflict handling. AH supports Jujutsu repositories with the following command mappings:

| Operation       | Git                               | Jujutsu                                         |
| --------------- | --------------------------------- | ----------------------------------------------- |
| Current branch  | `git rev-parse --abbrev-ref HEAD` | `jj bookmark list --tracked`                    |
| Create branch   | `git checkout -b NAME`            | `jj bookmark create NAME`                       |
| Checkout branch | `git checkout NAME`               | `jj edit NAME`                                  |
| Stage file      | `git add FILE`                    | `jj file track FILE`                            |
| Commit          | `git commit -m MSG`               | `jj describe -m MSG` + `jj new`                 |
| Push            | `git push REMOTE BRANCH`          | `jj git push --remote REMOTE --bookmark BRANCH` |
| Status          | `git status`                      | `jj status`                                     |
| List files      | `git ls-files`                    | `jj file list`                                  |
| List branches   | `git branch`                      | `jj bookmark list`                              |

**Key differences:**

- Jujutsu uses "bookmarks" instead of "branches"
- Changes are tracked automatically; explicit staging is optional
- `jj describe` sets the commit message for the working copy
- `jj new` creates a new empty change after committing

### Error Handling

#### No Repositories Found

When scanning subdirectories and no repositories are found:

```text
Error: No repositories found.
  Searched: /path/to/current/directory
  Hint: Run inside a repository or in a directory containing repository subdirectories.
```

#### Mixed VCS Types

AH handles mixed VCS types gracefully. Each repository is processed according to its detected VCS type.

#### Repository Access Errors

When a repository cannot be accessed (permissions, corruption):

```text
Warning: Skipping repo-broken: Permission denied
=== repo-alpha ===
Task content...
```

Errors for individual repositories are logged as warnings; processing continues for accessible repositories.

### Integration with CLI-Repository-Selection

This specification extends [CLI-Repository-Selection.md](CLI-Repository-Selection.md) with multi-repo capabilities:

- Section 3 (VCS root detection) is used for each discovered repository
- Section 5 (multi-repo and workspaces) references this document
- The `--repo` flag takes precedence over multi-repo discovery

### Non-Interactive Behavior

When `--non-interactive` is set:

- Multi-repo discovery proceeds automatically
- No confirmation prompts for multiple repositories
- Errors result in exit code 10 with actionable message

### Examples

#### Discover and list tasks in multiple repos

```bash
$ cd ~/projects
$ ls
repo-alpha/  repo-beta/  notes.txt
$ ah agent get-task
=== repo-alpha ===
Implement user authentication feature.

=== repo-beta ===
Fix database connection pooling bug.
```

#### Force single-repo mode

```bash
$ cd ~/projects/repo-alpha
$ ah agent get-task --single-repo
Implement user authentication feature.
```

#### Use workspace enumeration

```bash
$ cd ~/monorepo
$ cat .ah-workspace.toml
[workspace]
members = ["services/api", "services/worker"]

$ ah agent get-task --workspace
=== services/api ===
Add rate limiting to API endpoints.

=== services/worker ===
Optimize batch job processing.
```

### References

- [CLI-Repository-Selection.md](CLI-Repository-Selection.md) — VCS root detection and repository selection
- [CLI.md](CLI.md) — Full CLI specification
- [Local-Mode.md](Local-Mode.md) — Local execution mode details
- <https://github.com/jj-vcs/jj> — Jujutsu VCS documentation
