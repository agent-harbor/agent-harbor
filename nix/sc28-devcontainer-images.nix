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

      # Entrypoint shim. The SC11 hybrid Dockerfile ships the same
      # script at /usr/local/bin/ah-container-entrypoint.sh; we mirror
      # it here so the in-image experience matches across flavours.
      entrypointShim = pkgs.writeShellScriptBin "ah-container-entrypoint" ''
        set -euo pipefail

        agentharborfs_pid=""
        dispatch_pid=""
        agentharborfs_socket=""
        agentharborfs_socket_path=""
        agentharborfs_socket_identity=""
        agentharborfs_log=""
        agentharborfs_lock_fd=""
        agentharborfs_state_anchor=""
        agentharborfs_started=0
        completed_pid=""
        forwarded_signal=""

        child_is_reaped() {
          [ -n "''${completed_pid:-}" ] && [ "$1" = "$completed_pid" ]
        }

        wait_for_child_with_timeout() {
          local pid="$1"
          local timeout_seconds="$2"
          local reaped_pid=""
          local timer_pid

          trap ':' USR1
          (
            # The timer must not extend ownership of the state-directory lock.
            exec {agentharborfs_lock_fd}<&-
            ${pkgs.coreutils}/bin/sleep "$timeout_seconds"
            kill -USR1 "$$"
          ) &
          timer_pid=$!

          set +e
          wait -p reaped_pid "$pid"
          set -e
          if [ -n "''${reaped_pid:-}" ]; then
            kill -TERM "$timer_pid" 2>/dev/null || true
            wait "$timer_pid" 2>/dev/null || true
            trap - USR1
            return 0
          fi

          wait "$timer_pid" 2>/dev/null || true
          trap - USR1
          return 1
        }

        stop_and_reap() {
          local pid="$1"
          local signal="$2"
          if [ -z "$pid" ] || child_is_reaped "$pid"; then
            return 0
          fi

          # A direct child cannot have its PID reused before wait(1) reaps it.
          # Signal first, then always wait, and clear each PID immediately when
          # wait -n has already reaped it below.
          kill -"$signal" "$pid" 2>/dev/null || true
          if wait_for_child_with_timeout "$pid" 5; then
            return 0
          fi

          if [ "$signal" != TERM ]; then
            kill -TERM "$pid" 2>/dev/null || true
            if wait_for_child_with_timeout "$pid" 5; then
              return 0
            fi
          fi

          kill -KILL "$pid" 2>/dev/null || true
          wait "$pid" 2>/dev/null || true
        }

        remove_started_socket() {
          if [ "$agentharborfs_started" -ne 1 ] \
            || [ -z "$agentharborfs_socket_path" ] \
            || [ -z "$agentharborfs_socket_identity" ] \
            || [ -L "$agentharborfs_socket_path" ] \
            || [ ! -S "$agentharborfs_socket_path" ]; then
            return 0
          fi

          local current_identity
          current_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$agentharborfs_socket_path" 2>/dev/null)" \
            || return 0
          if [ "$current_identity" = "$agentharborfs_socket_identity" ]; then
            ${pkgs.coreutils}/bin/rm -f -- "$agentharborfs_socket_path"
          fi
        }

        cleanup_agentharborfs() {
          local status=$?
          local cleanup_signal="''${forwarded_signal:-TERM}"
          trap - EXIT HUP INT TERM

          stop_and_reap "$dispatch_pid" "$cleanup_signal"
          dispatch_pid=""
          stop_and_reap "$agentharborfs_pid" "$cleanup_signal"
          agentharborfs_pid=""
          remove_started_socket

          exit "$status"
        }

        forward_signal() {
          local interrupted_status=$?
          local signal="$1"
          forwarded_signal="$signal"
          if [ -n "$dispatch_pid" ] && ! child_is_reaped "$dispatch_pid"; then
            kill -"$signal" "$dispatch_pid" 2>/dev/null || true
          fi
          if [ -n "$agentharborfs_pid" ] && ! child_is_reaped "$agentharborfs_pid"; then
            kill -"$signal" "$agentharborfs_pid" 2>/dev/null || true
          fi
          return "$interrupted_status"
        }

        trap cleanup_agentharborfs EXIT
        trap 'forward_signal HUP' HUP
        trap 'forward_signal INT' INT
        trap 'forward_signal TERM' TERM

        # Phase 1: SC10 carrier bootstrap. Missing carriers are allowed
        # for recipe sessions; malformed carriers still fail.
        if [ -n "''${AH_BOOTSTRAP_PAYLOAD_BASE64:-}" ] && command -v ah >/dev/null 2>&1; then
          ah server bootstrap-from-carrier --allow-missing-carrier
        fi

        agentharborfs_socket_accessible() {
          [ -n "$agentharborfs_state_anchor" ] || return 1
          [ ! -L "$state_dir" ] || return 1
          [ -d "$state_dir" ] || return 1

          local current_state_identity anchored_state_identity
          current_state_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$state_dir")" \
            || return 1
          anchored_state_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$agentharborfs_state_anchor")" \
            || return 1
          [ "$current_state_identity" = "$anchored_state_identity" ] || return 1

          [ -S "$agentharborfs_socket_path" ] || return 1

          [ ! -L "$agentharborfs_socket_path" ] || return 1

          local socket_mode socket_owner socket_group socket_identity mode_bits
          socket_mode="$(${pkgs.coreutils}/bin/stat -Lc '%a' -- "$agentharborfs_socket_path")" || return 1
          socket_owner="$(${pkgs.coreutils}/bin/stat -Lc '%u' -- "$agentharborfs_socket_path")" || return 1
          socket_group="$(${pkgs.coreutils}/bin/stat -Lc '%g' -- "$agentharborfs_socket_path")" || return 1
          socket_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$agentharborfs_socket_path")" \
            || return 1
          [ "$socket_identity" = "$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$agentharborfs_socket")" ] \
            || return 1
          mode_bits=$((8#$socket_mode))

          if [ "$(${pkgs.coreutils}/bin/id -u)" -eq 0 ]; then
            # Root-launched images share the socket only with the enrollment
            # client group. Check the effective credentials of both production
            # clients, not merely the socket's textual mode.
            [ "$socket_owner" -eq 0 ] || return 1
            [ "$socket_group" -eq "$(${pkgs.coreutils}/bin/stat -Lc '%g' -- "$agentharborfs_state_anchor")" ] \
              || return 1
            (( (mode_bits & 0660) == 0660 )) || return 1
            (( (mode_bits & 0007) == 0 )) || return 1

            local client uid gid
            for client in ah-enroll agent; do
              uid="$(${pkgs.coreutils}/bin/id -u "$client")" || return 1
              gid="$(${pkgs.coreutils}/bin/id -g "$client")" || return 1
              ${pkgs.util-linux}/bin/setpriv \
                --reuid="$uid" \
                --regid="$gid" \
                --init-groups \
                ${pkgs.netcat-openbsd}/bin/nc -z -w 1 -U "$agentharborfs_socket" \
                >/dev/null 2>&1 || return 1
            done
          else
            # The direct image defaults to the agent account. In that mode the
            # daemon and enrollment process share a UID, so owner-only access is
            # sufficient and avoids requiring unavailable ownership changes.
            [ "$socket_owner" -eq "$(${pkgs.coreutils}/bin/id -u)" ] || return 1
            (( (mode_bits & 0600) == 0600 )) || return 1
            (( (mode_bits & 0077) == 0 )) || return 1
            ${pkgs.netcat-openbsd}/bin/nc -z -w 1 -U "$agentharborfs_socket" \
              >/dev/null 2>&1 || return 1
          fi
        }

        report_agentharborfs_failure() {
          printf 'ah-container-entrypoint: %s\n' "$1" >&2
          if [ -n "$agentharborfs_log" ] && [ -f "$agentharborfs_log" ]; then
            printf '%s\n' '--- agentharborfs-daemon log (last 50 lines) ---' >&2
            ${pkgs.coreutils}/bin/tail -n 50 "$agentharborfs_log" >&2 || true
          fi
        }

        # SC31: an image containing `agentharborfs-daemon` advertises AgentHarborFS-backed
        # sessions. Start it before enrollment and require a usable control
        # socket; dispatch never silently continues with raw workspace access.
        # Root uses the same setgid group/umask contract as the NixOS service.
        # The configured non-root image user instead receives an owner-only
        # state tree and socket, requiring no privileged ownership operation.
        if command -v agentharborfs-daemon >/dev/null 2>&1; then
          state_dir="''${AGENTHARBORFS_STATE_DIR:-/tmp/agentharborfs-daemon}"
          agentharborfs_socket="$state_dir/agentharborfs.sock"
          export AGENTHARBORFS_INTERPOSE_SOCKET="$agentharborfs_socket"

          if [ -L "$state_dir" ]; then
            report_agentharborfs_failure "refusing symlinked AgentHarborFS state directory at $state_dir"
            exit 1
          fi

          current_uid="$(${pkgs.coreutils}/bin/id -u)"
          if [ -e "$state_dir" ]; then
            if [ ! -d "$state_dir" ]; then
              report_agentharborfs_failure "refusing non-directory AgentHarborFS state path at $state_dir"
              exit 1
            fi
            state_owner="$(${pkgs.coreutils}/bin/stat -Lc '%u' -- "$state_dir")"
            if [ "$state_owner" -ne "$current_uid" ]; then
              report_agentharborfs_failure \
                "refusing AgentHarborFS state directory owned by uid $state_owner at $state_dir"
              exit 1
            fi
            state_mode="$(${pkgs.coreutils}/bin/stat -Lc '%a' -- "$state_dir")"
            if (( (8#$state_mode & 0022) != 0 )); then
              report_agentharborfs_failure \
                "refusing writable-by-others AgentHarborFS state directory mode $state_mode at $state_dir"
              exit 1
            fi
          else
            ${pkgs.coreutils}/bin/install -d -m 0700 "$state_dir"
          fi

          state_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$state_dir")"
          # Lock the directory inode itself. Opening a lock file here would
          # follow a hostile symlink before flock(1) ever saw the descriptor.
          exec {agentharborfs_lock_fd}<"$state_dir"
          if ! ${pkgs.util-linux}/bin/flock --exclusive --nonblock "$agentharborfs_lock_fd"; then
            report_agentharborfs_failure "another entrypoint owns AgentHarborFS state directory $state_dir"
            exit 1
          fi
          agentharborfs_state_anchor="/proc/$$/fd/$agentharborfs_lock_fd"
          anchored_state_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$agentharborfs_state_anchor")"
          current_state_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$state_dir")" \
            || current_state_identity=""
          if [ "$state_identity" != "$anchored_state_identity" ] \
            || [ "$current_state_identity" != "$anchored_state_identity" ] \
            || [ -L "$state_dir" ]; then
            report_agentharborfs_failure "AgentHarborFS state directory changed while acquiring its lock at $state_dir"
            exit 1
          fi

          if [ "$current_uid" -eq 0 ]; then
            ${pkgs.coreutils}/bin/chown root:ah-enroll-client "$agentharborfs_state_anchor"
            ${pkgs.coreutils}/bin/chmod 2750 "$agentharborfs_state_anchor"
            backstore_mode=0750
            daemon_umask=0007
          else
            ${pkgs.coreutils}/bin/chmod 0700 "$agentharborfs_state_anchor"
            backstore_mode=0700
            daemon_umask=0077
          fi

          backstore_path="$agentharborfs_state_anchor/backstore"
          if [ -L "$backstore_path" ]; then
            report_agentharborfs_failure "refusing symlinked AgentHarborFS backstore at $state_dir/backstore"
            exit 1
          fi
          if [ -e "$backstore_path" ]; then
            if [ ! -d "$backstore_path" ]; then
              report_agentharborfs_failure "refusing non-directory AgentHarborFS backstore at $state_dir/backstore"
              exit 1
            fi
            backstore_owner="$(${pkgs.coreutils}/bin/stat -Lc '%u' -- "$backstore_path")"
            if [ "$backstore_owner" -ne "$current_uid" ]; then
              report_agentharborfs_failure \
                "refusing AgentHarborFS backstore owned by uid $backstore_owner at $state_dir/backstore"
              exit 1
            fi
          else
            ${pkgs.coreutils}/bin/install -d -m "$backstore_mode" "$backstore_path"
          fi
          ${pkgs.coreutils}/bin/chmod "$backstore_mode" "$backstore_path"
          agentharborfs_socket_path="$agentharborfs_state_anchor/agentharborfs.sock"
          agentharborfs_log="$(${pkgs.coreutils}/bin/mktemp "$agentharborfs_state_anchor/agentharborfs-daemon.XXXXXX.log")"
          ${pkgs.coreutils}/bin/chmod 0600 "$agentharborfs_log"

          if [ -L "$agentharborfs_socket_path" ]; then
            report_agentharborfs_failure "refusing symlinked AgentHarborFS socket at $agentharborfs_socket"
            exit 1
          fi
          if [ -e "$agentharborfs_socket_path" ]; then
            if [ ! -S "$agentharborfs_socket_path" ]; then
              report_agentharborfs_failure \
                "refusing to remove non-socket path at $agentharborfs_socket"
              exit 1
            fi
            socket_owner="$(${pkgs.coreutils}/bin/stat -Lc '%u' -- "$agentharborfs_socket_path")"
            if [ "$socket_owner" -ne "$current_uid" ]; then
              report_agentharborfs_failure \
                "refusing to remove AgentHarborFS socket owned by uid $socket_owner at $agentharborfs_socket"
              exit 1
            fi
            if ${pkgs.netcat-openbsd}/bin/nc -z -w 1 -U "$agentharborfs_socket" \
              >/dev/null 2>&1; then
              report_agentharborfs_failure "AgentHarborFS socket is already active at $agentharborfs_socket"
              exit 1
            fi
            ${pkgs.coreutils}/bin/rm -f -- "$agentharborfs_socket_path"
          fi

          agentharborfs_started=1
          (
            # The supervisor alone owns the flock. Descendants must not keep
            # the directory locked after the entrypoint has reaped them.
            exec {agentharborfs_lock_fd}<&-
            # Bash marks asynchronous children as ignoring SIGINT. Install a
            # caught disposition so exec(2) resets all three signals to their
            # defaults in the daemon instead of preserving SIG_IGN.
            trap ':' HUP INT TERM
            umask "$daemon_umask"
            exec agentharborfs-daemon "$agentharborfs_socket_path" \
                --backstore-mode HostFs \
                --backstore-root "$backstore_path" \
                >"$agentharborfs_log" 2>&1
          ) &
          agentharborfs_pid=$!

          ready_timeout="''${AGENTHARBORFS_READY_TIMEOUT_SECONDS:-10}"
          case "$ready_timeout" in
            ""|*[!0-9]*|0)
              report_agentharborfs_failure \
                "AGENTHARBORFS_READY_TIMEOUT_SECONDS must be a positive integer, got '$ready_timeout'"
              exit 1
              ;;
          esac

          ready_deadline=$((SECONDS + ready_timeout))
          while ! agentharborfs_socket_accessible; do
            if ! kill -0 "$agentharborfs_pid" 2>/dev/null; then
              set +e
              wait "$agentharborfs_pid"
              daemon_status=$?
              set -e
              agentharborfs_pid=""
              report_agentharborfs_failure \
                "agentharborfs-daemon exited with status $daemon_status before its control socket became usable"
              exit 1
            fi
            if (( SECONDS >= ready_deadline )); then
              report_agentharborfs_failure \
                "timed out after ''${ready_timeout}s waiting for an accessible Unix socket at $agentharborfs_socket"
              exit 1
            fi
            ${pkgs.coreutils}/bin/sleep 0.05
          done
          agentharborfs_socket_identity="$(${pkgs.coreutils}/bin/stat -Lc '%d:%i' -- "$agentharborfs_socket_path")"
        fi

        # Phase 2: select the long-lived process. With AgentHarborFS enabled the
        # entrypoint remains as a supervisor so it can stop the daemon and
        # remove the control socket when dispatch exits or a signal arrives.
        if [ $# -gt 0 ]; then
          dispatch_command=( "$@" )
        elif command -v ah >/dev/null 2>&1 && ah server enrollment-agent --help >/dev/null 2>&1; then
          dispatch_command=( ah server enrollment-agent --idle-shutdown never )
        else
          dispatch_command=( /bin/sh -l )
        fi

        if [ "$agentharborfs_started" -eq 0 ]; then
          trap - EXIT HUP INT TERM
          exec "''${dispatch_command[@]}"
        fi

        (
          exec {agentharborfs_lock_fd}<&-
          trap ':' HUP INT TERM
          exec "''${dispatch_command[@]}"
        ) &
        dispatch_pid=$!
        completed_pid=""
        set +e
        wait -n -p completed_pid "$dispatch_pid" "$agentharborfs_pid"
        completed_status=$?
        set -e

        if [ "''${completed_pid:-}" = "$agentharborfs_pid" ]; then
          agentharborfs_pid=""
          report_agentharborfs_failure \
            "agentharborfs-daemon exited with status $completed_status while the container workload was running"
          if [ "$completed_status" -eq 0 ]; then
            completed_status=1
          fi
        elif [ "''${completed_pid:-}" = "$dispatch_pid" ]; then
          dispatch_pid=""
        fi

        exit "$completed_status"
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
            # The entrypoint shim below starts `agentharborfs-daemon` and gates
            # enrollment dispatch on a permission-checked control socket.
            ++ lib.optionals (agentharborfsDaemonPackage != null) [
              agentharborfsDaemonPackage
            ]
            ++ lib.optionals (agentharborfsInterposeShimPackage != null) [
              agentharborfsInterposeShimPackage
            ]
            # SC28/SC31: bake the privileged snapshot daemon and FUSE host
            # into the same base image. The project devcontainer grants
            # SYS_ADMIN + /dev/fuse + sudo; these binaries make that
            # capability usable instead of forcing developers to rebuild
            # them inside a fresh container before snapshot-backed work.
            ++ lib.optionals (fsSnapshotsDaemonPackage != null) [
              fsSnapshotsDaemonPackage
            ]
            ++ lib.optionals (agentharborfsFusePackage != null) [
              agentharborfsFusePackage
            ]
          );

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
              "PATH=/usr/local/bin:/bin:/usr/bin"
              "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
              "NIX_SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
              "NIX_CONFIG=experimental-features = nix-command flakes"
              "HOME=/home/agent"
              "AH_FLAVOR=nixos"
            ];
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
      packages = lib.optionalAttrs (isLinux && ahPackage != null) {
        ah-devcontainer-nixos-base = mkImage ahPackage;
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
