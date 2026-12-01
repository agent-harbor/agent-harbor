# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# The inference node's Python engines, each built from its own `uv.lock` with
# uv2nix (specs/Inference-Node.md IN-AREQ10 and § Packaging and build; the
# operator chose uv2nix on 2026-11-29, inference-node question 7 (a)).
#
# Every engine gets exactly the versions its upstream locked, each fetched by
# the hash in that lock: https://pyproject-nix.github.io/uv2nix/. Wheels are
# preferred over source builds, as upstream's own images install them; uv2nix
# runs autoPatchelf on every binary wheel, and the overrides below only add
# the system libraries a wheel expects the host to provide.
#
# - `ah-speaches`: Speaches (speaches-ai/speaches), the speech-to-text
#   engine, at upstream tag v0.9.0-rc.3, the version the fleet runs today.
# - `ah-kokoro-fastapi`: Kokoro-FastAPI (remsky/Kokoro-FastAPI) v0.9.0, the
#   text-to-speech engine, with the CUDA 12.8 PyTorch the fleet runs.
# - `ah-voice-talker`: the speech-to-speech talker (PoC/voice-mode/talker)
#   with its MiniCPM-o backend, from the lock in inference-node/talker-env.
#
# Each `ah-*` launcher takes the node's `--host` and `--port` (the launch
# plans in crates/ah-inference-node/src/engines.rs); the `*-env` attributes
# are the bare virtual environments.
#
# CUDA: every NVIDIA library comes from PyTorch's `nvidia-*` wheels, which
# the Q19 licence check covers. libcuda.so.1 is the driver's, mounted by the
# NVIDIA container toolkit or provided by NixOS's /run/opengl-driver, so it
# is never bundled and is allowed to be missing at build time.

{
  pkgs,
  lib,
  # nixpkgs with the CUDA toolkit allowed (inference-node.nix): SGLang's
  # kernels are compiled at run time (cudaJitEnv).
  cudaPkgs,
  pyproject-nix,
  uv2nix,
  pyproject-build-systems,
}:
let
  python = pkgs.python312;

  # Fetches an upstream release at evaluation time, pinned by hash, so uv2nix
  # can read its `pyproject.toml` and `uv.lock` without import-from-derivation.
  fetchRelease =
    { url, sha256 }:
    builtins.fetchTarball {
      inherit url sha256;
    };

  # The CUDA libraries Speaches' wheels (ctranslate2, onnxruntime-gpu) load
  # from the system rather than from `nvidia-*` wheels; upstream's image takes
  # them from its nvidia/cuda cuDNN base image. Here they come from the same
  # `nvidia-*` wheels the talker and Kokoro-FastAPI already carry (CUDA 12.8,
  # cuDNN 9), so the voice image holds one copy of each and every NVIDIA file
  # in it comes from a wheel.
  speachesCudaWheels = with talker-env.pythonSet; [
    nvidia-cuda-runtime-cu12
    nvidia-cublas-cu12
    nvidia-cufft-cu12
    nvidia-curand-cu12
    nvidia-cudnn-cu12
    # onnxruntime's CUDA provider compiles kernels with NVRTC.
    nvidia-cuda-nvrtc-cu12
  ];

  # Clears the executable-stack flag (PF_X on PT_GNU_STACK) of each ELF64
  # little-endian file it is given. glibc 2.41 refuses to dlopen a library
  # that asks for an executable stack
  # (https://sourceware.org/bugzilla/show_bug.cgi?id=32653), and some wheels
  # (ctranslate2 4.5.0) still ask for one they do not need. The patchelf this
  # nixpkgs has (0.15) predates `--clear-execstack`.
  clearExecstack = pkgs.writers.writePython3 "clear-execstack" { } ''
    import struct
    import sys

    PT_GNU_STACK = 0x6474E551
    PF_X = 1

    for path in sys.argv[1:]:
        with open(path, "r+b") as f:
            ident = f.read(16)
            if ident[:4] != b"\x7fELF" or ident[4] != 2 or ident[5] != 1:
                continue
            f.seek(0x20)
            (phoff,) = struct.unpack("<Q", f.read(8))
            f.seek(0x36)
            phentsize, phnum = struct.unpack("<HH", f.read(4))
            for i in range(phnum):
                at = phoff + i * phentsize
                f.seek(at)
                p_type, p_flags = struct.unpack("<II", f.read(8))
                if p_type == PT_GNU_STACK and p_flags & PF_X:
                    f.seek(at + 4)
                    f.write(struct.pack("<I", p_flags & ~PF_X))
                    print(f"cleared the executable stack of {path}")
  '';

  # Shell code adding the library directories of the given wheels (those of
  # PyTorch's `nvidia-*` wheels, and torch's own) to autoPatchelf's search.
  wheelLibSearch =
    wheels:
    lib.concatMapStrings (d: ''
      for l in ${d}/${python.sitePackages}/nvidia/*/lib ${d}/${python.sitePackages}/torch/lib; do
        if [ -d "$l" ]; then
          addAutoPatchelfSearchPath "$l"
          # Also in the RUNPATH even when nothing links it: cuDNN and
          # others dlopen libraries by name (libcudnn_graph.so.9).
          appendRunpaths="''${appendRunpaths:-} $l"
        fi
      done
    '') wheels;

  # Where a container or host provides the driver's libcuda.so.1: NixOS
  # (/run/opengl-driver/lib, which the NVIDIA container toolkit's CDI spec
  # also mounts into containers on NixOS hosts), the toolkit's
  # /usr/local/nvidia/lib64, and the usual multiarch and lib64 directories
  # of other distributions. libcuda is never bundled; the loader looks for
  # it in the RUNPATH of the library that dlopens it (libcudart and the
  # libraries that link it), and this nixpkgs' glibc reads no system
  # ld.so.cache, so these directories are appended to every CUDA wheel's
  # RUNPATH. The llm image's llama.cpp does the same (nix/inference-node.nix).
  driverLibDirs = [
    "/run/opengl-driver/lib"
    "/usr/local/nvidia/lib64"
    "/usr/lib/x86_64-linux-gnu"
    "/usr/lib64"
  ];

  # soundfile finds libsndfile with ctypes.util.find_library, which finds
  # nothing in a Nix closure, so it is pointed at nixpkgs' build
  # (pyproject.nix picks soundfile's pure wheel, which bundles no
  # libsndfile). Every engine environment that has soundfile needs this:
  # the voice engines read audio with it, and SGLang imports it at start
  # (IN11's window on gpu-server-001, 2026-11-29: "cannot load library
  # 'libsndfile.so'").
  soundfileWithLibsndfile =
    prev:
    prev.soundfile.overrideAttrs (old: {
      postInstall = (old.postInstall or "") + ''
        substituteInPlace $out/${python.sitePackages}/soundfile.py \
          --replace-fail "_libname = _find_library('sndfile')" \
                         "_libname = '${lib.getLib pkgs.libsndfile}/lib/libsndfile.so'"
      '';
    });

  # Links a binary wheel against the libraries of other wheels, appends the
  # driver directories to its RUNPATH and lets the driver library stay
  # unresolved at build time.
  withWheelLibs =
    wheels: pkg:
    pkg.overrideAttrs (old: {
      preFixup = (old.preFixup or "") + wheelLibSearch wheels;
      # $ORIGIN: a library's siblings in its own wheel, which it may dlopen
      # by name (cuDNN's sub-libraries); autoPatchelf's rewrite drops the
      # wheel's own $ORIGIN entries.
      appendRunpaths = (old.appendRunpaths or [ ]) ++ [ "$ORIGIN" ] ++ driverLibDirs;
      autoPatchelfIgnoreMissingDeps = (old.autoPatchelfIgnoreMissingDeps or [ ]) ++ [ "libcuda.so.1" ];
    });

  # Strips a wheel to the NVIDIA files the operator approved for
  # redistribution on 2026-11-29 (inference-node question 9, Q24 (a);
  # specs/Inference-Node.md § Packaging and build, "NVIDIA licences"):
  # headers, static libraries and NVIDIA tools are removed, and so are the
  # few CUDA libraries Attachment A of the CUDA EULA does not list
  # (https://docs.nvidia.com/cuda/eula/index.html#attachment-a), which
  # nothing in the engines links. `voice-closure-check` enforces the result.
  stripToRedistributable =
    pkg:
    pkg.overrideAttrs (old: {
      postInstall = (old.postInstall or "") + ''
        sp=$out/${python.sitePackages}
        if [ -d "$sp/nvidia" ]; then
          find "$sp/nvidia" \( -name '*.h' -o -name '*.hpp' -o -name '*.cuh' -o -name '*.a' \) -print -delete
          find "$sp/nvidia" \( -name 'libcusolverMg.so*' -o -name 'libnvperf_host.so*' -o -name 'libnvperf_target.so*' \
            -o -name 'libcheckpoint.so*' -o -name 'libpcsamplingutil.so*' \) -print -delete
          find "$sp/nvidia" -type d -empty -delete
        fi
        if [ -d "$sp/triton/backends/nvidia" ]; then
          # ptxas, cuobjdump, nvdisasm; CUPTI's static libraries; CUDA's
          # headers. Triton cannot compile kernels without them, which the
          # operator accepted: the engines do not use torch.compile.
          rm -rfv "$sp/triton/backends/nvidia/bin" "$sp/triton/backends/nvidia/include" \
            "$sp/triton/backends/nvidia/lib/cupti"
        fi
      '';
    });

  # Sdists whose setup.py imports setuptools without declaring it (uv does
  # not lock build systems: https://github.com/astral-sh/uv/issues/5190).
  withSetuptools =
    names: final: prev:
    lib.genAttrs names (
      name:
      prev.${name}.overrideAttrs (old: {
        nativeBuildInputs =
          (old.nativeBuildInputs or [ ]) ++ final.resolveBuildSystem { setuptools = [ ]; };
      })
    );

  # PyTorch's CUDA wheels (torch, the `nvidia-*` wheels it depends on, and
  # the extensions built against it: torchvision, torchaudio) find each
  # other's libraries through RPATHs relative to one shared site-packages
  # directory (`$ORIGIN/../../nvidia/cublas/lib`, `$ORIGIN/../torch/lib`).
  # Here each wheel is its own store path, so every such wheel gets the
  # library directories of the wheels it depends on, directly or through
  # torch, added to its autoPatchelf search path, which writes them into its
  # RPATH.
  # A wheel's dependency names. CUDA 13's PyTorch reaches its `nvidia-*`
  # wheels through the `cuda-toolkit` metapackage's extras (`cuda-toolkit
  # [cudart,cublas,…]`), so those extras are expanded into the wheels they
  # name; a CUDA 12 wheel has no such dependency and is unaffected.
  depNamesIn =
    prev: pkg:
    let
      deps = pkg.passthru.dependencies or { };
      toolkit = prev.cuda-toolkit.passthru.optional-dependencies or { };
    in
    lib.attrNames deps
    ++ lib.optionals (deps ? cuda-toolkit) (
      lib.concatMap (e: lib.attrNames (toolkit.${e} or { })) deps.cuda-toolkit
    );

  # `strip`: apply stripToRedistributable (the voice images' licence rule,
  # Q24 (a)). The LLM engines' environments are not stripped. vLLM and SGLang
  # compile kernels at run time with Triton's ptxas and NVIDIA's headers, and
  # our hosts run them with that toolchain. Public images that carry them
  # fetch it on first start instead (Q36 (b)), and no image includes these
  # environments as they are. Stripping them by mistake removed Triton's
  # cuda.h, so its launcher could not build (IN11's follow-up, 2026-11-29).
  cudaWheelFixupsWith =
    { strip }:
    final: prev:
    let
      stripIf = if strip then stripToRedistributable else lib.id;
      depNames = depNamesIn prev;
      fix =
        name: pkg:
        let
          direct = depNames pkg;
          viaTorch = lib.optionals (lib.elem "torch" direct) (depNames prev.torch);
          deps = map (d: final.${d}) (
            lib.unique (lib.filter (d: lib.hasPrefix "nvidia-" d || d == "torch") (direct ++ viaTorch))
          );
        in
        stripIf (withWheelLibs deps pkg);
    in
    # Selected by name; only the selected packages' dependency lists are
    # read, since forcing every value of the scope here would recurse.
    lib.genAttrs (lib.filter (
      n:
      lib.hasPrefix "nvidia-" n
      || lib.elem n [
        "torch"
        "torchvision"
        "torchaudio"
        # vLLM's and FlashInfer's own CUDA kernels, built against torch.
        "vllm"
        "flashinfer-python"
      ]
    ) (lib.attrNames prev)) (name: fix name prev.${name})
    // lib.optionalAttrs (prev ? triton) {
      triton = stripIf prev.triton;
      # The upstream wheel as published, for the closure check's fixture.
      nvidia-cuda-runtime-cu12-unstripped = prev.nvidia-cuda-runtime-cu12 or null;
    };

  cudaWheelFixups = cudaWheelFixupsWith { strip = true; };

  # Builds the virtual environment of one uv workspace.
  #
  # - `src`: the workspace root (its `pyproject.toml` and `uv.lock`);
  # - `deps`: which workspace members and extras to install;
  # - `overrides`: a pyproject.nix overlay for the wheels that need system
  #   libraries.
  mkUvEnv =
    {
      name,
      src,
      deps,
      overrides ? (_final: _prev: { }),
    }:
    let
      workspace = uv2nix.lib.workspace.loadWorkspace { workspaceRoot = src; };
      overlay = workspace.mkPyprojectOverlay {
        sourcePreference = "wheel";
        dependencies = deps;
      };
      pythonSet = (pkgs.callPackage pyproject-nix.build.packages { inherit python; }).overrideScope (
        lib.composeManyExtensions [
          # Build systems as wheels: a lock that pins an old runtime
          # setuptools (Speaches pins 75.2) then cannot break the build
          # systems built from source on top of it.
          pyproject-build-systems.overlays.wheel
          overlay
          overrides
        ]
      );
    in
    # The package set rides along, so another environment can link against
    # its wheels.
    pythonSet.mkVirtualEnv name deps // { inherit pythonSet; };

  speachesSrc = fetchRelease {
    url = "https://github.com/speaches-ai/speaches/archive/refs/tags/v0.9.0-rc.3.tar.gz";
    sha256 = "sha256-cbHyu4dTNZRKuZE2VDHs+s9yMUrdD4nHAXfI7SarGPM=";
  };

  speaches-env = mkUvEnv {
    name = "speaches-env";
    src = speachesSrc;
    deps = {
      speaches = [ ];
    };
    overrides =
      final: prev:
      {
        ctranslate2 = (withWheelLibs speachesCudaWheels prev.ctranslate2).overrideAttrs (old: {
          postInstall = (old.postInstall or "") + ''
            find $out -name '*.so*' -type f -exec ${clearExecstack} {} +
          '';
        });
        # The TensorRT provider is dropped: Speaches uses the CUDA and CPU
        # providers, and TensorRT is a separate NVIDIA SDK this image does not
        # carry.
        onnxruntime-gpu = (withWheelLibs speachesCudaWheels prev.onnxruntime-gpu).overrideAttrs (old: {
          postInstall = (old.postInstall or "") + ''
            rm $out/${python.sitePackages}/onnxruntime/capi/libonnxruntime_providers_tensorrt.so
          '';
        });
        # soundfile and sounddevice find libsndfile and PortAudio with
        # ctypes.util.find_library, which finds nothing in a Nix closure; they
        # are pointed at nixpkgs' builds instead (pyproject.nix picks
        # soundfile's pure wheel, which bundles no libsndfile).
        soundfile = soundfileWithLibsndfile prev;
        sounddevice = prev.sounddevice.overrideAttrs (old: {
          postInstall = (old.postInstall or "") + ''
            substituteInPlace $out/${python.sitePackages}/sounddevice.py \
              --replace-fail "'portaudio',  # Default name on POSIX systems" \
                             "'${lib.getLib pkgs.portaudio}/lib/libportaudio.so'," \
              --replace-fail "_libname = _find_library(_libname)" \
                             "_libname = _libname if _libname.startswith('/') else _find_library(_libname)"
          '';
        });
      }
      // withSetuptools [ "pylatexenc" ] final prev;
  };

  # Kokoro-FastAPI (remsky/Kokoro-FastAPI), the text-to-speech engine, at
  # upstream tag v0.9.0 with the `gpu-cu128` extra, the variant the fleet runs
  # today (`kokoro-fastapi-gpu:v0.9.0-cu128`). Upstream's image installs the
  # dependencies only (`uv sync --no-install-project`) and runs the app from
  # its source tree, so the project's own package is left empty here and
  # `ah-kokoro-fastapi` runs the tree the same way.
  kokoroSrc = fetchRelease {
    url = "https://github.com/remsky/Kokoro-FastAPI/archive/refs/tags/v0.9.0.tar.gz";
    sha256 = "sha256-BqDWxVeJPEfliJQBVe6tZPzVdcNaZpxIfkjEepM4PdY=";
  };

  kokoro-env = mkUvEnv {
    name = "kokoro-fastapi-env";
    src = kokoroSrc;
    deps = {
      kokoro-fastapi = [ "gpu-cu128" ];
    };
    overrides =
      final: prev:
      let
        cuda' = cudaWheelFixups final prev;
      in
      cuda'
      // withSetuptools [
        "docopt"
        "jieba"
        "unidic"
      ] final prev
      // {
        # misaki[ja]'s OpenJTalk binding, an sdist that builds OpenJTalk with
        # CMake from its setup.py and needs numpy and Cython to do it.
        pyopenjtalk = prev.pyopenjtalk.overrideAttrs (old: {
          nativeBuildInputs =
            (old.nativeBuildInputs or [ ])
            ++ [ pkgs.cmake ]
            ++ final.resolveBuildSystem {
              setuptools = [ ];
              cython = [ ];
              numpy = [ ];
            };
          dontUseCmakeConfigure = true;
        });
        # cuFile's GPUDirect-over-RDMA library links rdma-core.
        nvidia-cufile-cu12 = cuda'.nvidia-cufile-cu12.overrideAttrs (old: {
          buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.rdma-core ];
        });
        kokoro-fastapi = prev.kokoro-fastapi.overrideAttrs {
          dontUnpack = true;
          dontConfigure = true;
          buildPhase = "true";
          installPhase = "mkdir -p $out";
          nativeBuildInputs = [ ];
        };
        soundfile = soundfileWithLibsndfile prev;
      };
  };

  # espeak-ng for Kokoro's phonemizer, without the MBROLA voices (0.7 GB)
  # nixpkgs adds by default; upstream's image installs Ubuntu's espeak-ng,
  # which has none, and Kokoro does not use them.
  espeak = pkgs.espeak-ng.override { mbrolaSupport = false; };

  # Upstream's entrypoint (docker/scripts/entrypoint.sh) without the model
  # download: the node provides the model through MODEL_DIR.
  ah-kokoro-fastapi = pkgs.runCommand "ah-kokoro-fastapi-0.9.0" { } ''
    mkdir -p $out/share/kokoro-fastapi $out/bin
    cp -r ${kokoroSrc}/api ${kokoroSrc}/web ${kokoroSrc}/VERSION $out/share/kokoro-fastapi/
    cat > $out/bin/ah-kokoro-fastapi <<EOF
    #!${pkgs.runtimeShell}
    set -eu
    cd $out/share/kokoro-fastapi
    export PYTHONPATH=$out/share/kokoro-fastapi:$out/share/kokoro-fastapi/api
    export PHONEMIZER_ESPEAK_LIBRARY=${lib.getLib espeak}/lib/libespeak-ng.so
    export PHONEMIZER_ESPEAK_DATA=${espeak}/share/espeak-ng-data
    export ESPEAK_DATA_PATH=${espeak}/share/espeak-ng-data
    # Kokoro-FastAPI keeps streamed audio in temp_file_dir, by default
    # under its (read-only) app tree.
    export TEMP_FILE_DIR=\''${TMPDIR:-/tmp}/kokoro-fastapi
    # The image has no coreutils on PATH.
    ${pkgs.coreutils}/bin/mkdir -p "\$TEMP_FILE_DIR"
    exec ${kokoro-env}/bin/python -m uvicorn api.src.main:app "\$@"
    EOF
    chmod +x $out/bin/ah-kokoro-fastapi
  '';

  # Upstream's command (`uvicorn --factory speaches.main:create_app`), run
  # from a directory holding what upstream's image puts beside the code
  # (its .dockerignore admits `model_aliases.json` and `realtime-console`),
  # which the app reads by relative paths. The directory is read-only, so
  # the Realtime API's session dumps (`sessions/<id>.json`) fail; the node
  # uses Speaches for transcription only.
  ah-speaches = pkgs.runCommand "ah-speaches-0.9.0-rc.3" { } ''
    mkdir -p $out/share/speaches/realtime-console $out/bin
    cp -r ${speachesSrc}/realtime-console/dist $out/share/speaches/realtime-console/
    cp ${speachesSrc}/model_aliases.json $out/share/speaches/
    cat > $out/bin/ah-speaches <<EOF
    #!${pkgs.runtimeShell}
    set -eu
    cd $out/share/speaches
    exec ${speaches-env}/bin/uvicorn --factory speaches.main:create_app "\$@"
    EOF
    chmod +x $out/bin/ah-speaches
  '';

  # The speech-to-speech talker's CUDA environment, locked in
  # nix/inference-node/talker-env (its header says why it is not the
  # talker's own uv.lock).
  talker-env = mkUvEnv {
    name = "voice-talker-env";
    src = ./inference-node/talker-env;
    deps = {
      ah-voice-talker-env = [ ];
    };
    overrides =
      final: prev:
      let
        cuda' = cudaWheelFixups final prev;
      in
      cuda'
      // withSetuptools [ "minicpmo-utils" ] final prev
      // {
        # torchaudio ships its FFmpeg extension for FFmpeg 4, 5 and 6 and
        # loads whichever the host has; only the FFmpeg 6 one is kept, linked
        # to nixpkgs' FFmpeg 6; its sox backend links libsox.
        torchaudio = cuda'.torchaudio.overrideAttrs (old: {
          buildInputs = (old.buildInputs or [ ]) ++ [
            (lib.getLib pkgs.ffmpeg_6-headless)
            (lib.getLib pkgs.sox)
          ];
          postInstall = (old.postInstall or "") + ''
            find $out -name '*torio_ffmpeg[45].so' -print -delete
          '';
        });
        # numba's TBB threading layer links oneTBB (libtbb.so.12).
        numba = prev.numba.overrideAttrs (old: {
          buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.tbb ];
        });
        nvidia-cufile-cu12 = cuda'.nvidia-cufile-cu12.overrideAttrs (old: {
          buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.rdma-core ];
        });
        soundfile = soundfileWithLibsndfile prev;
      };
  };

  # The model path the talker is given, made safe for transformers' remote
  # code: MiniCPM-o loads its configuration and model classes with
  # trust_remote_code, and for a local directory transformers names the
  # dynamic module after the directory's basename, unchanged
  # (transformers/dynamic_module_utils.py, get_cached_module_file:
  # `submodule = os.path.basename(pretrained_model_name_or_path)`). The node's
  # models directory names a model by its catalog id, such as
  # `minicpm-o-4.5`, and the dot makes the module
  # `transformers_modules.minicpm-o-4.5`, whose relative imports then fail
  # ("No module named 'transformers_modules.minicpm-o-4'"; IN3 window B,
  # 2026-11-29). A directory whose basename has a dot is linked under a
  # dot-free name in $TMPDIR, and that link is printed; any other path is
  # printed unchanged. Plain shell with absolute tool paths: the image has no
  # shell utilities on PATH.
  ah-voice-talker-model-path = pkgs.writeScript "ah-voice-talker-model-path" ''
    #!${pkgs.runtimeShell}
    set -eu
    path=$1
    base=''${path%/}
    base=''${base##*/}
    case $base in
      *.*) ;;
      *) printf '%s\n' "$path"; exit 0 ;;
    esac
    links=''${TMPDIR:-/tmp}/ah-voice-talker-models
    ${pkgs.coreutils}/bin/mkdir -p "$links"
    link=$links/$(printf '%s' "$base" | ${pkgs.coreutils}/bin/tr . _)
    ${pkgs.coreutils}/bin/ln -sfn "$path" "$link"
    printf '%s\n' "$link"
  '';

  # The talker's server and its MiniCPM-o backend, unchanged from
  # PoC/voice-mode/talker (the files its GPU Dockerfile copies), run as that
  # image runs them; ffmpeg is on PATH as the image's apt package puts it.
  # The launcher rewrites only the --model path (see
  # ah-voice-talker-model-path); the talker's own sources stay as they are.
  ah-voice-talker = pkgs.runCommand "ah-voice-talker" { } ''
    mkdir -p $out/share/voice-talker $out/bin
    cp ${../PoC/voice-mode/talker/server.py} $out/share/voice-talker/server.py
    cp ${../PoC/voice-mode/talker/onset.py} $out/share/voice-talker/onset.py
    cp ${../PoC/voice-mode/talker/minicpm.py} $out/share/voice-talker/minicpm.py
    cat > $out/bin/ah-voice-talker <<EOF
    #!${pkgs.runtimeShell}
    set -eu
    export PATH=${lib.makeBinPath [ pkgs.ffmpeg_6-headless ]}:\$PATH
    export PYTHONUNBUFFERED=1 HF_HUB_DISABLE_TELEMETRY=1
    # rebuild the arguments with a remote-code-safe --model path
    n=\$#
    while [ \$n -gt 0 ]; do
      a=\$1; shift; n=\$((n - 1))
      case \$a in
        --model)
          if [ \$n -gt 0 ]; then
            m=\$(${ah-voice-talker-model-path} "\$1"); shift; n=\$((n - 1))
            set -- "\$@" --model "\$m"
          else
            set -- "\$@" --model
          fi ;;
        --model=*) set -- "\$@" "--model=\$(${ah-voice-talker-model-path} "\''${a#--model=}")" ;;
        *) set -- "\$@" "\$a" ;;
      esac
    done
    exec ${talker-env}/bin/python $out/share/voice-talker/server.py "\$@"
    EOF
    chmod +x $out/bin/ah-voice-talker
  '';

  # The NVIDIA files the voice engines may carry (Q24 (a)): every shared
  # library under an `nvidia/` wheel directory or Triton's NVIDIA backend
  # must be one of these. Attachment A of the CUDA EULA lists the CUDA ones;
  # the cuDNN and cuSPARSELt supplements make their runtime .so files
  # distributable; NCCL (BSD-3-Clause) and NVTX (Apache-2.0) are open source.
  voiceNvidiaAllowed = [
    "libcudart"
    "libcufft"
    "libcufftw"
    "libcublas"
    "libcublasLt"
    "libnvblas"
    "libcusparse"
    "libcusolver"
    "libcurand"
    "libnvrtc"
    "libnvrtc-builtins"
    "libnvrtc.alt"
    "libnvrtc-builtins.alt"
    "libnvJitLink"
    "libcupti"
    "libnvToolsExt"
    "libcufile"
    "libcufile_rdma"
    "libnvvm"
    "libcudnn"
    "libcudnn_adv"
    "libcudnn_cnn"
    "libcudnn_engines_precompiled"
    "libcudnn_engines_runtime_compiled"
    "libcudnn_graph"
    "libcudnn_heuristic"
    "libcudnn_ops"
    "libcusparseLt"
    "libnccl"
    "libnvjpeg"
  ];

  # Refuses, in every store path of a closure, an NVIDIA file outside the
  # approved list: under an `nvidia/` wheel directory or Triton's NVIDIA
  # backend only the allowed shared libraries, Python files, licence texts
  # and libdevice (Attachment A) may appear; NVIDIA tools are refused
  # anywhere, and so is nixpkgs' CUDA, which the voice engines no longer use.
  voiceClosureCheck =
    pkgs.writers.writePython3 "voice-nvidia-closure-check"
      {
        flakeIgnore = [ "E501" ];
      }
      ''
        import os
        import re
        import sys

        allowed = set(sys.argv[2].split(","))
        tools = {"ptxas", "cuobjdump", "nvdisasm", "nvcc", "fatbinary", "nvlink", "nvprune", "cudafe++"}
        # Python and licence files, libdevice (Attachment A) and Triton's own
        # (MIT) driver source.
        harmless = re.compile(r".*\.(py|pyc|pyi|typed|txt|md|json|bc|c)$|^(License|LICENSE|NOTICE)")
        # A library auditwheel vendored into another wheel's `<pkg>.libs/`, such
        # as ctranslate2's cuDNN or torchvision's cudart, carries a hash.
        vendored_nvidia = re.compile(r"^lib(cu|nv|nccl)")
        hashed = re.compile(r"[-.][0-9a-f]{8}$")
        bad = []
        for path in open(os.path.join(sys.argv[1], "store-paths")).read().split():
            name = os.path.basename(path)
            if re.search(r"-cuda\d+\.\d+-|-cuda_cccl-|-cuda_nvcc-", name):
                bad.append(f"nixpkgs CUDA package: {path}")
            for root, _, files in os.walk(path):
                nvidia = "/site-packages/nvidia/" in root + "/" or "/triton/backends/nvidia" in root
                vendor_dir = root.endswith(".libs")
                for f in files:
                    full = os.path.join(root, f)
                    if f in tools:
                        bad.append(f"NVIDIA tool: {full}")
                    elif (nvidia and not harmless.match(f)) or (vendor_dir and vendored_nvidia.match(f)):
                        stem = hashed.sub("", f.split(".so")[0]) if ".so" in f else None
                        if stem not in allowed:
                            bad.append(f"not on the approved list: {full}")
        for line in bad:
            print("refused", line)
        sys.exit(1 if bad else 0)
      '';

  # Per-wheel licence texts and a CycloneDX 1.5 SBOM of the NVIDIA wheels
  # in a closure (Q24 (a)): /usr/share/licenses/nvidia/<wheel>/ and
  # /usr/share/licenses/nvidia/nvidia-components.cdx.json.
  voiceNoticesScript =
    pkgs.writers.writePython3 "voice-nvidia-notices"
      {
        flakeIgnore = [ "E501" ];
      }
      ''
        import glob
        import json
        import os
        import re
        import shutil
        import sys

        closure, out, image = sys.argv[1], sys.argv[2], sys.argv[3]
        base = os.path.join(out, "usr/share/licenses/nvidia")
        os.makedirs(base)
        components = []
        for path in sorted(open(os.path.join(closure, "store-paths")).read().split()):
            name = os.path.basename(path).split("-", 1)[1]
            if not (name.startswith("nvidia-") or name.startswith("triton-")):
                continue
            sp = glob.glob(os.path.join(path, "lib/python*/site-packages"))
            if not sp:
                continue
            meta = glob.glob(os.path.join(sp[0], "*.dist-info/METADATA"))
            fields = {}
            for line in open(meta[0], errors="replace") if meta else []:
                if not line.strip():
                    break
                key, _, value = line.partition(":")
                fields.setdefault(key, value.strip())
            dest = os.path.join(base, name)
            os.makedirs(dest)
            texts = [f for f in glob.glob(os.path.join(sp[0], "**/*"), recursive=True)
                     if os.path.isfile(f) and os.path.basename(f).upper().startswith(("LICENSE", "LICENCE", "NOTICE"))]
            for f in texts:
                shutil.copy(f, os.path.join(dest, os.path.relpath(f, sp[0]).replace("/", "__")))
            libs = sorted({os.path.basename(f) for f in glob.glob(os.path.join(sp[0], "**/*.so*"), recursive=True)})
            components.append({
                "type": "library",
                "name": fields.get("Name", name),
                "version": fields.get("Version", ""),
                "supplier": {"name": "NVIDIA Corporation" if name.startswith("nvidia-") else fields.get("Author", "")},
                "licenses": [{"license": {"name": fields.get("License-Expression") or fields.get("License") or "see licence texts"}}],
                "properties": [{"name": "agent-harbor:file", "value": lib} for lib in libs],
            })
        # NVIDIA libraries auditwheel vendored into other wheels.
        vendored_licence = {"libcudnn": "cuDNN Supplement to the NVIDIA SDK License Agreement"}
        for path in sorted(open(os.path.join(closure, "store-paths")).read().split()):
            owner = os.path.basename(path).split("-", 1)[1]
            for lib in sorted(glob.glob(os.path.join(path, "lib/python*/site-packages/*.libs/lib*.so*"))):
                f = os.path.basename(lib)
                # A virtual environment only links (file or directory) to the
                # wheel that carries the library.
                if not os.path.realpath(lib).startswith(path + "/") or not re.match(r"^lib(cu|nv|nccl)", f):
                    continue
                stem = re.sub(r"[-.][0-9a-f]{8}$", "", f.split(".so")[0])
                components.append({
                    "type": "library",
                    "name": stem,
                    "version": f.split(".so.", 1)[1] if ".so." in f else "",
                    "supplier": {"name": "NVIDIA Corporation"},
                    "licenses": [{"license": {"name": vendored_licence.get(stem, "NVIDIA CUDA Toolkit End User License Agreement")}}],
                    "properties": [{"name": "agent-harbor:file", "value": f}, {"name": "agent-harbor:vendored-in", "value": owner}],
                })
        json.dump({
            "bomFormat": "CycloneDX",
            "specVersion": "1.5",
            "version": 1,
            "metadata": {"component": {"type": "container", "name": "ghcr.io/agent-harbor/inference-node", "version": image}},
            "components": components,
        }, open(os.path.join(base, "nvidia-components.cdx.json"), "w"), indent=1)
        with open(os.path.join(base, "NOTICE"), "w") as f:
            f.write("This image contains NVIDIA libraries from PyTorch's nvidia-* wheels and Triton,\n"
                    "redistributed under the licence texts in the directory named after each\n"
                    "wheel, and listed in nvidia-components.cdx.json. Only their runtime\n"
                    "libraries are included.\n")
      '';

  voiceEngines = [
    ah-voice-talker
    ah-speaches
    ah-kokoro-fastapi
  ];

  voice-nvidia-notices =
    imageVersion:
    pkgs.runCommand "inference-node-voice-nvidia-notices"
      { closure = pkgs.closureInfo { rootPaths = voiceEngines; }; }
      ''
        ${voiceNoticesScript} "$closure" "$out" ${lib.escapeShellArg imageVersion}
      '';

  voice-closure-check =
    pkgs.runCommand "inference-node-voice-closure-check"
      {
        image = pkgs.closureInfo { rootPaths = voiceEngines; };
        # The CUDA runtime wheel as NVIDIA publishes it (with its headers),
        # which the check must refuse, so a check that passes everything
        # cannot pass silently.
        fixture = pkgs.closureInfo {
          rootPaths = [ talker-env.pythonSet.nvidia-cuda-runtime-cu12-unstripped ];
        };
      }
      ''
        allowed=${lib.concatStringsSep "," voiceNvidiaAllowed}
        if ${voiceClosureCheck} "$fixture" "$allowed" > fixture.log; then
          echo "the check accepted the unstripped CUDA runtime wheel" >&2
          exit 1
        fi
        grep -q 'not on the approved list: .*\.h$' fixture.log
        ${voiceClosureCheck} "$image" "$allowed"
        echo ok > $out
      '';

  # A GPU-less check of the three environments: every shared library in
  # each resolves except the driver's libcuda.so.1, and each engine's app or
  # backend imports the way its launcher runs it. A wheel whose override is
  # missing fails here rather than in a GPU window.
  voice-engines-check =
    pkgs.runCommand "inference-node-voice-engines-check"
      {
        nativeBuildInputs = [ pkgs.glibc.bin ];
      }
      ''
        export HOME=$TMPDIR
        unresolved=0
        for env in ${speaches-env} ${kokoro-env} ${talker-env}; do
          while IFS= read -r so; do
            missing=$(ldd "$so" 2>/dev/null | grep 'not found' | grep -v 'libcuda\.so\.1' || true)
            if [ -n "$missing" ]; then
              echo "$so: $missing"; unresolved=1
            fi
          done < <(find -L $env/${python.sitePackages} -name '*.so*' -type f)
        done
        [ $unresolved = 0 ] || { echo "unresolved libraries above" >&2; exit 1; }

        # libcudart dlopens the driver's libcuda.so.1 through its own
        # RUNPATH, which must name the driver directories (window A of IN3's
        # smoke run found torch on CPU without them).
        for env in ${kokoro-env} ${talker-env} ${speaches-env}; do
          cudart=$(find -L $env/${python.sitePackages} -name 'libcudart.so*' -type f | head -1)
          if [ -z "$cudart" ]; then
            # Speaches' environment links the talker's CUDA wheels; check the
            # library that loads them.
            cudart=$(find -L $env/${python.sitePackages}/ctranslate2.libs -name 'libctranslate2*.so*' -type f | head -1)
          fi
          for d in ${lib.concatStringsSep " " driverLibDirs}; do
            ${pkgs.patchelf}/bin/patchelf --print-rpath "$cudart" | tr ':' '\n' | grep -qx "$d" \
              || { echo "$cudart: RUNPATH lacks $d" >&2; exit 1; }
          done
        done

        # cuDNN loads its sub-libraries (libcudnn_graph.so.9, ...) by name
        # when first called; cudnnGetVersion is such a call and needs no GPU
        # (window A of IN3's second smoke run found it failing).
        for env in ${kokoro-env} ${talker-env} ${speaches-env}; do
          for so in $(find -L $env/${python.sitePackages} \( -name 'libcudnn.so.9' -o -name 'libcudnn-*.so.9*' \) -type f); do
            ${talker-env}/bin/python -c 'import ctypes, sys; v = ctypes.CDLL(sys.argv[1]).cudnnGetVersion(); assert v > 0, v; print(sys.argv[1], v)' "$so"
          done
        done

        # The launchers run in an image with no shell utilities on PATH.
        for launcher in ${ah-kokoro-fastapi}/bin/ah-kokoro-fastapi ${ah-speaches}/bin/ah-speaches ${ah-voice-talker}/bin/ah-voice-talker; do
          if ! err=$(env -i HOME=$TMPDIR TMPDIR=$TMPDIR "$launcher" --help 2>&1 > /dev/null) \
            || echo "$err" | grep -q 'command not found'; then
            echo "$launcher fails with an empty environment: $err" >&2; exit 1
          fi
        done

        (cd ${ah-speaches}/share/speaches && ENABLE_UI=false ${speaches-env}/bin/python -c '
        import ctranslate2, onnxruntime, soundfile, sounddevice
        from speaches.main import create_app
        create_app()
        ')
        (cd ${ah-kokoro-fastapi}/share/kokoro-fastapi \
          && PYTHONPATH=$PWD:$PWD/api ${kokoro-env}/bin/python -c '
        import torch, soundfile
        import api.src.main
        ')
        (cd ${ah-voice-talker}/share/voice-talker && ${talker-env}/bin/python -c '
        import torch, torchaudio, transformers, soundfile, librosa, minicpmo
        import minicpm
        ')

        # A remote-code model in a directory named like a catalog id with a
        # dot (minicpm-o-4.5) loads through the talker's model path, and fails
        # without it: the IN3 window B failure, with transformers' own loader.
        rc=$TMPDIR/remote-code/m-4.5
        mkdir -p $rc
        echo '{"model_type": "rctest", "auto_map": {"AutoConfig": "configuration_rc.RcConfig"}}' > $rc/config.json
        printf '%s\n' 'from transformers import PretrainedConfig' 'from .helper_rc import VALUE' \
          'class RcConfig(PretrainedConfig):' '    model_type = "rctest"' > $rc/configuration_rc.py
        echo 'VALUE = 1' > $rc/helper_rc.py
        load_rc() {
          env -i HOME=$TMPDIR TMPDIR=$TMPDIR HF_HUB_OFFLINE=1 HF_MODULES_CACHE=$TMPDIR/hf-modules-$2 \
            ${talker-env}/bin/python -c '
        import sys
        from transformers import AutoConfig
        AutoConfig.from_pretrained(sys.argv[1], trust_remote_code=True)
        ' "$1"
        }
        if load_rc $rc direct 2>/dev/null; then
          echo "the remote-code fixture loads from a dotted directory: it no longer reproduces the failure" >&2; exit 1
        fi
        safe=$(env -i TMPDIR=$TMPDIR ${ah-voice-talker-model-path} $rc)
        [ "''${safe##*/}" = m-4_5 ] || { echo "unexpected talker model path: $safe" >&2; exit 1; }
        load_rc "$safe" safe
        [ "$(env -i TMPDIR=$TMPDIR ${ah-voice-talker-model-path} /m/plain-model)" = /m/plain-model ]
        echo ok > $out
      '';

  # The vLLM engine's environment (nix/inference-node/vllm-env; IN-AREQ12,
  # the operator's Q29: llama.cpp, vLLM and SGLang behind the node, each GPU
  # class's default chosen by measurement).
  # The overrides of a CUDA 13 PyTorch stack (vLLM's and SGLang's): many
  # wheels built against torch, NCCL or TVM-FFI, each linked to the library
  # directories of every direct dependency and of torch's CUDA wheels; the
  # specific cases are commented where they are fixed.
  cuda13StackOverrides =
    final: prev:
    let
      cuda' = cudaWheelFixupsWith { strip = false; } final prev;
      depNames = depNamesIn prev;
      # vLLM's stack has many more wheels built against torch, NCCL or
      # TVM-FFI than the voice engines; each gets the library directories
      # of every direct dependency (and of torch's CUDA wheels).
      # Some of them link torch or NCCL without declaring it
      # (torchaudio, torchcodec, nccl-extensions), so torch, its CUDA
      # wheels and NCCL are always searched.
      implicit = [
        "torch"
        "nvidia-nccl-cu13"
        "nvidia-nvshmem-cu13"
      ];
      withDepLibs =
        name:
        let
          pkg = prev.${name};
          direct = depNames pkg ++ implicit;
          names = lib.unique (direct ++ depNames prev.torch);
          deps = map (d: final.${d}) (lib.filter (d: final ? ${d}) names);
        in
        stripToRedistributable (
          pkg.overrideAttrs (old: {
            preFixup =
              (old.preFixup or "")
              + lib.concatMapStrings (d: ''
                for l in ${d}/${python.sitePackages}/*/lib ${d}/${python.sitePackages}/nvidia/*/lib; do
                  if [ -d "$l" ]; then
                    addAutoPatchelfSearchPath "$l"
                    appendRunpaths="''${appendRunpaths:-} $l"
                  fi
                done
              '') deps;
            appendRunpaths = (old.appendRunpaths or [ ]) ++ [ "$ORIGIN" ] ++ driverLibDirs;
            autoPatchelfIgnoreMissingDeps = (old.autoPatchelfIgnoreMissingDeps or [ ]) ++ [ "libcuda.so.1" ];
          })
        );
      torchUsers = lib.filter (n: prev ? ${n}) [
        "torchaudio"
        "torchcodec"
        "humming-kernels"
        "nccl-extensions"
        "xgrammar"
        "tilelang"
        "torch-c-dlpack-ext"
        "pynvvideocodec"
        # SGLang's own kernels.
        "sglang"
        "sglang-kernel"
        "sgl-deep-gemm"
        "sgl-deep-ep"
        "sgl-flash-mla"
        "torch-memory-saver"
      ];
      fixed = lib.genAttrs torchUsers withDepLibs;
      rdma = old: { buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.rdma-core ]; };
    in
    cuda'
    // fixed
    // lib.optionalAttrs (prev ? nvidia-cufile) {
      nvidia-cufile = cuda'.nvidia-cufile.overrideAttrs rdma;
    }
    // lib.optionalAttrs (prev ? nvidia-nvshmem-cu13) {
      # NVSHMEM's bootstrap and transport plugins for MPI, OpenSHMEM, PMIx,
      # UCX and libfabric are loaded only when a multi-node job asks for
      # them; the node runs on one host, so they stay unresolved.
      nvidia-nvshmem-cu13 = cuda'.nvidia-nvshmem-cu13.overrideAttrs (old: {
        buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.rdma-core ];
        autoPatchelfIgnoreMissingDeps = (old.autoPatchelfIgnoreMissingDeps or [ ]) ++ [
          "libfabric.so.1"
          "libmpi.so.40"
          "liboshmem.so.40"
          "libpmix.so.2"
          "libucp.so.0"
          "libucs.so.0"
        ];
      });
    }
    // lib.optionalAttrs (prev ? torchcodec) {
      # torchcodec ships its core for several FFmpeg majors and loads the
      # one the host has; only the FFmpeg 7 one is kept, linked to nixpkgs'.
      torchcodec = fixed.torchcodec.overrideAttrs (old: {
        buildInputs = (old.buildInputs or [ ]) ++ [
          (lib.getLib pkgs.ffmpeg_7-headless)
          (lib.getLib pkgs.libheif)
        ];
        postInstall = (old.postInstall or "") + ''
          for f in $(find $out -name '*.so*' -type f); do
            needed=$(${pkgs.patchelf}/bin/patchelf --print-needed "$f" 2>/dev/null || true)
            if echo "$needed" | grep -qE '^libavcodec\.so\.[0-9]+$' && ! echo "$needed" | grep -qx 'libavcodec.so.61'; then
              echo "removing $f (an FFmpeg major other than 7)"; rm "$f"
            fi
          done
        '';
      });
    }
    // lib.optionalAttrs (prev ? torch-c-dlpack-ext) {
      # Both it and FlashInfer ship a stray top-level `build_backend.py`
      # (a packaging leftover), which collides in the environment.
      torch-c-dlpack-ext = fixed.torch-c-dlpack-ext.overrideAttrs (old: {
        postInstall = (old.postInstall or "") + ''
          rm -f $out/${python.sitePackages}/build_backend.py
        '';
      });
    }
    // lib.optionalAttrs (prev ? tilelang) {
      # TileLang uses z3 only to compile its own kernels, which vLLM uses
      # on Hopper and later; nixpkgs' z3 is 4.16, not the 4.15 it links.
      tilelang = fixed.tilelang.overrideAttrs (old: {
        autoPatchelfIgnoreMissingDeps = (old.autoPatchelfIgnoreMissingDeps or [ ]) ++ [ "libz3.so.4.15" ];
      });
    }
    // lib.optionalAttrs (prev ? torch-memory-saver) {
      # It ships a hook library for CUDA 12 and one for CUDA 13 and loads the
      # one matching torch; the CUDA 12 one stays unresolved.
      torch-memory-saver = fixed.torch-memory-saver.overrideAttrs (old: {
        autoPatchelfIgnoreMissingDeps = (old.autoPatchelfIgnoreMissingDeps or [ ]) ++ [ "libcudart.so.12" ];
      });
    }
    // lib.optionalAttrs (prev ? sglang) {
      # SGLang 0.5.23's AWQ configs quantize a fused layer (qkv_proj,
      # gate_up_proj, in_proj_qkvz) even when the checkpoint keeps all of its
      # projections unquantized, so those weights never load (agent-harbor
      # issue 2026-11-30, "SGLang 0.5.23's AWQ path quantizes the layers the
      # Qwen3.6 AWQ checkpoint keeps unquantized"). Upstream fixed it after
      # 0.5.23 (sgl-project/sglang#52304); this is that commit backported,
      # dropped when the pinned release has it. llm-engines-check runs
      # sglang-patches/check_awq_skips.py against it.
      sglang = fixed.sglang.overrideAttrs (old: {
        postInstall = (old.postInstall or "") + ''
          patch -p1 -d $out/${python.sitePackages} < ${./inference-node/sglang-patches/sglang-52304-awq-fused-shards.patch}
        '';
      });
    }
    // lib.optionalAttrs (prev ? soundfile) {
      soundfile = soundfileWithLibsndfile prev;
    }
    // lib.optionalAttrs (prev ? numba) {
      numba = prev.numba.overrideAttrs (old: {
        buildInputs = (old.buildInputs or [ ]) ++ [ pkgs.tbb ];
      });
    };

  vllm-env = mkUvEnv {
    name = "vllm-env";
    src = ./inference-node/vllm-env;
    deps = {
      ah-vllm-env = [ ];
    };
    overrides = cuda13StackOverrides;
  };

  # The SGLang engine's environment (nix/inference-node/sglang-env; the same
  # CUDA 13 PyTorch stack as vLLM's).
  sglang-env = mkUvEnv {
    name = "sglang-env";
    src = ./inference-node/sglang-env;
    deps = {
      ah-sglang-env = [ ];
    };
    overrides = cuda13StackOverrides;
  };

  # The NVIDIA management library for vLLM and SGLang, sourced by their
  # launchers. Both detect the GPU through pynvml (nvidia-ml-py), which loads
  # `libnvidia-ml.so.1` by bare name with ctypes
  # (https://github.com/NVIDIA/nvidia-ml-py, pynvml.py, _LoadNvmlLibrary), so
  # a RUNPATH cannot reach it, and NixOS keeps it in /run/opengl-driver/lib,
  # outside the default search path. Without it vLLM fails at start with
  # "Failed to infer device type" (IN11's window on gpu-server-001,
  # 2026-11-29). The first driver directory that holds the library gets it
  # linked into a private directory, and only that directory goes first on
  # LD_LIBRARY_PATH: putting a whole driver directory there would let a
  # host's /usr/lib/x86_64-linux-gnu (its libc, libstdc++) override the
  # store's libraries. AH_DRIVER_LIB_DIRS replaces the searched directories,
  # for tests. No library found leaves the environment as it was.
  driverNvml = pkgs.writeText "ah-driver-nvml.sh" ''
    ah_links=''${TMPDIR:-/tmp}/ah-driver-nvml
    ah_linked=
    # Each library from the first driver directory that holds it. Kernels
    # that Triton and SGLang build at run time link libcuda.so.1 but carry no
    # RUNPATH, so it must be on the search path too; vLLM's workers failed to
    # load Triton's launcher module without it.
    for ah_lib in libnvidia-ml.so.1 libcuda.so.1; do
      for ah_d in ''${AH_DRIVER_LIB_DIRS:-${lib.concatStringsSep " " driverLibDirs}}; do
        if [ -e "$ah_d/$ah_lib" ]; then
          ${pkgs.coreutils}/bin/mkdir -p "$ah_links"
          ${pkgs.coreutils}/bin/ln -sfn "$ah_d/$ah_lib" "$ah_links/$ah_lib"
          ah_linked=1
          # Triton finds libcuda with `/sbin/ldconfig -p` unless
          # TRITON_LIBCUDA_PATH names its directory
          # (triton/backends/nvidia/driver.py, libcuda_dirs), and NixOS has
          # no /sbin/ldconfig: vLLM's workers failed with "No such file or
          # directory: '/sbin/ldconfig'" (IN11's follow-up window on
          # gpu-server-001, 2026-11-29).
          if [ "$ah_lib" = libcuda.so.1 ] && [ -z "''${TRITON_LIBCUDA_PATH:-}" ]; then
            export TRITON_LIBCUDA_PATH="$ah_d"
          fi
          break
        fi
      done
    done
    if [ -n "$ah_linked" ]; then
      export LD_LIBRARY_PATH="$ah_links''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    fi
    unset ah_d ah_lib ah_links ah_linked
  '';

  # SGLang compiles some kernels when it loads a model (the AWQ Marlin repack
  # among them, with its own ninja builder under sglang/kernels/jit), so it
  # needs a CUDA toolkit at run time: nvcc, the runtime headers, CCCL, the
  # libcuda link stub and a host C++ compiler nvcc supports. The wheels carry
  # nvcc and CCCL but not the runtime headers or the stub, so the toolkit is
  # nixpkgs' CUDA 13.2, the major version of the PyTorch cu130 wheels, joined
  # into the layout SGLang's toolchain resolves (CUDA_HOME with bin/, include/,
  # lib64/ and lib64/stubs/; sglang/kernels/jit/utils/compile/toolchain.py).
  # Found by IN11's window on gpu-server-001, 2026-11-29: SGLang failed at
  # model load with "No such file or directory: 'ninja'". This is our hosts'
  # toolchain; public images fetch theirs on first start instead (Q36 (b)).
  jitCuda = cudaPkgs.cudaPackages_13_2;
  jitCudaHome = pkgs.symlinkJoin {
    name = "inference-node-jit-cuda-home-${jitCuda.cudaMajorMinorVersion}";
    paths = with jitCuda; [
      cuda_nvcc
      cuda_cudart
      cuda_cccl
      cuda_crt
      libnvvm
    ];
    postBuild = ''
      [ -e $out/lib64 ] || ln -s lib $out/lib64
      for f in bin/nvcc include/cuda_runtime.h lib64/libcudart.so lib64/stubs/libcuda.so; do
        [ -e $out/$f ] || { echo "the JIT CUDA toolkit lacks $f" >&2; exit 1; }
      done
    '';
  };
  jitHostCc = jitCuda.backendStdenv.cc;

  # Sourced by ah-sglang and ah-vllm: points their run-time kernel builds at
  # jitCudaHome, the host compiler nvcc supports, and ninja. SGLang's JIT reads
  # CUDA_HOME and CXX; Triton builds its launcher module with CC ("Failed to
  # find C compiler" otherwise), and FlashInfer's JIT reads CUDA_HOME.
  cudaJitEnv = pkgs.writeText "ah-cuda-jit-env.sh" ''
    export CUDA_HOME=${jitCudaHome}
    export CC=${jitHostCc}/bin/cc
    export CXX=${jitHostCc}/bin/c++
    # nixpkgs' nvcc.profile names only nvcc's and CCCL's include directories
    # (the runtime headers normally come from build-time setup hooks), so
    # every nvcc call also searches the joined toolkit's include directory
    # (NVCC_PREPEND_FLAGS: https://docs.nvidia.com/cuda/cuda-compiler-driver-nvcc/#nvcc-environment-variables).
    export NVCC_PREPEND_FLAGS="-I${jitCudaHome}/include''${NVCC_PREPEND_FLAGS:+ $NVCC_PREPEND_FLAGS}"
    export PATH=${
      lib.makeBinPath [
        pkgs.ninja
        jitHostCc
        jitCudaHome
      ]
    }''${PATH:+:$PATH}
  '';

  # The check for cudaJitEnv: with exactly what the launcher sources, SGLang's
  # toolchain resolves to jitCudaHome and the host compiler, ninja runs, and
  # the two steps of SGLang's own build rules (compile_cuda, then the link)
  # compile a CUDA kernel for the RTX 3090s' sm_86 and link it against
  # libcudart, without a GPU. ninja itself runs each step through /bin/sh,
  # which the build sandbox lacks and NixOS hosts have, so here the steps run
  # directly; an image needs a /bin/sh for SGLang's JIT (Q36 (b)'s fetch).
  sglang-jit-check = pkgs.runCommand "inference-node-sglang-jit-check" { } ''
    export HOME=$TMPDIR
    work=$TMPDIR/jit; mkdir -p $work; cd $work
    cat > k.cu <<'EOF'
    #include <cuda_runtime.h>
    __global__ void add_one(int *x) { x[threadIdx.x] += 1; }
    extern "C" int launch(int *x) { add_one<<<1, 32>>>(x); return (int) cudaGetLastError(); }
    EOF
    env -i HOME=$TMPDIR TMPDIR=$TMPDIR ${pkgs.runtimeShell} -c '
      . ${cudaJitEnv}
      ninja --version
      nvcc -ccbin "$CXX" -std=c++17 -arch=sm_86 -Xcompiler -fPIC -c k.cu -o k.o
      "$CXX" -shared k.o -L"$CUDA_HOME/lib64" -lcudart -o k.so
    '
    [ -s k.so ] || { echo "the JIT toolchain built no module" >&2; exit 1; }
    env -i HOME=$TMPDIR TMPDIR=$TMPDIR ${pkgs.runtimeShell} -c ". ${cudaJitEnv}; ${sglang-env}/bin/python -I -c '
    from sglang.kernels.jit.utils.compile import toolchain
    home = toolchain.cuda_home()
    assert home == \"${jitCudaHome}\", home
    print(\"cuda_home\", home, \"compilers\", toolchain.compilers())
    '"

    # Triton (vLLM's) builds its CUDA launcher module with CC, its bundled
    # cuda.h and libcuda; here libcuda is the toolkit's link stub, named
    # libcuda.so.1 as on a host. It failed with no compiler, and then on a
    # cuda.h the licence stripping had removed from the LLM environments.
    mkdir -p $TMPDIR/driver
    ln -s ${jitCudaHome}/lib64/stubs/libcuda.so $TMPDIR/driver/libcuda.so.1
    env -i HOME=$TMPDIR TMPDIR=$TMPDIR TRITON_CACHE_DIR=$TMPDIR/triton-cache AH_DRIVER_LIB_DIRS=$TMPDIR/driver \
      ${pkgs.runtimeShell} -c ". ${driverNvml}; . ${cudaJitEnv}; ${vllm-env}/bin/python -I -c '
    from triton.backends.nvidia.driver import CudaUtils
    CudaUtils()
    print(\"triton launcher module built\")
    '"

    # And Triton compiles a kernel for sm_86 to a cubin with its own ptxas, which
    # the licence stripping had removed from the LLM environments.
    cat > $TMPDIR/triton_kernel.py <<'EOF'
    import triton, triton.language as tl
    from triton.backends.compiler import GPUTarget
    from triton.compiler import ASTSource

    @triton.jit
    def add_one(x_ptr, n, BLOCK: tl.constexpr):
        i = tl.program_id(0) * BLOCK + tl.arange(0, BLOCK)
        m = i < n
        tl.store(x_ptr + i, tl.load(x_ptr + i, mask=m) + 1, mask=m)

    src = ASTSource(fn=add_one, signature={"x_ptr": "*fp32", "n": "i32"}, constexprs={"BLOCK": 128})
    k = triton.compile(src, target=GPUTarget("cuda", 86, 32))
    assert len(k.asm["cubin"]) > 0
    print("triton cubin for sm_86:", len(k.asm["cubin"]), "bytes")
    EOF
    env -i HOME=$TMPDIR TMPDIR=$TMPDIR TRITON_CACHE_DIR=$TMPDIR/triton-cache-2 \
      ${pkgs.runtimeShell} -c ". ${cudaJitEnv}; ${vllm-env}/bin/python -I $TMPDIR/triton_kernel.py"
    echo ok > $out
  '';

  # The check for driverNvml: with a fake driver directory holding a real
  # shared object named libnvidia-ml.so.1, ctypes loads it by bare name after
  # the snippet and not before; the library's other neighbours are not put on
  # the path; and with no driver directory the environment is unchanged.
  driver-nvml-check =
    pkgs.runCommand "inference-node-driver-nvml-check"
      {
        nativeBuildInputs = [
          pkgs.stdenv.cc
          python
        ];
      }
      ''
        drv=$TMPDIR/fake-driver
        mkdir -p $drv
        echo 'int nvmlInit_v2(void) { return 0; }' > nvml.c
        cc -shared -fPIC -o $drv/libnvidia-ml.so.1 nvml.c
        cp $drv/libnvidia-ml.so.1 $drv/libneighbour.so.1
        load='import ctypes, sys; ctypes.CDLL(sys.argv[1])'

        if env -i TMPDIR=$TMPDIR python -c "$load" libnvidia-ml.so.1 2>/dev/null; then
          echo "the fake libnvidia-ml.so.1 loads without the snippet: the check proves nothing" >&2; exit 1
        fi
        env -i TMPDIR=$TMPDIR AH_DRIVER_LIB_DIRS="/nonexistent $drv" PATH=${python}/bin \
          ${pkgs.runtimeShell} -c ". ${driverNvml}; python -c '$load' libnvidia-ml.so.1"
        if env -i TMPDIR=$TMPDIR AH_DRIVER_LIB_DIRS="$drv" PATH=${python}/bin \
          ${pkgs.runtimeShell} -c ". ${driverNvml}; python -c '$load' libneighbour.so.1" 2>/dev/null; then
          echo "the driver directory's other libraries are on the search path" >&2; exit 1
        fi
        out_env=$(env -i TMPDIR=$TMPDIR AH_DRIVER_LIB_DIRS=/nonexistent ${pkgs.runtimeShell} -c ". ${driverNvml}; echo \"[\''${LD_LIBRARY_PATH-unset}]\"")
        [ "$out_env" = "[unset]" ] || { echo "no driver, yet LD_LIBRARY_PATH is $out_env" >&2; exit 1; }
        cp $drv/libnvidia-ml.so.1 $drv/libcuda.so.1
        triton=$(env -i TMPDIR=$TMPDIR AH_DRIVER_LIB_DIRS="/nonexistent $drv" ${pkgs.runtimeShell} -c ". ${driverNvml}; echo \"[\''${TRITON_LIBCUDA_PATH-unset}]\"")
        [ "$triton" = "[$drv]" ] || { echo "TRITON_LIBCUDA_PATH is $triton, not [$drv]" >&2; exit 1; }
        triton=$(env -i TMPDIR=$TMPDIR AH_DRIVER_LIB_DIRS=/nonexistent ${pkgs.runtimeShell} -c ". ${driverNvml}; echo \"[\''${TRITON_LIBCUDA_PATH-unset}]\"")
        [ "$triton" = "[unset]" ] || { echo "no driver, yet TRITON_LIBCUDA_PATH is $triton" >&2; exit 1; }
        echo ok > $out
      '';

  # The LLM engines' start-up imports, without a GPU: each environment that
  # has soundfile loads libsndfile through it; SGLang's launcher answers
  # --help in an empty environment, which imports its server's modules
  # (they failed to import soundfile's library at start in IN11's window on
  # gpu-server-001, 2026-11-29); vLLM's OpenAI server module imports; and
  # SGLang's AWQ configs keep the AWQ checkpoint's unquantized layers
  # unquantized.
  # vLLM's own CLI resolves its platform before it parses arguments, so its
  # --help needs a GPU and cannot be the check.
  llm-engines-check = pkgs.runCommand "inference-node-llm-engines-check" { } ''
    export HOME=$TMPDIR
    for env in ${vllm-env} ${sglang-env}; do
      if [ -e $env/${python.sitePackages}/soundfile.py ]; then
        env -i HOME=$TMPDIR $env/bin/python -I -c 'import soundfile; print(soundfile.__libsndfile_version__)'
      fi
    done
    if ! err=$(env -i HOME=$TMPDIR TMPDIR=$TMPDIR ${ah-sglang}/bin/ah-sglang --help 2>&1 > /dev/null); then
      echo "ah-sglang --help fails with an empty environment:" >&2
      echo "$err" | tail -20 >&2
      exit 1
    fi
    env -i HOME=$TMPDIR TMPDIR=$TMPDIR ${vllm-env}/bin/python -I -c 'import vllm.entrypoints.openai.api_server'
    # SGLang's AWQ skip decisions for the catalog's AWQ checkpoint (the
    # carried backport of sgl-project/sglang#52304).
    env -i HOME=$TMPDIR TMPDIR=$TMPDIR ${sglang-env}/bin/python -I -W ignore \
      ${./inference-node/sglang-patches/check_awq_skips.py}
    echo ok > $out
  '';

  # vLLM's own CLI (`vllm serve …`, the launch plan in
  # crates/ah-inference-node/src/engines.rs), as the node's `vllm` program.
  ah-vllm = pkgs.runCommand "ah-vllm-${vllm-env.pythonSet.vllm.version}" { } ''
    mkdir -p $out/bin
    cat > $out/bin/ah-vllm <<EOF
    #!${pkgs.runtimeShell}
    set -eu
    . ${driverNvml}
    . ${cudaJitEnv}
    exec ${vllm-env}/bin/vllm "\$@"
    EOF
    chmod +x $out/bin/ah-vllm
  '';

  # SGLang's server (`python -m sglang.launch_server …`, the launch plan in
  # crates/ah-inference-node/src/engines.rs), as the node's `sglang` program.
  ah-sglang = pkgs.runCommand "ah-sglang-${sglang-env.pythonSet.sglang.version}" { } ''
    mkdir -p $out/bin
    cat > $out/bin/ah-sglang <<EOF
    #!${pkgs.runtimeShell}
    set -eu
    . ${driverNvml}
    . ${cudaJitEnv}
    exec ${sglang-env}/bin/python -m sglang.launch_server "\$@"
    EOF
    chmod +x $out/bin/ah-sglang
  '';
in
{
  inherit
    ah-sglang
    ah-vllm
    driver-nvml-check
    llm-engines-check
    sglang-jit-check
    vllm-env
    sglang-env
    voice-engines-check
    voice-nvidia-notices
    voice-closure-check
    speaches-env
    ah-speaches
    kokoro-env
    ah-kokoro-fastapi
    talker-env
    ah-voice-talker
    ;
}
