# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Shared importCargoLock policy for every Rust workspace package.
#
# Nixpkgs' importCargoLock default still downloads registry crates through the
# crates.io API.  The API is rate-limited for CI traffic, while crates.io's
# static CDN serves the same checksum-addressed archives.  Keep this override
# at the registry level so every crate retains the checksum from Cargo.lock and
# git dependencies continue to use their explicit outputHashes.
#
# Nixpkgs interface:
# https://github.com/NixOS/nixpkgs/blob/549bd84d6279f9852cae6225e372cc67fb91a4c1/pkgs/build-support/rust/import-cargo-lock.nix#L20-L31
{
  lockFile,
  outputHashes ? { },
}:
{
  inherit lockFile outputHashes;
  extraRegistries = {
    "https://github.com/rust-lang/crates.io-index" = "https://static.crates.io/crates";
  };
}
