# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Production-contract test for the SC28 Family-A devcontainer entrypoint.
# It executes the exact generated entrypoint as root and as the configured
# non-root agent user, using a protocol-neutral Unix listener in place of the
# heavyweight AgentHarborFS daemon. The test exercises ownership, effective access,
# readiness failures, signal forwarding, and stale-socket cleanup in a NixOS VM.

{ pkgs, entrypointShim }:

let
  fakeAgentHarborFsDaemon = pkgs.writeShellScriptBin "agentharborfs-daemon" ''
    set -euo pipefail
    socket="$1"
    child_pid=""

    stop_child() {
      local signal="$1"
      if [ -n "$child_pid" ]; then
        kill -"$signal" "$child_pid" 2>/dev/null || true
        wait "$child_pid" 2>/dev/null || true
        child_pid=""
      fi
    }

    handle_signal() {
      local signal="$1"
      if [ -n "''${FAKE_AGENTHARBORFS_SIGNAL_FILE:-}" ]; then
        printf '%s\n' "$signal" >>"$FAKE_AGENTHARBORFS_SIGNAL_FILE"
      fi
      stop_child "$signal"
      exit 0
    }

    trap 'handle_signal HUP' HUP
    trap 'handle_signal INT' INT
    trap 'handle_signal TERM' TERM

    if [ -n "''${FAKE_AGENTHARBORFS_PID_FILE:-}" ]; then
      printf '%s\n' "$$" >"$FAKE_AGENTHARBORFS_PID_FILE"
    fi
    if [ "''${FAKE_AGENTHARBORFS_EXIT_BEFORE_READY:-0}" = 1 ]; then
      exit 23
    fi
    if [ -n "''${FAKE_AGENTHARBORFS_READY_DELAY_SECONDS:-}" ]; then
      ${pkgs.coreutils}/bin/sleep "$FAKE_AGENTHARBORFS_READY_DELAY_SECONDS" &
      child_pid=$!
      if [ -n "''${FAKE_AGENTHARBORFS_CHILD_PID_FILE:-}" ]; then
        printf '%s\n' "$child_pid" >"$FAKE_AGENTHARBORFS_CHILD_PID_FILE"
      fi
      wait "$child_pid"
      child_pid=""
    fi

    ${pkgs.socat}/bin/socat \
      "UNIX-LISTEN:$socket,fork,unlink-close=0" \
      "EXEC:${pkgs.coreutils}/bin/cat" &
    child_pid=$!
    if [ -n "''${FAKE_AGENTHARBORFS_CHILD_PID_FILE:-}" ]; then
      printf '%s\n' "$child_pid" >"$FAKE_AGENTHARBORFS_CHILD_PID_FILE"
    fi

    if [ -n "''${FAKE_AGENTHARBORFS_DIE_AFTER_READY_SECONDS:-}" ]; then
      ${pkgs.coreutils}/bin/sleep "$FAKE_AGENTHARBORFS_DIE_AFTER_READY_SECONDS"
      stop_child TERM
      exit 42
    fi

    wait "$child_pid"
  '';

  testWorkload = pkgs.writeShellScriptBin "ah-entrypoint-test-workload" ''
    set -euo pipefail
    : "''${AH_TEST_DISPATCH_MARKER:?AH_TEST_DISPATCH_MARKER is required}"
    printf '%s\n' "$$" >"$AH_TEST_DISPATCH_MARKER"
    ${pkgs.coreutils}/bin/sleep 300 &
    child_pid=$!
    if [ -n "''${AH_TEST_WORKLOAD_CHILD_PID_FILE:-}" ]; then
      printf '%s\n' "$child_pid" >"$AH_TEST_WORKLOAD_CHILD_PID_FILE"
    fi

    handle_signal() {
      local signal="$1"
      if [ -n "''${AH_TEST_WORKLOAD_SIGNAL_FILE:-}" ]; then
        printf '%s\n' "$signal" >>"$AH_TEST_WORKLOAD_SIGNAL_FILE"
      fi
      kill -"$signal" "$child_pid" 2>/dev/null || true
      wait "$child_pid" 2>/dev/null || true
      exit 0
    }
    trap 'handle_signal HUP' HUP
    trap 'handle_signal INT' INT
    trap 'handle_signal TERM' TERM

    if [ -n "''${AH_TEST_EXIT_STATUS:-}" ]; then
      kill -TERM "$child_pid" 2>/dev/null || true
      wait "$child_pid" 2>/dev/null || true
      exit "$AH_TEST_EXIT_STATUS"
    fi
    wait "$child_pid"
  '';

  fakeAh = pkgs.writeShellScriptBin "ah" ''
    set -euo pipefail
    : "''${FAKE_AH_LOG:?FAKE_AH_LOG is required}"
    printf '%s\n' "$*" >>"$FAKE_AH_LOG"
    if [ "$*" = "server bootstrap-from-carrier --allow-missing-carrier" ]; then
      exit "''${FAKE_AH_BOOTSTRAP_EXIT_STATUS:-0}"
    fi
    if [ "$*" = "server enrollment-agent --help" ]; then
      exit 0
    fi
    if [ "$*" = "server enrollment-agent --idle-shutdown never" ]; then
      exit "''${FAKE_AH_ENROLL_EXIT_STATUS:-0}"
    fi
    exit 90
  '';

  testPath = pkgs.lib.makeBinPath [
    fakeAgentHarborFsDaemon
    fakeAh
    entrypointShim
    testWorkload
    pkgs.coreutils
    pkgs.socat
    pkgs.util-linux
  ];
  noAgentHarborFsPath = pkgs.lib.makeBinPath [
    fakeAh
    entrypointShim
    testWorkload
    pkgs.coreutils
  ];
in
pkgs.testers.runNixOSTest {
  name = "ah-devcontainer-agentharborfs-entrypoint";

  nodes.machine =
    { ... }:
    {
      users.groups = {
        ah-enroll.gid = 602;
        ah-enroll-client.gid = 604;
        agent.gid = 605;
        outsider.gid = 606;
      };
      users.users = {
        ah-enroll = {
          uid = 602;
          isSystemUser = true;
          group = "ah-enroll";
          extraGroups = [ "ah-enroll-client" ];
        };
        agent = {
          uid = 605;
          isSystemUser = true;
          group = "agent";
          extraGroups = [ "ah-enroll-client" ];
        };
        outsider = {
          uid = 606;
          isSystemUser = true;
          group = "outsider";
        };
      };
      environment.systemPackages = [
        entrypointShim
        fakeAgentHarborFsDaemon
        fakeAh
        testWorkload
        pkgs.coreutils
        pkgs.socat
        pkgs.util-linux
      ];
    };

  testScript = ''
    start_all()
    machine.wait_for_unit("multi-user.target")

    entrypoint = "${entrypointShim}/bin/ah-container-entrypoint"
    workload = "${testWorkload}/bin/ah-entrypoint-test-workload"
    path = "${testPath}"
    setpriv = "${pkgs.util-linux}/bin/setpriv"
    socat = "${pkgs.socat}/bin/socat"
    no_agentharborfs_path = "${noAgentHarborFsPath}"

    def start_service(name, user, state_dir, log, extra_env=""):
        user_flag = f"--uid={user}" if user else ""
        workload_pid = f"{state_dir}/workload.pid"
        agentharborfs_pid = f"{state_dir}/agentharborfs.pid"
        agentharborfs_child_pid = f"{state_dir}/agentharborfs-child.pid"
        workload_child_pid = f"{state_dir}/workload-child.pid"
        machine.succeed(
            f"systemd-run --unit={name} --service-type=exec {user_flag} "
            f"--property=StandardOutput=append:{log} "
            f"--property=StandardError=append:{log} "
            f"--setenv=PATH={path} "
            f"--setenv=AGENTHARBORFS_STATE_DIR={state_dir} "
            f"--setenv=AH_TEST_DISPATCH_MARKER={workload_pid} "
            f"--setenv=FAKE_AGENTHARBORFS_PID_FILE={agentharborfs_pid} "
            f"--setenv=FAKE_AGENTHARBORFS_CHILD_PID_FILE={agentharborfs_child_pid} "
            f"--setenv=FAKE_AGENTHARBORFS_SIGNAL_FILE={state_dir}/agentharborfs.signal "
            f"--setenv=AH_TEST_WORKLOAD_CHILD_PID_FILE={workload_child_pid} "
            f"--setenv=AH_TEST_WORKLOAD_SIGNAL_FILE={state_dir}/workload.signal "
            f"{extra_env} {entrypoint} {workload}"
        )
        machine.succeed(
            "for attempt in $(seq 1 200); do "
            f"test -s {workload_pid} && exit 0; "
            f"systemctl is-active --quiet {name}.service || "
            f"{{ cat {log} >&2; exit 1; }}; "
            "sleep 0.05; done; "
            f"cat {log} >&2; exit 1"
        )

    def assert_connects(uid, gid, socket):
        machine.succeed(
            f"{setpriv} --reuid={uid} --regid={gid} --init-groups "
            f"{socat} -u /dev/null UNIX-CONNECT:{socket}"
        )

    def assert_rejected(uid, gid, socket):
        machine.fail(
            f"{setpriv} --reuid={uid} --regid={gid} --init-groups "
            f"{socat} -u /dev/null UNIX-CONNECT:{socket}"
        )

    def read_pid(path):
        return machine.succeed(f"cat {path}").strip()

    def assert_pid_gone(pid):
        machine.succeed(f"! kill -0 {pid} 2>/dev/null")

    def create_stale_socket(socket, log, uid=None, gid=None):
        privilege = ""
        if uid is not None:
            privilege = f"{setpriv} --reuid={uid} --regid={gid} --clear-groups "
        machine.succeed(
            "set -e; "
            f"{privilege}{socat} 'UNIX-LISTEN:{socket},unlink-close=0' "
            f"'EXEC:${pkgs.coreutils}/bin/cat' >{log} 2>&1 & "
            "listener=$!; "
            f"for attempt in $(seq 1 100); do test -S {socket} && break; sleep 0.01; done; "
            f"test -S {socket}; kill -TERM $listener; wait $listener || true; test -S {socket}"
        )

    def start_replacement_listener(name, socket, log):
        machine.succeed(
            f"systemd-run --unit={name} --service-type=exec "
            "--property=UMask=0007 "
            f"--property=StandardOutput=append:{log} "
            f"--property=StandardError=append:{log} "
            f"{socat} 'UNIX-LISTEN:{socket},unlink-close=0,fork' "
            f"'EXEC:${pkgs.coreutils}/bin/cat'"
        )
        machine.wait_until_succeeds(f"test -S {socket}")

    def stop_and_assert_clean(name, state_dir, socket, signal):
        entrypoint_pid = machine.succeed(
            f"systemctl show {name}.service --property=MainPID --value"
        ).strip()
        daemon_pid = read_pid(f"{state_dir}/agentharborfs.pid")
        daemon_child_pid = read_pid(f"{state_dir}/agentharborfs-child.pid")
        workload_pid = read_pid(f"{state_dir}/workload.pid")
        workload_child_pid = read_pid(f"{state_dir}/workload-child.pid")
        machine.succeed(f"kill -{signal} {entrypoint_pid}")
        clean_condition = (
            f"! kill -0 {entrypoint_pid} 2>/dev/null && "
            f"! kill -0 {daemon_pid} 2>/dev/null && "
            f"! kill -0 {daemon_child_pid} 2>/dev/null && "
            f"! kill -0 {workload_pid} 2>/dev/null && "
            f"! kill -0 {workload_child_pid} 2>/dev/null && ! test -e {socket}"
        )
        machine.succeed(
            "for attempt in $(seq 1 400); do "
            f"{clean_condition} && exit 0; sleep 0.05; done; "
            f"cat /tmp/ah-devcontainer-agentharborfs-entrypoint-{name.removeprefix('ah-entrypoint-')}.log >&2; "
            "ps -ef >&2; exit 1"
        )
        machine.succeed(f"grep -Fx {signal} {state_dir}/agentharborfs.signal")
        machine.succeed(f"grep -Fx {signal} {state_dir}/workload.signal")

    # Root path: exact NixOS-compatible setgid directory and group socket.
    root_state = "/run/ah-agentharborfs-root"
    root_socket = f"{root_state}/agentharborfs.sock"
    root_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-root.log"
    start_service("ah-entrypoint-root", None, root_state, root_log)
    machine.wait_for_file(root_socket)
    machine.succeed(f"test -S {root_socket}")
    machine.succeed(f"test \"$(stat -c '%U:%G:%a' {root_state})\" = root:ah-enroll-client:2750")
    machine.succeed(f"test \"$(stat -c '%U:%G:%a' {root_socket})\" = root:ah-enroll-client:770")
    assert_connects(602, 602, root_socket)
    assert_connects(605, 605, root_socket)
    assert_rejected(606, 606, root_socket)
    machine.fail(
        f"readlink /proc/$(cat {root_state}/agentharborfs.pid)/fd/* 2>/dev/null | "
        f"grep -Fx {root_state}"
    )
    machine.fail(
        f"readlink /proc/$(cat {root_state}/workload.pid)/fd/* 2>/dev/null | "
        f"grep -Fx {root_state}"
    )
    stop_and_assert_clean("ah-entrypoint-root", root_state, root_socket, "HUP")

    # INT is forwarded independently to both children and both are reaped.
    int_state = "/run/ah-agentharborfs-int"
    int_socket = f"{int_state}/agentharborfs.sock"
    int_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-int.log"
    start_service("ah-entrypoint-int", None, int_state, int_log)
    stop_and_assert_clean("ah-entrypoint-int", int_state, int_socket, "INT")

    # Direct-image path: no chown attempt, owner-only state and socket access.
    nonroot_state = "/tmp/ah-agentharborfs-nonroot"
    nonroot_socket = f"{nonroot_state}/agentharborfs.sock"
    nonroot_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-nonroot.log"
    start_service("ah-entrypoint-nonroot", "agent", nonroot_state, nonroot_log)
    machine.wait_for_file(nonroot_socket)
    machine.succeed(f"test \"$(stat -c '%U:%G:%a' {nonroot_state})\" = agent:agent:700")
    machine.succeed(f"test \"$(stat -c '%U:%G:%a' {nonroot_socket})\" = agent:agent:700")
    assert_connects(605, 605, nonroot_socket)
    assert_rejected(606, 606, nonroot_socket)
    stop_and_assert_clean("ah-entrypoint-nonroot", nonroot_state, nonroot_socket, "TERM")

    # Directory-inode locking rejects a concurrent owner without dispatching
    # its workload. No lock-file path is opened or followed.
    concurrent_state = "/run/ah-agentharborfs-concurrent"
    concurrent_socket = f"{concurrent_state}/agentharborfs.sock"
    concurrent_owner_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-concurrent-owner.log"
    concurrent_contender_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-concurrent-contender.log"
    start_service(
        "ah-entrypoint-concurrent-owner",
        None,
        concurrent_state,
        concurrent_owner_log,
    )
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={concurrent_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/concurrent-contender.workload.pid "
        f"{entrypoint} {workload} >{concurrent_contender_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'another entrypoint owns AgentHarborFS state directory {concurrent_state}' "
        f"{concurrent_contender_log}"
    )
    machine.succeed("test ! -e /run/concurrent-contender.workload.pid")
    stop_and_assert_clean(
        "ah-entrypoint-concurrent-owner",
        concurrent_state,
        concurrent_socket,
        "TERM",
    )

    # A lock-file symlink left by an older implementation is never opened.
    lock_state = "/run/ah-agentharborfs-lock-symlink"
    lock_socket = f"{lock_state}/agentharborfs.sock"
    lock_target = "/run/ah-agentharborfs-lock-symlink-target"
    lock_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-lock-symlink.log"
    machine.succeed(
        f"install -d -m 0700 {lock_state}; printf protected >{lock_target}; "
        f"ln -s {lock_target} {lock_state}/.ah-container-entrypoint.lock"
    )
    start_service("ah-entrypoint-lock-symlink", None, lock_state, lock_log)
    machine.succeed(f"test \"$(cat {lock_target})\" = protected")
    stop_and_assert_clean("ah-entrypoint-lock-symlink", lock_state, lock_socket, "TERM")

    # An inactive socket owned by the entrypoint user is removed and replaced
    # by the daemon's listener before dispatch.
    stale_state = "/run/ah-agentharborfs-stale"
    stale_socket = f"{stale_state}/agentharborfs.sock"
    stale_prep_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-stale-prep.log"
    stale_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-stale.log"
    machine.succeed(f"install -d -m 0700 {stale_state}")
    create_stale_socket(stale_socket, stale_prep_log)
    stale_identity = machine.succeed(f"stat -Lc '%d:%i' {stale_socket}").strip()
    start_service("ah-entrypoint-stale", None, stale_state, stale_log)
    machine.succeed(
        f"test \"$(stat -Lc '%d:%i' {stale_socket})\" != {stale_identity}"
    )
    assert_connects(602, 602, stale_socket)
    stop_and_assert_clean("ah-entrypoint-stale", stale_state, stale_socket, "TERM")

    # A normal workload exit remains the entrypoint/container exit status.
    status_state = "/run/ah-agentharborfs-workload-status"
    status_socket = f"{status_state}/agentharborfs.sock"
    status_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-workload-status.log"
    start_service(
        "ah-entrypoint-workload-status",
        None,
        status_state,
        status_log,
        "--setenv=AH_TEST_EXIT_STATUS=37",
    )
    machine.wait_until_succeeds(
        "test \"$(systemctl show ah-entrypoint-workload-status.service "
        "--property=ExecMainStatus --value)\" = 37"
    )
    assert_pid_gone(read_pid(f"{status_state}/agentharborfs.pid"))
    assert_pid_gone(read_pid(f"{status_state}/agentharborfs-child.pid"))
    assert_pid_gone(read_pid(f"{status_state}/workload-child.pid"))
    machine.succeed(f"test ! -e {status_socket}")

    # A daemon death is a failure even while an otherwise healthy workload runs.
    death_state = "/run/ah-agentharborfs-daemon-death"
    death_socket = f"{death_state}/agentharborfs.sock"
    death_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-daemon-death.log"
    start_service(
        "ah-entrypoint-daemon-death",
        None,
        death_state,
        death_log,
        "--setenv=FAKE_AGENTHARBORFS_DIE_AFTER_READY_SECONDS=1",
    )
    machine.wait_until_succeeds(
        "test \"$(systemctl show ah-entrypoint-daemon-death.service "
        "--property=ExecMainStatus --value)\" = 42"
    )
    machine.succeed(f"grep -F 'agentharborfs-daemon exited with status 42 while the container workload was running' {death_log}")
    assert_pid_gone(read_pid(f"{death_state}/workload.pid"))
    assert_pid_gone(read_pid(f"{death_state}/workload-child.pid"))
    machine.succeed(f"test ! -e {death_socket}")

    # A daemon that exits before bind must block dispatch and surface its status.
    exit_state = "/run/ah-agentharborfs-early-exit"
    exit_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-early-exit.log"
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={exit_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/early-exit.workload.pid "
        f"FAKE_AGENTHARBORFS_EXIT_BEFORE_READY=1 {entrypoint} {workload} >{exit_log} 2>&1"
    )
    machine.succeed(f"grep -F 'exited with status 23 before its control socket became usable' {exit_log}")
    machine.succeed(f"test ! -e /run/early-exit.workload.pid && test ! -e {exit_state}/agentharborfs.sock")

    # A daemon that never binds must time out, be killed, and leave no socket.
    timeout_state = "/run/ah-agentharborfs-timeout"
    timeout_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-timeout.log"
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={timeout_state} "
        f"AGENTHARBORFS_READY_TIMEOUT_SECONDS=1 FAKE_AGENTHARBORFS_READY_DELAY_SECONDS=30 "
        f"FAKE_AGENTHARBORFS_PID_FILE=/run/timeout.agentharborfs.pid "
        f"FAKE_AGENTHARBORFS_CHILD_PID_FILE=/run/timeout.agentharborfs-child.pid "
        f"AH_TEST_DISPATCH_MARKER=/run/timeout.workload.pid "
        f"{entrypoint} {workload} >{timeout_log} 2>&1"
    )
    timeout_pid = machine.succeed("cat /run/timeout.agentharborfs.pid").strip()
    timeout_child_pid = machine.succeed("cat /run/timeout.agentharborfs-child.pid").strip()
    machine.succeed(f"grep -F 'timed out after 1s waiting for an accessible Unix socket' {timeout_log}")
    machine.succeed(
        f"! kill -0 {timeout_pid} 2>/dev/null && "
        f"! kill -0 {timeout_child_pid} 2>/dev/null && "
        f"test ! -e /run/timeout.workload.pid && test ! -e {timeout_state}/agentharborfs.sock"
    )

    # Refuse arbitrary paths instead of unlinking anything named agentharborfs.sock.
    foreign_state = "/run/ah-agentharborfs-foreign-path"
    foreign_socket = f"{foreign_state}/agentharborfs.sock"
    foreign_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-path.log"
    machine.succeed(f"mkdir -p {foreign_state} && printf protected >{foreign_socket}")
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={foreign_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/foreign-path.workload.pid "
        f"{entrypoint} {workload} >{foreign_log} 2>&1"
    )
    machine.succeed(f"grep -F 'refusing to remove non-socket path' {foreign_log}")
    machine.succeed(f"test \"$(cat {foreign_socket})\" = protected")

    # A socket with foreign ownership is neither connected to nor removed.
    foreign_owner_state = "/run/ah-agentharborfs-foreign-owner"
    foreign_owner_socket = f"{foreign_owner_state}/agentharborfs.sock"
    foreign_owner_prep_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-owner-prep.log"
    foreign_owner_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-owner.log"
    machine.succeed(
        f"install -d -o outsider -g outsider -m 0700 {foreign_owner_state}"
    )
    create_stale_socket(foreign_owner_socket, foreign_owner_prep_log, 606, 606)
    machine.succeed(
        f"chown root:root {foreign_owner_state}; chmod 0700 {foreign_owner_state}; "
        f"test \"$(stat -Lc '%u' {foreign_owner_socket})\" = 606"
    )
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={foreign_owner_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/foreign-owner.workload.pid "
        f"{entrypoint} {workload} >{foreign_owner_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'refusing to remove AgentHarborFS socket owned by uid 606' {foreign_owner_log}; "
        f"test -S {foreign_owner_socket}; test ! -e /run/foreign-owner.workload.pid"
    )
    machine.succeed(f"rm -f {foreign_owner_socket}")

    # Foreign and symlinked state paths fail before any child is launched.
    foreign_state_dir = "/run/ah-agentharborfs-foreign-state-dir"
    foreign_state_dir_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-state-dir.log"
    machine.succeed(f"install -d -o outsider -g outsider -m 0700 {foreign_state_dir}")
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={foreign_state_dir} "
        f"AH_TEST_DISPATCH_MARKER=/run/foreign-state-dir.workload.pid "
        f"{entrypoint} {workload} >{foreign_state_dir_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'refusing AgentHarborFS state directory owned by uid 606' {foreign_state_dir_log}; "
        "test ! -e /run/foreign-state-dir.workload.pid"
    )

    state_symlink_target = "/run/ah-agentharborfs-state-symlink-target"
    state_symlink = "/run/ah-agentharborfs-state-symlink"
    state_symlink_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-state-symlink.log"
    machine.succeed(
        f"install -d -m 0700 {state_symlink_target}; ln -s {state_symlink_target} {state_symlink}"
    )
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={state_symlink} "
        f"AH_TEST_DISPATCH_MARKER=/run/state-symlink.workload.pid "
        f"{entrypoint} {workload} >{state_symlink_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'refusing symlinked AgentHarborFS state directory' {state_symlink_log}; "
        "test ! -e /run/state-symlink.workload.pid"
    )

    socket_symlink_state = "/run/ah-agentharborfs-socket-symlink"
    socket_symlink = f"{socket_symlink_state}/agentharborfs.sock"
    socket_symlink_target = "/run/ah-agentharborfs-socket-symlink-target"
    socket_symlink_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-socket-symlink.log"
    machine.succeed(
        f"install -d -m 0700 {socket_symlink_state}; "
        f"printf protected >{socket_symlink_target}; "
        f"ln -s {socket_symlink_target} {socket_symlink}"
    )
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={socket_symlink_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/socket-symlink.workload.pid "
        f"{entrypoint} {workload} >{socket_symlink_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'refusing symlinked AgentHarborFS socket' {socket_symlink_log}; "
        f"test \"$(cat {socket_symlink_target})\" = protected; "
        "test ! -e /run/socket-symlink.workload.pid"
    )

    backstore_symlink_state = "/run/ah-agentharborfs-backstore-symlink"
    backstore_symlink_target = "/run/ah-agentharborfs-backstore-symlink-target"
    backstore_symlink_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-backstore-symlink.log"
    machine.succeed(
        f"install -d -m 0700 {backstore_symlink_state} {backstore_symlink_target}; "
        f"ln -s {backstore_symlink_target} {backstore_symlink_state}/backstore"
    )
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={backstore_symlink_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/backstore-symlink.workload.pid "
        f"{entrypoint} {workload} >{backstore_symlink_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'refusing symlinked AgentHarborFS backstore' {backstore_symlink_log}; "
        "test ! -e /run/backstore-symlink.workload.pid"
    )

    # Cleanup is inode-qualified: a replacement listening socket survives.
    replacement_state = "/run/ah-agentharborfs-replacement"
    replacement_socket = f"{replacement_state}/agentharborfs.sock"
    replacement_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-replacement.log"
    replacement_listener_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-replacement-listener.log"
    start_service("ah-entrypoint-replacement", None, replacement_state, replacement_log)
    original_socket_identity = machine.succeed(
        f"stat -Lc '%d:%i' {replacement_socket}"
    ).strip()
    replacement_daemon_pid = read_pid(f"{replacement_state}/agentharborfs.pid")
    replacement_daemon_child_pid = read_pid(f"{replacement_state}/agentharborfs-child.pid")
    replacement_workload_pid = read_pid(f"{replacement_state}/workload.pid")
    replacement_workload_child_pid = read_pid(f"{replacement_state}/workload-child.pid")
    machine.succeed(f"rm -f {replacement_socket}")
    start_replacement_listener(
        "ah-entrypoint-replacement-listener",
        replacement_socket,
        replacement_listener_log,
    )
    machine.succeed(
        f"test \"$(stat -Lc '%d:%i' {replacement_socket})\" != {original_socket_identity}"
    )
    replacement_entrypoint_pid = machine.succeed(
        "systemctl show ah-entrypoint-replacement.service --property=MainPID --value"
    ).strip()
    machine.succeed(f"kill -TERM {replacement_entrypoint_pid}")
    machine.wait_until_succeeds(
        f"! kill -0 {replacement_entrypoint_pid} 2>/dev/null && "
        f"! kill -0 {replacement_daemon_pid} 2>/dev/null && "
        f"! kill -0 {replacement_daemon_child_pid} 2>/dev/null && "
        f"! kill -0 {replacement_workload_pid} 2>/dev/null && "
        f"! kill -0 {replacement_workload_child_pid} 2>/dev/null"
    )
    machine.succeed(f"test -S {replacement_socket}")
    assert_connects(602, 602, replacement_socket)
    machine.succeed("systemctl stop ah-entrypoint-replacement-listener.service")
    machine.succeed(f"rm -f {replacement_socket}")

    # Renaming the state directory after startup cannot redirect cleanup into a
    # replacement directory because all owned paths are anchored to its locked
    # inode through /proc/<entrypoint-pid>/fd/<lock-fd>.
    path_replace_state = "/run/ah-agentharborfs-path-replacement"
    path_replace_old_state = "/run/ah-agentharborfs-path-replacement-owned"
    path_replace_socket = f"{path_replace_state}/agentharborfs.sock"
    path_replace_old_socket = f"{path_replace_old_state}/agentharborfs.sock"
    path_replace_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-path-replacement.log"
    path_replace_listener_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-path-replacement-listener.log"
    start_service("ah-entrypoint-path-replacement", None, path_replace_state, path_replace_log)
    path_replace_entrypoint_pid = machine.succeed(
        "systemctl show ah-entrypoint-path-replacement.service --property=MainPID --value"
    ).strip()
    path_replace_daemon_pid = read_pid(f"{path_replace_state}/agentharborfs.pid")
    path_replace_daemon_child_pid = read_pid(f"{path_replace_state}/agentharborfs-child.pid")
    path_replace_workload_pid = read_pid(f"{path_replace_state}/workload.pid")
    path_replace_workload_child_pid = read_pid(f"{path_replace_state}/workload-child.pid")
    machine.succeed(
        f"mv {path_replace_state} {path_replace_old_state}; "
        f"install -d -o root -g ah-enroll-client -m 2750 {path_replace_state}"
    )
    start_replacement_listener(
        "ah-entrypoint-path-replacement-listener",
        path_replace_socket,
        path_replace_listener_log,
    )
    machine.succeed(f"kill -TERM {path_replace_entrypoint_pid}")
    machine.wait_until_succeeds(
        f"! kill -0 {path_replace_entrypoint_pid} 2>/dev/null && "
        f"! kill -0 {path_replace_daemon_pid} 2>/dev/null && "
        f"! kill -0 {path_replace_daemon_child_pid} 2>/dev/null && "
        f"! kill -0 {path_replace_workload_pid} 2>/dev/null && "
        f"! kill -0 {path_replace_workload_child_pid} 2>/dev/null && "
        f"test ! -e {path_replace_old_socket}"
    )
    machine.succeed(f"test -S {path_replace_socket}")
    assert_connects(602, 602, path_replace_socket)
    machine.succeed("systemctl stop ah-entrypoint-path-replacement-listener.service")
    machine.succeed(f"rm -f {path_replace_socket}")

    # Without AgentHarborFS, bootstrap still runs and dispatch is an exact exec whose
    # exit code and PID are those of the requested workload.
    no_agentharborfs_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-no-agentharborfs.log"
    no_agentharborfs_ah_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-no-agentharborfs-ah.log"
    no_agentharborfs_marker = "/run/no-agentharborfs.workload.pid"
    no_agentharborfs_child = "/run/no-agentharborfs.workload-child.pid"
    no_agentharborfs_pid = machine.succeed(
        f"set +e; env PATH={no_agentharborfs_path} AH_BOOTSTRAP_PAYLOAD_BASE64=payload "
        f"FAKE_AH_LOG={no_agentharborfs_ah_log} AH_TEST_DISPATCH_MARKER={no_agentharborfs_marker} "
        f"AH_TEST_WORKLOAD_CHILD_PID_FILE={no_agentharborfs_child} AH_TEST_EXIT_STATUS=17 "
        f"{entrypoint} {workload} >{no_agentharborfs_log} 2>&1 & "
        "entrypoint_pid=$!; wait $entrypoint_pid; status=$?; "
        "test $status -eq 17; printf '%s' $entrypoint_pid"
    ).strip()
    machine.succeed(f"test \"$(cat {no_agentharborfs_marker})\" = {no_agentharborfs_pid}")
    machine.succeed(
        f"grep -Fx 'server bootstrap-from-carrier --allow-missing-carrier' {no_agentharborfs_ah_log}"
    )
    assert_pid_gone(read_pid(no_agentharborfs_child))

    # A malformed carrier failure still prevents dispatch.
    bootstrap_failure_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-bootstrap-failure.log"
    bootstrap_failure_ah_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-bootstrap-failure-ah.log"
    machine.succeed(
        f"set +e; env PATH={no_agentharborfs_path} AH_BOOTSTRAP_PAYLOAD_BASE64=bad "
        f"FAKE_AH_LOG={bootstrap_failure_ah_log} FAKE_AH_BOOTSTRAP_EXIT_STATUS=64 "
        f"AH_TEST_DISPATCH_MARKER=/run/bootstrap-failure.workload.pid "
        f"{entrypoint} {workload} >{bootstrap_failure_log} 2>&1; "
        "status=$?; test $status -eq 64"
    )
    machine.succeed("test ! -e /run/bootstrap-failure.workload.pid")

    # The no-argument, no-AgentHarborFS path retains the enrollment-agent command.
    default_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-default.log"
    default_ah_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-default-ah.log"
    machine.succeed(
        f"set +e; env PATH={no_agentharborfs_path} FAKE_AH_LOG={default_ah_log} "
        f"FAKE_AH_ENROLL_EXIT_STATUS=29 {entrypoint} >{default_log} 2>&1; "
        "status=$?; test $status -eq 29"
    )
    machine.succeed(f"grep -Fx 'server enrollment-agent --help' {default_ah_log}")
    machine.succeed(
        f"grep -Fx 'server enrollment-agent --idle-shutdown never' {default_ah_log}"
    )
  '';
}
