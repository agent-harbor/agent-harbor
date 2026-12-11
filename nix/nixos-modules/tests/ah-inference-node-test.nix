# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# NixOS VM test for the inference node module (specs/Inference-Node.md
# IN-AREQ8, milestone IN1's "a NixOS VM test reads each engine's cgroup
# cpu.weight and nice value").
#
# Two engines run as their own systemd units with different CPU weights and
# nice values; the test reads each engine's cgroup `cpu.weight` and its
# process's nice value, and checks that the control unit's /health sees both
# engines ready.
#
# Why fixtures: the VM has no network and no GPU, and what is under test is
# the module's per-engine units, not llama.cpp. So the "model" is a small file
# placed in the models directory before the node starts (the node still
# verifies its sha256 before the engine starts), the catalog names it, and the
# engine program is a shell script that serves /health with Python's
# http.server on the port it is given. Everything else (run-engine's
# preparation and exec, the control unit, systemd's CPUWeight= and Nice=) is
# the production code.
#
# Run: nix build .#checks.x86_64-linux.ah-inference-node-test

{
  pkgs,
  ah-inference-node,
}:
let
  modelFile = pkgs.writeText "tiny.gguf" "a tiny stand-in model file\n";
  modelSha = builtins.hashFile "sha256" modelFile;
  modelSize = builtins.stringLength (builtins.readFile modelFile);

  catalog = pkgs.writeText "catalog.toml" ''
    schema = "agent-harbor.inference-node.catalog.v1"
    [[model]]
    id = "tiny"
    description = "a test fixture"
    engine = "llama-cpp"
    capabilities = ["llm"]
    license = "MIT"
    revision = "fixture"
    [[model.file]]
    path = "tiny.gguf"
    url = "http://127.0.0.1:9/tiny.gguf"
    size = ${toString modelSize}
    sha256 = "${modelSha}"
  '';

  # Serves /health on the --port it is given, as an engine would.
  fakeEngine = pkgs.writeShellScript "fake-llama-server" ''
    set -eu
    port=""
    prev=""
    for a in "$@"; do
      if [ "$prev" = "--port" ]; then port="$a"; fi
      prev="$a"
    done
    www=$(mktemp -d)
    echo ok > "$www/health"
    exec ${pkgs.python3}/bin/python3 -m http.server "$port" --bind 127.0.0.1 --directory "$www"
  '';

  # Answers the two nvidia-smi queries the node makes (gpu.rs): one GPU with
  # 100 MiB in use, and no compute processes. The VM has no GPU, and what is
  # under test is that the units can run the program the module names.
  fakeNvidiaSmi = pkgs.writeShellScript "fake-nvidia-smi" ''
    for a in "$@"; do
      case "$a" in
        --query-gpu=*) echo "0, GPU-fake-0, Fake GPU, 100, 24576, 0" ;;
      esac
    done
  '';
in
pkgs.testers.runNixOSTest {
  name = "ah-inference-node";
  # `autoStart = false` installs the units without starting them, so a
  # migration can deploy the node beside the services it replaces and start
  # it in a window (Inference-Node.milestones.org IN4).
  nodes.idle =
    { ... }:
    {
      imports = [ ../ah-inference-node.nix ];
      services.agent-harbor.inference-node = {
        enable = true;
        autoStart = false;
        package = ah-inference-node;
        catalog = "${catalog}";
        pullOnStart = false;
        programs.llama-cpp = fakeEngine;
        engines.fast = {
          capability = "llm";
          engine = "llama-cpp";
          model = "tiny";
          port = 18080;
        };
      };
    };
  nodes.machine =
    { ... }:
    {
      imports = [ ../ah-inference-node.nix ];
      services.agent-harbor.inference-node = {
        enable = true;
        package = ah-inference-node;
        catalog = "${catalog}";
        pullOnStart = false;
        programs.llama-cpp = fakeEngine;
        engines = {
          fast = {
            capability = "llm";
            engine = "llama-cpp";
            model = "tiny";
            port = 18080;
            cpuWeight = 8192;
            nice = -5;
          };
          slow = {
            capability = "llm";
            engine = "llama-cpp";
            model = "tiny";
            port = 18081;
            cpuWeight = 100;
            nice = 5;
            # The GPU check runs before this engine starts, through the
            # nvidia-smi the module passes to the unit.
            gpus = [ 0 ];
            gpuMemoryBudgetMiB = 1000;
          };
        };
        nvidiaSmi = "${fakeNvidiaSmi}";
      };
      # The model file is in place before the node starts.
      systemd.tmpfiles.rules = [
        "d /var/lib/ah-inference/models/tiny 0750 ah-inference ah-inference -"
        "C /var/lib/ah-inference/models/tiny/tiny.gguf 0640 ah-inference ah-inference - ${modelFile}"
      ];
      environment.systemPackages = [ pkgs.curl ];
    };

  testScript = ''
    idle.wait_for_unit("multi-user.target")
    idle.succeed("systemctl cat ah-inference-node.service ah-inference-engine-fast.service")
    idle.fail("systemctl is-active ah-inference-node.service")
    idle.fail("systemctl is-active ah-inference-engine-fast.service")
    # Nothing on `idle` places a model, so its models directory exists only
    # if the module creates it; the control unit fails to start (226/NAMESPACE)
    # when it is missing.
    idle.succeed("test \"$(stat -c %U:%G:%a /var/lib/ah-inference/models)\" = ah-inference:ah-inference:750")
    idle.succeed("systemctl start ah-inference-node.service")
    idle.wait_for_unit("ah-inference-node.service")

    machine.wait_for_unit("ah-inference-node.service")
    for name, port in (("fast", 18080), ("slow", 18081)):
        machine.wait_for_unit(f"ah-inference-engine-{name}.service")
        machine.wait_until_succeeds(f"curl -sf http://127.0.0.1:{port}/health")

    def weight(unit):
        cg = machine.succeed(f"systemctl show -p ControlGroup --value {unit}").strip()
        return machine.succeed(f"cat /sys/fs/cgroup{cg}/cpu.weight").strip()

    def nice(unit):
        pid = machine.succeed(f"systemctl show -p MainPID --value {unit}").strip()
        return machine.succeed(f"ps -o ni= -p {pid}").strip()

    assert weight("ah-inference-engine-fast.service") == "8192", weight("ah-inference-engine-fast.service")
    assert weight("ah-inference-engine-slow.service") == "100", weight("ah-inference-engine-slow.service")
    assert nice("ah-inference-engine-fast.service") == "-5", nice("ah-inference-engine-fast.service")
    assert nice("ah-inference-engine-slow.service") == "5", nice("ah-inference-engine-slow.service")

    # The engine process is the exec-ed engine itself (run-engine execs in place).
    pid = machine.succeed("systemctl show -p MainPID --value ah-inference-engine-fast.service").strip()
    machine.succeed(f"grep -q python3 /proc/{pid}/cmdline")

    # The control unit sees both engines ready.
    machine.wait_until_succeeds(
        "curl -sf http://127.0.0.1:8769/health | grep -q '\"status\":\"ok\"'"
    )
  '';
}
