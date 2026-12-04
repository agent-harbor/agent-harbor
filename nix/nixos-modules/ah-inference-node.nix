# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The Agent Harbor inference node as a NixOS service (specs/Inference-Node.md).
#
# One systemd unit per engine runs `ah-inference-node run-engine <name>`:
# the node checks the engine's model (pulling it when absent, re-hashing it
# when `verifyOnStart`), checks its GPUs against its memory budget, then
# exec-s the engine in place. Because each engine is its own unit, its
# `CPUWeight=` and `Nice=` apply to it alone (IN-AREQ8), and systemd restarts
# it on failure. A control unit runs `ah-inference-node serve
# --external-engines`: the control API (/health, /v1/node, /v1/node/load,
# /v1/node/models), which watches the engine units' health.
#
# Example (gpu-server-001's LLM, as mcl.llm-serve serves it today):
#
#   services.agent-harbor.inference-node = {
#     enable = true;
#     listen = "0.0.0.0";
#     apiKeyFile = "/run/agenix/inference-node-key";
#     engines.llm = {
#       capability = "llm";
#       engine = "llama-cpp";
#       model = "qwen3.6-35b-a3b-q4";
#       alias = "local-default";
#       port = 8080;
#       gpus = [ 0 1 ];
#       cpuWeight = 1024;
#       args = { context-per-slot = 262144; slots = 8; ubatch = 512; batch = 512; };
#     };
#   };
#
# The engine programs come from `programs` (llama.cpp by default; the voice
# engines are added by their packages).

{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.services.agent-harbor.inference-node;
  toml = pkgs.formats.toml { };

  engineSubmodule =
    { name, ... }:
    {
      options = {
        capability = lib.mkOption {
          type = lib.types.enum [
            "llm"
            "embeddings"
            "stt"
            "tts"
            "dialogue"
          ];
          description = "What the engine serves (IN-AREQ4).";
        };
        engine = lib.mkOption {
          type = lib.types.str;
          example = "llama-cpp";
          description = "The engine kind; must match the model's catalog engine.";
        };
        model = lib.mkOption {
          type = lib.types.str;
          description = "The catalog id of the model the engine loads.";
        };
        extraModels = lib.mkOption {
          type = lib.types.listOf lib.types.str;
          default = [ ];
          description = "More catalog models served on the same port, for an engine that loads a model per request (Speaches).";
        };
        alias = lib.mkOption {
          type = lib.types.nullOr lib.types.str;
          default = null;
          description = "The model name clients use (an LLM's --alias).";
        };
        port = lib.mkOption {
          type = lib.types.port;
          description = "The port the engine listens on.";
        };
        gpus = lib.mkOption {
          type = lib.types.listOf lib.types.ints.unsigned;
          default = [ ];
          description = "The GPUs the engine may use; empty means CPU only (IN-AREQ7).";
        };
        gpuMemoryBudgetMiB = lib.mkOption {
          type = lib.types.nullOr lib.types.ints.unsigned;
          default = null;
          description = "The most foreign memory (MiB) its GPUs may hold when it starts.";
        };
        cpuWeight = lib.mkOption {
          type = lib.types.ints.between 1 10000;
          default = 1024;
          description = "systemd CPUWeight= of the engine's unit (IN-AREQ8).";
        };
        nice = lib.mkOption {
          type = lib.types.ints.between (-20) 19;
          default = 0;
          description = "systemd Nice= of the engine's unit (IN-AREQ8).";
        };
        args = lib.mkOption {
          type = toml.type;
          default = { };
          description = "Engine-specific arguments (see crates/ah-inference-node/src/engines.rs).";
        };
      };
    };

  # The node's configuration file, built from the options. Engine names are
  # the attribute names.
  configFile = toml.generate "inference-node.toml" {
    inference-node = {
      inherit (cfg) listen port;
      models-dir = cfg.modelsDir;
      catalog = cfg.catalog;
      verify-on-start = cfg.verifyOnStart;
      pull-on-start = cfg.pullOnStart;
      programs = lib.mapAttrs (_: p: "${p}") cfg.programs;
      engine = lib.mapAttrsToList (
        name: e:
        {
          inherit name;
          inherit (e)
            capability
            engine
            model
            port
            gpus
            nice
            args
            ;
          cpu-weight = e.cpuWeight;
        }
        // lib.optionalAttrs (e.alias != null) { inherit (e) alias; }
        // lib.optionalAttrs (e.extraModels != [ ]) { extra-models = e.extraModels; }
        // lib.optionalAttrs (e.gpuMemoryBudgetMiB != null) {
          gpu-memory-budget-mib = e.gpuMemoryBudgetMiB;
        }
      ) cfg.engines;
    }
    // lib.optionalAttrs (cfg.apiKeyFile != null) { api-key-file = cfg.apiKeyFile; }
    // lib.optionalAttrs (cfg.mirror != null) { inherit (cfg) mirror; };
  };

  usesGpu = lib.any (e: e.gpus != [ ]) (lib.attrValues cfg.engines);
  stateDir = "/var/lib/ah-inference";

  common = {
    User = cfg.user;
    Group = cfg.group;
    StateDirectory = "ah-inference";
    StateDirectoryMode = "0750";
    Environment = [
      "AH_INFERENCE_NODE_CONFIG=${configFile}"
    ]
    # The node checks an engine's GPUs with nvidia-smi before the engine
    # starts (gpu.rs reads AH_INFERENCE_NVIDIA_SMI, else PATH). A unit's PATH
    # holds only systemd's base tools, so the program is named explicitly.
    ++ lib.optional (cfg.nvidiaSmi != null) "AH_INFERENCE_NVIDIA_SMI=${cfg.nvidiaSmi}";
    NoNewPrivileges = true;
    ProtectSystem = "strict";
    ReadWritePaths = [ cfg.modelsDir ];
    ProtectHome = true;
    PrivateTmp = true;
  };
in
{
  options.services.agent-harbor.inference-node = {
    enable = lib.mkEnableOption "the Agent Harbor inference node";

    package = lib.mkOption {
      type = lib.types.package;
      description = "The package providing `ah-inference-node`.";
    };

    programs = lib.mkOption {
      type = lib.types.attrsOf lib.types.path;
      default = {
        llama-cpp = lib.getExe' pkgs.llama-cpp "llama-server";
      };
      defaultText = lib.literalExpression ''{ llama-cpp = lib.getExe' pkgs.llama-cpp "llama-server"; }'';
      description = "The program each engine kind runs.";
    };

    user = lib.mkOption {
      type = lib.types.str;
      default = "ah-inference";
      description = "The user the node and its engines run as.";
    };
    group = lib.mkOption {
      type = lib.types.str;
      default = "ah-inference";
      description = "The node's group.";
    };

    listen = lib.mkOption {
      type = lib.types.str;
      default = "127.0.0.1";
      description = "The address the control API and the engines listen on.";
    };
    port = lib.mkOption {
      type = lib.types.port;
      default = 8769;
      description = "The control API's port.";
    };
    apiKeyFile = lib.mkOption {
      type = lib.types.nullOr lib.types.path;
      default = null;
      description = "The bearer key file; required when `listen` is not loopback (IN-AREQ9).";
    };
    autoStart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Start the control unit and the engine units at boot and on activation.
        When false they are installed but wanted by no target: a migration can
        deploy them beside the services they replace, and start them in an
        announced window with `systemctl start ah-inference-node
        ah-inference-engine-<name>` (as `mcl.llm-serve.autoStart` does).
      '';
    };
    modelsDir = lib.mkOption {
      type = lib.types.path;
      default = "${stateDir}/models";
      description = "Where model files are kept (IN-AREQ3).";
    };
    nvidiaSmi = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = if usesGpu then "${lib.getBin config.hardware.nvidia.package}/bin/nvidia-smi" else null;
      defaultText = lib.literalExpression ''
        if any engine has gpus then "''${lib.getBin config.hardware.nvidia.package}/bin/nvidia-smi" else null
      '';
      description = ''
        The nvidia-smi the node runs to check an engine's GPUs before it starts.
        The default is the one from the host's NVIDIA driver package, when any
        engine uses a GPU.
      '';
    };
    catalog = lib.mkOption {
      type = lib.types.str;
      default = "builtin";
      description = "\"builtin\", or the path of a catalog file.";
    };
    mirror = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "A content-addressed mirror (<mirror>/<sha256>).";
    };
    verifyOnStart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Re-hash every model file before its engine starts (IN-AREQ2).";
    };
    pullOnStart = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Pull an absent model before its engine starts.";
    };
    openFirewall = lib.mkOption {
      type = lib.types.bool;
      default = false;
      description = "Open the control port and every engine port.";
    };
    engines = lib.mkOption {
      type = lib.types.attrsOf (lib.types.submodule engineSubmodule);
      default = { };
      description = "The engines this node runs, by name.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [
      {
        assertion = !usesGpu || cfg.nvidiaSmi != null;
        message = "services.agent-harbor.inference-node: an engine uses a GPU, so nvidiaSmi must name the nvidia-smi to check it with.";
      }
      {
        assertion = cfg.listen == "127.0.0.1" || cfg.listen == "::1" || cfg.apiKeyFile != null;
        message = "services.agent-harbor.inference-node: a node listening on ${cfg.listen} needs apiKeyFile (IN-AREQ9).";
      }
    ];

    users.users.${cfg.user} = {
      isSystemUser = true;
      inherit (cfg) group;
      home = stateDir;
      # GPU device nodes on NixOS belong to the video group.
      extraGroups = lib.optional usesGpu "video";
    };
    users.groups.${cfg.group} = { };

    environment.systemPackages = [ cfg.package ];

    # The units list the models directory in ReadWritePaths=, and systemd
    # refuses to start a unit whose ReadWritePaths= entry is missing (status
    # 226/NAMESPACE). StateDirectory= creates only its top directory, and
    # `modelsDir` may lie elsewhere, so the directory is created here, before
    # any unit starts.
    systemd.tmpfiles.rules = [
      "d ${cfg.modelsDir} 0750 ${cfg.user} ${cfg.group} -"
    ];

    systemd.services = {
      ah-inference-node = {
        description = "Agent Harbor inference node: control API";
        wantedBy = lib.optionals cfg.autoStart [ "multi-user.target" ];
        after = [ "network.target" ];
        serviceConfig = common // {
          ExecStart = "${lib.getExe' cfg.package "ah-inference-node"} serve --external-engines";
          Restart = "on-failure";
          RestartSec = "5s";
        };
      };
    }
    // lib.mapAttrs' (
      name: e:
      lib.nameValuePair "ah-inference-engine-${name}" {
        description = "Agent Harbor inference node: engine ${name} (${e.engine}, ${e.model})";
        wantedBy = lib.optionals cfg.autoStart [ "multi-user.target" ];
        after = [
          "network-online.target"
          "ah-inference-node.service"
        ];
        wants = [ "network-online.target" ];
        serviceConfig = common // {
          ExecStart = "${lib.getExe' cfg.package "ah-inference-node"} run-engine ${name}";
          CPUWeight = e.cpuWeight;
          Nice = e.nice;
          Restart = "on-failure";
          RestartSec = "10s";
          # A first start may download tens of GB and load a large model.
          TimeoutStartSec = "infinity";
          # systemd applies Nice= (negative included) before dropping to the
          # service user, so the engine needs no CAP_SYS_NICE of its own.
        };
        startLimitIntervalSec = 600;
        startLimitBurst = 5;
      }
    ) cfg.engines;

    networking.firewall.allowedTCPPorts = lib.mkIf cfg.openFirewall (
      [ cfg.port ] ++ lib.mapAttrsToList (_: e: e.port) cfg.engines
    );
  };
}
