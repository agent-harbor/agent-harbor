#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Built-in benchmark: build a small subset of LLVM (clang front-end +
# X86 backend, Release, Ninja). The subset keeps the wall clock in the
# 10–30 minute range on modern hardware, vs hours for a full LLVM build,
# while still exercising a realistic CMake → Ninja → C++ compile pipeline.
#
# The harness clones llvm/llvm-project at a pinned tag (see
# bench/projects.toml). We run inside that worktree.
#
# Phases:
#   1. cmake-configure   -- cmake -S llvm -B build -G Ninja
#                          -DLLVM_ENABLE_PROJECTS=clang
#                          -DLLVM_TARGETS_TO_BUILD=X86
#                          -DCMAKE_BUILD_TYPE=Release
#                          + a few flags that keep the link/build time bounded
#                          (no examples, no tests/utils, no docs).
#   2. build-llvm-support -- ninja -C build LLVMSupport (a small, foundational
#                          library — exercises the "tens of TU" tier).
#   3. build-llc          -- ninja -C build llc (the LLVM static compiler;
#                          links against most of the LLVM target/codegen libs
#                          and is a realistic mid-size binary).
#   4. build-clang-driver -- ninja -C build clang (the clang driver — the
#                          big-ticket item that dominates the wall time).
#
# Snapshots between phases via lib-ah-snapshot.sh.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" && pwd)"
. "$SCRIPT_DIR/lib-ah-snapshot.sh"

repo_root=$(pwd)
echo "LLVM subset benchmark in: $repo_root"

# --- Sanity checks ---------------------------------------------------------

if [ ! -d llvm ] || [ ! -f llvm/CMakeLists.txt ]; then
  echo "FATAL: expected llvm-project root with ./llvm/ subdir — got $(pwd)" >&2
  ls -la >&2
  exit 2
fi

for tool in cmake ninja; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "FATAL: '$tool' not on PATH (required for the LLVM subset benchmark)." >&2
    echo "  On Windows DIY: see scripts/windows-devenv for cmake + ninja install." >&2
    exit 3
  fi
done

# Pick the C/C++ compiler. The Windows DIY env ships LLVM clang under
# $blocksense-dev-deps/llvm/.../bin/clang.exe, plus MSVC via Ensure-MsvcSdkEnvironment.
# On Linux/macOS we use whatever's on PATH (typically system clang or gcc).
case "$(uname -s 2>/dev/null || echo Windows)" in
  MINGW* | MSYS* | CYGWIN* | Windows*)
    # On Windows, prefer clang-cl (drop-in MSVC-compatible driver) since
    # clang.exe alone uses GNU-style CLI which CMake then has to be told
    # to use a different ABI. clang-cl + MSVC linker matches what most
    # Windows LLVM CI configurations use.
    if command -v clang-cl >/dev/null 2>&1; then
      LLVM_BENCH_CC_FLAGS=(-DCMAKE_C_COMPILER=clang-cl -DCMAKE_CXX_COMPILER=clang-cl)
    else
      LLVM_BENCH_CC_FLAGS=()
    fi
    ;;
  *)
    LLVM_BENCH_CC_FLAGS=()
    ;;
esac

# Linker: lld is dramatically faster than the bfd/Apple linker for LLVM
# itself; the upstream docs recommend it. The DIY toolchain ships lld
# alongside clang. Use it whenever present.
if command -v ld.lld >/dev/null 2>&1 || command -v lld >/dev/null 2>&1 || command -v lld-link >/dev/null 2>&1; then
  LLVM_BENCH_LINKER_FLAGS=(-DLLVM_USE_LINKER=lld)
else
  LLVM_BENCH_LINKER_FLAGS=()
fi

# Honour AH_BENCH_NPROC if set (lets the harness force determinism);
# otherwise let ninja pick.
JOBS_ARG=()
if [ -n "${AH_BENCH_NPROC:-}" ]; then
  JOBS_ARG=(-j "$AH_BENCH_NPROC")
fi

# --- Phase 1: cmake configure ---------------------------------------------

ah_phase_begin cmake-configure
# Configuration tuned for a fast but realistic subset build:
#   LLVM_ENABLE_PROJECTS=clang   — pull in the clang driver
#   LLVM_TARGETS_TO_BUILD=X86    — just one backend, dropping ~15 others
#   LLVM_BUILD_LLVM_DYLIB=OFF    — static libs only; faster link, less RAM
#   LLVM_INCLUDE_TESTS=OFF       — skip unit-test targets
#   LLVM_INCLUDE_EXAMPLES=OFF    — skip examples
#   LLVM_INCLUDE_BENCHMARKS=OFF  — skip google-benchmark integration
#   LLVM_INCLUDE_DOCS=OFF        — skip docs
#   LLVM_ENABLE_ASSERTIONS=OFF   — Release mode, no asserts
# Compile_commands.json is requested so users can grep the recompile graph.
cmake -S llvm -B build -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DLLVM_ENABLE_PROJECTS=clang \
  -DLLVM_TARGETS_TO_BUILD=X86 \
  -DLLVM_BUILD_LLVM_DYLIB=OFF \
  -DLLVM_INCLUDE_TESTS=OFF \
  -DLLVM_INCLUDE_EXAMPLES=OFF \
  -DLLVM_INCLUDE_BENCHMARKS=OFF \
  -DLLVM_INCLUDE_DOCS=OFF \
  -DLLVM_ENABLE_ASSERTIONS=OFF \
  -DCMAKE_EXPORT_COMPILE_COMMANDS=ON \
  "${LLVM_BENCH_CC_FLAGS[@]}" \
  "${LLVM_BENCH_LINKER_FLAGS[@]}"
ah_phase_end

# --- Phase 2: build LLVMSupport (small static lib) ------------------------

ah_phase_begin build-llvm-support
ninja -C build "${JOBS_ARG[@]}" LLVMSupport
ah_phase_end

# --- Phase 3: build llc (mid-size binary) ---------------------------------

ah_phase_begin build-llc
ninja -C build "${JOBS_ARG[@]}" llc
ah_phase_end

# --- Phase 4: build clang driver (largest target) -------------------------

ah_phase_begin build-clang-driver
ninja -C build "${JOBS_ARG[@]}" clang
ah_phase_end

# --- Sanity probe: does the freshly built clang actually run? -------------

case "$(uname -s 2>/dev/null || echo Windows)" in
  MINGW* | MSYS* | CYGWIN* | Windows*) clang_bin="build/bin/clang.exe" ;;
  *)                                    clang_bin="build/bin/clang"     ;;
esac

if [ -x "$clang_bin" ]; then
  "$clang_bin" --version | head -1
else
  echo "WARNING: clang binary missing at $clang_bin; build target produced no exe?" >&2
fi

echo "LLVM subset benchmark: SUCCESS"
