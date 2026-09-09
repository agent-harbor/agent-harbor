# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared Cargo.lock policy for every Rust workspace package.  Archive routing
# belongs to workspace-rust-platform.nix: adding the default crates.io index to
# importCargoLock.extraRegistries also emits a second Cargo source for that
# index, which makes Cargo reject the generated configuration as a duplicate.
{
  lockFile,
  outputHashes ? { },
}:
{
  inherit lockFile outputHashes;
}
