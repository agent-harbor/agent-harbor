# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
# NixOS VM proof that a system switch whose hand-over fails never runs two
# daemons and never fails silently (Daemon-Hot-Upgrades.md § Nix, NixOS;
# Auto-Daemonization.md § Toggling afterwards, "A hand-over in progress";
# amended 2026-12-08 after the infra CD race on gpu-server-002, 2026-12-07).
#
# The user's daemon runs outside the startup unit (an `ah` command spawned it),
# as it did on gpu-server-002, so the unit is inactive and every switch starts
# it while the user activation hands the daemon over. The successor is made to
# fail after commit through the daemon's test hook
# (`AH_DAEMON_UPGRADE_FAULT=exit-after-commit`, in the user manager's
# environment, which the activation and the successor it spawns inherit).
#
# 1. Switch to N+1 with run at startup on: the hand-over fails and leaves no
#    daemon; the activation's recovery starts the unit, which brings one up.
#    The switch succeeds, the activation's journal carries the recovery
#    warning, and exactly one daemon runs afterwards (none beside it).
# 2. Switch to N+2 with the unit masked: the hand-over fails again and the
#    recovery cannot start a daemon. The user activation fails with the "no
#    Agent Harbor daemon serves" error, which the switch reports.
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
      throw "ah-user-daemon-failed-handover-test.nix requires ahBinary or ahPackage";
  mkAgentHarborPackage =
    suffix:
    pkgs.runCommand "agent-harbor-nixos-failed-handover-${suffix}" { } ''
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
  versionN1 = mkAgentHarborPackage "n-plus-one";
  versionN2 = mkAgentHarborPackage "n-plus-two";
  userName = "ahuser";
  userUid = 1000;
  homeDir = "/home/${userName}";
  runtimeDir = "/run/user/${toString userUid}";
  pidFile = "${homeDir}/.local/state/agent-harbor/server.pid";
  evidenceDir = "/var/log/agent-harbor-failed-handover-proof";
  guestDriver = pkgs.writeShellScript "agent-harbor-nixos-failed-handover-guest-driver" ''
    set -euo pipefail
    USER_NAME=${lib.escapeShellArg userName}
    USER_UID=${toString userUid}
    HOME_DIR=${lib.escapeShellArg homeDir}
    RUNTIME_DIR=${lib.escapeShellArg runtimeDir}
    EVIDENCE_DIR=${lib.escapeShellArg evidenceDir}
    PID_FILE=${lib.escapeShellArg pidFile}
    VERSION_N=${lib.escapeShellArg "${versionN}"}
    VERSION_N1=${lib.escapeShellArg "${versionN1}"}
    # Resolved before the first switch: a specialisation's own system has no
    # specialisations of its own.
    SWITCH_N1=$(readlink -f /run/current-system/specialisation/agent-harbor-n-plus-one)/bin/switch-to-configuration
    SWITCH_N2=$(readlink -f /run/current-system/specialisation/agent-harbor-n-plus-two)/bin/switch-to-configuration
    mkdir -p "$EVIDENCE_DIR"
    chmod 0755 "$EVIDENCE_DIR"

    fail() {
      printf 'FAIL: %s\n' "$*" >&2
      exit 1
    }
    run_as_user() {
      sudo -u "$USER_NAME" env HOME="$HOME_DIR" USER="$USER_NAME" LOGNAME="$USER_NAME" \
        XDG_RUNTIME_DIR="$RUNTIME_DIR" "$@"
    }
    userctl() {
      run_as_user systemctl --user "$@"
    }
    # The `ah` daemon processes of the user, one pid per line: the processes
    # that hold a daemon role (`server start` or the `daemon serve` child).
    daemon_pids() {
      pgrep -u "$USER_NAME" -f 'ah(-real)? (.* )?(server start|daemon serve)' || true
    }
    snapshot() {
      local label=$1
      cp "$PID_FILE" "$EVIDENCE_DIR/$label.server.pid" 2>/dev/null || true
      cp "$PID_FILE.handover" "$EVIDENCE_DIR/$label.server.pid.handover" 2>/dev/null || true
      daemon_pids >"$EVIDENCE_DIR/$label.daemon-pids.txt"
      ps -u "$USER_NAME" -o pid,ppid,args >"$EVIDENCE_DIR/$label.ps.txt" || true
      userctl status agent-harbor-daemon.service >"$EVIDENCE_DIR/$label.unit.status" 2>&1 || true
      run_as_user journalctl --user -u agent-harbor-daemon.service -n 200 --no-pager \
        >"$EVIDENCE_DIR/$label.unit.journal.log" 2>&1 || true
      run_as_user journalctl --user -u nixos-activation.service -n 200 --no-pager \
        >"$EVIDENCE_DIR/$label.activation.journal.log" 2>&1 || true
    }
    switch_to() {
      local label=$1
      local switch_cmd=$2
      set +e
      "$switch_cmd" switch >"$EVIDENCE_DIR/switch-$label.stdout.log" 2>"$EVIDENCE_DIR/switch-$label.stderr.log"
      local status=$?
      set -e
      printf '%s\n' "$status" >"$EVIDENCE_DIR/switch-$label.status"
      return 0
    }
    wait_for_serving() {
      local timeout=$1
      local waited=0
      while [ "$waited" -lt "$timeout" ]; do
        run_as_user ${lib.escapeShellArg "${versionN}/bin/ah"} server status >/dev/null 2>&1 && return 0
        sleep 1
        waited=$((waited + 1))
      done
      return 1
    }

    systemctl start "user@$USER_UID.service"
    for _ in $(seq 1 30); do [ -S "$RUNTIME_DIR/bus" ] && break; sleep 1; done
    [ -S "$RUNTIME_DIR/bus" ] || fail "no user bus"
    run_as_user mkdir -p "$HOME_DIR/.config/agent-harbor"
    printf '[daemon]\nautostart = true\n' | run_as_user tee "$HOME_DIR/.config/agent-harbor/config.toml" >/dev/null

    # A daemon outside the unit, spawned on demand by an `ah` command, as on
    # gpu-server-002; the unit stays inactive.
    userctl stop agent-harbor-daemon.service || true
    run_as_user ${lib.escapeShellArg "${versionN}/bin/ah"} session list >/dev/null 2>&1 || true
    wait_for_serving 120 || fail "no on-demand daemon came up"
    userctl is-active --quiet agent-harbor-daemon.service && fail "the unit must be inactive before the switch"
    snapshot before

    # Every successor of this user fails after commit from now on.
    userctl set-environment AH_DAEMON_UPGRADE_FAULT=exit-after-commit AH_DAEMON_TEST_EXIT_AFTER_COMMIT_MS=3000

    # 1. The hand-over fails; the activation recovers through the unit.
    switch_to recovered "$SWITCH_N1"
    snapshot recovered
    [ "$(cat "$EVIDENCE_DIR/switch-recovered.status")" = 0 ] ||
      fail "a switch whose failed hand-over was recovered must succeed (status $(cat "$EVIDENCE_DIR/switch-recovered.status"))"
    grep -q 'failed-after-commit' "$EVIDENCE_DIR/recovered.server.pid.handover" ||
      fail "the hand-over was made to fail after commit"
    grep -q 'the startup service started one' "$EVIDENCE_DIR/recovered.activation.journal.log" ||
      fail "the activation must log that it recovered the failed hand-over"
    wait_for_serving 60 || fail "no daemon serves after the recovered switch"
    userctl is-active --quiet agent-harbor-daemon.service || fail "the recovery must run the daemon under the unit"
    [ "$(daemon_pids | wc -l)" -eq 1 ] || fail "exactly one daemon must run after the switch: $(daemon_pids | tr '\n' ' ')"

    # 2. The hand-over fails and the recovery cannot start a daemon.
    # A persistent mask (the user's own unit directory): a runtime mask does not
    # survive the switch's re-execution of the user manager.
    userctl mask agent-harbor-daemon.service
    switch_to unrecovered "$SWITCH_N2"
    snapshot unrecovered
    grep -q 'its recovery started no daemon; no Agent Harbor daemon serves' "$EVIDENCE_DIR/unrecovered.activation.journal.log" ||
      fail "the activation must say that the hand-over and its recovery failed"
    # The switch reports the failed user activation through its own status
    # (switch-to-configuration exits 4). It then runs the user activation once
    # more, which, with no daemon live, only publishes the pointer, so the
    # unit's final state is not the signal.
    [ "$(cat "$EVIDENCE_DIR/switch-unrecovered.status")" != 0 ] ||
      fail "the switch must report the failed user activation"
    [ "$(daemon_pids | wc -l)" -eq 0 ] || fail "no daemon serves after the unrecovered switch: $(daemon_pids | tr '\n' ' ')"

    printf 'failed_handover_is_recovered_or_reported passed\n'
  '';
in
makeTest {
  name = "failed-handover-is-recovered-or-reported";
  meta.maintainers = [ ];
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
        recoveryTimeoutSecs = 120;
      };
      specialisation.agent-harbor-n-plus-one = {
        inheritParentConfig = true;
        configuration.services.agent-harbor.user-daemon.package = lib.mkForce versionN1;
      };
      specialisation.agent-harbor-n-plus-two = {
        inheritParentConfig = true;
        configuration.services.agent-harbor.user-daemon.package = lib.mkForce versionN2;
      };
      environment.systemPackages = [
        pkgs.bash
        pkgs.coreutils
        pkgs.gnugrep
        pkgs.jq
        pkgs.procps
        pkgs.sudo
        pkgs.systemd
      ];
      environment.etc."ah-failed-handover-test/guest-driver.sh".source = guestDriver;
    };
  testScript = ''
    machine.start()
    machine.wait_for_unit("multi-user.target")
    try:
        machine.succeed("/etc/ah-failed-handover-test/guest-driver.sh")
    finally:
        machine.succeed("test -d ${evidenceDir}")
        machine.copy_from_machine("${evidenceDir}")
  '';
}
