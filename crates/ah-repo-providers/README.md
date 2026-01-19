# ah-repo-providers

Repository discovery and metadata providers for Agent Harbor.

## Overview

This crate implements the `RepositoryProvider` trait from `ah-core`, providing pluggable mechanisms for discovering and managing repository information across different sources.

## Providers

### Filesystem Provider
Scans local directories for version control repositories (Git, Hg, Bzr, Fossil).

### Configuration Provider  
Loads repository metadata from Agent Harbor configuration files.

### Database Provider
Retrieves cached repository information from the local database.

### Recently Used Provider
Tracks and provides recently accessed repositories from system history.

## Usage

```rust
use ah_repo_providers::{FilesystemProvider, RepositoryProvider};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let provider = FilesystemProvider::new(vec!["/path/to/workspace".into()]);
    let repos = provider.list_repositories().await?;
    
    for repo in repos {
        println!("Found: {} at {}", repo.name, repo.path);
    }
    
    Ok(())
}
```

## Features

- **Async I/O**: All operations are async for non-blocking execution
- **Pluggable**: Implement `RepositoryProvider` to add custom sources
- **Caching**: Built-in caching support for improved performance
- **Error handling**: Comprehensive error types for provider operations

## Architecture

See `specs/Public/Multi-Repository-Support.md` for the complete specification.
