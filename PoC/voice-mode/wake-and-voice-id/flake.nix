# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Development shell for the wake-name and voice-ID measurements (README.md):
# uv and Python 3.11 for the recorder and the reports, and PortAudio for the
# microphone capture. `.envrc` layers it on top of the voice-mode prototypes'
# shell (../flake.nix), which layers the repository's shell with the pinned
# Rust toolchain for the evaluator (src/); the scripts enter it through
# ../dev-shell.sh.
{
  description = "Agent Harbor voice-mode wake-name and voice-ID measurements";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      # The synthetic sets are spoken by macOS `say`: macOS only.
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
            pkgs.uv # the recorder's and the reports' Python environment (pyproject.toml)
            pkgs.python311 # pyproject.toml requires Python 3.11
            pkgs.curl # model downloads (prepare.sh)
          ];
          buildInputs = [
            pkgs.portaudio # sounddevice (record.py) loads PortAudio at run time
            # The repository shell's Apple SDK in place of nixpkgs' default
            # 14.4 (see ../flake.nix), for the Rust evaluator (src/) and
            # anything uv compiles.
            pkgs.apple-sdk_15
          ];
          shellHook = ''
            export VOICE_POC_SHELL=wake-and-voice-id # checked by ../dev-shell.sh
            export PORTAUDIO_LIB="${pkgs.portaudio}/lib"
            export DYLD_FALLBACK_LIBRARY_PATH="${pkgs.portaudio}/lib''${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"
            # uv uses the shell's Python instead of downloading its own.
            export UV_PYTHON_PREFERENCE=only-system
            export UV_PYTHON="${pkgs.python311}/bin/python3.11"
          '';
        };
      });
    };
}
