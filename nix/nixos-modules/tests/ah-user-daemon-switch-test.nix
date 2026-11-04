# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM proof for the Agent Harbor system-wide user-daemon switch flow.
#
# The VM boots package root N as the active NixOS configuration and carries a
# prebuilt N+1 NixOS specialisation. The test switches to that specialisation
# through `switch-to-configuration switch`, which exercises real NixOS system
# activation, system.userActivationScripts, and systemd user-service reload and
# restart decisions without doing a full in-guest rebuild.

{
  repo ? ../../..,
  system ? builtins.currentSystem,
  pkgs ? (builtins.getFlake "git+file://${toString repo}").inputs.nixpkgs.legacyPackages.${system},
  ahBinary ? null,
  ahPackage ? null,
  runtimeLibraryPath ? [ ],
}:

let
  lib = pkgs.lib;
  makeTest = (import (pkgs.path + "/nixos/lib/testing-python.nix") { inherit pkgs system; }).makeTest;
  wrapperSnippet = import ../../lib/agent-harbor-wrapper.nix;
  runtimeLibrarySearchPath = lib.concatMapStringsSep ":" (path: "${path}/lib") runtimeLibraryPath;

  ahExecutable =
    if ahBinary != null then
      builtins.path {
        path = ahBinary;
        name = "agent-harbor-current-ah-binary";
      }
    else if ahPackage != null then
      "${ahPackage}/bin/ah"
    else
      throw "ah-user-daemon-switch-test.nix requires ahBinary or ahPackage";

  mkAgentHarborPackage =
    suffix:
    pkgs.runCommand "agent-harbor-nixos-switch-${suffix}" { } ''
      mkdir -p "$out/bin" "$out/libexec" "$out/share/agent-harbor/ah-lib"
      cp ${ahExecutable} "$out/libexec/ah-real"
      chmod +x "$out/libexec/ah-real"
      printf '%s\n' ${lib.escapeShellArg suffix} > "$out/share/agent-harbor/nixos-switch-version"

      ${wrapperSnippet {
        inherit pkgs;
        ahExecutable = "$out/libexec/ah-real";
        sandboxToolsDir = "$out";
      }}
      ${lib.optionalString (runtimeLibraryPath != [ ]) ''
        substituteInPlace "$out/bin/ah" \
          --replace-fail 'set -u' 'set -u
        export LD_LIBRARY_PATH=${runtimeLibrarySearchPath}:''${LD_LIBRARY_PATH:-}'
      ''}
    '';

  versionN = mkAgentHarborPackage "n";
  versionNPlusOne = mkAgentHarborPackage "n-plus-one";

  userName = "ahuser";
  userUid = 1000;
  homeDir = "/home/${userName}";
  runtimeDir = "/run/user/${toString userUid}";
  activationStore = "${homeDir}/.local/state/agent-harbor/activation-store";
  gcRootsDir = "${homeDir}/.local/state/agent-harbor/nix-gcroots";
  pidFile = "${homeDir}/.local/state/agent-harbor/server.pid";
  evidenceDir = "/var/log/agent-harbor-switch-proof";
  workDir = "/tmp/ah-nixos-switch";
  specialisationName = "agent-harbor-n-plus-one";

  guestDriver = pkgs.writeShellScript "agent-harbor-nixos-switch-guest-driver" ''
        set -euo pipefail

        USER_NAME=${lib.escapeShellArg userName}
        USER_UID=${toString userUid}
        HOME_DIR=${lib.escapeShellArg homeDir}
        RUNTIME_DIR=${lib.escapeShellArg runtimeDir}
        EVIDENCE_DIR=${lib.escapeShellArg evidenceDir}
        WORK_DIR=${lib.escapeShellArg workDir}
        ACTIVATION_STORE=${lib.escapeShellArg activationStore}
        GC_ROOTS_DIR=${lib.escapeShellArg gcRootsDir}
        PID_FILE=${lib.escapeShellArg pidFile}
        VERSION_N=${lib.escapeShellArg "${versionN}"}
        VERSION_N_PLUS_ONE=${lib.escapeShellArg "${versionNPlusOne}"}
        SWITCH_N_PLUS_ONE=/run/current-system/specialisation/${specialisationName}/bin/switch-to-configuration
        OLD_MANIFEST="$EVIDENCE_DIR/old-runner.manifest.json"
        NEW_MANIFEST="$EVIDENCE_DIR/new-runner.manifest.json"
        OLD_STOP="$WORK_DIR/old.stop"
        NEW_STOP="$WORK_DIR/new.stop"
        SESSION_OLD_SOCK="$RUNTIME_DIR/ah-switch/old-runner.session.sock"
        SESSION_NEW_SOCK="$RUNTIME_DIR/ah-switch/new-runner.session.sock"

        mkdir -p "$EVIDENCE_DIR" "$WORK_DIR"
        chmod 0755 "$EVIDENCE_DIR"

        fail() {
          printf 'FAIL: %s\n' "$*" >&2
          exit 1
        }

        run_as_user() {
          sudo -u "$USER_NAME" env \
            HOME="$HOME_DIR" \
            USER="$USER_NAME" \
            LOGNAME="$USER_NAME" \
            XDG_RUNTIME_DIR="$RUNTIME_DIR" \
            "$@"
        }

        userctl() {
          run_as_user systemctl --user "$@"
        }

        ah_env() {
          run_as_user env \
            AH_ACTIVATION_STORE="$ACTIVATION_STORE" \
            AH_NIX_GC_ROOTS_DIR="$GC_ROOTS_DIR" \
            AH_NIX_STORE_BIN=${lib.escapeShellArg "${pkgs.nix}/bin/nix-store"} \
            "$@"
        }

        wait_for_file() {
          local path=$1
          local timeout=''${2:-30}
          local waited=0
          while [ "$waited" -lt "$timeout" ]; do
            [ -e "$path" ] && return 0
            sleep 1
            waited=$((waited + 1))
          done
          fail "timed out waiting for $path"
        }

        wait_for_json_root() {
          local file=$1
          local expected_root=$2
          local timeout=''${3:-60}
          local waited=0
          while [ "$waited" -lt "$timeout" ]; do
            if [ -f "$file" ] && jq -e --arg root "$expected_root" \
              '.root == $root and .source.immutable_package_root.channel == "nix"' \
              "$file" >/dev/null 2>&1; then
              return 0
            fi
            sleep 1
            waited=$((waited + 1))
          done
          [ -f "$file" ] && cp "$file" "$EVIDENCE_DIR/failed-$(basename "$file")" || true
          fail "timed out waiting for $file to point at $expected_root"
        }

        wait_for_daemon_pid() {
          local old_pid=''${1:-}
          local timeout=''${2:-60}
          local waited=0
          while [ "$waited" -lt "$timeout" ]; do
            if [ -f "$PID_FILE" ]; then
              local pid task_manager_sock
              pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
              task_manager_sock=$(jq -r '.task_manager_sock // empty' "$PID_FILE" 2>/dev/null || true)
              if [ -n "$pid" ] && { [ -z "$old_pid" ] || [ "$pid" != "$old_pid" ]; } &&
                kill -0 "$pid" 2>/dev/null &&
                [ -S "$task_manager_sock" ]; then
                printf '%s\n' "$pid"
                return 0
              fi
            fi
            sleep 1
            waited=$((waited + 1))
          done
          [ -f "$PID_FILE" ] && cp "$PID_FILE" "$EVIDENCE_DIR/failed-daemon.pid.json" || true
          fail "timed out waiting for live daemon PID in $PID_FILE"
        }

        wait_for_manifest_root() {
          local manifest=$1
          local expected_root=$2
          local timeout=''${3:-60}
          local waited=0
          while [ "$waited" -lt "$timeout" ]; do
            if [ -f "$manifest" ] && jq -e --arg root "$expected_root" \
              '.payload_root == $root and .runtime_root_pin.status == "pinned"' \
              "$manifest" >/dev/null 2>&1; then
              return 0
            fi
            sleep 1
            waited=$((waited + 1))
          done
          [ -f "$manifest" ] && cp "$manifest" "$EVIDENCE_DIR/failed-$(basename "$manifest")" || true
          fail "manifest $manifest did not record payload root $expected_root"
        }

        assert_json() {
          local file=$1
          local message=$2
          shift 2
          jq -e "$@" "$file" >/dev/null || fail "$message"
        }

        assert_live_reference() {
          local kind=$1
          local root=$2
          local gc_root_required=$3
          local filter
          filter='.kind == $kind and .runtime_root.root == $root and .runtime_root.source.immutable_package_root.channel == "nix"'
          if [ "$gc_root_required" = "yes" ]; then
            filter="$filter and (.runtime_root.gc_root | type == \"string\")"
          fi
          jq -e --arg kind "$kind" --arg root "$root" "select($filter)" "$ACTIVATION_STORE"/live-references/*.json >/dev/null ||
            fail "missing live reference kind=$kind root=$root gc_root_required=$gc_root_required"
        }

        assert_symlink_target() {
          local link=$1
          local expected=$2
          [ -L "$link" ] || fail "expected GC root symlink $link"
          local target
          target=$(readlink "$link")
          [ "$target" = "$expected" ] || fail "GC root $link points at $target, expected $expected"
        }

        assert_live_reference_gc_root_symlink() {
          local kind=$1
          local root=$2
          local link
          link=$(jq -r --arg kind "$kind" --arg root "$root" \
            'select(.kind == $kind and .runtime_root.root == $root) | .runtime_root.gc_root // empty' \
            "$ACTIVATION_STORE"/live-references/*.json | head -n 1)
          [ -n "$link" ] || fail "missing GC root in live reference kind=$kind root=$root"
          assert_symlink_target "$link" "$root"
        }

        run_system_switch() {
          local label=$1
          local switch_cmd=$2
          [ -x "$switch_cmd" ] || fail "missing switch command $switch_cmd"
          set +e
          "$switch_cmd" switch \
            >"$EVIDENCE_DIR/system-switch-$label.stdout.log" \
            2>"$EVIDENCE_DIR/system-switch-$label.stderr.log"
          local status=$?
          set -e
          if [ "$status" -ne 0 ]; then
            printf 'switch-to-configuration (%s) failed with exit code %s\n' "$label" "$status" >&2
            printf '%s\n' "--- stdout ($label) ---" >&2
            tail -200 "$EVIDENCE_DIR/system-switch-$label.stdout.log" >&2 || true
            printf '%s\n' "--- stderr ($label) ---" >&2
            tail -200 "$EVIDENCE_DIR/system-switch-$label.stderr.log" >&2 || true
            exit "$status"
          fi
        }

        copy_evidence_snapshot() {
          cp "$PID_FILE" "$EVIDENCE_DIR/daemon.pid.json" 2>/dev/null || true
          cp "$ACTIVATION_STORE/current.json" "$EVIDENCE_DIR/current.json" 2>/dev/null || true
          if [ -d "$ACTIVATION_STORE/live-references" ]; then
            mkdir -p "$EVIDENCE_DIR/live-references"
            cp "$ACTIVATION_STORE"/live-references/*.json "$EVIDENCE_DIR/live-references/" 2>/dev/null || true
          fi
          find "$GC_ROOTS_DIR" -maxdepth 1 -type l -print -exec readlink {} \; >"$EVIDENCE_DIR/gcroots.txt" 2>/dev/null || true
          userctl cat agent-harbor-daemon.service >"$EVIDENCE_DIR/user-agent-harbor-daemon.service" 2>&1 || true
          userctl show agent-harbor-daemon.service >"$EVIDENCE_DIR/user-agent-harbor.show" 2>&1 || true
          userctl status agent-harbor-daemon.service >"$EVIDENCE_DIR/user-agent-harbor.status" 2>&1 || true
          userctl status nixos-activation.service >"$EVIDENCE_DIR/user-nixos-activation.status" 2>&1 || true
          run_as_user journalctl --user -u agent-harbor-daemon.service -n 200 --no-pager >"$EVIDENCE_DIR/user-agent-harbor.journal.log" 2>&1 || true
          run_as_user journalctl --user -u nixos-activation.service -n 200 --no-pager >"$EVIDENCE_DIR/user-nixos-activation.journal.log" 2>&1 || true
          journalctl -u "user@$USER_UID.service" -n 200 --no-pager >"$EVIDENCE_DIR/user-manager.journal.log" 2>&1 || true
        }

        cleanup() {
          set +e
          touch "$OLD_STOP" "$NEW_STOP"
          [ -n "''${old_runner_launcher_pid:-}" ] && wait "$old_runner_launcher_pid" 2>/dev/null
          [ -n "''${new_runner_launcher_pid:-}" ] && wait "$new_runner_launcher_pid" 2>/dev/null
          if [ -f "$PID_FILE" ]; then
            daemon_pid=$(jq -r '.pid // empty' "$PID_FILE" 2>/dev/null || true)
            [ -n "$daemon_pid" ] && kill "$daemon_pid" 2>/dev/null
          fi
        }
        trap cleanup EXIT

        printf 'version_n=%s\nversion_n_plus_one=%s\nswitch_n_plus_one=%s\n' \
          "$VERSION_N" \
          "$VERSION_N_PLUS_ONE" \
          "$SWITCH_N_PLUS_ONE" \
          >"$EVIDENCE_DIR/package-roots.txt"

        systemctl start "user@$USER_UID.service"
        wait_for_file "$RUNTIME_DIR/bus" 30
        # The unit is the per-user startup service: it starts a daemon only
        # when the user's run-at-startup setting is on (Packaging.md
        # "Installed Services vs. Activated Modes"). Turn it on the way
        # onboarding records it, as a boolean.
        run_as_user mkdir -p "$HOME_DIR/.config/agent-harbor"
        printf '[daemon]\nautostart = true\n' | run_as_user tee "$HOME_DIR/.config/agent-harbor/config.toml" >/dev/null
        userctl start agent-harbor-daemon.service
        chown "$USER_NAME:$USER_NAME" "$EVIDENCE_DIR"

        wait_for_json_root "$ACTIVATION_STORE/current.json" "$VERSION_N"
        daemon_pid_before=$(wait_for_daemon_pid)
        task_manager_sock=$(jq -r '.task_manager_sock' "$PID_FILE")
        assert_live_reference daemon "$VERSION_N" yes
        assert_symlink_target "$GC_ROOTS_DIR/daemon-$(basename "$VERSION_N")" "$VERSION_N"

        mkdir -p "$RUNTIME_DIR/ah-switch"
        chown "$USER_NAME:$USER_NAME" "$RUNTIME_DIR/ah-switch"

        old_script="printf 'old:pre\n'; while [ ! -f '$OLD_STOP' ]; do printf 'old:tick\n'; sleep 1; done; printf 'old:post\n'"
        ah_env "$VERSION_N/bin/ah" agent record \
          --headless \
          --passthrough \
          --session-id old-live-session \
          --task-manager-socket "$task_manager_sock" \
          --session-socket "$SESSION_OLD_SOCK" \
          --runner-manifest "$OLD_MANIFEST" \
          --out-file "$EVIDENCE_DIR/old-runner.ahr" \
          -- \
          ${lib.escapeShellArg "${pkgs.bash}/bin/bash"} -lc "$old_script" \
          >"$EVIDENCE_DIR/old-runner.stdout.log" \
          2>"$EVIDENCE_DIR/old-runner.stderr.log" &
        old_runner_launcher_pid=$!

        wait_for_manifest_root "$OLD_MANIFEST" "$VERSION_N"
        old_manifest_pid=$(jq -r '.pid' "$OLD_MANIFEST")
        kill -0 "$old_manifest_pid" 2>/dev/null || fail "old runner PID $old_manifest_pid is not live before switch"
        assert_live_reference runner "$VERSION_N" yes
        assert_live_reference_gc_root_symlink runner "$VERSION_N"

        run_system_switch "n-plus-one" "$SWITCH_N_PLUS_ONE"

        grep -Eq 'NOT restarting the following user units:.*agent-harbor-daemon\.service|NOT restarting the following user units: agent-harbor-daemon\.service' \
          "$EVIDENCE_DIR/system-switch-n-plus-one.stderr.log" ||
          fail "system switch did not report restartIfChanged=false skip for agent-harbor-daemon.service"

        daemon_pid_after=$(wait_for_daemon_pid "$daemon_pid_before")
        [ "$daemon_pid_after" != "$daemon_pid_before" ] || fail "daemon PID did not advance after system switch"
        kill -0 "$old_manifest_pid" 2>/dev/null || fail "old runner PID $old_manifest_pid died during system switch"

        assert_json "$ACTIVATION_STORE/current.json" \
          "system switch did not publish N+1 as current" \
          --arg root "$VERSION_N_PLUS_ONE" '.root == $root and .source.immutable_package_root.channel == "nix"'
        assert_live_reference runner "$VERSION_N" yes
        assert_live_reference daemon "$VERSION_N_PLUS_ONE" yes
        assert_symlink_target "$GC_ROOTS_DIR/daemon-$(basename "$VERSION_N_PLUS_ONE")" "$VERSION_N_PLUS_ONE"

        userctl cat agent-harbor-daemon.service >"$EVIDENCE_DIR/user-agent-harbor-daemon.service"
        grep -q '^X-RestartIfChanged=false$' "$EVIDENCE_DIR/user-agent-harbor-daemon.service" ||
          fail "NixOS generated user service lacks X-RestartIfChanged=false"
        grep -q "^ExecStart=$VERSION_N_PLUS_ONE/bin/ah server start --no-access-point-loop --at-startup$" "$EVIDENCE_DIR/user-agent-harbor-daemon.service" ||
          fail "NixOS generated user service does not point at N+1 package"

        profile_ah=/run/current-system/sw/bin/ah
        [ -x "$profile_ah" ] || fail "system profile did not expose $profile_ah"
        readlink -f "$profile_ah" >"$EVIDENCE_DIR/current-system-ah-realpath.txt"
        grep -Fxq "$VERSION_N_PLUS_ONE/bin/ah" "$EVIDENCE_DIR/current-system-ah-realpath.txt" ||
          fail "system profile ah does not resolve to N+1 package"

        task_manager_sock=$(jq -r '.task_manager_sock' "$PID_FILE")
        new_script="printf 'new:pre\n'; while [ ! -f '$NEW_STOP' ]; do printf 'new:tick\n'; sleep 1; done; printf 'new:post\n'"
        ah_env "$profile_ah" agent record \
          --headless \
          --passthrough \
          --session-id new-post-switch-session \
          --task-manager-socket "$task_manager_sock" \
          --session-socket "$SESSION_NEW_SOCK" \
          --runner-manifest "$NEW_MANIFEST" \
          --out-file "$EVIDENCE_DIR/new-runner.ahr" \
          -- \
          ${lib.escapeShellArg "${pkgs.bash}/bin/bash"} -lc "$new_script" \
          >"$EVIDENCE_DIR/new-runner.stdout.log" \
          2>"$EVIDENCE_DIR/new-runner.stderr.log" &
        new_runner_launcher_pid=$!

        wait_for_manifest_root "$NEW_MANIFEST" "$VERSION_N_PLUS_ONE"
        new_manifest_pid=$(jq -r '.pid' "$NEW_MANIFEST")
        kill -0 "$new_manifest_pid" 2>/dev/null || fail "new runner PID $new_manifest_pid is not live"
        assert_live_reference runner "$VERSION_N_PLUS_ONE" yes
        assert_live_reference_gc_root_symlink runner "$VERSION_N_PLUS_ONE"

        cat >"$EVIDENCE_DIR/assertions.json" <<EOF
        {
          "system_switch_command": "switch-to-configuration switch",
          "system_switch_uses_prebuilt_nixos_specialisation": true,
          "old_runner_survived_system_switch": true,
          "old_runner_payload_root": "$VERSION_N",
          "new_runner_payload_root": "$VERSION_N_PLUS_ONE",
          "daemon_pid_before": $daemon_pid_before,
          "daemon_pid_after": $daemon_pid_after,
          "current_root_after_switch": "$VERSION_N_PLUS_ONE",
          "system_switch_log_not_restarting_user_service": true,
          "generated_user_service_restart_if_changed_false": true
        }
    EOF

        copy_evidence_snapshot
        printf 'system_nixos_rebuild_switch_preserves_live_sessions passed\n'
  '';

in
makeTest {
  name = "system-nixos-rebuild-switch-preserves-live-sessions";

  meta = with lib; {
    maintainers = [ ];
  };

  nodes.machine =
    { lib, pkgs, ... }:
    {
      imports = [ ../../nixos-modules/ah-user-daemon.nix ];

      documentation.enable = false;
      system.stateVersion = "25.05";

      virtualisation.diskSize = 4096;
      virtualisation.memorySize = 4096;

      users.users.${userName} = {
        isNormalUser = true;
        uid = userUid;
        home = homeDir;
        createHome = true;
        group = userName;
        linger = true;
      };
      users.groups.${userName} = { };

      services.agent-harbor.user-daemon = {
        enable = true;
        package = versionN;
        activationStore = "%h/.local/state/agent-harbor/activation-store";
        gcRootsDir = "%h/.local/state/agent-harbor/nix-gcroots";
        nixStoreBin = "${pkgs.nix}/bin/nix-store";
      };

      specialisation.${specialisationName} = {
        inheritParentConfig = true;
        configuration = {
          services.agent-harbor.user-daemon.package = lib.mkForce versionNPlusOne;
        };
      };

      environment.systemPackages = [
        pkgs.bash
        pkgs.coreutils
        pkgs.findutils
        pkgs.gnugrep
        pkgs.gnused
        pkgs.jq
        pkgs.nix
        pkgs.procps
        pkgs.sudo
        pkgs.systemd
        pkgs.util-linux
      ];

      environment.etc."ah-switch-test/guest-driver.sh".source = guestDriver;
    };

  testScript = ''
    machine.start()
    machine.wait_for_unit("multi-user.target")
    try:
        machine.succeed("/etc/ah-switch-test/guest-driver.sh")
    finally:
        machine.succeed("test -d ${evidenceDir}")
        machine.copy_from_machine("${evidenceDir}")
  '';
}
