# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# SC28 — flake-parts module that wires the Family A devcontainer
# Layer-2 base image into the flake output set.
#
# Exposes:
#   - perSystem.packages.ah-devcontainer-nixos-base
#       — an OCI image tarball produced by
#         `pkgs.dockerTools.buildLayeredImage`. The image's `/bin/ah`
#         resolves against the image's own Nix store, so it works on
#         any docker host without the cross-store interpreter
#         mismatch SC26 documented.
#
# This is the devcontainer analogue of `nix/sc27-base-images.nix`. Both
# files participate in the "two-flavour Layer-2" split: SC27 covers the
# VM base, SC28 covers the devcontainer base. The agent CLI list is
# kept consistent with `nix/package-sets/tools.nix`'s `aiCodingAgents`
# (Layer-2.5 in `packaging/devcontainers/agents-base/` consumes it).
#
# See:
#   - packaging/devcontainers/nixos-base/README.md (consumer docs).
#   - specs/Public/Nix-Devcontainer/Devcontainer-Design.md
#     §"Layered Images" (architecture).

{ lib, ... }:
{
  perSystem =
    {
      pkgs,
      config,
      ...
    }:
    let
      isLinux = pkgs.stdenv.hostPlatform.isLinux;

      # Reuse the flake's own `ah` package, exposed via legacyPackages
      # in nix/packages.nix to avoid the perSystem.packages self-merge
      # cycle that `config.packages.ah` triggers.
      ahPackage = config.legacyPackages.ah-binary or null;

      # Static `/etc/passwd` + `/etc/group` describing the SC27-pinned
      # users so the rootfs has a real user table (matters when the
      # image runs without an `nss-files` overlay).
      usersFiles = pkgs.runCommand "ah-devcontainer-users" { } ''
        mkdir -p $out/etc
        cat >$out/etc/passwd <<'PASSWD'
        root:x:0:0:root:/root:/bin/sh
        ah-enroll:x:602:602:Agent Harbor enrollment daemon:/var/lib/ah/enrollment-daemon:/sbin/nologin
        agent:x:605:605:Agent Harbor agent user:/home/agent:/bin/sh
        PASSWD
        cat >$out/etc/group <<'GROUP'
        root:x:0:
        ah-enroll:x:602:
        ah-enroll-admin:x:603:
        ah-enroll-client:x:604:agent
        agent:x:605:
        GROUP
        mkdir -p $out/home/agent $out/var/lib/ah/enrollment-daemon
      '';

      # Entrypoint shim. The SC11 hybrid Dockerfile ships the same
      # script at /usr/local/bin/ah-container-entrypoint.sh; we mirror
      # it here so the in-image experience matches across flavours.
      entrypointShim = pkgs.writeShellScriptBin "ah-container-entrypoint" ''
        # Phase 1: SC10 carrier bootstrap.
        if [ -n "''${AH_BOOTSTRAP_PAYLOAD_BASE64:-}" ] && command -v ah >/dev/null 2>&1; then
          ah server bootstrap-from-carrier || true
        fi

        # Phase 2: dispatch.
        if [ $# -gt 0 ]; then
          exec "$@"
        fi

        if command -v ah >/dev/null 2>&1 && ah server enrollment-agent --help >/dev/null 2>&1; then
          exec ah server enrollment-agent
        fi

        exec /bin/sh -l
      '';

      mitmCaMarker = pkgs.runCommand "ah-mitm-ca-marker" { } ''
        mkdir -p $out/usr/local/share/ah-mitm $out/usr/local/share/ca-certificates $out/usr/local/lib
        cat >$out/usr/local/share/ah-mitm/MISSING <<'EOF'
        SC28 Family A devcontainer image — no operator-provided MITM CA was baked.
        The in-VM PassthroughRecorder will run PTY-only recording until a CA is
        injected at session-start via the recorder's mitm_proxy_listen config.
        EOF
        cat >$out/usr/local/share/ah-mitm/SHIM_MISSING <<'EOF'
        SC28 Family A devcontainer image — no command-trace shim was baked.
        Rebuild this image overriding the flake's `traceShim` arg to install
        a real /usr/local/lib/ah-trace-shim.so. PTY-only recording continues
        to work without the shim.
        EOF
      '';

      mkImage =
        ahPkg:
        pkgs.dockerTools.buildLayeredImage {
          name = "agent-harbor-nixos-devcontainer-base";
          tag = "latest";

          contents = [
            ahPkg
            pkgs.cacert
            pkgs.bashInteractive
            pkgs.coreutils
            pkgs.curl
            pkgs.gitMinimal
            pkgs.gnused
            pkgs.gnugrep
            pkgs.iana-etc
            pkgs.jq
            pkgs.tini
            pkgs.shadow
            entrypointShim
            usersFiles
            mitmCaMarker
          ];

          config = {
            Entrypoint = [
              "${pkgs.tini}/bin/tini"
              "--"
              "${entrypointShim}/bin/ah-container-entrypoint"
            ];
            Cmd = [
              "/bin/sh"
              "-l"
            ];
            Env = [
              "PATH=/bin:/usr/bin:/usr/local/bin"
              "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
              "NIX_SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
              "HOME=/home/agent"
              "AH_FLAVOR=nixos"
            ];
            User = "agent";
            WorkingDir = "/workspaces";
            Labels = {
              "org.opencontainers.image.title" = "agent-harbor-nixos-devcontainer-base";
              "org.opencontainers.image.description" =
                "SC28 Family A — NixOS-based devcontainer Layer-2 base; ships pkgs.ah, ah-enroll/agent users, tini-wrapped ah-container-entrypoint.";
              "org.opencontainers.image.source" = "https://github.com/blocksense-network/agent-harbor";
            };
          };
        };
    in
    {
      packages = lib.optionalAttrs (isLinux && ahPackage != null) {
        ah-devcontainer-nixos-base = mkImage ahPackage;
      };
    };
}
