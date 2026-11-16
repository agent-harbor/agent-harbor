# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Our build of the AppImage type2-runtime, and the electron-builder AppImage
# toolset that carries it.
#
# specs/Packaging.md § "The AppImage runtime and the electron-builder
# toolset" is the contract; the facts it rests on (D1 to D10) are in
# specs/Agent-Harbor-GUI.md § "Our own AppImage runtime (design D)".
#
# The runtime is the small static program at the start of every AppImage: it
# mounts the image's squashfs through FUSE and execs its AppRun. Upstream
# (https://github.com/AppImage/type2-runtime) builds it in an Alpine chroot
# with scripts that download their inputs over the network
# (scripts/common/install-dependencies.sh, src/runtime/Makefile,
# scripts/build-runtime.sh). None of those scripts is run here. Their steps
# are restated below against fixed-hash inputs:
#
#   - libfuse 3.15.0 with upstream's patches/libfuse/mount.c.diff (which
#     takes the fusermount path from $FUSERMOUNT_PROG), as a static library;
#   - squashfuse 0.5.2, statically, with its headers installed the way
#     upstream installs them (every top-level *.h, config.h included);
#   - the runtime itself, linked against those and nixpkgs' static musl
#     zstd, zlib and mimalloc as a static PIE with upstream's
#     data_sections.ld; then stripped, with its debug information kept in
#     the `debug` output, and the magic bytes `AI\x02` written at offset 8.
#
# The source is our fork's commit, which carries exactly two changes on an
# upstream commit, each with its regression test (change 3 of the spec): the
# teardown fix and the extract-and-run cleanup fix. They are the two commits
# offered upstream as two independent pull requests
# (upstream-patches/type2-runtime-*), so the binary we ship is built from the
# commits proposed upstream. The same derivation built from the upstream
# commit underneath is the negative control of the runtime teardown test and
# of the extract-and-run cleanup test (`passthru.unpatched`).
#
# Upstream links with Alpine's zstd, zlib and mimalloc, so our binary is not
# byte-identical to upstream's even without the patch. It is reproducible
# from its own inputs (`nix build --rebuild`).
{
  pkgs,
  lib,
}:
let
  # The upstream commit the fork's branch is based on: AppImage/type2-runtime
  # `main` on 2026-11-16.
  upstreamSource = {
    owner = "AppImage";
    repo = "type2-runtime";
    rev = "fedfad51acc2860b2916a1eef32ba4a500ff31ef";
    hash = "sha256-OSwpZKe+r67kXGaSlYsIYRljmjnsxd7fHul62GwMUrA=";
  };

  # agent-harbor/type2-runtime, branch `agent-harbor-runtime`: upstreamSource
  # plus two commits, each the series of one upstream pull request:
  # a5a04ad5d0ee (ignore termination signals while the FUSE daemon unmounts,
  # upstream-patches/type2-runtime-ignore-termination-signals-during-teardown)
  # and 54e022d9a6a5 (remove the extract-and-run directory when built with
  # musl, upstream-patches/type2-runtime-remove-extract-and-run-directory; the
  # same change as f7c8a55b505c on the branch `remove-extract-and-run-directory`,
  # cut from upstreamSource alone).
  forkSource = {
    owner = "agent-harbor";
    repo = "type2-runtime";
    rev = "54e022d9a6a52f623c66b086e86a8e25e0cc2e6a";
    hash = "sha256-OLsDc931S6o/331pG9X+oFSFW0QEWJ5Lc6M4GE9S6LM=";
  };

  # libfuse and squashfuse exactly as upstream's install-dependencies.sh
  # downloads them, with the SHA-256 it checks.
  libfuseTarball = pkgs.fetchurl {
    url = "https://github.com/libfuse/libfuse/releases/download/fuse-3.15.0/fuse-3.15.0.tar.xz";
    sha256 = "70589cfd5e1cff7ccd6ac91c86c01be340b227285c5e200baa284e401eea2ca0";
  };
  squashfuseTarball = pkgs.fetchurl {
    url = "https://github.com/vasi/squashfuse/archive/0.5.2.tar.gz";
    name = "squashfuse-0.5.2.tar.gz";
    sha256 = "db0238c5981dabbd80ee09ae15387f390091668ca060a7bc38047912491443d3";
  };

  # electron-builder-binaries `appimage@1.0.3`, the asset electron-builder
  # 26.18.1 itself would download for `toolsets.appimage: "1.0.3"` (the same
  # SHA-256 is built into app-builder-lib's out/toolsets/linux.js). Only its
  # `lib/x64` and `lib/arm64` are used.
  appimageToolsetAsset = {
    release = "appimage@1.0.3";
    file = "appimage-tools-runtime-20251108.tar.gz";
    sha256 = "84021a78ee214ae6fd33a2d62a92ba25542dd10bc86bf117a9b2d0bba44e7665";
  };
  appimageToolsetTarball = pkgs.fetchurl {
    url = "https://github.com/electron-userland/electron-builder-binaries/releases/download/${appimageToolsetAsset.release}/${appimageToolsetAsset.file}";
    inherit (appimageToolsetAsset) sha256;
  };

  # The compile line of upstream's src/runtime/Makefile, restated. The build
  # compares it with the Makefile of the source it builds, so an upstream
  # change to the flags fails here instead of being silently dropped.
  makefileCflags = ''-std=gnu99 -Os -D_FILE_OFFSET_BITS=64 -DGIT_COMMIT=\"$(GIT_COMMIT)\" -T data_sections.ld -ffunction-sections -fdata-sections -Wl,--gc-sections -static -Wall -Werror -static-pie'';
  makefileLibs = "-lsquashfuse -lsquashfuse_ll -lzstd -lz -lfuse3 -lmimalloc";

  # electron-builder's architecture names (`runtimes/runtime-<arch>`,
  # `lib/<arch>`) for the two architectures we ship.
  architectures = {
    x86_64 = {
      electronBuilderArch = "x64";
      system = "x86_64-linux";
      elfMachine = "x86-64";
      # The musl cross package set used when the host is the other
      # architecture; its static variant builds the runtime.
      crossPkgs = pkgs.pkgsCross.musl64;
    };
    aarch64 = {
      electronBuilderArch = "arm64";
      system = "aarch64-linux";
      elfMachine = "AArch64";
      crossPkgs = pkgs.pkgsCross.aarch64-multiplatform-musl;
    };
  };

  mkRuntime =
    {
      arch,
      source,
    }:
    let
      archInfo = architectures.${arch};
      native = archInfo.system == pkgs.stdenv.hostPlatform.system;
      # The static musl package set for this architecture, from either host.
      sp = if native then pkgs.pkgsStatic else archInfo.crossPkgs.pkgsStatic;
      src = pkgs.fetchFromGitHub source;
      commitUrl = "https://github.com/${source.owner}/${source.repo}/commit/${source.rev}";

      libfuse = sp.stdenv.mkDerivation {
        pname = "libfuse-static-type2-runtime";
        version = "3.15.0";
        src = libfuseTarball;
        # Upstream's own patch: the runtime hands libfuse the fusermount it
        # found on PATH through $FUSERMOUNT_PROG.
        patches = [ "${src}/patches/libfuse/mount.c.diff" ];
        nativeBuildInputs =
          with pkgs.buildPackages;
          [
            meson
            ninja
            pkg-config
          ]
          # meson.build runs a test program (does getmntent unescape?). When
          # cross-building it runs under the host's emulator, as nixpkgs'
          # fuse3 does, so the answer is the target libc's own.
          ++ lib.optionals (!native) [ archInfo.crossPkgs.buildPackages.mesonEmulatorHook ];
        # Only the library is linked into the runtime. The helper programs
        # (fusermount3, mount.fuse3) would want setuid-root installation,
        # and the examples and tests are not part of it either.
        mesonFlags = [
          "-Ddefault_library=static"
          "-Dutils=false"
          "-Dexamples=false"
          "-Dtests=false"
          "-Duseroot=false"
        ];
      };

      squashfuse = sp.stdenv.mkDerivation {
        pname = "squashfuse-static-type2-runtime";
        version = "0.5.2";
        src = squashfuseTarball;
        nativeBuildInputs = with pkgs.buildPackages; [
          autoconf
          automake
          libtool
          pkg-config
        ];
        buildInputs = [
          libfuse
          sp.zstd
          sp.zlib
        ];
        # upstream: ./autogen.sh; ./configure LDFLAGS="-static"
        preConfigure = "./autogen.sh";
        configureFlags = [ "LDFLAGS=-static" ];
        env.CFLAGS = "-ffunction-sections -fdata-sections -Os";
        # upstream: install -c -m 644 ./*.h '/usr/local/include/squashfuse'.
        # The runtime includes squashfuse's private headers (fuseprivate.h)
        # and its config.h through them.
        postInstall = ''
          install -d "$out/include/squashfuse"
          install -c -m 644 ./*.h "$out/include/squashfuse"
        '';
      };
    in
    # clang, as upstream's Makefile sets (CC = clang): its -Wall -Werror is
    # calibrated against clang, and GCC 15 rejects runtime.c with
    # -Wformat-overflow.
    sp.clangStdenv.mkDerivation {
      pname = "appimage-type2-runtime-${arch}";
      version = "0-unstable-${builtins.substring 0 7 source.rev}";
      inherit src;
      outputs = [
        "out"
        "debug"
      ];
      buildInputs = [
        libfuse
        squashfuse
        sp.zstd
        sp.zlib
        sp.mimalloc
      ];
      # We strip, link the debug file and write the magic bytes ourselves, in
      # upstream's order; nixpkgs' fixup would strip or patch the ELF again
      # after the magic bytes are written.
      dontStrip = true;
      dontPatchELF = true;
      dontPatchShebangs = true;
      # The runtime is a static PIE by construction (-static-pie below).
      hardeningDisable = [ "fortify" ];
      # A static PIE loads nothing, so a RUNPATH would only put build-time
      # store paths into every AppImage: neither the linker wrapper's rpath
      # for the libraries it links (read with its target's suffix; these are
      # cross package sets, even for the host's own architecture) nor
      # stdenv's `-rpath $out/lib`.
      env = {
        "NIX_DONT_SET_RPATH_${sp.clangStdenv.cc.bintools.suffixSalt}" = "1";
        NIX_NO_SELF_RPATH = "1";
      };

      buildPhase = ''
        runHook preBuild
        cd src/runtime

        # The compile line below restates the Makefile's; refuse a source
        # whose Makefile says something else.
        expected_cflags='CFLAGS        = ${makefileCflags}'
        expected_libs='LIBS          = ${makefileLibs}'
        grep -qxF -- "$expected_cflags" Makefile || {
          echo "src/runtime/Makefile CFLAGS changed; update nix/appimage-runtime.nix" >&2
          grep -n '^CFLAGS' Makefile >&2
          exit 1
        }
        grep -qxF -- "$expected_libs" Makefile || {
          echo "src/runtime/Makefile LIBS changed; update nix/appimage-runtime.nix" >&2
          grep -n '^LIBS' Makefile >&2
          exit 1
        }

        # What upstream's CI writes into src/runtime/version before building
        # (.github/workflows/build.yaml): the commit URL, which
        # `--appimage-version` prints.
        printf '%s' '${commitUrl}' > version

        # clang's driver names -lgcc_eh for a -static link. nixpkgs' static
        # musl GCC is built without a shared libgcc, so it ships no
        # libgcc_eh.a: its unwinder (_Unwind_*) is in libgcc.a, which clang
        # links too. An empty archive satisfies the name; runtime.c is C and
        # unwinds nothing.
        mkdir -p ../../no-gcc-eh
        $AR rc ../../no-gcc-eh/libgcc_eh.a

        $CC \
          -L"$PWD/../../no-gcc-eh" \
          -I${squashfuse}/include/squashfuse -I${libfuse}/include/fuse3 \
          -std=gnu99 -Os -D_FILE_OFFSET_BITS=64 \
          -DGIT_COMMIT="\"$(cat version)\"" \
          -T data_sections.ld -ffunction-sections -fdata-sections \
          -Wl,--gc-sections -static -Wall -Werror -static-pie \
          runtime.c ${makefileLibs} -o runtime

        # scripts/build-runtime.sh, from `objcopy --only-keep-debug` on.
        $OBJCOPY --only-keep-debug runtime runtime.debug
        $STRIP --strip-debug --strip-unneeded runtime
        mv runtime runtime-${arch}
        mv runtime.debug runtime-${arch}.debug
        $OBJCOPY --add-gnu-debuglink runtime-${arch}.debug runtime-${arch}
        # The "classic" magic bytes, always after strip and objcopy.
        printf 'AI\002' | dd of=runtime-${arch} bs=1 count=3 seek=8 conv=notrunc
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        install -D -m 755 runtime-${arch} "$out/bin/runtime-${arch}"
        install -D -m 644 runtime-${arch}.debug "$debug/lib/debug/runtime-${arch}.debug"
        runHook postInstall
      '';

      passthru = {
        inherit
          arch
          source
          commitUrl
          libfuse
          squashfuse
          ;
        inherit (archInfo) electronBuilderArch elfMachine system;
        runtimeFile = "bin/runtime-${arch}";
      };

      meta = {
        description = "AppImage type2-runtime (static, musl) built from ${commitUrl}";
        homepage = "https://github.com/AppImage/type2-runtime";
        license = lib.licenses.mit;
        platforms = lib.platforms.linux;
      };
    };

  # One runtime per architecture from the fork's commit, each carrying the
  # same derivation built from the upstream base as `unpatched`.
  mkRuntimePair =
    arch:
    (mkRuntime {
      inherit arch;
      source = forkSource;
    }).overrideAttrs
      (old: {
        passthru = old.passthru // {
          unpatched = mkRuntime {
            inherit arch;
            source = upstreamSource;
          };
        };
      });

  runtimes = {
    x86_64 = mkRuntimePair "x86_64";
    aarch64 = mkRuntimePair "aarch64";
  };

  manifest = {
    schema = "agent-harbor.appimage-toolset.v1";
    electronBuilderToolset = "1.0.3";
    runtimeSource = {
      repository = "https://github.com/${forkSource.owner}/${forkSource.repo}";
      commit = forkSource.rev;
      commitUrl = runtimes.x86_64.commitUrl;
      narHash = forkSource.hash;
      upstreamBase = {
        repository = "https://github.com/${upstreamSource.owner}/${upstreamSource.repo}";
        commit = upstreamSource.rev;
      };
    };
    sources = {
      libfuse = {
        inherit (libfuseTarball) url;
        sha256 = "70589cfd5e1cff7ccd6ac91c86c01be340b227285c5e200baa284e401eea2ca0";
      };
      squashfuse = {
        inherit (squashfuseTarball) url;
        sha256 = "db0238c5981dabbd80ee09ae15387f390091668ca060a7bc38047912491443d3";
      };
    };
    appimageAsset = appimageToolsetAsset;
    # Filled in by the toolset build: { "<electron-builder arch>": { sha256, size } }.
    runtimes = { };
  };

  # The directory APPIMAGE_TOOLS_PATH names (D3). electron-builder 26.18.1
  # requires, for a toolset other than "0.0.0": mksquashfs,
  # desktop-file-validate, runtimes/runtime-<arch> and lib/<arch>.
  toolset = pkgs.stdenvNoCC.mkDerivation {
    pname = "agent-harbor-appimage-toolset";
    version = "1.0.3-${builtins.substring 0 7 forkSource.rev}";
    src = appimageToolsetTarball;
    sourceRoot = ".";
    nativeBuildInputs = [ pkgs.jq ];
    dontBuild = true;
    dontFixup = true;
    passAsFile = [ "manifestTemplate" ];
    manifestTemplate = builtins.toJSON manifest;
    installPhase = ''
      runHook preInstall
      mkdir -p "$out/runtimes" "$out/lib"

      # The host's mksquashfs (gzip and zstd) and desktop-file-validate.
      # electron-builder runs the first; it only checks that the second exists.
      ln -s ${pkgs.squashfsTools}/bin/mksquashfs "$out/mksquashfs"
      ln -s ${pkgs.desktop-file-utils}/bin/desktop-file-validate "$out/desktop-file-validate"

      # The libraries electron-builder copies into usr/lib, unchanged.
      cp -a lib/x64 "$out/lib/x64"
      cp -a lib/arm64 "$out/lib/arm64"

      install -m 755 ${runtimes.x86_64}/${runtimes.x86_64.runtimeFile} "$out/runtimes/runtime-x64"
      install -m 755 ${runtimes.aarch64}/${runtimes.aarch64.runtimeFile} "$out/runtimes/runtime-arm64"

      runtime_entry() {
        jq -n --arg sha256 "$(sha256sum "$1" | cut -d' ' -f1)" \
          --argjson size "$(stat -c %s "$1")" '{sha256: $sha256, size: $size}'
      }
      jq --argjson x64 "$(runtime_entry "$out/runtimes/runtime-x64")" \
        --argjson arm64 "$(runtime_entry "$out/runtimes/runtime-arm64")" \
        '.runtimes = {x64: $x64, arm64: $arm64}' \
        "$manifestTemplatePath" > "$out/agent-harbor-toolset.json"
      runHook postInstall
    '';
    passthru = {
      inherit runtimes manifest;
      # The stock asset, for tests/appimage_toolset_test.py's refusal of the
      # stock runtime.
      stockAsset = appimageToolsetTarball;
    };
    meta = {
      description = "electron-builder AppImage toolset (1.0.3 layout) carrying our type2-runtime";
      platforms = lib.platforms.linux;
    };
  };
in
{
  inherit
    runtimes
    toolset
    upstreamSource
    forkSource
    mkRuntime
    ;
}
