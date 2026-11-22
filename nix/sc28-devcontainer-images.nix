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
#   - specs/Nix-Devcontainer/Devcontainer-Design.md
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
      agentPackages = config.legacyPackages.aiCodingAgents or [ ];
      computerUseRuntimePackages = config.legacyPackages.computerUseRuntimes or [ ];
      ciDevshellPackage = config.devShells.ci or null;
      ciDevshellMarker =
        if ciDevshellPackage == null then
          null
        else
          let
            ciDevshellClosure = pkgs.closureInfo {
              rootPaths = [ ciDevshellPackage ];
            };
          in
          pkgs.runCommand "ah-ci-devshell-devcontainer-marker" { } ''
            mkdir -p $out/etc
            cp ${ciDevshellClosure}/store-paths $out/etc/ah-ci-devshell-store-paths
            touch $out/etc/ah-ci-devshell-store-baked
          '';
      # SC31: the in-VM AgentHarborFS control-plane daemon — baked alongside
      # `ah` so the in-VM `InVmLocalServices::execute_agent` can wire an
      # `AgentHarborFsProvider` to it (closes the SC30 in-VM AgentHarborFS gap).
      agentharborfsDaemonPackage = config.legacyPackages.agentharborfs-daemon-binary or null;
      agentharborfsInterposeShimPackage =
        config.legacyPackages.agentharborfs-interpose-shim-binary or null;
      # SC28/SC31: privileged snapshot + FUSE helpers are also part of
      # the usable in-container development surface. Without them the
      # container has sudo but cannot start `ah-fs-snapshots-daemon` or
      # mount AgentHarborFS branches.
      fsSnapshotsDaemonPackage = config.legacyPackages.ah-fs-snapshot-daemon-binary or null;
      agentharborfsFusePackage = config.legacyPackages.agentharborfs-fuse-binary or null;

      # Docker's overlay2 driver enforces 128 lower directories. Moby's layer
      # store independently caps immutable image chains at 125 so graphdrivers
      # with a 127-layer limit retain the two additional layers needed for a
      # read-write mount. Relative to overlay2, that leaves three directories;
      # 125 is therefore the portable runnable-image ceiling:
      # https://github.com/moby/moby/blob/v27.5.1/daemon/graphdriver/overlay2/overlay.go
      # https://github.com/moby/moby/blob/v27.5.1/layer/layer_store.go
      #
      # The production chain currently adds 17 filesystem layers in Layer-2.5,
      # 14 in the generated project Layer-3, and 20 in the generated clean
      # starting-point Layer-4. Capping Layer-2 at 48 therefore bounds the known
      # chain at 99 and leaves 26 layers for future recipe/session growth. The
      # 77-layer downstream reserve covers all 51 known downstream layers plus
      # that headroom. Nixpkgs packs less-popular store paths into bulk layers
      # when maxLayers is below the closure size, preserving the semantic image
      # boundaries while retaining 47 independently cached store layers plus
      # the customization layer:
      # https://nixos.org/manual/nixpkgs/stable/#ssec-pkgs-dockerTools-buildLayeredImage
      dockerOverlay2MaxDepth = 128;
      dockerRunnableImageMaxLayers = 125;
      nixosLayer2MaxLayers = 48;
      startingPointDownstreamLayerReserve = dockerRunnableImageMaxLayers - nixosLayer2MaxLayers;

      # Static `/etc/passwd` + `/etc/group` describing the SC27-pinned
      # users so the rootfs has a real user table (matters when the
      # image runs without an `nss-files` overlay).
      usersFiles = pkgs.runCommand "ah-devcontainer-users" { } ''
        mkdir -p $out/etc
        cat >$out/etc/passwd <<'PASSWD'
        root:x:0:0:root:/root:/bin/sh
        ah-enroll:x:602:602:Agent Harbor enrollment daemon:/var/lib/ah/enrollment-daemon:/sbin/nologin
        agent:x:605:605:Agent Harbor agent user:/home/agent:/bin/sh
        nixbld1:x:30001:30000:Nix build user 1:/var/empty:/sbin/nologin
        nixbld2:x:30002:30000:Nix build user 2:/var/empty:/sbin/nologin
        nixbld3:x:30003:30000:Nix build user 3:/var/empty:/sbin/nologin
        nixbld4:x:30004:30000:Nix build user 4:/var/empty:/sbin/nologin
        nixbld5:x:30005:30000:Nix build user 5:/var/empty:/sbin/nologin
        nixbld6:x:30006:30000:Nix build user 6:/var/empty:/sbin/nologin
        nixbld7:x:30007:30000:Nix build user 7:/var/empty:/sbin/nologin
        nixbld8:x:30008:30000:Nix build user 8:/var/empty:/sbin/nologin
        nixbld9:x:30009:30000:Nix build user 9:/var/empty:/sbin/nologin
        nixbld10:x:30010:30000:Nix build user 10:/var/empty:/sbin/nologin
        PASSWD
        cat >$out/etc/group <<'GROUP'
        root:x:0:
        ah-enroll:x:602:
        ah-enroll-admin:x:603:ah-enroll
        ah-enroll-client:x:604:ah-enroll,agent
        agent:x:605:
        nixbld:x:30000:nixbld1,nixbld2,nixbld3,nixbld4,nixbld5,nixbld6,nixbld7,nixbld8,nixbld9,nixbld10
        GROUP
        mkdir -p $out/root $out/home/agent $out/var/empty $out/var/lib/ah/enrollment-daemon
      '';

      runtimeFiles = pkgs.runCommand "ah-devcontainer-runtime-files" { } ''
        mkdir -p $out/etc/pam.d $out/etc/sudoers.d $out/usr/bin
        ln -s /bin/env $out/usr/bin/env
        cat >$out/etc/fuse.conf <<'FUSE_CONF'
        # Required for AgentHarborFS mounts created with the allow_other option.
        user_allow_other
        FUSE_CONF
        chmod 0444 $out/etc/fuse.conf
        cat >$out/etc/sudoers <<'SUDOERS'
        Defaults env_keep += "NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE PATH"
        root ALL=(ALL:ALL) ALL
        agent ALL=(root) NOPASSWD: ALL
        #includedir /etc/sudoers.d
        SUDOERS
        chmod 0440 $out/etc/sudoers
        cat >$out/etc/sudoers.d/agent <<'SUDOERS_AGENT'
        Defaults:agent env_keep += "NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE PATH"
        agent ALL=(root) NOPASSWD: ALL
        SUDOERS_AGENT
        chmod 0440 $out/etc/sudoers.d/agent
        cat >$out/etc/sudoers.d/ah-enroll-agent <<'SUDOERS_AH_ENROLL_AGENT'
        Defaults:ah-enroll env_keep += "NIX_CONFIG NIX_SSL_CERT_FILE SSL_CERT_FILE PATH PWD AH_NIX_DEVSHELL AH_AGENT_NIX_DEVSHELL AH_AGENT_NIX_DEVELOP AGENTHARBORFS_INTERPOSE_SOCKET AGENTHARBORFS_INTERPOSE_EXE AGENTHARBORFS_INTERPOSE_RUNTIME_DIR AGENTHARBORFS_BRANCH_ID LD_PRELOAD DYLD_INSERT_LIBRARIES OPENAI_API_BASE OPENAI_BASE_URL HTTP_PROXY HTTPS_PROXY NO_PROXY"
        ah-enroll ALL=(root) NOPASSWD: SETENV: /bin/ah --log-file /dev/null server drop-privs-exec *
        ah-enroll ALL=(root) NOPASSWD: SETENV: /usr/local/bin/ah --log-file /dev/null server drop-privs-exec *
        SUDOERS_AH_ENROLL_AGENT
        chmod 0440 $out/etc/sudoers.d/ah-enroll-agent
        cat >$out/etc/pam.d/sudo <<'PAM'
        auth required ${pkgs.pam}/lib/security/pam_permit.so
        account required ${pkgs.pam}/lib/security/pam_permit.so
        password required ${pkgs.pam}/lib/security/pam_permit.so
        session required ${pkgs.pam}/lib/security/pam_permit.so
        PAM
        chmod 0444 $out/etc/pam.d/sudo
        mkdir -p $out/tmp
        chmod 1777 $out/tmp
      '';

      # Entrypoint: the shared script of every devcontainer base image
      # (packaging/devcontainers/shared/ah-container-entrypoint.sh; Family B
      # and the nix-on-ubuntu hybrid install byte-identical copies). It
      # starts `agentharborfs-daemon` on a Persistent store as `agent` and
      # supervises it (Devcontainer-Design.md § Requirements on a
      # devcontainer definition, items 4 and 5). Its tools are APPENDED to
      # PATH, so the image's PATH (and a test's fakes) keep precedence and the
      # workload's commands are not shadowed.
      entrypointToolsPath = lib.makeBinPath [
        pkgs.coreutils
        pkgs.gnugrep
        pkgs.getent
        pkgs.socat
        pkgs.util-linux
      ];
      entrypointShim = pkgs.writeShellScriptBin "ah-container-entrypoint" ''
        export PATH="''${PATH:+$PATH:}${entrypointToolsPath}"
        exec ${pkgs.bash}/bin/bash ${../packaging/devcontainers/shared/ah-container-entrypoint.sh} "$@"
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

      # The entrypoint and environment every devcontainer image of this
      # family shares, the full base and the entrypoint test image alike.
      imageEntrypoint = [
        "${pkgs.tini}/bin/tini"
        "--"
        "${entrypointShim}/bin/ah-container-entrypoint"
      ];
      imageEnv = [
        "PATH=/usr/local/bin:/bin:/usr/bin"
        "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
        "NIX_SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
        "NIX_CONFIG=experimental-features = nix-command flakes"
        "HOME=/home/agent"
        "AH_FLAVOR=nixos"
        # Items 2 and 5: the execution-environment marker, and the
        # branch provider's socket for every process in the container
        # (`docker exec` and VS Code terminals included).
        "AH_EXECUTION_ENVIRONMENT=devcontainer"
        "AGENTHARBORFS_INTERPOSE_SOCKET=/tmp/agentharborfs-daemon/agentharborfs.sock"
      ];

      # The smallest image that proves the entrypoint's contract with the
      # real daemon (packaging/devcontainers/tests/ah-container-entrypoint-docker-test.sh):
      # Family A's users, sudoers, entrypoint and environment, plus git and a
      # shell, without `ah`, the agent CLIs or the computer-use runtimes. The
      # test bind-mounts `ah`, `agentharborfs-daemon` and the interpose shim
      # it built, with the host's /nix/store read-only for their libraries.
      entrypointTestImage = pkgs.dockerTools.buildLayeredImage {
        name = "agent-harbor-devcontainer-entrypoint-test";
        tag = "latest";
        contents = [
          pkgs.bashInteractive
          pkgs.cacert
          pkgs.coreutils
          pkgs.findutils
          pkgs.gitMinimal
          pkgs.gnugrep
          pkgs.gnused
          pkgs.procps
          pkgs.tini
          pkgs.util-linux
          entrypointShim
          usersFiles
          runtimeFiles
        ];
        config = {
          Entrypoint = imageEntrypoint;
          Env = imageEnv;
          User = "agent";
          WorkingDir = "/home/agent";
        };
        fakeRootCommands = ''
          chown 605:605 ./home/agent
          chmod 0755 ./home/agent
          chown 0:0 ./root
          chmod 0700 ./root
          chown 0:0 ./tmp
          chmod 1777 ./tmp
        '';
      };

      mkImage =
        ahPkg:
        pkgs.dockerTools.buildLayeredImage {
          name = "agent-harbor-nixos-devcontainer-base";
          tag = "latest";
          includeNixDB = true;
          maxLayers = nixosLayer2MaxLayers;

          contents = lib.unique (
            [
              ahPkg
              pkgs.cacert
              pkgs.bashInteractive
              pkgs.coreutils
              pkgs.curl
              pkgs.fuse3
              pkgs.gitMinimal
              pkgs.gnused
              pkgs.gnugrep
              pkgs.hostname
              pkgs.iana-etc
              pkgs.jq
              pkgs.nix
              pkgs.pam
              pkgs.python3
              pkgs.sudo
              pkgs.tini
              pkgs.shadow
              pkgs.util-linux
              entrypointShim
              usersFiles
              runtimeFiles
              mitmCaMarker
            ]
            ++ agentPackages
            # `ah desktop`/remote-view runtimes are part of the production AH
            # surface, not project-specific dependencies. Baking the shared
            # computer-use package set into Layer-2 keeps Layer-3 project images
            # from compiling AT-SPI/RustDesk/Appium dependencies inside Docker.
            ++ computerUseRuntimePackages
            # Match the VM starting-point image contract: the reusable
            # devcontainer base already contains the CI/test devshell closure
            # and Nix DB registration, so Layer-3 project warmup should verify
            # and use it instead of building heavyweight toolchains in Docker.
            ++ lib.optionals (ciDevshellMarker != null) [
              ciDevshellMarker
            ]
            # SC31: bake the in-VM AgentHarborFS daemon into the Family A
            # devcontainer base when the legacyPackages alias is wired.
            # The entrypoint starts `agentharborfs-daemon` as `agent` on a
            # Persistent store before it dispatches, and supervises it.
            ++ lib.optionals (agentharborfsDaemonPackage != null) [
              agentharborfsDaemonPackage
            ]
            ++ lib.optionals (agentharborfsInterposeShimPackage != null) [
              agentharborfsInterposeShimPackage
            ]
            # SC28/SC31: bake the privileged snapshot daemon and FUSE host
            # into the same base image. They serve only a launch that names
            # `agentharborfs-fuse`, which alone is granted /dev/fuse and
            # SYS_ADMIN (Devcontainer-Design.md § Requirements on a
            # devcontainer definition, item 7); the branch provider every
            # container runs (the entrypoint's daemon) needs neither.
            ++ lib.optionals (fsSnapshotsDaemonPackage != null) [
              fsSnapshotsDaemonPackage
            ]
            ++ lib.optionals (agentharborfsFusePackage != null) [
              agentharborfsFusePackage
            ]
          );

          config = {
            Entrypoint = imageEntrypoint;
            # No Cmd: with no command the entrypoint runs the enrollment agent
            # (carrier set), a login shell (on a terminal) or a keep-alive
            # (Devcontainer-Design.md § Requirements on a devcontainer
            # definition, item 4).
            Env = imageEnv;
            User = "agent";
            WorkingDir = "/workspaces";
            Labels = {
              "org.opencontainers.image.title" = "agent-harbor-nixos-devcontainer-base";
              "org.opencontainers.image.description" =
                "SC28 Family A — NixOS-based devcontainer Layer-2 base; ships pkgs.ah, ah-enroll/agent users, tini-wrapped ah-container-entrypoint.";
              "org.opencontainers.image.source" = "https://github.com/agent-harbor/agent-harbor";
              "com.agent-harbor.layer-budget.layer2-max-layers" = toString nixosLayer2MaxLayers;
              "com.agent-harbor.layer-budget.downstream-reserved-layers" =
                toString startingPointDownstreamLayerReserve;
              "com.agent-harbor.layer-budget.supported-image-max-layers" = toString dockerRunnableImageMaxLayers;
              "com.agent-harbor.layer-budget.overlay2-max-depth" = toString dockerOverlay2MaxDepth;
            };
          };

          fakeRootCommands = ''
            if [ -L ./bin/sudo ]; then
              sudo_target="$(readlink ./bin/sudo)"
              rm ./bin/sudo
              cp "$sudo_target" ./bin/sudo
            fi
            chown 0:0 ./bin/sudo
            chmod 4755 ./bin/sudo
            chown 605:605 ./home/agent
            chmod 0755 ./home/agent
            if [ ! -d ./root ] || [ -L ./root ]; then
              echo "the privileged home must be a real directory" >&2
              exit 1
            fi
            chown 0:0 ./root
            chmod 0700 ./root
            chown 0:0 ./var/empty
            chmod 0555 ./var/empty
            chown 602:602 ./var/lib/ah/enrollment-daemon
            chmod 0750 ./var/lib/ah/enrollment-daemon
            chown 0:0 ./tmp
            chmod 1777 ./tmp
          '';
        };
    in
    {
      packages =
        lib.optionalAttrs (isLinux && ahPackage != null) {
          ah-devcontainer-nixos-base = mkImage ahPackage;
        }
        // lib.optionalAttrs isLinux {
          ah-devcontainer-entrypoint-test-image = entrypointTestImage;
        };

      checks = lib.optionalAttrs isLinux {
        ah-devcontainer-agentharborfs-entrypoint-test =
          import ./nixos-modules/tests/ah-devcontainer-agentharborfs-entrypoint-test.nix
            {
              inherit pkgs entrypointShim;
            };
      };
    };
}
