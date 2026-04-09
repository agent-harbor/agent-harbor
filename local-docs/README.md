# Local Documentation Docsets

Offline-first documentation system that builds [Dash][]-compatible docsets
from source and makes them searchable via [dasht][] and browsable in [Zeal][].

[Dash]: https://kapeli.com/dash
[dasht]: https://github.com/sunaku/dasht
[Zeal]: https://zealdocs.org/

## Quick Start

```bash
# Enter the dev shell (provides all required tools)
nix develop

# Build every docset
just build-local-docs

# Build only one language family
just build-local-docs --rust
just build-local-docs --python
just build-local-docs --js
just build-local-docs --go
just build-local-docs --system

# Verify installation and list docset entry counts
just install-local-docs

# Incremental rebuild (same as build, re-runs all steps)
just update-local-docs

# Search across all installed docsets
just query-docs "HashMap"
```

## Directory Layout

```
local-docs/
  docsets/              Built .docset bundles (gitignored)
  docsets.json          Inventory template (versions, checksums)
  dashing-configs/      Per-docset dashing.json configurations
  README.md             This file

scripts/local-docs/
  build-all-docsets           Master build script (--rust/--system/--python/--go/--js)
  build-rust-workspace-docset Workspace crate docs via cargo-docset
  build-rust-stdlib-docset    Rust standard library
  build-crate-docset          Individual crate docsets
  build-python-docsets        Python stdlib and packages via doc2dash
  build-go-stdlib-docset      Go standard library
  build-js-frameworks-docsets JS framework docs (React, Vue, etc.)
  build-js-tooling-docsets    JS tooling docs (esbuild, Vite, etc.)
  build-ts-node-docsets       TypeScript and Node.js API docs
  build-linux-manpages-docset Linux man pages via dashing
  extract-xcode-docsets       macOS Xcode documentation
  install-to-zeal             Verify installation, list entry counts
  download-prebuilt-docsets   (stub) Download pre-built docsets from Dash feeds
  query-docsets               Search across installed docsets via dasht
```

## Required Tools

All tools are provided by `nix develop`. The build script checks for:

- `cargo-docset` -- Rust documentation
- `dashing` -- HTML-to-docset conversion
- `dasht` -- Docset search from the terminal
- `doc2dash` -- Python Sphinx docs to docsets
- `pandoc` -- Document format conversion
- `sqlite3` -- Docset index inspection

## How It Works

1. Each `build-*` script generates a `.docset` bundle and installs it
   to `$DASHT_DOCSETS_DIR` (defaults to `~/.local/share/Zeal/Zeal/docsets`).
2. `build-all-docsets` orchestrates all builders. Failures in individual
   steps are reported as warnings but do not abort the run.
3. `install-to-zeal` verifies the installation by listing each docset
   and its entry count from the SQLite index.
4. `query-docsets` wraps `dasht` for searching across all installed docsets.

## Browsing

- **Terminal**: `just query-docs "pattern"` or `scripts/local-docs/query-docsets pattern`
- **GUI**: Open [Zeal](https://zealdocs.org/) -- it reads the same docset directory.
