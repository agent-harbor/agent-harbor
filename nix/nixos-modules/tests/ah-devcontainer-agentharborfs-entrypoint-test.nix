# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Production-contract test for the devcontainer entrypoint as Family A
# installs it (the shared packaging/devcontainers/shared/ah-container-entrypoint.sh
# behind the Nix wrapper), against specs/Nix-Devcontainer/Devcontainer-Design.md
# § Requirements on a devcontainer definition, items 4 and 5 (plan: WA3f).
# It executes the exact generated entrypoint as root and as `agent`, in a
# NixOS VM with the image's accounts (agent 605, ah-enroll 602, group
# ah-enroll-client 604), and checks: the daemon's arguments (Persistent store,
# no branch view), its uid (605, also when the entrypoint is root) and its
# no-new-privileges flag (set, except when agentharborfs-fuse is named);
# ownership and modes (state directory 2750, store 0700, socket 0660,
# agent:ah-enroll-client, nothing owned by root); effective access; the
# restart policy and the give-up rule with and without a request; fatal start
# failures; dispatch without a command; signal forwarding; and the hardening
# of the state paths.
#
# Mocks (justified): `agentharborfs-daemon` is a protocol-neutral Unix
# listener (socat) that records its arguments, uid and signals, because this
# test checks the entrypoint's policy without building the daemon. The real
# daemon is exercised, as `agent` in a container with no /dev/fuse and no
# SYS_ADMIN, by packaging/devcontainers/tests/ah-container-entrypoint-docker-test.sh.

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
    if [ -n "''${FAKE_AGENTHARBORFS_RECORD:-}" ]; then
      printf 'start uid=%s args=%s\n' "$(${pkgs.coreutils}/bin/id -u)" "$*" >>"$FAKE_AGENTHARBORFS_RECORD"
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

    # --pdeathsig: a SIGKILLed fake must not leave its listener behind.
    ${pkgs.util-linux}/bin/setpriv --pdeathsig TERM ${pkgs.socat}/bin/socat \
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
      # The sleep was started as an asynchronous child of a non-interactive
      # shell, so it ignores SIGINT; TERM ends it whatever was received.
      kill -TERM "$child_pid" 2>/dev/null || true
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

    # Test markers live beside the state directory, never in it: the state
    # directory must hold only what the entrypoint and the daemon made.
    def marks(state_dir):
        return f"{state_dir}.marks"

    def start_service(name, user, state_dir, log, extra_env="", command=None):
        user_flag = f"--uid={user}" if user else ""
        m = marks(state_dir)
        machine.succeed(f"install -d -m 1777 {m}")
        if command is None:
            command = workload
        machine.succeed(
            f"systemd-run --unit={name} --service-type=exec {user_flag} "
            f"--property=StandardOutput=append:{log} "
            f"--property=StandardError=append:{log} "
            f"--setenv=PATH={path} "
            f"--setenv=AGENTHARBORFS_STATE_DIR={state_dir} "
            f"--setenv=AH_TEST_DISPATCH_MARKER={m}/workload.pid "
            f"--setenv=FAKE_AGENTHARBORFS_PID_FILE={m}/agentharborfs.pid "
            f"--setenv=FAKE_AGENTHARBORFS_CHILD_PID_FILE={m}/agentharborfs-child.pid "
            f"--setenv=FAKE_AGENTHARBORFS_SIGNAL_FILE={m}/agentharborfs.signal "
            f"--setenv=FAKE_AGENTHARBORFS_RECORD={m}/agentharborfs.record "
            f"--setenv=AH_TEST_WORKLOAD_CHILD_PID_FILE={m}/workload-child.pid "
            f"--setenv=AH_TEST_WORKLOAD_SIGNAL_FILE={m}/workload.signal "
            f"{extra_env} {entrypoint} {command}"
        )

    def wait_for_workload(name, state_dir, log):
        machine.succeed(
            "for attempt in $(seq 1 200); do "
            f"test -s {marks(state_dir)}/workload.pid && exit 0; "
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

    def run_status(cmd):
        return int(machine.succeed(f"set +e; {cmd}; echo $?").strip().splitlines()[-1])

    def prepare_state(state_dir):
        # A state directory left by an earlier start: owned by agent.
        machine.succeed(f"install -d -o agent -g ah-enroll-client -m 2750 {state_dir}")

    def create_stale_socket(socket, log, uid=605, gid=605):
        machine.succeed(
            "set -e; "
            f"{setpriv} --reuid={uid} --regid={gid} --clear-groups "
            f"{socat} 'UNIX-LISTEN:{socket},unlink-close=0' "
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

    def stop_and_assert_clean(name, state_dir, socket, signal, log):
        m = marks(state_dir)
        entrypoint_pid = machine.succeed(
            f"systemctl show {name}.service --property=MainPID --value"
        ).strip()
        daemon_pid = read_pid(f"{m}/agentharborfs.pid")
        daemon_child_pid = read_pid(f"{m}/agentharborfs-child.pid")
        workload_pid = read_pid(f"{m}/workload.pid")
        workload_child_pid = read_pid(f"{m}/workload-child.pid")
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
            f"cat {log} >&2; ps -ef >&2; exit 1"
        )
        # The workload gets the signal; the daemon is always stopped with
        # TERM, on which it commits its store.
        machine.succeed(f"grep -Fx {signal} {m}/workload.signal")
        machine.succeed(f"grep -Fx TERM {m}/agentharborfs.signal")

    def assert_contract(state_dir, socket):
        m = marks(state_dir)
        machine.succeed(f"test \"$(stat -c '%U:%G:%a' {state_dir})\" = agent:ah-enroll-client:2750")
        # W1 (Zahary Karadjov, 2026-11-23): the store is the daemon's alone.
        machine.succeed(f"test \"$(stat -c '%U:%G:%a' {state_dir}/store)\" = agent:ah-enroll-client:700")
        # W3 (Zahary Karadjov, 2026-11-23): no-new-privileges on the daemon.
        machine.succeed(f"grep -E '^NoNewPrivs:[[:space:]]+1$' /proc/$(cat {m}/agentharborfs.pid)/status")
        machine.succeed(f"test \"$(stat -c '%U:%G:%a' {socket})\" = agent:ah-enroll-client:660")
        machine.succeed(f"test -z \"$(find {state_dir} -user 0)\"")
        machine.succeed(
            f"grep -F 'start uid=605 args={socket} --backstore-mode Persistent "
            f"--backstore-root {state_dir}/store' {m}/agentharborfs.record"
        )
        machine.fail(f"grep -F -- --branch-view {m}/agentharborfs.record")
        assert_connects(602, 602, socket)
        assert_connects(605, 605, socket)
        assert_rejected(606, 606, socket)

    # Root path (the Agent Harbor launcher): the daemon alone drops to agent.
    root_state = "/run/ah-agentharborfs-root"
    root_socket = f"{root_state}/agentharborfs.sock"
    root_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-root.log"
    start_service("ah-entrypoint-root", None, root_state, root_log)
    wait_for_workload("ah-entrypoint-root", root_state, root_log)
    assert_contract(root_state, root_socket)
    machine.succeed(
        f"test \"$(stat -c '%u' /proc/$(cat {marks(root_state)}/agentharborfs.pid))\" = 605"
    )
    machine.succeed(
        f"grep -E '^CapEff:[[:space:]]+0+$' /proc/$(cat {marks(root_state)}/agentharborfs.pid)/status"
    )
    machine.fail(
        f"readlink /proc/$(cat {marks(root_state)}/agentharborfs.pid)/fd/* 2>/dev/null | "
        f"grep -Fx {root_state}"
    )
    machine.fail(
        f"readlink /proc/$(cat {marks(root_state)}/workload.pid)/fd/* 2>/dev/null | "
        f"grep -Fx {root_state}"
    )
    machine.succeed(f"grep -E 'agentharborfs-daemon ready in [0-9]+ ms' {root_log}")
    stop_and_assert_clean("ah-entrypoint-root", root_state, root_socket, "HUP", root_log)

    # W3: a container whose sessions named agentharborfs-fuse keeps setuid
    # helpers (fusermount3) usable for the daemon: no no-new-privileges.
    fuse_state = "/run/ah-agentharborfs-fuse"
    fuse_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-fuse.log"
    start_service(
        "ah-entrypoint-fuse", None, fuse_state, fuse_log,
        extra_env="--setenv=AH_FS_SNAPSHOTS=agentharborfs-fuse",
    )
    wait_for_workload("ah-entrypoint-fuse", fuse_state, fuse_log)
    machine.succeed(
        f"grep -E '^NoNewPrivs:[[:space:]]+0$' /proc/$(cat {marks(fuse_state)}/agentharborfs.pid)/status"
    )
    machine.succeed(
        f"test \"$(stat -c '%u' /proc/$(cat {marks(fuse_state)}/agentharborfs.pid))\" = 605"
    )
    stop_and_assert_clean("ah-entrypoint-fuse", fuse_state, f"{fuse_state}/agentharborfs.sock", "TERM", fuse_log)

    # INT is forwarded to the workload and both children are reaped.
    int_state = "/run/ah-agentharborfs-int"
    int_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-int.log"
    start_service("ah-entrypoint-int", None, int_state, int_log)
    wait_for_workload("ah-entrypoint-int", int_state, int_log)
    stop_and_assert_clean("ah-entrypoint-int", int_state, f"{int_state}/agentharborfs.sock", "INT", int_log)

    # The entrypoint run as agent (VS Code with the image's user): the same
    # ownership and modes, the daemon started directly.
    agent_state = "/tmp/ah-agentharborfs-agent"
    agent_socket = f"{agent_state}/agentharborfs.sock"
    agent_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-agent.log"
    start_service("ah-entrypoint-agent", "agent", agent_state, agent_log)
    wait_for_workload("ah-entrypoint-agent", agent_state, agent_log)
    assert_contract(agent_state, agent_socket)
    stop_and_assert_clean("ah-entrypoint-agent", agent_state, agent_socket, "TERM", agent_log)

    # Any other user cannot meet the definition.
    other_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-other-user.log"
    machine.succeed("install -d -m 1777 /tmp/ah-agentharborfs-other.marks")
    machine.fail(
        f"{setpriv} --reuid=606 --regid=606 --clear-groups env PATH={path} "
        "AGENTHARBORFS_STATE_DIR=/tmp/ah-agentharborfs-other "
        "AH_TEST_DISPATCH_MARKER=/tmp/ah-agentharborfs-other.marks/workload.pid "
        f"{entrypoint} {workload} >{other_log} 2>&1"
    )
    machine.succeed(f"grep -F 'neither root nor the AgentHarborFS daemon account' {other_log}")
    machine.succeed("test ! -e /tmp/ah-agentharborfs-other.marks/workload.pid")

    # Directory-inode locking rejects a concurrent owner without dispatching
    # its workload. No lock-file path is opened or followed.
    concurrent_state = "/run/ah-agentharborfs-concurrent"
    concurrent_owner_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-concurrent-owner.log"
    concurrent_contender_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-concurrent-contender.log"
    start_service("ah-entrypoint-concurrent-owner", None, concurrent_state, concurrent_owner_log)
    wait_for_workload("ah-entrypoint-concurrent-owner", concurrent_state, concurrent_owner_log)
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
        "ah-entrypoint-concurrent-owner", concurrent_state,
        f"{concurrent_state}/agentharborfs.sock", "TERM", concurrent_owner_log,
    )

    # A lock-file symlink left by an older implementation is never opened.
    lock_state = "/run/ah-agentharborfs-lock-symlink"
    lock_target = "/run/ah-agentharborfs-lock-symlink-target"
    lock_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-lock-symlink.log"
    prepare_state(lock_state)
    machine.succeed(
        f"printf protected >{lock_target}; "
        f"ln -s {lock_target} {lock_state}/.ah-container-entrypoint.lock; "
        f"chown -h agent:ah-enroll-client {lock_state}/.ah-container-entrypoint.lock"
    )
    start_service("ah-entrypoint-lock-symlink", None, lock_state, lock_log)
    wait_for_workload("ah-entrypoint-lock-symlink", lock_state, lock_log)
    machine.succeed(f"test \"$(cat {lock_target})\" = protected")
    stop_and_assert_clean(
        "ah-entrypoint-lock-symlink", lock_state, f"{lock_state}/agentharborfs.sock", "TERM", lock_log
    )

    # An inactive socket the daemon account owns is replaced before dispatch.
    stale_state = "/run/ah-agentharborfs-stale"
    stale_socket = f"{stale_state}/agentharborfs.sock"
    stale_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-stale.log"
    prepare_state(stale_state)
    create_stale_socket(stale_socket, "/tmp/ah-devcontainer-agentharborfs-entrypoint-stale-prep.log")
    stale_identity = machine.succeed(f"stat -Lc '%d:%i' {stale_socket}").strip()
    start_service("ah-entrypoint-stale", None, stale_state, stale_log)
    wait_for_workload("ah-entrypoint-stale", stale_state, stale_log)
    machine.succeed(f"test \"$(stat -Lc '%d:%i' {stale_socket})\" != {stale_identity}")
    assert_connects(602, 602, stale_socket)
    stop_and_assert_clean("ah-entrypoint-stale", stale_state, stale_socket, "TERM", stale_log)

    # A normal workload exit remains the entrypoint/container exit status.
    status_state = "/run/ah-agentharborfs-workload-status"
    status_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-workload-status.log"
    start_service(
        "ah-entrypoint-workload-status", None, status_state, status_log,
        "--setenv=AH_TEST_EXIT_STATUS=37",
    )
    machine.wait_until_succeeds(
        "test \"$(systemctl show ah-entrypoint-workload-status.service "
        "--property=ExecMainStatus --value)\" = 37"
    )
    assert_pid_gone(read_pid(f"{marks(status_state)}/agentharborfs.pid"))
    assert_pid_gone(read_pid(f"{marks(status_state)}/agentharborfs-child.pid"))
    assert_pid_gone(read_pid(f"{marks(status_state)}/workload-child.pid"))
    machine.succeed(f"test ! -e {status_state}/agentharborfs.sock")

    # A daemon killed during the workload is restarted, as agent, on the same
    # store, and the workload keeps running.
    restart_state = "/run/ah-agentharborfs-restart"
    restart_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-restart.log"
    start_service("ah-entrypoint-restart", None, restart_state, restart_log)
    wait_for_workload("ah-entrypoint-restart", restart_state, restart_log)
    first_daemon = read_pid(f"{marks(restart_state)}/agentharborfs.pid")
    machine.succeed(f"kill -KILL {first_daemon}")
    machine.wait_until_succeeds(
        f"test \"$(grep -c '^start uid=605 ' {marks(restart_state)}/agentharborfs.record)\" -eq 2 && "
        f"test \"$(cat {restart_state}/agentharborfs-daemon.pid)\" != {first_daemon}"
    )
    machine.succeed(
        f"test \"$(grep -c -- '--backstore-root {restart_state}/store' "
        f"{marks(restart_state)}/agentharborfs.record)\" -eq 2"
    )
    machine.succeed(f"kill -0 $(cat {marks(restart_state)}/workload.pid)")
    machine.succeed(f"grep -F 'restarting it on {restart_state}/store (restart 1 of 3' {restart_log}")
    assert_contract(restart_state, f"{restart_state}/agentharborfs.sock")
    stop_and_assert_clean(
        "ah-entrypoint-restart", restart_state, f"{restart_state}/agentharborfs.sock", "TERM", restart_log
    )

    # Four deaths within 60 s with no request: the entrypoint gives up, the
    # workload keeps running, and the reason is recorded for ah branch create.
    giveup_state = "/run/ah-agentharborfs-giveup"
    giveup_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-giveup.log"
    start_service(
        "ah-entrypoint-giveup", None, giveup_state, giveup_log,
        "--setenv=FAKE_AGENTHARBORFS_DIE_AFTER_READY_SECONDS=1",
    )
    # The file also holds "...; restarting" between a death and the next
    # successful start, so wait for the give-up reason itself.
    machine.wait_until_succeeds(
        f"grep -F 'exited with status 42 while the container workload was running; "
        f"gave up after 3 restarts within 60s' {giveup_state}/agentharborfs-daemon.unavailable",
        timeout=60,
    )
    machine.succeed(f"test \"$(stat -c '%U' {giveup_state}/agentharborfs-daemon.unavailable)\" = agent")
    machine.succeed("sleep 2; systemctl is-active --quiet ah-entrypoint-giveup.service")
    machine.succeed(f"test \"$(grep -c '^start ' {marks(giveup_state)}/agentharborfs.record)\" -eq 4")
    machine.succeed(f"kill -0 $(cat {marks(giveup_state)}/workload.pid)")
    giveup_pid = machine.succeed(
        "systemctl show ah-entrypoint-giveup.service --property=MainPID --value"
    ).strip()
    machine.succeed(f"kill -TERM {giveup_pid}")
    machine.wait_until_succeeds("! systemctl is-active --quiet ah-entrypoint-giveup.service")

    # The same with a request for an agentharborfs provider: the container ends non-zero.
    requested_state = "/run/ah-agentharborfs-requested"
    requested_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-requested.log"
    start_service(
        "ah-entrypoint-requested", None, requested_state, requested_log,
        "--setenv=FAKE_AGENTHARBORFS_DIE_AFTER_READY_SECONDS=1 "
        "--setenv=AH_FS_SNAPSHOTS=agentharborfs-interpose",
    )
    machine.wait_until_succeeds(
        "! systemctl is-active --quiet ah-entrypoint-requested.service", timeout=60
    )
    machine.succeed(
        "test \"$(systemctl show ah-entrypoint-requested.service "
        "--property=ExecMainStatus --value)\" -ne 0"
    )
    machine.succeed(f"grep -F 'requested agentharborfs-interpose' {requested_log}")
    assert_pid_gone(read_pid(f"{marks(requested_state)}/workload-child.pid"))

    # A daemon that exits before bind blocks dispatch and surfaces its status.
    exit_state = "/run/ah-agentharborfs-early-exit"
    exit_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-early-exit.log"
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={exit_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/early-exit.workload.pid "
        f"FAKE_AGENTHARBORFS_EXIT_BEFORE_READY=1 {entrypoint} {workload} >{exit_log} 2>&1"
    )
    machine.succeed(f"grep -F 'exited with status 23 before its control socket became usable' {exit_log}")
    machine.succeed(f"test ! -e /run/early-exit.workload.pid && test ! -e {exit_state}/agentharborfs.sock")

    # A daemon that never binds times out, is killed, and leaves no socket.
    timeout_state = "/run/ah-agentharborfs-timeout"
    timeout_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-timeout.log"
    # The fake runs as agent, so its PID files go to a directory it can write.
    machine.succeed("install -d -m 1777 /run/timeout.marks")
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={timeout_state} "
        f"AGENTHARBORFS_READY_TIMEOUT_SECONDS=1 FAKE_AGENTHARBORFS_READY_DELAY_SECONDS=30 "
        f"FAKE_AGENTHARBORFS_PID_FILE=/run/timeout.marks/agentharborfs.pid "
        f"FAKE_AGENTHARBORFS_CHILD_PID_FILE=/run/timeout.marks/agentharborfs-child.pid "
        f"AH_TEST_DISPATCH_MARKER=/run/timeout.workload.pid "
        f"{entrypoint} {workload} >{timeout_log} 2>&1"
    )
    timeout_pid = machine.succeed("cat /run/timeout.marks/agentharborfs.pid").strip()
    timeout_child_pid = machine.succeed("cat /run/timeout.marks/agentharborfs-child.pid").strip()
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
    prepare_state(foreign_state)
    machine.succeed(f"printf protected >{foreign_socket}")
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
    foreign_owner_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-owner.log"
    machine.succeed(f"install -d -o outsider -g outsider -m 0700 {foreign_owner_state}")
    create_stale_socket(
        foreign_owner_socket, "/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-owner-prep.log", 606, 606
    )
    machine.succeed(
        f"chown agent:ah-enroll-client {foreign_owner_state}; chmod 2750 {foreign_owner_state}; "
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

    # Foreign-owned (including root-owned) and symlinked state paths fail
    # before any child is launched.
    for owner, uid in (("outsider:outsider", 606), ("root:root", 0)):
        d = f"/run/ah-agentharborfs-foreign-state-{uid}"
        lg = f"/tmp/ah-devcontainer-agentharborfs-entrypoint-foreign-state-{uid}.log"
        machine.succeed(f"install -d -o {owner.split(':')[0]} -g {owner.split(':')[1]} -m 0700 {d}")
        machine.fail(
            f"env PATH={path} AGENTHARBORFS_STATE_DIR={d} "
            f"AH_TEST_DISPATCH_MARKER=/run/foreign-state-{uid}.workload.pid "
            f"{entrypoint} {workload} >{lg} 2>&1"
        )
        machine.succeed(
            f"grep -F 'refusing AgentHarborFS state directory owned by uid {uid}' {lg}; "
            f"test ! -e /run/foreign-state-{uid}.workload.pid"
        )

    state_symlink_target = "/run/ah-agentharborfs-state-symlink-target"
    state_symlink = "/run/ah-agentharborfs-state-symlink"
    state_symlink_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-state-symlink.log"
    prepare_state(state_symlink_target)
    machine.succeed(f"ln -s {state_symlink_target} {state_symlink}")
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
    prepare_state(socket_symlink_state)
    machine.succeed(
        f"printf protected >{socket_symlink_target}; ln -s {socket_symlink_target} {socket_symlink}"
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

    store_symlink_state = "/run/ah-agentharborfs-store-symlink"
    store_symlink_target = "/run/ah-agentharborfs-store-symlink-target"
    store_symlink_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-store-symlink.log"
    prepare_state(store_symlink_state)
    machine.succeed(
        f"install -d -o agent -m 0700 {store_symlink_target}; "
        f"ln -s {store_symlink_target} {store_symlink_state}/store"
    )
    machine.fail(
        f"env PATH={path} AGENTHARBORFS_STATE_DIR={store_symlink_state} "
        f"AH_TEST_DISPATCH_MARKER=/run/store-symlink.workload.pid "
        f"{entrypoint} {workload} >{store_symlink_log} 2>&1"
    )
    machine.succeed(
        f"grep -F 'refusing symlinked AgentHarborFS store' {store_symlink_log}; "
        "test ! -e /run/store-symlink.workload.pid"
    )

    # Cleanup is inode-qualified: a replacement listening socket survives.
    replacement_state = "/run/ah-agentharborfs-replacement"
    replacement_socket = f"{replacement_state}/agentharborfs.sock"
    replacement_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-replacement.log"
    start_service("ah-entrypoint-replacement", None, replacement_state, replacement_log)
    wait_for_workload("ah-entrypoint-replacement", replacement_state, replacement_log)
    m = marks(replacement_state)
    original_socket_identity = machine.succeed(f"stat -Lc '%d:%i' {replacement_socket}").strip()
    pids = [read_pid(f"{m}/{n}") for n in ("agentharborfs.pid", "agentharborfs-child.pid", "workload.pid", "workload-child.pid")]
    machine.succeed(f"rm -f {replacement_socket}")
    start_replacement_listener(
        "ah-entrypoint-replacement-listener", replacement_socket,
        "/tmp/ah-devcontainer-agentharborfs-entrypoint-replacement-listener.log",
    )
    machine.succeed(f"test \"$(stat -Lc '%d:%i' {replacement_socket})\" != {original_socket_identity}")
    replacement_entrypoint_pid = machine.succeed(
        "systemctl show ah-entrypoint-replacement.service --property=MainPID --value"
    ).strip()
    machine.succeed(f"kill -TERM {replacement_entrypoint_pid}")
    machine.wait_until_succeeds(
        f"! kill -0 {replacement_entrypoint_pid} 2>/dev/null && "
        + " && ".join(f"! kill -0 {p} 2>/dev/null" for p in pids)
    )
    machine.succeed(f"test -S {replacement_socket}")
    assert_connects(602, 602, replacement_socket)
    machine.succeed("systemctl stop ah-entrypoint-replacement-listener.service")
    machine.succeed(f"rm -f {replacement_socket}")

    # Renaming the state directory after startup cannot redirect cleanup into
    # a replacement directory: owned paths are anchored to the locked inode.
    path_replace_state = "/run/ah-agentharborfs-path-replacement"
    path_replace_old_state = "/run/ah-agentharborfs-path-replacement-owned"
    path_replace_socket = f"{path_replace_state}/agentharborfs.sock"
    path_replace_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-path-replacement.log"
    start_service("ah-entrypoint-path-replacement", None, path_replace_state, path_replace_log)
    wait_for_workload("ah-entrypoint-path-replacement", path_replace_state, path_replace_log)
    m = marks(path_replace_state)
    pids = [read_pid(f"{m}/{n}") for n in ("agentharborfs.pid", "agentharborfs-child.pid", "workload.pid", "workload-child.pid")]
    path_replace_entrypoint_pid = machine.succeed(
        "systemctl show ah-entrypoint-path-replacement.service --property=MainPID --value"
    ).strip()
    machine.succeed(
        f"mv {path_replace_state} {path_replace_old_state}; "
        f"install -d -o root -g ah-enroll-client -m 2750 {path_replace_state}"
    )
    start_replacement_listener(
        "ah-entrypoint-path-replacement-listener", path_replace_socket,
        "/tmp/ah-devcontainer-agentharborfs-entrypoint-path-replacement-listener.log",
    )
    machine.succeed(f"kill -TERM {path_replace_entrypoint_pid}")
    machine.wait_until_succeeds(
        f"! kill -0 {path_replace_entrypoint_pid} 2>/dev/null && "
        + " && ".join(f"! kill -0 {p} 2>/dev/null" for p in pids)
        + f" && test ! -e {path_replace_old_state}/agentharborfs.sock"
    )
    machine.succeed(f"test -S {path_replace_socket}")
    assert_connects(602, 602, path_replace_socket)
    machine.succeed("systemctl stop ah-entrypoint-path-replacement-listener.service")
    machine.succeed(f"rm -f {path_replace_socket}")

    # Without the daemon the container cannot branch: bootstrap runs, then the
    # start fails and no workload runs.
    no_agentharborfs_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-no-agentharborfs.log"
    no_agentharborfs_ah_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-no-agentharborfs-ah.log"
    status = run_status(
        f"env PATH={no_agentharborfs_path} AH_BOOTSTRAP_PAYLOAD_BASE64=payload "
        f"AGENTHARBORFS_STATE_DIR=/run/ah-agentharborfs-none "
        f"FAKE_AH_LOG={no_agentharborfs_ah_log} AH_TEST_DISPATCH_MARKER=/run/no-agentharborfs.workload.pid "
        f"{entrypoint} {workload} >{no_agentharborfs_log} 2>&1"
    )
    assert status != 0, f"a container without the daemon must not start (status {status})"
    machine.succeed(f"grep -Fx 'server bootstrap-from-carrier --allow-missing-carrier' {no_agentharborfs_ah_log}")
    machine.succeed(f"grep -F 'agentharborfs-daemon is not on PATH' {no_agentharborfs_log}")
    # W2 (a): the refusal tells a hybrid-based image where the daemon belongs.
    machine.succeed(
        "grep -F 'an image built on agent-harbor-nix-on-ubuntu-base must add the daemon in its own layer' "
        f"{no_agentharborfs_log}"
    )
    machine.succeed("test ! -e /run/no-agentharborfs.workload.pid")

    # A malformed carrier failure still prevents dispatch.
    status = run_status(
        f"env PATH={path} AH_BOOTSTRAP_PAYLOAD_BASE64=bad "
        f"AGENTHARBORFS_STATE_DIR=/run/ah-agentharborfs-bootstrap-failure "
        f"FAKE_AH_LOG=/tmp/ah-devcontainer-agentharborfs-entrypoint-bootstrap-failure-ah.log "
        f"FAKE_AH_BOOTSTRAP_EXIT_STATUS=64 AH_TEST_DISPATCH_MARKER=/run/bootstrap-failure.workload.pid "
        f"{entrypoint} {workload} >/tmp/ah-devcontainer-agentharborfs-entrypoint-bootstrap-failure.log 2>&1"
    )
    assert status == 64, f"bootstrap failure status {status}"
    machine.succeed("test ! -e /run/bootstrap-failure.workload.pid")

    # No command, carrier set: the enrollment agent, after the daemon.
    default_ah_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-default-ah.log"
    status = run_status(
        f"env PATH={path} AH_BOOTSTRAP_PAYLOAD_BASE64=payload "
        f"AGENTHARBORFS_STATE_DIR=/run/ah-agentharborfs-default "
        f"FAKE_AH_LOG={default_ah_log} FAKE_AH_ENROLL_EXIT_STATUS=29 "
        f"{entrypoint} </dev/null >/tmp/ah-devcontainer-agentharborfs-entrypoint-default.log 2>&1"
    )
    assert status == 29, f"enrollment agent status {status}"
    machine.succeed(f"grep -Fx 'server enrollment-agent --idle-shutdown never' {default_ah_log}")

    # No command, no carrier, no terminal: a keep-alive until signalled.
    keepalive_state = "/run/ah-agentharborfs-keepalive"
    keepalive_log = "/tmp/ah-devcontainer-agentharborfs-entrypoint-keepalive.log"
    start_service("ah-entrypoint-keepalive", None, keepalive_state, keepalive_log, command="")
    machine.wait_until_succeeds(f"test -S {keepalive_state}/agentharborfs.sock")
    machine.succeed("sleep 5; systemctl is-active --quiet ah-entrypoint-keepalive.service")
    machine.succeed("systemctl kill --kill-whom=main --signal=TERM ah-entrypoint-keepalive.service")
    machine.wait_until_succeeds("! systemctl is-active --quiet ah-entrypoint-keepalive.service")
    machine.succeed(
        "test \"$(systemctl show ah-entrypoint-keepalive.service --property=ExecMainStatus --value)\" = 0"
    )
    machine.succeed(f"test ! -e {keepalive_state}/agentharborfs.sock")
  '';
}
