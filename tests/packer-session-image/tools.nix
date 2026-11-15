# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Packer and its Amazon plugin, for validating the AWS session base image
# template (infra/packer/aws-session-base.pkr.hcl) without network access
# (tests/packer-session-image/run.sh).
#
# `packer init` downloads plugins from GitHub at run time. To validate
# offline, the plugin is built here from its pinned source instead and laid
# out the way Packer discovers installed plugins
# (https://developer.hashicorp.com/packer/docs/plugins/install#plugin-installation-directory):
#
#   $out/bin/packer
#   $out/plugins/github.com/hashicorp/amazon/packer-plugin-amazon_v<version>_x5.0_<os>_<arch>
#   $out/plugins/github.com/hashicorp/amazon/packer-plugin-amazon_v<version>_x5.0_<os>_<arch>_SHA256SUM
#
# Point PACKER_PLUGIN_PATH at $out/plugins.
#
# Build with: nix-build tests/packer-session-image/tools.nix
# cspell:ignore foldl
{
  system ? builtins.currentSystem,
  pkgs ?
    let
      # The repository's flake-locked nixpkgs, resolved without evaluating the
      # root flake (the same approach as tests/mock-cloud/mocks.nix).
      lock = builtins.fromJSON (builtins.readFile ../../flake.lock);
      rootNixpkgsInput = lock.nodes.${lock.root}.inputs.nixpkgs;
      nixpkgsNode =
        if builtins.isList rootNixpkgsInput then
          builtins.foldl' (
            nodeName: inputName: lock.nodes.${nodeName}.inputs.${inputName}
          ) lock.root rootNixpkgsInput
        else
          rootNixpkgsInput;
      nixpkgsSource = builtins.fetchTree lock.nodes.${nixpkgsNode}.locked;
    in
    import nixpkgsSource {
      inherit system;
      # Packer is BUSL-1.1, which nixpkgs classes as unfree. Allow only it.
      config.allowUnfreePredicate = pkg: (pkg.pname or "") == "packer";
    },
}:
let
  # v1.8.0 is the newest release whose Go requirement (1.24) the pinned
  # nixpkgs toolchain meets; later releases need Go 1.26.10.
  pluginVersion = "1.8.0";
  # The plugin API version Packer matches the binary name against; the
  # plugin SDK the source pins speaks protocol 5.0.
  apiVersion = "x5.0";
  goArch =
    {
      x86_64 = "amd64";
      aarch64 = "arm64";
    }
    .${pkgs.stdenv.hostPlatform.parsed.cpu.name};
  goOs = if pkgs.stdenv.hostPlatform.isDarwin then "darwin" else "linux";

  amazonPlugin = pkgs.buildGoModule {
    pname = "packer-plugin-amazon";
    version = pluginVersion;
    src = pkgs.fetchFromGitHub {
      owner = "hashicorp";
      repo = "packer-plugin-amazon";
      rev = "v${pluginVersion}";
      hash = "sha256-Act1qk/Akf6NaHwC5UCOEPWIQzwGemffq8ShAZNMJOU=";
    };
    vendorHash = "sha256-oLAqMGvugZv730SvWv9jeW4firAqH5MZRX1JcqTEQvM=";
    subPackages = [ "." ];
    env.CGO_ENABLED = "0";
    doCheck = false;
  };
in
pkgs.runCommand "packer-session-image-tools" { } ''
  mkdir -p $out/bin $out/plugins/github.com/hashicorp/amazon
  ln -s ${pkgs.packer}/bin/packer $out/bin/packer
  plugin=$out/plugins/github.com/hashicorp/amazon/packer-plugin-amazon_v${pluginVersion}_${apiVersion}_${goOs}_${goArch}
  cp ${amazonPlugin}/bin/packer-plugin-amazon "$plugin"
  chmod 0755 "$plugin"
  sha256sum "$plugin" | cut -d' ' -f1 > "''${plugin}_SHA256SUM"
''
