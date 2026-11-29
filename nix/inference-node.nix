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
    mkdir -p $out/var/lib/ah-inference/models $out/run/secrets $out/tmp $out/etc/ah-inference
    echo "ah:x:${toString uid}:${toString uid}::/var/lib/ah-inference:/sbin/nologin" > $out/etc/passwd
    echo "ah:x:${toString uid}:" > $out/etc/group
  '';

  # The OCI config every variant shares (Packaging.md § Server role images).
  imageConfig = variant: {
    User = "${toString uid}:${toString uid}";
    Entrypoint = [ "${lib.getExe ah-inference-node}" ];
    Cmd = [ "serve" ];
    Env = [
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
      "org.opencontainers.image.title" = "Agent Harbor inference node (${variant})";
      "org.opencontainers.image.source" = "https://github.com/agent-harbor/agent-harbor";
      "org.opencontainers.image.licenses" = "AGPL-3.0-only";
      "org.opencontainers.image.version" = agentHarborVersion;
    };
  };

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
      cp ${cpuConfig} ./etc/ah-inference/inference-node.toml
    '';
    enableFakechroot = false;
    config = imageConfig "cpu";
  };

  # ---- The `llm` GPU variant (amd64 only) ----------------------------------
  #
  # A nixpkgs instance with CUDA, allowing unfree packages by name for the
  # CUDA libraries only. With the same nixpkgs and this config, llama.cpp is
  # the very store path the fleet's mcl.llm-serve runs on gpu-server-001
  # (llama-cpp-8983, CUDA 12.9), so it is substituted rather than compiled.
  cudaPkgs = import pkgs.path {
    inherit (pkgs.stdenv.hostPlatform) system;
    config = {
      cudaSupport = true;
      allowUnfreePredicate =
        p:
        let
          n = lib.getName p;
        in
        lib.hasPrefix "cuda" n
        || lib.hasPrefix "libcu" n
        || lib.hasPrefix "libnv" n
        || builtins.elem n [ "cudnn" ];
    };
  };
  cuda = cudaPkgs.cudaPackages;
  llamaCuda = cudaPkgs.llama-cpp;

  # Only what the CUDA EULA's Attachment A lets an application redistribute
  # (inference-node question 5): the shared runtime libraries libcudart,
  # libcublas and libcublasLt, copied out of NVIDIA's packages, with the
  # binaries' RPATHs rewritten. `disallowedReferences` fails the build if the
  # full cudart output (headers, static libraries) or cuda_cccl (headers
  # under the EULA) is still referenced. libcuda.so is the driver's, mounted
  # by the NVIDIA container toolkit: the RPATH includes the paths it uses.
  llamaCudaRuntime =
    pkgs.runCommand "llama-server-cuda-runtime-${llamaCuda.version}"
      {
        nativeBuildInputs = [
          pkgs.patchelf
          pkgs.removeReferencesTo
        ];
        disallowedReferences = [
          cuda.cuda_cudart
          cuda.cuda_cccl
          llamaCuda
        ];
      }
      ''
        mkdir -p $out/bin $out/lib
        cp ${llamaCuda}/bin/llama-server $out/bin/
        cp -P ${llamaCuda}/lib/*.so* $out/lib/
        cp -P ${cuda.cuda_cudart}/lib/libcudart.so* $out/lib/
        cp -P ${lib.getLib cuda.libcublas}/lib/libcublas.so* ${lib.getLib cuda.libcublas}/lib/libcublasLt.so* $out/lib/
        chmod -R u+w $out
        for f in $out/bin/llama-server $(find $out/lib -name '*.so*' -type f); do
          old=$(patchelf --print-rpath "$f" || true)
          keep=$(echo "$old" | tr ':' '\n' | grep -v -e '${cuda.cuda_cudart}' -e '${llamaCuda}' -e '${lib.getLib cuda.libcublas}' | paste -sd: -)
          patchelf --set-rpath "$out/lib''${keep:+:$keep}:/usr/lib64:/usr/lib/x86_64-linux-gnu:/run/opengl-driver/lib" "$f"
          remove-references-to -t ${cuda.cuda_cudart} -t ${cuda.cuda_cccl} -t ${llamaCuda} "$f"
        done
      '';

  # The llm variant's default configuration: one GPU, the fleet's model. A
  # user replaces it by mounting a file over /etc/ah-inference/inference-node.toml.
  llmConfig = (pkgs.formats.toml { }).generate "inference-node-llm.toml" {
    inference-node = {
      listen = "0.0.0.0";
      port = 8769;
      api-key-file = "/run/secrets/inference-node-key";
      models-dir = "/var/lib/ah-inference/models";
      programs = {
        llama-cpp = "${llamaCudaRuntime}/bin/llama-server";
      };
      engine = [
        {
          name = "llm";
          capability = "llm";
          engine = "llama-cpp";
          model = "qwen3.6-35b-a3b-q4";
          alias = "local-default";
          port = 8080;
          gpus = [ 0 ];
          args = {
            context-per-slot = 16384;
            slots = 4;
          };
        }
      ];
    };
  };

  # The NVIDIA licence text and a NOTICE, as question 5's option (a) requires.
  nvidiaNotices = pkgs.runCommand "inference-node-nvidia-notices" { } ''
    mkdir -p $out/usr/share/licenses/nvidia-cuda
    cp ${cuda.cuda_cccl}/LICENSE $out/usr/share/licenses/nvidia-cuda/CUDA-EULA.txt
    cat > $out/usr/share/licenses/nvidia-cuda/NOTICE <<'NOTE'
    This image contains NVIDIA CUDA runtime libraries (libcudart, libcublas,
    libcublasLt), which are NVIDIA's and are redistributed under the CUDA
    Toolkit End User License Agreement (CUDA-EULA.txt, Attachment A).
    NOTE
  '';

  inference-node-image-llm = pkgs.dockerTools.streamLayeredImage {
    name = "ghcr.io/agent-harbor/inference-node";
    tag = "${agentHarborVersion}-llm";
    maxLayers = 120;
    contents = [
      ah-inference-node
      llamaCudaRuntime
      pkgs.cacert
      pkgs.tzdata
      stateDirs
      nvidiaNotices
    ];
    fakeRootCommands = ''
      chown -R ${toString uid}:${toString uid} ./var/lib/ah-inference ./tmp
      chmod 0750 ./var/lib/ah-inference
      chmod 1777 ./tmp
      cp ${llmConfig} ./etc/ah-inference/inference-node.toml
    '';
    enableFakechroot = false;
    config = imageConfig "llm";
  };
in
{
  inherit ah-inference-node inference-node-image-cpu inference-node-image-llm;
}
