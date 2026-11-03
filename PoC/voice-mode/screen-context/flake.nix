# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Development shell for the screen-context benchmark (README.md): uv and the
# Python it builds the pyobjc environment with. `.envrc` layers it on top of
# the voice-mode prototypes' shell (../flake.nix).
{
  description = "Agent Harbor voice-mode screen-context benchmark";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      # pyobjc, Vision, ScreenCaptureKit and the AX API are macOS only.
      systems = [
        "aarch64-darwin"
        "x86_64-darwin"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.uv
            pkgs.python312
          ];
          # The repository shell's Apple SDK in place of nixpkgs' default
          # 14.4 (see ../flake.nix: an SDK replaces the default only from
          # buildInputs).
          buildInputs = [ pkgs.apple-sdk_15 ];
          shellHook = ''
            export VOICE_POC_SHELL=screen-context # checked by ../dev-shell.sh
            # uv uses the shell's Python instead of downloading its own.
            export UV_PYTHON_PREFERENCE=only-system
            export UV_PYTHON="${pkgs.python312}/bin/python3.12"
          '';
        };
      });
    };
}
