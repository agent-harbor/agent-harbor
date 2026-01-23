# Multi-Repository Support

## Overview

This document specifies the architecture and implementation plan for extending Agent Harbor to support seamless multi-repository workflows. Currently, the system operates on a single repository context (the current working directory or `--repo` path). This enhancement enables users to:

- Discover and catalog multiple repositories across their system
- Switch between repositories without leaving the TUI or restarting the CLI
- Maintain repository metadata (remote URLs, branches, last access times) for quick access
- Work with both local repositories and remote repository providers (GitHub, GitLab)

## Motivation

### User Pain Points

1. **Context Switching Cost**: Developers working on multiple projects must exit the TUI, change directories, and restart to work on a different repository
2. **No Repository Discovery**: Users must manually navigate to each repository; there's no centralized view of available repositories
3. **Lost Context**: Repository-specific settings and state are lost when switching between projects
4. **Limited Remote Integration**: No support for browsing or cloning repositories from remote providers within the UI

### Business Value

- **Developer Productivity**: 30-50% reduction in context-switching overhead for multi-project workflows
- **Improved UX**: Seamless repository management comparable to modern IDEs (VS Code, JetBrains)
- **Enterprise Readiness**: Support for repository catalogs in team environments
- **Competitive Parity**: Feature parity with competitors like Cursor, Windsurf, and GitHub Copilot Workspace

## Architecture

### Core Components

```
┌─────────────────────────────────────────────────────────────┐
│                      Application Layer                       │
│  ┌────────────┐  ┌────────────┐  ┌──────────────────────┐  │
│  │    TUI     │  │   WebUI    │  │        CLI           │  │
│  └─────┬──────┘  └──────┬─────┘  └──────────┬───────────┘  │
└────────┼─────────────────┼────────────────────┼──────────────┘
         │                 │                    │
┌────────┼─────────────────┼────────────────────┼──────────────┐
│        │    Repository Management Layer       │              │
│  ┌─────▼──────────────────▼────────────────────▼──────────┐  │
│  │            RepositoryRegistry (ah-core)                 │  │
│  │  - In-memory repository catalog                         │  │
│  │  - Discovery & scanning                                 │  │
│  │  - Cache management (TTL-based)                         │  │
│  │  - Persistence to local database                        │  │
│  └──────────────────────┬──────────────────────────────────┘  │
│                         │                                      │
│  ┌──────────────────────▼──────────────────────────────────┐  │
│  │       Repository Providers (ah-repo-providers)           │  │
│  │  ┌──────────────┐ ┌───────────────┐ ┌────────────────┐ │  │
│  │  │ LocalProvider│ │ GitHubProvider│ │ GitLabProvider │ │  │
│  │  └──────────────┘ └───────────────┘ └────────────────┘ │  │
│  └──────────────────────┬──────────────────────────────────┘  │
└─────────────────────────┼───────────────────────────────────┘
                          │
┌─────────────────────────▼───────────────────────────────────┐
│                   Storage Layer                              │
│  ┌────────────────┐         ┌──────────────────────────┐    │
│  │  VcsRepo       │         │  LocalDB (SQLite)        │    │
│  │  (ah-repo)     │         │  - repos table           │    │
│  │  - Git/Hg/Bzr  │         │  - repo_metadata table   │    │
│  └────────────────┘         └──────────────────────────┘    │
└──────────────────────────────────────────────────────────────┘
```

### Data Model

#### RepositoryInfo

Core data structure representing a repository:

```rust
pub struct RepositoryInfo {
    /// Unique identifier (hash of canonical path or remote URL)
    pub id: String,

    /// Display name (derived from path or explicitly set)
    pub name: String,

    /// Local filesystem path (absolute, canonicalized)
    pub path: PathBuf,

    /// Remote URL (if available)
    pub remote_url: Option<String>,

    /// Current/default branch
    pub current_branch: Option<String>,

    /// VCS type (Git, Hg, Bzr, Fossil)
    pub vcs_type: VcsType,

    /// Last accessed timestamp (for sorting/cleanup)
    pub last_accessed: SystemTime,

    /// Repository state (healthy, inaccessible, dirty)
    pub state: RepositoryState,

    /// Additional metadata (tags, keywords, etc.)
    pub metadata: HashMap<String, String>,
}
```

#### RepositoryRegistry

Central registry managing all known repositories:

```rust
pub struct RepositoryRegistry {
    /// In-memory cache of repository info
    repos: HashMap<String, Arc<RepositoryInfo>>,

    /// Repository providers (local, GitHub, GitLab, etc.)
    providers: Vec<Box<dyn RepositoryProvider>>,

    /// Cache for VcsRepo instances
    vcs_cache: HashMap<PathBuf, Arc<VcsRepo>>,

    /// Configuration (scan paths, TTL, etc.)
    config: RegistryConfig,

    /// Persistence layer
    db: Arc<LocalDb>,
}
```

### Repository Providers

#### RepositoryProvider Trait

```rust
#[async_trait]
pub trait RepositoryProvider: Send + Sync {
    /// List all repositories available from this provider
    async fn list_repositories(&self) -> Result<Vec<RepositoryInfo>>;

    /// Get detailed information for a specific repository
    async fn get_repository(&self, id: &str) -> Result<RepositoryInfo>;

    /// Search repositories by query
    async fn search_repositories(&self, query: &str) -> Result<Vec<RepositoryInfo>>;

    /// Check if repository is accessible
    async fn check_access(&self, repo: &RepositoryInfo) -> Result<bool>;

    /// Refresh repository metadata
    async fn refresh(&self, repo: &mut RepositoryInfo) -> Result<()>;
}
```

#### LocalProvider

Discovers repositories on the local filesystem:

```rust
pub struct LocalProvider {
    /// Root paths to scan for repositories
    scan_paths: Vec<PathBuf>,

    /// Maximum depth for recursive scanning
    max_depth: usize,

    /// Exclusion patterns (.gitignore-style)
    exclude_patterns: Vec<String>,
}
```

**Discovery Strategy**:

1. Walk filesystem from configured `scan_paths`
2. Detect VCS roots using standard markers (`.git`, `.hg`, etc.)
3. Extract metadata (remote URL, current branch, last commit)
4. Cache results with configurable TTL
5. Respect system exclusions (`.gitignore`, `.hgignore`, etc.)

#### GitHubProvider

Integrates with GitHub API:

```rust
pub struct GitHubProvider {
    /// Authentication token
    token: Option<String>,

    /// API client
    client: octocrab::Octocrab,

    /// Organization/user filters
    filters: GitHubFilters,
}
```

**Features**:

- List user's repositories (personal and organizational)
- Search repositories by name/description
- Fetch branch information
- Clone repositories to local filesystem
- Support for GitHub Enterprise Server

#### GitLabProvider

Similar to GitHubProvider for GitLab instances.

## Configuration

### Config File Schema

```toml
[repositories]
# Enable/disable repository registry
enabled = true

# TTL for cached repository metadata (seconds)
cache_ttl = 3600

# Maximum number of repositories to track
max_repos = 1000

# Local filesystem scanning
[repositories.local]
enabled = true

# Paths to scan for repositories
scan_paths = [
    "~/code",
    "~/projects",
    "~/dev",
]

# Maximum directory depth for scanning
max_depth = 4

# Exclude patterns (glob syntax)
exclude_patterns = [
    "**/node_modules",
    "**/target",
    "**/.terraform",
    "**/vendor",
]

# GitHub integration
[repositories.github]
enabled = false

# Personal access token (can also use AH_GITHUB_TOKEN env var)
token = ""

# Include personal repositories
include_personal = true

# Include organization repositories
include_organizations = true

# Organization whitelist (empty = all)
organizations = []

# GitLab integration
[repositories.gitlab]
enabled = false
url = "https://gitlab.com"
token = ""
include_personal = true
include_groups = true
groups = []
```

### Environment Variables

- `AH_GITHUB_TOKEN`: GitHub personal access token
- `AH_GITLAB_TOKEN`: GitLab personal access token
- `AH_REPO_SCAN_PATHS`: Colon-separated list of scan paths (overrides config)
- `AH_REPO_CACHE_TTL`: Cache TTL in seconds

## User Experience

### TUI Integration

#### Repository Selector

**Activation**: Press `Ctrl+P` (configurable) to open repository selector

**Interface**:

```
┌─────────────────── Select Repository ────────────────────┐
│ Search: agent-h▊                                         │
├──────────────────────────────────────────────────────────┤
│ > 📁 agent-harbor        main   ~/code/agent-harbor      │
│   📁 agent-harbor-cli    dev    ~/code/ah-cli            │
│   📁 dotfiles            main   ~/.config/dotfiles       │
│   🌐 example/project     main   github.com/example/...   │
│   📁 my-app              feat   ~/projects/my-app        │
│   ...                                                    │
├──────────────────────────────────────────────────────────┤
│ Showing 5 of 47 repositories                             │
│ ↑↓: Navigate  Enter: Select  Esc: Cancel  F5: Refresh   │
└──────────────────────────────────────────────────────────┘
```

**Features**:

- Fuzzy search by name, path, or remote URL
- Visual indicators: 📁 (local), 🌐 (remote), ⚠️ (inaccessible)
- Branch display for quick context
- Keyboard navigation with Vim-style bindings
- Recently used repositories at the top
- Pin favorites for quick access

#### Repository Switcher in Draft Card

Update the draft card to show a repository selector button:

```
┌─────────────────────────────────────────────────┐
│  New Task                                       │
├─────────────────────────────────────────────────┤
│                                                 │
│  Write your prompt here...                     │
│                                                 │
├─────────────────────────────────────────────────┤
│ 📁 agent-harbor ▼  │ 🌿 main ▼  │ 🤖 Claude ▼ │
└─────────────────────────────────────────────────┘
```

Clicking `📁 agent-harbor ▼` opens the repository selector.

#### Task Execution in Selected Repository

When a user selects a different repository and launches a task, the agent must execute in the selected repository's working directory, not the directory where the TUI was started.

**Behavior**:

1. User starts TUI from directory A (e.g., `~/code/project-a`)
2. User selects repository B from the dropdown (e.g., `~/code/project-b`)
3. User writes a task prompt and presses Enter
4. The agent process is spawned with:
   - Working directory set to `~/code/project-b`
   - Git operations target `~/code/project-b`
   - File reads/writes happen in `~/code/project-b`

**Implementation**:

The `LocalTaskManager.launch_task()` method must use the repository path from `params.starting_point()` instead of `std::env::current_dir()`:

```rust
// Get working directory from the selected repository, not process cwd
let current_dir = {
    let repo_path = params.repository();
    if repo_path.is_empty() {
        // Fallback for FilesystemSnapshot or when no repo specified
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    } else {
        PathBuf::from(repo_path)
    }
};
```

This ensures:

- Agent command receives the correct `--cwd` argument
- Multiplexer layout uses the correct working directory
- Git operations (branch creation, commits) happen in the selected repository

#### Status Bar Integration

Show current repository in the status bar:

```
┌──────────────────────────────────────────────────────────┐
│ Agent Harbor  │  🏠 Dashboard                            │
├──────────────────────────────────────────────────────────┤
│                                                          │
│  [Task list content]                                     │
│                                                          │
├──────────────────────────────────────────────────────────┤
│ 📁 agent-harbor (main)  │  Ctrl+P: Switch Repo          │
└──────────────────────────────────────────────────────────┘
```

### WebUI Integration

#### Repository Dropdown

In the WebUI draft card, replace the current repository text input with a searchable dropdown (TomSelect):

```typescript
<TomSelectComponent<RepositoryInfo>
  id="repo-select"
  items={availableRepositories}
  selectedItem={currentRepository}
  onSelect={handleRepositoryChange}
  getDisplayText={(repo) => `${repo.name} (${repo.current_branch})`}
  getSearchTokens={(repo) => [
    repo.name,
    repo.path,
    repo.remote_url || "",
  ]}
  placeholder="Select Repository"
  onQuery={handleRepositorySearch}
/>
```

**Features**:

- Lazy loading (fetch repositories on demand)
- Real-time search with debouncing
- Visual indicators for local vs. remote repositories
- Recent repositories at the top
- "Add New Repository" option

#### Repository Management Page

Add a dedicated settings page at `/settings/repositories`:

```
┌────────────────────────────────────────────────────────────┐
│ Settings > Repositories                                    │
├────────────────────────────────────────────────────────────┤
│ [Search repositories...]                        [+ Add]    │
├────────────────────────────────────────────────────────────┤
│ Local Repositories (23)                         [Refresh]  │
│ ┌──────────────────────────────────────────────────────┐   │
│ │ 📁 agent-harbor                                      │   │
│ │    ~/code/agent-harbor                               │   │
│ │    https://github.com/example/agent-harbor.git       │   │
│ │    Last used: 2 hours ago                    [•••]  │   │
│ └──────────────────────────────────────────────────────┘   │
│ ┌──────────────────────────────────────────────────────┐   │
│ │ 📁 my-project                                        │   │
│ │    ~/projects/my-project                             │   │
│ │    No remote configured                      [•••]  │   │
│ └──────────────────────────────────────────────────────┘   │
│                                                             │
│ GitHub Repositories (5)                                     │
│ [Not configured - Connect GitHub]                           │
├────────────────────────────────────────────────────────────┤
│ Scan Settings                                               │
│ Scan paths: ~/code, ~/projects           [Edit]            │
│ Max depth: 4                                                │
│ Auto-scan: Enabled (every hour)                             │
└────────────────────────────────────────────────────────────┘
```

### CLI Integration

#### New Commands

```bash
# List all known repositories
ah repo list [--local] [--remote] [--provider <name>] [--json]

# Add a repository
ah repo add <PATH|URL> [--name <name>]

# Remove a repository
ah repo remove <PATH|URL>

# Scan for repositories
ah repo scan [--path <path>] [--refresh]

# Show repository details
ah repo show <PATH|URL>

# Switch current repository (for interactive sessions)
ah repo switch <PATH|URL>
```

#### Example Usage

```bash
# List all repositories
$ ah repo list
📁 agent-harbor        ~/code/agent-harbor        (main)
📁 my-app              ~/projects/my-app          (dev)
🌐 example/project     github.com/example/...     (main)

# Add a repository
$ ah repo add ~/code/new-project --name "New Project"
✓ Added repository: New Project

# Scan for new repositories
$ ah repo scan --path ~/code
Scanning ~/code...
Found 5 repositories (3 new)

# Launch TUI with specific repository
$ ah tui --repo ~/code/my-app
```

## Implementation Plan

See [Multi-Repository-Support.status.md](Multi-Repository-Support.status.md) for detailed milestones and task breakdown.

### High-Level Phases

1. **Phase 1: Core Infrastructure** (Weeks 1-2)
   - Implement `RepositoryInfo` data model
   - Create `RepositoryRegistry` with in-memory storage
   - Add database schema for repository persistence
   - Implement basic caching layer

2. **Phase 2: Local Discovery** (Week 3)
   - Implement `LocalProvider`
   - Add filesystem scanning with exclusion patterns
   - Extract metadata from VCS repositories
   - Add configuration file support

3. **Phase 3: CLI Integration** (Week 4)
   - Implement `ah repo` subcommands
   - Add repository persistence
   - Update `ah task` to use repository registry
   - Add shell completions

4. **Phase 4: TUI Integration** (Weeks 5-6)
   - Implement repository selector UI
   - Add keyboard shortcuts
   - Update draft card with repository dropdown
   - Add status bar integration

5. **Phase 5: WebUI Integration** (Week 7)
   - Add repository API endpoints
   - Implement repository dropdown component
   - Add repository management page
   - Add auto-refresh and lazy loading

6. **Phase 6: Remote Providers** (Weeks 8-9)
   - Implement GitHub provider
   - Implement GitLab provider
   - Add OAuth authentication flow
   - Add repository cloning support

7. **Phase 7: Polish & Documentation** (Week 10)
   - Performance optimization
   - Add comprehensive tests
   - Write user documentation
   - Update migration guides

## Testing Strategy

### Unit Tests

- Repository discovery and scanning
- Metadata extraction from various VCS types
- Cache invalidation and TTL
- Provider implementations

### Integration Tests

- End-to-end repository switching in TUI
- Repository persistence across restarts
- CLI commands with various repository sources
- WebUI repository selector

### Performance Tests

- Scan 1000+ repositories on local filesystem
- Cache performance under load
- Memory usage with large repository catalogs
- API response times for remote providers

### Manual Testing

- Cross-platform compatibility (Linux, macOS, Windows)
- Various VCS types (Git, Hg, Bzr, Fossil)
- GitHub/GitLab integration with real accounts
- Network resilience (offline mode, API failures)

## Security Considerations

### Authentication

- **API Tokens**: Store GitHub/GitLab tokens securely using platform keychains (see [Credentials-Management.md](Credentials-Management.md))
- **OAuth Flow**: Implement secure OAuth for remote providers
- **Token Rotation**: Support token refresh and rotation

### Access Control

- **File System**: Respect file permissions when scanning
- **Remote APIs**: Rate limiting and error handling
- **Tenant Isolation**: In enterprise mode, enforce repository access based on tenant membership

### Privacy

- **Local Scanning**: Never upload repository paths or content without explicit user consent
- **Metadata Only**: Remote providers only access metadata, not repository content
- **Opt-Out**: Users can disable repository discovery entirely

## Performance Considerations

### Caching Strategy

- **TTL-based**: Default 1-hour TTL for repository metadata
- **Lazy Loading**: Load repository details on demand
- **Background Refresh**: Periodic background scans in TUI/WebUI
- **Incremental Updates**: Only refresh changed repositories

### Scalability

- **Pagination**: Support for large repository catalogs (10,000+ repos)
- **Virtual Scrolling**: In TUI/WebUI for smooth navigation
- **Indexing**: SQLite FTS for fast repository search
- **Async Operations**: Non-blocking repository discovery

## Migration Path

### For Existing Users

1. **First Launch**: Automatic scan of common paths (~/code, ~/projects)
2. **Background Indexing**: Non-intrusive initial repository discovery
3. **Graceful Fallback**: Existing workflows continue to work unchanged
4. **Opt-In**: Remote providers are disabled by default

### Configuration Migration

- No breaking changes to existing configuration
- New `[repositories]` section is optional
- Backward compatibility with current `--repo` behavior

## Future Enhancements

- **Repository Templates**: Quick-start templates for common project types
- **Multi-Repository Tasks**: Execute tasks across multiple repositories
- **Repository Groups**: Organize repositories into logical groups
- **Workspace Support**: Link repositories to workspace configurations
- **Custom Providers**: Plugin system for third-party VCS providers
- **Smart Suggestions**: ML-based repository recommendations

## References

- [CLI-Repository-Selection.md](CLI-Repository-Selection.md) - Current repository selection behavior
- [State-Persistence.md](State-Persistence.md) - Database schema and persistence patterns
- [Configuration.md](Configuration.md) - Configuration file format
- [Credentials-Management.md](Credentials-Management.md) - Secure token storage
- [TUI-PRD.md](TUI-PRD.md) - TUI design patterns
- [WebUI-PRD.md](WebUI-PRD.md) - WebUI design patterns
- [REST-Service/API.md](REST-Service/API.md) - REST API endpoints

## Appendix: API Specification

### REST Endpoints

```
GET    /api/v1/repositories
POST   /api/v1/repositories
GET    /api/v1/repositories/{id}
PATCH  /api/v1/repositories/{id}
DELETE /api/v1/repositories/{id}
GET    /api/v1/repositories/{id}/branches
GET    /api/v1/repositories/{id}/files
POST   /api/v1/repositories/scan
GET    /api/v1/repositories/providers
```

See [REST-Service/API.md](REST-Service/API.md) for detailed endpoint specifications.
