# Using `ah repo` - Repository Management Guide

This guide shows you how to use the `ah repo` command suite to manage multiple repositories in Agent Harbor.

## Quick Start

### Step 1: Build the CLI

```bash
cargo build --package ah-cli --bin ah
```

### Step 2: Discover Your Repositories

Scan your code directories:

```bash
# Using the built binary
./target/debug/ah repo scan

# Or if installed
ah repo scan
```

The scan command will:

- Search your default code directories (`~/code`, `~/projects`)
- Detect Git, Mercurial, Bazaar, and Fossil repositories
- Add newly discovered repositories to the catalog
- Skip repositories already in the catalog

### Step 3: View Your Repositories

```bash
ah repo list
```

Output example:

```
┌──────┬─────────────────────┬──────────────────────────────┬────────┬─────────┬──────┬───────────┐
│ Icon │ Name                │ Path                         │ Branch │ State   │ VCS  │ Worktrees │
├──────┼─────────────────────┼──────────────────────────────┼────────┼─────────┼──────┼───────────┤
│ 📁   │ agent-harbor        │ /home/user/code/ah-tmp       │ main   │ healthy │ Git  │ 5         │
│ 📁   │ my-project          │ /home/user/projects/app      │ dev    │ healthy │ Git  │ 1         │
│ 🌐   │ remote-repo         │ /home/user/code/remote       │ main   │ healthy │ Git  │ 2         │
└──────┴─────────────────────┴──────────────────────────────┴────────┴─────────┴──────┴───────────┘

Total: 3 repositories
```

Icons indicate:

- 📁 = Local repository
- 🌐 = Repository with remote URL
- ⚠️ = Inaccessible repository
- 🔄 = Repository with uncommitted changes

### Viewing Worktrees

To see all repositories grouped with their worktrees:

```bash
ah repo list --show-worktrees
```

This displays each repository with its worktrees in separate tables, showing:

- Path to the worktree
- Current branch
- Type: Main, AH-managed, or Manual

## Common Use Cases

### Scanning Specific Directories

```bash
# Scan your entire home directory (with depth limit)
ah repo scan --path ~ --depth 3

# Scan multiple directories (run multiple times)
ah repo scan --path ~/work
ah repo scan --path ~/personal

# Exclude large directories
ah repo scan --exclude node_modules --exclude target --exclude build
```

### Searching and Filtering

```bash
# Search by name
ah repo list --search harbor

# Only local repositories
ah repo list --local

# Compact output
ah repo list --compact

# Show worktrees grouped by repository
ah repo list --show-worktrees
```

### Working with Specific Repositories

```bash
# Get detailed info by path
ah repo show --repo-path ~/code/my-project

# Get detailed info by name
ah repo show --repo-name my-project

# Get detailed info by ID
ah repo show --repo-id abc123

# See all branches
ah repo show --repo-path ~/code/my-project --branches

# Machine-readable output
ah repo show --repo-name my-project --json
```

### Managing Your Catalog

```bash
# Add a repository manually
ah repo add ~/new-project --name "New Project"

# Remove a repository from catalog (doesn't delete files)
ah repo remove ~/old-project

# Force remove without confirmation
ah repo remove ~/old-project --yes

# Refresh catalog - remove entries for deleted repos
ah repo refresh

# Dry run - see what would be removed
ah repo refresh --dry-run

# Auto-confirm removal of stale entries
ah repo refresh --yes
```

## Advanced Usage

### JSON Output for Scripting

All commands support `--json` for automation:

```bash
# List repositories as JSON
ah repo list --json | jq '.repositories[] | .name'

# Get repository details
ah repo show ~/code/project --json | jq '.remote_url'

# Scan results
ah repo scan --json | jq '.added'
```

### Programmatic Access

The repository catalog is stored in SQLite at:

```
~/.ah/agent-harbor.db
```

You can query it directly or use the RepositoryRegistry API from Rust code.

### Configuration

Configure repository scanning in your Agent Harbor config file (`~/.config/agent-harbor/config.toml`):

```toml
[repositories]
cache-ttl-seconds = 300
max-cached-repos = 10000

[repositories.local]
enabled = true
scan-paths = ["~/code", "~/work", "~/projects"]
depth = 3
exclude-patterns = ["node_modules", "target", "build", ".git"]
follow-symlinks = false
scan-on-startup = true
scan-interval-seconds = 3600
```

## Troubleshooting

### "No repositories found"

If `ah repo list` shows no repositories:

1. Run `ah repo scan` first to discover repositories
2. Check that you have VCS repositories in your scan paths
3. Verify scan paths in configuration

### "Repository not found" error

When showing or removing a repository:

- Make sure you use the exact path or ID
- Run `ah repo list` to see available repositories
- Try using the repository ID instead of path

### Database location

The repository catalog is stored at:

- Linux: `~/.ah/agent-harbor.db`
- macOS: `~/.ah/agent-harbor.db`
- Windows: `%USERPROFILE%\.ah\agent-harbor.db`

## Next Steps

- Use repositories in tasks: `ah task create --repo ~/code/project`
- Switch repositories in TUI (coming in Phase 4)
- Configure GitHub/GitLab providers (coming in Phase 6)

## Examples

### Daily Workflow

```bash
# Morning: scan for new repositories
ah repo scan

# Work: find a specific project
ah repo list --search backend

# Get project details before starting work
ah repo show ~/code/backend-service --branches

# End of day: clean up old projects
ah repo remove ~/code/old-prototype --yes
```

### Team Setup

```bash
# Initial setup on new machine
ah repo scan --path ~/workspace --depth 2

# Verify all team repositories found
ah repo list --json | jq -r '.repositories[].name'

# Add any missing repositories manually
ah repo add ~/workspace/special-project --name "Special Project"
```

### Automation

```bash
#!/bin/bash
# Weekly repository health check

# Scan for new repositories
ah repo scan --json > /tmp/scan-results.json

# List all repositories with details
ah repo list --json > /tmp/repositories.json

# Send report
cat /tmp/repositories.json | jq '.count' | \
  mail -s "Weekly Repo Count" admin@example.com
```
