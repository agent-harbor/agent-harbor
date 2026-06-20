# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Python environment and related packages for development.
#
# This module defines the Python environment with all required packages,
# as well as standalone Python tools needed for the development shell.

{ ... }:
{
  perSystem =
    {
      pkgs,
      ...
    }:
    let
      # Python environment with all required packages for development
      pythonEnv = pkgs.python3.withPackages (ps: [
        ps.pygobject3
        ps.pyyaml
        ps.pexpect
        ps.ptyprocess
        ps.pytest
        ps.pyzmq
        # YAML automation engine dependencies
        ps.pytesseract # OCR wrapper for Tesseract
        ps.pillow # Image processing for OCR
        ps.paramiko # SSH client for health checks
      ]);

    in
    {
      legacyPackages = {
        # Complete Python environment for the devShell
        inherit pythonEnv;

        # Python package manager for benchmark harnesses
        # Fast Python package installer (used by Terminal-Bench, Harbor)
        pythonUv = pkgs.uv;

        # Additional Python compression libraries for mitmproxy addon
        pythonCompressionLibs = [
          pkgs.python3Packages.brotli
          pkgs.python3Packages.zstandard
        ];
      };
    };
}
