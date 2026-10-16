# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Development shell for the voice-mode prototypes (README.md). `.envrc` layers
# it on top of the repository's own shell, which provides the agents' ACP
# adapters (claude-code-acp, codex-acp, ...) and the Rust toolchain.
# Python packages are per prototype, managed by uv from each pyproject.toml.
{
  description = "Agent Harbor voice-mode prototypes";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      systems = [
        "aarch64-darwin"
        "x86_64-darwin"
        "aarch64-linux"
        "x86_64-linux"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          packages = [
            pkgs.uv # Python environments of every prototype
            pkgs.python312
            pkgs.livekit # livekit-server --dev (livekit/)
            pkgs.jq
            pkgs.curl
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.isDarwin [ pkgs.switchaudio-osx ];
          # PyAudio (pipecat/) and sounddevice (wake-and-voice-id/) need
          # PortAudio at build and run time.
          buildInputs = [ pkgs.portaudio ];
          shellHook = ''
            export PORTAUDIO_LIB="${pkgs.portaudio}/lib"
            export DYLD_FALLBACK_LIBRARY_PATH="${pkgs.portaudio}/lib''${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"
            export LD_LIBRARY_PATH="${pkgs.portaudio}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            # uv uses the shell's Python instead of downloading its own.
            export UV_PYTHON_PREFERENCE=only-system
            export UV_PYTHON="${pkgs.python312}/bin/python3.12"
          '';
        };
      });
    };
}
