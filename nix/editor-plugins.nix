# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Flake-parts module for the Neovim and Emacs plugins.
#
# These are the same sources that scripts/ide-publish-editor-mirrors.cjs
# publishes to agent-harbor/agent-harbor.nvim and agent-harbor/agent-harbor.el
# (see ide-plugins/mirrors/README.md). The mirrors exist for plugin managers
# and MELPA; these packages exist so that a Nix user can install the plugin
# from the same flake that gives them `ah`, with the version guaranteed to
# match rather than merely hoped to.
#
# The source filesets deliberately mirror the publisher's copy lists: `tests/`
# is left out of both, because the tests drive the monorepo's harness.

{ lib, ... }:
{
  perSystem =
    { pkgs, ... }:
    let
      # One version for both plugins and for `ah`, read from the same place the
      # publisher reads it from, so a Nix install and a mirror install of the
      # same commit cannot report different versions.
      version = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.version;

      nvimSource = lib.fileset.toSource {
        root = ../ide-plugins/nvim;
        fileset = lib.fileset.unions [
          ../ide-plugins/nvim/autoload
          ../ide-plugins/nvim/doc
          ../ide-plugins/nvim/ftdetect
          ../ide-plugins/nvim/ftplugin
          ../ide-plugins/nvim/lua
          ../ide-plugins/nvim/plugin
        ];
      };

      emacsSource = lib.fileset.toSource {
        root = ../ide-plugins/emacs;
        fileset =
          lib.fileset.difference (lib.fileset.fileFilter (file: file.hasExt "el") ../ide-plugins/emacs)
            (
              lib.fileset.unions [
                # Consumer integration code and tests: not part of the package, and
                # `trivialBuild` would try to byte-compile the Doom and Spacemacs
                # layers against macros that are not present here.
                ../ide-plugins/emacs/doom
                ../ide-plugins/emacs/spacemacs
                ../ide-plugins/emacs/tests
              ]
            );
      };

      meta = {
        homepage = "https://github.com/agent-harbor/agent-harbor";
        license = lib.licenses.agpl3Only;
        maintainers = [ ];
      };
    in
    {
      packages = {
        # `programs.neovim.plugins = [ ...agent-harbor-nvim ]` in home-manager,
        # or `nix build .#agent-harbor-nvim`.
        agent-harbor-nvim = pkgs.vimUtils.buildVimPlugin {
          pname = "agent-harbor.nvim";
          inherit version;
          src = nvimSource;

          # The published mirror carries a real version here; without this the
          # Nix build would install the `0.0.0-dev` placeholder and
          # `:checkhealth agent-harbor` would call a pinned release unreleased.
          postPatch = ''
            substituteInPlace lua/agent-harbor/version.lua \
              --replace-fail 'M.version = "0.0.0-dev"' 'M.version = "${version}"'
          '';

          # Loads the plugin's entry module in the built runtime path, which is
          # what catches a syntax error or a require of a file the fileset
          # above forgot.
          nvimRequireCheck = "agent-harbor";

          meta = meta // {
            description = "Agent Harbor integration for Neovim and Vim 9";
          };
        };

        # `programs.emacs.extraPackages = epkgs: [ ...agent-harbor-emacs ]`,
        # or `nix build .#agent-harbor-emacs`.
        agent-harbor-emacs = pkgs.emacsPackages.trivialBuild {
          pname = "agent-harbor";
          inherit version;
          src = emacsSource;

          # Both places a version appears, stamped the way the publisher stamps
          # them: the defconst the package reports, and the header package.el
          # reads.
          postPatch = ''
            substituteInPlace agent-harbor-version.el \
              --replace-fail '(defconst agent-harbor-version "0.0.0-dev"' \
                             '(defconst agent-harbor-version "${version}"'
            substituteInPlace agent-harbor.el \
              --replace-fail ';; Version: 0.0.0-dev' ';; Version: ${version}'
          '';

          meta = meta // {
            description = "Agent Harbor integration for Emacs";
          };
        };
      };
    };
}
