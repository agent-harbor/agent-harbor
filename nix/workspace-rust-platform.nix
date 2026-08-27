# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Keep Agent Harbor's Rust package builder identical to the selected Nixpkgs
# platform except for the endpoint used to download crates.io archives.  The
# crates are content-addressed by their Cargo.lock checksums, so switching the
# rate-limited API endpoint to crates.io's static CDN does not change inputs.
#
# Override fetchurl below importCargoLock instead of using extraRegistries.
# extraRegistries describes alternate Cargo sources and therefore cannot
# replace the already built-in crates.io source without generating a duplicate
# source entry in .cargo/config.toml.
{
  lib,
  rustPlatform,
  fetchurl,
}:
let
  cratesIoApiPrefix = "https://crates.io/api/v1/crates/";
  cratesIoStaticPrefix = "https://static.crates.io/crates/";

  rewriteCratesIoUrl =
    url:
    if lib.hasPrefix cratesIoApiPrefix url then
      cratesIoStaticPrefix + lib.removePrefix cratesIoApiPrefix url
    else
      url;

  workspaceFetchurl =
    args:
    fetchurl (
      args
      // lib.optionalAttrs (args ? url) {
        url = rewriteCratesIoUrl args.url;
      }
      // lib.optionalAttrs (args ? urls) {
        urls = map rewriteCratesIoUrl args.urls;
      }
    );

  importCargoLock = rustPlatform.importCargoLock.override {
    fetchurl = workspaceFetchurl;
  };
in
{
  inherit importCargoLock workspaceFetchurl;
  buildRustPackage = rustPlatform.buildRustPackage.override { inherit importCargoLock; };
}
