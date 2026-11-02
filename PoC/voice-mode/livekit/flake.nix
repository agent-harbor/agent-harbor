# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Development shell for the LiveKit Agents prototype (README.md): uv, the
# Python it builds the agent's venv with, and livekit-server for the local
# dev server. `.envrc` layers it on top of the voice-mode prototypes' shell
# (../flake.nix); run.sh enters it through ../dev-shell.sh.
{
  description = "Agent Harbor voice-mode LiveKit Agents prototype";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      # MLX and the macOS audio stack: Apple Silicon Macs only.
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
            pkgs.uv # the agent's Python environment (pyproject.toml)
            pkgs.python312
            pkgs.livekit # livekit-server --dev
          ];
          # The repository shell's Apple SDK in place of nixpkgs' default
          # 14.4 (see ../flake.nix: an SDK replaces the default only from
          # buildInputs).
          buildInputs = [ pkgs.apple-sdk_15 ];
          shellHook = ''
            export VOICE_POC_SHELL=livekit # checked by ../dev-shell.sh
            # uv uses the shell's Python instead of downloading its own.
            export UV_PYTHON_PREFERENCE=only-system
            export UV_PYTHON="${pkgs.python312}/bin/python3.12"
          '';
        };
      });
    };
}
