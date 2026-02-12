#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
install_root="$repo_root/.tools/windows-diy"
sync=0
gc=0

while [[ $# -gt 0 ]]; do
  case "$1" in
  --sync)
    sync=1
    shift
    ;;
  --gc)
    gc=1
    shift
    ;;
  *)
    break
    ;;
  esac
done

# shellcheck disable=SC1091
source "$script_dir/toolchain-versions.env"

to_windows_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -w "$1"
  else
    echo "$1"
  fi
}

ensure_synced() {
  local -
  set -euo pipefail
  local rustc="$install_root/cargo/bin/rustc.exe"
  local node_glob="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-*/node.exe"
  local yarn_glob="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-*/yarn.cmd"
  local python_glob="$install_root/python/**/python.exe"
  local llvm_glob="$install_root/llvm/$DIY_LLVM_VERSION/clang+llvm-$DIY_LLVM_VERSION-*/bin/clang.exe"
  local jq_exe="$install_root/jq/$DIY_JQ_VERSION/jq.exe"
  local neovim_glob="$install_root/neovim/$DIY_NEOVIM_VERSION/**/nvim.exe"
  local wt_glob="$install_root/windows-terminal/$DIY_WINDOWS_TERMINAL_VERSION/**/wt.exe"
  if [[ "$sync" -eq 1 || ! -f "$rustc" ]]; then
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
    return
  fi
  shopt -s nullglob
  local node_matches=($node_glob)
  local yarn_matches=($yarn_glob)
  shopt -s globstar
  local python_matches=($python_glob)
  local llvm_matches=($llvm_glob)
  local neovim_matches=($neovim_glob)
  local wt_matches=($wt_glob)
  shopt -u globstar nullglob
  if [[ ${#node_matches[@]} -eq 0 || ${#yarn_matches[@]} -eq 0 || ${#python_matches[@]} -eq 0 || ${#llvm_matches[@]} -eq 0 || ! -f "$jq_exe" || ${#neovim_matches[@]} -eq 0 || ${#wt_matches[@]} -eq 0 ]]; then
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
  fi
}

activate_env() {
  local -
  set -euo pipefail
  ensure_synced
  export RUSTUP_HOME="$install_root/rustup"
  export CARGO_HOME="$install_root/cargo"

  shopt -s nullglob
  local node_matches=("$install_root"/node/"$DIY_NODE_VERSION"/node-v"$DIY_NODE_VERSION"-*)
  shopt -u nullglob
  if [[ ${#node_matches[@]} -eq 0 ]]; then
    echo "Node directory not found under $install_root/node/$DIY_NODE_VERSION" >&2
    return 1
  fi
  local node_dir="${node_matches[0]}"
  local yarn_cmd="$node_dir/yarn.cmd"
  if [[ ! -f "$yarn_cmd" ]]; then
    echo "Yarn $DIY_YARN_VERSION not found under $install_root/node/$DIY_NODE_VERSION" >&2
    return 1
  fi
  local py_suffixes=("windows-x86_64-none")
  local system_type
  system_type="$(powershell.exe -NoProfile -Command "(Get-CimInstance Win32_ComputerSystem).SystemType" | tr -d '\r' | tr '[:upper:]' '[:lower:]')"
  case "$system_type" in
  *arm64*) py_suffixes=("windows-aarch64-none" "windows-x86_64-none") ;;
  *x64* | *x86_64*) py_suffixes=("windows-x86_64-none") ;;
  esac
  local python_exe=""
  local suffix
  for suffix in "${py_suffixes[@]}"; do
    local candidate="$install_root/python/cpython-$PYTHON_VERSION-$suffix/python.exe"
    if [[ -f "$candidate" ]]; then
      python_exe="$candidate"
      break
    fi
  done
  if [[ -z "$python_exe" ]]; then
    echo "Python $PYTHON_VERSION not found under $install_root/python" >&2
    return 1
  fi
  local python_bin
  python_bin="$(dirname "$python_exe")"
  shopt -s nullglob
  local clang_matches=("$install_root"/llvm/"$DIY_LLVM_VERSION"/clang+llvm-"$DIY_LLVM_VERSION"-*/bin/clang.exe)
  shopt -u nullglob
  if [[ ${#clang_matches[@]} -eq 0 ]]; then
    echo "LLVM clang not found under $install_root/llvm/$DIY_LLVM_VERSION" >&2
    return 1
  fi
  local clang_bin
  clang_bin="$(dirname "${clang_matches[0]}")"
  local jq_dir="$install_root/jq/$DIY_JQ_VERSION"
  if [[ ! -f "$jq_dir/jq.exe" ]]; then
    echo "jq $DIY_JQ_VERSION not found under $jq_dir" >&2
    return 1
  fi
  local uv_dir="$install_root/uv/$UV_VERSION"
  local prek_dir="$install_root/prek/$PREK_VERSION"
  shopt -s nullglob globstar
  local neovim_matches=("$install_root"/neovim/"$DIY_NEOVIM_VERSION"/**/nvim.exe)
  local wt_matches=("$install_root"/windows-terminal/"$DIY_WINDOWS_TERMINAL_VERSION"/**/wt.exe)
  shopt -u globstar nullglob
  if [[ ! -f "$prek_dir/prek.exe" ]]; then
    echo "prek $PREK_VERSION not found under $prek_dir" >&2
    return 1
  fi
  if [[ ${#neovim_matches[@]} -eq 0 ]]; then
    echo "Neovim $DIY_NEOVIM_VERSION not found under $install_root/neovim/$DIY_NEOVIM_VERSION" >&2
    return 1
  fi
  if [[ ${#wt_matches[@]} -eq 0 ]]; then
    echo "Windows Terminal $DIY_WINDOWS_TERMINAL_VERSION not found under $install_root/windows-terminal/$DIY_WINDOWS_TERMINAL_VERSION" >&2
    return 1
  fi
  local neovim_bin
  neovim_bin="$(dirname "${neovim_matches[0]}")"
  local wt_bin
  wt_bin="$(dirname "${wt_matches[0]}")"

  export PATH="$CARGO_HOME/bin:$node_dir:$python_bin:$uv_dir:$clang_bin:$jq_dir:$prek_dir:$neovim_bin:$wt_bin:$PATH"
  export CC="${CC:-clang-cl}"
  export CXX="${CXX:-clang-cl}"
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(to_windows_path "$script_dir/windows-diy-mark-used.ps1")" -InstallRoot "$(to_windows_path "$install_root")" >/dev/null
  if [[ "$gc" -eq 1 ]]; then
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(to_windows_path "$script_dir/windows-diy-gc.ps1")" -InstallRoot "$(to_windows_path "$install_root")" >/dev/null
  fi
}

if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
  activate_env
else
  activate_env
  if [[ $# -gt 0 ]]; then
    exec "$@"
  fi
fi
