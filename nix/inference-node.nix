# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The inference node's package and its container images
# (specs/Inference-Node.md § Packaging and build; milestone IN3).
#
# - `ah-inference-node`: the node binary, built from the workspace like the
#   other `ah-*` services.
# - `inference-node-image-cpu`: the `cpu` variant, the node plus llama.cpp
#   built without CUDA, for CI smoke runs and GPU-less hosts. It is a
#   `streamLayeredImage`, so each store path is its own layer and variants
#   share the layers they have in common
#   (https://nixos.org/manual/nixpkgs/stable/#ssec-pkgs-dockerTools-streamLayeredImage).
#   `maxLayers = 120` follows the agreement with BPP (Docker's limit is 127).
#
# The GPU variants (`llm`, `voice`, `all`) need the CUDA closure and the
# voice engines' Python environments, and are not public until the NVIDIA
# licence check is approved (IN-AREQ10); they follow in a later change.
#
# Image rules (Packaging.md § Server role images, as agreed with BPP): uid
# and gid 65532, no shell, no package manager, state in /var/lib/ah-inference,
# the key under /run/secrets/inference-node-key, a HEALTHCHECK through the
# node's own binary, every tag naming its variant.

{
  pkgs,
  lib,
  workspaceRustPlatform,
  rustWorkspaceSource,
  workspaceCargoLock,
  agentHarborVersion,
}:
let
  ah-inference-node = workspaceRustPlatform.buildRustPackage {
    pname = "ah-inference-node";
    version = agentHarborVersion;
    src = rustWorkspaceSource;
    cargoLock = workspaceCargoLock;
    nativeBuildInputs = [ pkgs.pkg-config ];
    cargoBuildFlags = [
      "--package"
      "ah-inference-node"
      "--bin"
      "ah-inference-node"
    ];
    doCheck = false;
    meta = {
      description = "The Agent Harbor inference node (specs/Inference-Node.md)";
      license = lib.licenses.agpl3Only;
      mainProgram = "ah-inference-node";
    };
  };

  # llama.cpp without CUDA, for the cpu variant.
  llamaCpu = pkgs.llama-cpp.override {
    cudaSupport = false;
    rocmSupport = false;
  };

  uid = 65532;

  # The node's configuration inside the image: a loopback-free listener
  # requires the key (IN-AREQ9), so the image always names the key file.
  cpuConfig = (pkgs.formats.toml { }).generate "inference-node.toml" {
    inference-node = {
      listen = "0.0.0.0";
      port = 8769;
      api-key-file = "/run/secrets/inference-node-key";
      models-dir = "/var/lib/ah-inference/models";
      programs = {
        llama-cpp = "${llamaCpu}/bin/llama-server";
      };
      engine = [
        {
          name = "llm";
          capability = "llm";
          engine = "llama-cpp";
          model = "smollm2-135m-q8";
          alias = "local-default";
          port = 8080;
          args = {
            context-per-slot = 4096;
            slots = 2;
          };
        }
      ];
    };
  };

  # The writable directories the node uses, owned by the image user. The
  # root filesystem stays read-only at run time (`--read-only`), with /tmp a
  # tmpfs and /var/lib/ah-inference a volume.
  stateDirs = pkgs.runCommand "inference-node-state-dirs" { } ''
    mkdir -p $out/var/lib/ah-inference/models $out/run/secrets $out/tmp $out/etc
    echo "ah:x:${toString uid}:${toString uid}::/var/lib/ah-inference:/sbin/nologin" > $out/etc/passwd
    echo "ah:x:${toString uid}:" > $out/etc/group
  '';

  inference-node-image-cpu = pkgs.dockerTools.streamLayeredImage {
    name = "ghcr.io/agent-harbor/inference-node";
    tag = "${agentHarborVersion}-cpu";
    maxLayers = 120;
    contents = [
      ah-inference-node
      llamaCpu
      pkgs.cacert
      pkgs.tzdata
      stateDirs
    ];
    fakeRootCommands = ''
      chown -R ${toString uid}:${toString uid} ./var/lib/ah-inference ./tmp
      chmod 0750 ./var/lib/ah-inference
      chmod 1777 ./tmp
    '';
    enableFakechroot = false;
    config = {
      User = "${toString uid}:${toString uid}";
      Entrypoint = [ "${lib.getExe ah-inference-node}" ];
      Cmd = [ "serve" ];
      Env = [
        "AH_INFERENCE_NODE_CONFIG=${cpuConfig}"
        "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
      ];
      ExposedPorts = {
        "8769/tcp" = { };
        "8080/tcp" = { };
      };
      Volumes = {
        "/var/lib/ah-inference" = { };
      };
      Healthcheck = {
        Test = [
          "CMD"
          "${lib.getExe ah-inference-node}"
          "healthcheck"
        ];
        Interval = 30000000000;
        Timeout = 10000000000;
        StartPeriod = 600000000000;
        Retries = 3;
      };
      Labels = {
        "org.opencontainers.image.title" = "Agent Harbor inference node (cpu)";
        "org.opencontainers.image.source" = "https://github.com/agent-harbor/agent-harbor";
        "org.opencontainers.image.licenses" = "AGPL-3.0-only";
        "org.opencontainers.image.version" = agentHarborVersion;
      };
    };
  };
in
{
  inherit ah-inference-node inference-node-image-cpu;
}
