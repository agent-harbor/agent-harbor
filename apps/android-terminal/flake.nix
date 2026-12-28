# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# The development shell of the Android terminal app (apps/android-terminal):
# a JDK, Gradle and the Android SDK (platform 34, build-tools 34.0.0) for the
# `core` module's JVM tests and the `app` module. The builds need a lot of
# memory: run them on a machine with room for them, never on a shared CI host
# without its heavy-build lock.
{
  description = "Agent Harbor Android terminal app";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAll =
        f:
        nixpkgs.lib.genAttrs systems (
          system:
          f (
            import nixpkgs {
              inherit system;
              config.allowUnfree = true;
              config.android_sdk.accept_license = true;
            }
          )
        );
    in
    {
      devShells = forAll (pkgs: {
        default =
          let
            sdk =
              (pkgs.androidenv.composeAndroidPackages {
                platformVersions = [ "34" ];
                buildToolsVersions = [ "34.0.0" ];
              }).androidsdk;
          in
          pkgs.mkShell {
            packages = [
              pkgs.jdk17
              pkgs.gradle
              sdk
            ];
            ANDROID_HOME = "${sdk}/libexec/android-sdk";
            ANDROID_SDK_ROOT = "${sdk}/libexec/android-sdk";
            # aapt2 from the SDK, not the one AGP downloads (a generic Linux
            # binary that does not run on NixOS).
            GRADLE_OPTS = "-Dorg.gradle.project.android.aapt2FromMavenOverride=${sdk}/libexec/android-sdk/build-tools/34.0.0/aapt2";
          };
      });
    };
}
