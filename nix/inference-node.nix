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
# - `inference-node-image-llm`: the `llm` variant, the node plus the fleet's
#   CUDA llama.cpp with only NVIDIA's shared runtime libraries, the CUDA EULA,
#   a NOTICE and a CycloneDX SBOM of the NVIDIA components. The operator
#   approved this licence position on 2026-11-29 (Inference-Node.md §
#   Packaging, "NVIDIA licences").
# - `inference-node-image-llm-closure-check`: fails if the `llm` image's
#   closure holds an NVIDIA header, static library, tool, cuda_cccl or a CUDA
#   library outside Attachment A's list; it also proves it refuses a fixture
#   closure that holds cuda_cccl.
#
# - `inference-node-image-voice`: the `voice` variant, the node plus the
#   talker, Speaches and Kokoro-FastAPI (nix/inference-node-python.nix),
#   with PyTorch's `nvidia-*` wheels stripped to the runtime the operator
#   approved on 2026-11-29 (Q24 (a)) and `voice-closure-check` enforcing it.
#
# The `all` variant follows in a later change.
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
  pyproject-nix,
  uv2nix,
  pyproject-build-systems,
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
  imageConfig = variant: ports: {
    User = "${toString uid}:${toString uid}";
    Entrypoint = [ "${lib.getExe ah-inference-node}" ];
    Cmd = [ "serve" ];
    Env = [
      "SSL_CERT_FILE=${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt"
    ];
    ExposedPorts = lib.listToAttrs (
      map (port: lib.nameValuePair "${toString port}/tcp" { }) ([ 8769 ] ++ ports)
    );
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
    config = imageConfig "cpu" [ 8080 ];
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

  # The voice engines' Python environments (question 7 (a), uv2nix).
  pythonEngines = import ./inference-node-python.nix {
    inherit
      pkgs
      lib
      cudaPkgs
      pyproject-nix
      uv2nix
      pyproject-build-systems
      ;
  };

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

  # One SBOM entry per NVIDIA component in the image, in CycloneDX 1.5 JSON
  # (https://cyclonedx.org/docs/1.5/json/). The EULA has no SPDX identifier,
  # so each licence is named and points at the copy in the image.
  nvidiaComponent = pkg: files: {
    type = "library";
    name = pkg.pname;
    version = pkg.version;
    supplier.name = "NVIDIA Corporation";
    licenses = [
      {
        license = {
          name = "NVIDIA CUDA Toolkit End User License Agreement";
          url = "https://docs.nvidia.com/cuda/eula/index.html";
        };
      }
    ];
    properties = map (f: {
      name = "agent-harbor:file";
      value = f;
    }) files;
  };
  nvidiaSbom = pkgs.writeText "nvidia-components.cdx.json" (
    builtins.toJSON {
      bomFormat = "CycloneDX";
      specVersion = "1.5";
      version = 1;
      metadata.component = {
        type = "container";
        name = "ghcr.io/agent-harbor/inference-node";
        version = "${agentHarborVersion}-llm";
      };
      components = [
        (nvidiaComponent cuda.cuda_cudart [ "libcudart.so" ])
        (nvidiaComponent cuda.libcublas [
          "libcublas.so"
          "libcublasLt.so"
        ])
      ];
    }
  );

  # The NVIDIA licence text, a NOTICE and the SBOM, as question 5's option (a)
  # requires (approved 2026-11-29).
  nvidiaNotices = pkgs.runCommand "inference-node-nvidia-notices" { } ''
    mkdir -p $out/usr/share/licenses/nvidia-cuda
    cp ${cuda.cuda_cccl}/LICENSE $out/usr/share/licenses/nvidia-cuda/CUDA-EULA.txt
    cp ${nvidiaSbom} $out/usr/share/licenses/nvidia-cuda/nvidia-components.cdx.json
    cat > $out/usr/share/licenses/nvidia-cuda/NOTICE <<'NOTE'
    This image contains NVIDIA CUDA runtime libraries (libcudart, libcublas,
    libcublasLt), which are NVIDIA's and are redistributed under the CUDA
    Toolkit End User License Agreement (CUDA-EULA.txt, Attachment A). They are
    listed in nvidia-components.cdx.json.
    NOTE
  '';

  llmContents = [
    ah-inference-node
    llamaCudaRuntime
    pkgs.cacert
    pkgs.tzdata
    stateDirs
    nvidiaNotices
  ];

  # The closure rule of the operator's 2026-11-29 approval: no NVIDIA header,
  # static library, tool or cuda_cccl, and every NVIDIA CUDA shared library
  # one that Attachment A of the CUDA EULA lists as distributable
  # (https://docs.nvidia.com/cuda/eula/index.html#attachment-a). It reads
  # every file of every store path in a closure, so a reference that slips
  # past `disallowedReferences` (a path baked into a data file, say) is still
  # caught.
  nvidiaClosureCheck = pkgs.writeShellScript "nvidia-closure-check" ''
    set -u
    bad=0
    while read -r path; do
      case "$(basename "$path")" in
        *-cuda_cccl-* | *-cuda_nvcc-* | *-cuda_cudart-*-dev | *-cuda_cudart-*-static | *-libcublas-*-dev | *-libcublas-*-static)
          echo "refused store path: $path"; bad=1 ;;
      esac
      while IFS= read -r f; do
        name=$(basename "$f")
        case "$name" in
          cuda*.h | cuda*.hpp | cublas*.h | cudart*.h | nvrtc*.h | *.cuh)
            echo "refused NVIDIA header: $f"; bad=1 ;;
          libcu*_static.a | libcudadevrt.a | libculibos.a | libnv*_static.a)
            echo "refused NVIDIA static library: $f"; bad=1 ;;
          nvcc | ptxas | fatbinary | nvlink | cuobjdump | nvdisasm | nvprune | cudafe++ | cu++filt)
            echo "refused NVIDIA tool: $f"; bad=1 ;;
          libcudart.so* | libcublas.so* | libcublasLt.so* | libnvblas.so*) ;;
          libcu*.so* | libnv*.so* | libcudnn*.so*)
            echo "refused: $f is not on Attachment A's list for this image"; bad=1 ;;
        esac
      done < <(find "$path" \( -type f -o -type l \) 2>/dev/null)
    done < "$1/store-paths"
    exit $bad
  '';

  inference-node-image-llm-closure-check =
    pkgs.runCommand "inference-node-image-llm-closure-check"
      {
        image = pkgs.closureInfo { rootPaths = llmContents; };
        # A closure the check must refuse, so a check that passes everything
        # cannot pass silently.
        fixture = pkgs.closureInfo { rootPaths = [ cuda.cuda_cccl ]; };
      }
      ''
        if ${nvidiaClosureCheck} "$fixture" > fixture.log; then
          echo "the check accepted a closure holding cuda_cccl" >&2
          exit 1
        fi
        grep -q 'refused store path: .*cuda_cccl' fixture.log
        ${nvidiaClosureCheck} "$image"
        echo ok > $out
      '';

  inference-node-image-llm = pkgs.dockerTools.streamLayeredImage {
    name = "ghcr.io/agent-harbor/inference-node";
    tag = "${agentHarborVersion}-llm";
    maxLayers = 120;
    contents = llmContents;
    fakeRootCommands = ''
      chown -R ${toString uid}:${toString uid} ./var/lib/ah-inference ./tmp
      chmod 0750 ./var/lib/ah-inference
      chmod 1777 ./tmp
      cp ${llmConfig} ./etc/ah-inference/inference-node.toml
    '';
    enableFakechroot = false;
    config = imageConfig "llm" [ 8080 ];
  };
  # ---- The `voice` GPU variant (amd64 only) --------------------------------
  #
  # The talker, Speaches and Kokoro-FastAPI, each from its own lock
  # (nix/inference-node-python.nix), configured as gpu-server-002 runs them
  # today: the talker alone on GPU 0, speech-to-text and text-to-speech on
  # GPU 1. Its NVIDIA files are PyTorch's `nvidia-*` wheels, stripped to the
  # runtime the operator approved on 2026-11-29 (Q24 (a)), with each wheel's
  # licence text and a CycloneDX SBOM in /usr/share/licenses/nvidia/;
  # `voice-closure-check` enforces the list.
  voiceConfig = (pkgs.formats.toml { }).generate "inference-node-voice.toml" {
    inference-node = {
      listen = "0.0.0.0";
      port = 8769;
      api-key-file = "/run/secrets/inference-node-key";
      models-dir = "/var/lib/ah-inference/models";
      programs = {
        voice-talker = lib.getExe' pythonEngines.ah-voice-talker "ah-voice-talker";
        speaches = lib.getExe' pythonEngines.ah-speaches "ah-speaches";
        kokoro = lib.getExe' pythonEngines.ah-kokoro-fastapi "ah-kokoro-fastapi";
      };
      engine = [
        {
          name = "talker";
          capability = "dialogue";
          engine = "voice-talker";
          model = "minicpm-o-4.5";
          port = 8770;
          gpus = [ 0 ];
          cpu-weight = 8192;
        }
        {
          name = "stt";
          capability = "stt";
          engine = "speaches";
          model = "faster-whisper-large-v3-turbo";
          # The fleet's clients also ask this port for large-v3.
          extra-models = [ "faster-whisper-large-v3" ];
          port = 8771;
          gpus = [ 1 ];
        }
        {
          name = "tts";
          capability = "tts";
          engine = "kokoro";
          model = "kokoro-82m-v1.0";
          port = 8772;
          gpus = [ 1 ];
        }
      ];
    };
  };

  inference-node-image-voice = pkgs.dockerTools.streamLayeredImage {
    name = "ghcr.io/agent-harbor/inference-node";
    tag = "${agentHarborVersion}-voice";
    maxLayers = 120;
    contents = [
      ah-inference-node
      pythonEngines.ah-voice-talker
      pythonEngines.ah-speaches
      pythonEngines.ah-kokoro-fastapi
      (pythonEngines.voice-nvidia-notices "${agentHarborVersion}-voice")
      pkgs.cacert
      pkgs.tzdata
      stateDirs
    ];
    fakeRootCommands = ''
      chown -R ${toString uid}:${toString uid} ./var/lib/ah-inference ./tmp
      chmod 0750 ./var/lib/ah-inference
      chmod 1777 ./tmp
      cp ${voiceConfig} ./etc/ah-inference/inference-node.toml
    '';
    enableFakechroot = false;
    config = imageConfig "voice" [
      8770
      8771
      8772
    ];
  };
in
{
  inherit
    inference-node-image-voice
    ah-inference-node
    inference-node-image-cpu
    inference-node-image-llm
    inference-node-image-llm-closure-check
    ;
  inherit (pythonEngines)
    speaches-env
    ah-speaches
    kokoro-env
    ah-kokoro-fastapi
    talker-env
    ah-voice-talker
    voice-engines-check
    voice-closure-check
    vllm-env
    ah-vllm
    sglang-env
    ah-sglang
    driver-nvml-check
    llm-engines-check
    sglang-jit-check
    ;
}
