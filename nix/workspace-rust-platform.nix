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
#
# The one other addition is perl on every package's build PATH. Since SDS2
# (milestones/2026-10-16-Sensitive-Data-Sources.milestones.org) `ah-local-db`
# links SQLCipher through `libsqlite3-sys`'s `bundled-sqlcipher-vendored-openssl`
# feature on Linux, so any package whose graph includes it compiles OpenSSL from
# the `openssl-src` crate, whose `Configure` is a perl script. The stdenv build
# PATH has no perl, and adding it here keeps every caller from having to know
# which of its binaries reach `ah-local-db`. Callers pass attribute sets (not
# `finalAttrs` functions), which is what the merge below requires.
#
# `releaseCodegenUnits` (null by default, so every derivation is unchanged)
# sets CARGO_PROFILE_RELEASE_CODEGEN_UNITS for the package's cargo build. The
# aarch64 release guests have ~12 GiB and no swap, and with the release
# profile's `codegen-units = 1` the single rustc of ah_rest_server needed more
# than that even with one job at a time (release dry run 43873969697, after the
# parallelism cap). Sixteen units cut each LLVM module, and so the peak, at some
# cost in speed; the Windows release jobs already build with 16.
{
  lib,
  rustPlatform,
  fetchurl,
  perl,
  releaseCodegenUnits ? null,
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
  buildRustPackage =
    args:
    (rustPlatform.buildRustPackage.override { inherit importCargoLock; }) (
      args
      // {
        nativeBuildInputs = (args.nativeBuildInputs or [ ]) ++ [ perl ];
      }
      # SQLite's global memory statistics off, as .cargo/config.toml's [env]
      # sets for cargo builds (see there).
      // lib.optionalAttrs (!(args ? LIBSQLITE3_FLAGS)) {
        LIBSQLITE3_FLAGS = "-DSQLITE_DEFAULT_MEMSTATUS=0";
      }
      //
        lib.optionalAttrs (releaseCodegenUnits != null && !(args ? CARGO_PROFILE_RELEASE_CODEGEN_UNITS))
          {
            CARGO_PROFILE_RELEASE_CODEGEN_UNITS = toString releaseCodegenUnits;
          }
    );
}
