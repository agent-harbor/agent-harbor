#!/usr/bin/env bash
# Rendered by `ah cloud env render` from .agents/cloud-environments.toml; edit the declaration, not this file.
set -euo pipefail
# ah: on-start, per session, after the restore.
repro hooks ensure --vcs
