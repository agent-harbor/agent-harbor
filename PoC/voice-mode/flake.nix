# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Development shell for the voice-mode prototypes (README.md). `.envrc` layers
# it on top of the repository's own shell, which provides the agents' ACP
# adapters (claude-code-acp, codex-acp, ...) and the Rust toolchain.
# Python packages are per prototype, managed by uv from each pyproject.toml.
# Entry scripts enter this shell through ./dev-shell.sh.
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
            pkgs.jq
            pkgs.curl
          ]
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.switchaudio-osx ];
          # PyAudio (pipecat/) and sounddevice (wake-and-voice-id/) need
          # PortAudio at build and run time.
          buildInputs = [
            pkgs.portaudio
          ]
          # The Apple SDK the repository's shell pins (nix/devshell.nix,
          # darwinPackages). Without it this shell's stdenv brings nixpkgs'
          # default SDK, 14.4, whose setup hook overwrites the repository
          # shell's DEVELOPER_DIR and SDKROOT (15.5) in every shell layered
          # over it through `source_up`, so everything built there (PyAudio,
          # the Rust prototypes) would compile and link against 14.4. An SDK
          # must be in buildInputs to replace the default; the newest one
          # present wins (nixpkgs manual, "Darwin (macOS)" platform notes).
          ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ pkgs.apple-sdk_15 ];
          shellHook = ''
            export VOICE_POC_SHELL=voice-mode # checked by ./dev-shell.sh
            export PORTAUDIO_LIB="${pkgs.portaudio}/lib"
            export DYLD_FALLBACK_LIBRARY_PATH="${pkgs.portaudio}/lib''${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"
            # On Linux the venvs' binary wheels (numpy, torch, onnxruntime,
            # ...) are manylinux builds that load a distribution's libstdc++
            # and zlib, which NixOS has at no standard path: without them
            # here their import fails ("libstdc++.so.6: cannot open shared
            # object file"). macOS wheels link the system's own libraries.
            # https://wiki.nixos.org/wiki/Python#Using_pip_or_uv_with_binary_wheels
            export LD_LIBRARY_PATH="${
              pkgs.lib.makeLibraryPath (
                [ pkgs.portaudio ]
                ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
                  pkgs.stdenv.cc.cc.lib
                  pkgs.zlib
                ]
              )
            }''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
            # uv uses the shell's Python instead of downloading its own.
            export UV_PYTHON_PREFERENCE=only-system
            export UV_PYTHON="${pkgs.python312}/bin/python3.12"
          '';
        };
      });
    };
}
