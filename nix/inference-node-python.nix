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
        if [ -d "$l" ]; then addAutoPatchelfSearchPath "$l"; fi
      done
    '') wheels;

  # Links a binary wheel against the libraries of other wheels and lets the
  # driver library stay unresolved.
  withWheelLibs =
    wheels: pkg:
    pkg.overrideAttrs (old: {
      preFixup = (old.preFixup or "") + wheelLibSearch wheels;
      autoPatchelfIgnoreMissingDeps = (old.autoPatchelfIgnoreMissingDeps or [ ]) ++ [ "libcuda.so.1" ];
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
  cudaWheelFixups =
    final: prev:
    let
      depNames = pkg: lib.attrNames (pkg.passthru.dependencies or { });
      fix =
        name: pkg:
        let
          direct = depNames pkg;
          viaTorch = lib.optionals (lib.elem "torch" direct) (depNames prev.torch);
          deps = map (d: final.${d}) (
            lib.unique (lib.filter (d: lib.hasPrefix "nvidia-" d || d == "torch") (direct ++ viaTorch))
          );
        in
        withWheelLibs deps pkg;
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
      ]
    ) (lib.attrNames prev)) (name: fix name prev.${name});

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
        soundfile = prev.soundfile.overrideAttrs (old: {
          postInstall = (old.postInstall or "") + ''
            substituteInPlace $out/${python.sitePackages}/soundfile.py \
              --replace-fail "_libname = _find_library('sndfile')" \
                             "_libname = '${lib.getLib pkgs.libsndfile}/lib/libsndfile.so'"
          '';
        });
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
        soundfile = prev.soundfile.overrideAttrs (old: {
          postInstall = (old.postInstall or "") + ''
            substituteInPlace $out/${python.sitePackages}/soundfile.py \
              --replace-fail "_libname = _find_library('sndfile')" \
                             "_libname = '${lib.getLib pkgs.libsndfile}/lib/libsndfile.so'"
          '';
        });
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
    cd $out/share/kokoro-fastapi
    export PYTHONPATH=$out/share/kokoro-fastapi:$out/share/kokoro-fastapi/api
    export PHONEMIZER_ESPEAK_LIBRARY=${lib.getLib espeak}/lib/libespeak-ng.so
    export PHONEMIZER_ESPEAK_DATA=${espeak}/share/espeak-ng-data
    export ESPEAK_DATA_PATH=${espeak}/share/espeak-ng-data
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
        soundfile = prev.soundfile.overrideAttrs (old: {
          postInstall = (old.postInstall or "") + ''
            substituteInPlace $out/${python.sitePackages}/soundfile.py \
              --replace-fail "_libname = _find_library('sndfile')" \
                             "_libname = '${lib.getLib pkgs.libsndfile}/lib/libsndfile.so'"
          '';
        });
      };
  };

  # The talker's server and its MiniCPM-o backend, unchanged from
  # PoC/voice-mode/talker (the files its GPU Dockerfile copies), run as that
  # image runs them; ffmpeg is on PATH as the image's apt package puts it.
  ah-voice-talker = pkgs.runCommand "ah-voice-talker" { } ''
    mkdir -p $out/share/voice-talker $out/bin
    cp ${../PoC/voice-mode/talker/server.py} $out/share/voice-talker/server.py
    cp ${../PoC/voice-mode/talker/onset.py} $out/share/voice-talker/onset.py
    cp ${../PoC/voice-mode/talker/minicpm.py} $out/share/voice-talker/minicpm.py
    cat > $out/bin/ah-voice-talker <<EOF
    #!${pkgs.runtimeShell}
    export PATH=${lib.makeBinPath [ pkgs.ffmpeg_6-headless ]}:\$PATH
    export PYTHONUNBUFFERED=1 HF_HUB_DISABLE_TELEMETRY=1
    exec ${talker-env}/bin/python $out/share/voice-talker/server.py "\$@"
    EOF
    chmod +x $out/bin/ah-voice-talker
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
        echo ok > $out
      '';
in
{
  inherit
    voice-engines-check
    speaches-env
    ah-speaches
    kokoro-env
    ah-kokoro-fastapi
    talker-env
    ah-voice-talker
    ;
}
