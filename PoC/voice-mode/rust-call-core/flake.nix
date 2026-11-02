# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Development shell for the Rust call core prototype (README.md): a local
# voice conversation on ah_voice::VoiceCallSession. `.envrc` layers it on top
# of the voice-mode prototypes' shell (../flake.nix), which layers the
# repository's shell with the pinned Rust toolchain; run.sh enters it through
# ../dev-shell.sh.
{
  description = "Agent Harbor voice-mode Rust call core prototype";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { nixpkgs, ... }:
    let
      # Built and measured on macOS only (Metal whisper.cpp, CoreAudio).
      systems = [
        "aarch64-darwin"
        "x86_64-darwin"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      devShells = forAll (pkgs: {
        # No C compiler of its own (mkShellNoCC): cargo and rustc come from
        # the repository's shell and the C compiler the ah-voice build
        # scripts use (whisper.cpp, sherpa-onnx) from the voice-mode shell,
        # both layered in by `source_up`.
        default = pkgs.mkShellNoCC {
          packages = [
            pkgs.curl # model downloads (run.sh)
            pkgs.bzip2
          ];
          # The repository shell's Apple SDK (see ../flake.nix), so the
          # voice-call binary links against the same SDK as Agent Harbor.
          buildInputs = [ pkgs.apple-sdk_15 ];
          shellHook = ''
            export VOICE_POC_SHELL=rust-call-core # checked by ../dev-shell.sh
          '';
        };
      });
    };
}
