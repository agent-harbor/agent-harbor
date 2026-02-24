#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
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

if [[ -z "${WINDOWS_DIY_INSTALL_ROOT:-}" ]]; then
  if [[ -n "${LOCALAPPDATA:-}" ]]; then
    if command -v cygpath >/dev/null 2>&1; then
      windows_diy_local_app_data="$(cygpath -u "$LOCALAPPDATA")"
    else
      windows_diy_local_app_data="$LOCALAPPDATA"
    fi
  else
    windows_diy_local_app_data="$HOME/AppData/Local"
  fi
  WINDOWS_DIY_INSTALL_ROOT="$windows_diy_local_app_data/agent-harbor/windows-diy"
fi
install_root="$WINDOWS_DIY_INSTALL_ROOT"
export WINDOWS_DIY_INSTALL_ROOT

to_windows_path() {
  if command -v cygpath >/dev/null 2>&1; then
    cygpath -w "$1"
  else
    echo "$1"
  fi
}

resolve_powershell_cmd() {
  if command -v pwsh.exe >/dev/null 2>&1; then
    echo "pwsh.exe"
    return
  fi
  if command -v pwsh >/dev/null 2>&1; then
    echo "pwsh"
    return
  fi
  echo "powershell.exe"
}

run_powershell_file() {
  local shell_cmd
  shell_cmd="$(resolve_powershell_cmd)"
  "$shell_cmd" -NoProfile -ExecutionPolicy Bypass -File "$@"
}

run_powershell_command() {
  local shell_cmd
  shell_cmd="$(resolve_powershell_cmd)"
  "$shell_cmd" -NoProfile -Command "$@"
}

detect_windows_arch() {
  local uname_arch
  uname_arch="$(uname -m 2>/dev/null | tr '[:upper:]' '[:lower:]')"
  case "$uname_arch" in
  *aarch64* | *arm64*) echo "arm64" ; return ;;
  *x86_64* | *amd64*) echo "x64" ; return ;;
  esac

  local proc_arch="${PROCESSOR_ARCHITECTURE:-} ${PROCESSOR_ARCHITEW6432:-}"
  proc_arch="$(echo "$proc_arch" | tr '[:upper:]' '[:lower:]')"
  case "$proc_arch" in
  *arm64*) echo "arm64" ; return ;;
  *amd64* | *x86_64*) echo "x64" ; return ;;
  esac

  # Conservative default matching prior behavior.
  echo "x64"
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
  local node_tools_dir="$install_root/node-tools"
  local custom_tools_dir="$install_root/bin"
  local cspell_cmd="$node_tools_dir/cspell.cmd"
  local markdownlint_cmd="$node_tools_dir/markdownlint-cli2.cmd"
  local prettier_cmd="$node_tools_dir/prettier.cmd"
  local cargo_sort_exe="$install_root/cargo/bin/cargo-sort.exe"
  local taplo_exe="$install_root/cargo/bin/taplo.exe"
  local nixfmt_exe="$install_root/cargo/bin/nixpkgs-fmt-rnix.exe"
  local ah_status_lint_exe="$install_root/cargo/bin/ah-status-lint.exe"
  local shfmt_exe="$custom_tools_dir/shfmt.exe"
  local addlicense_exe="$custom_tools_dir/addlicense.exe"
  local neovim_glob="$install_root/neovim/$DIY_NEOVIM_VERSION/**/nvim.exe"
  local wt_glob="$install_root/windows-terminal/$DIY_WINDOWS_TERMINAL_VERSION/**/wt.exe"
  if [[ "$sync" -eq 1 || ! -f "$rustc" ]]; then
    run_powershell_file "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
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
  if [[ ${#node_matches[@]} -eq 0 || ${#yarn_matches[@]} -eq 0 || ${#python_matches[@]} -eq 0 || ${#llvm_matches[@]} -eq 0 || ! -f "$jq_exe" || ! -f "$cspell_cmd" || ! -f "$markdownlint_cmd" || ! -f "$prettier_cmd" || ! -f "$cargo_sort_exe" || ! -f "$taplo_exe" || ! -f "$nixfmt_exe" || ! -f "$ah_status_lint_exe" || ! -f "$shfmt_exe" || ! -f "$addlicense_exe" || ${#neovim_matches[@]} -eq 0 || ${#wt_matches[@]} -eq 0 ]]; then
    run_powershell_file "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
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
  local windows_arch
  windows_arch="$(detect_windows_arch)"
  case "$windows_arch" in
  arm64) py_suffixes=("windows-aarch64-none" "windows-x86_64-none") ;;
  x64) py_suffixes=("windows-x86_64-none") ;;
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
  local node_tools_dir="$install_root/node-tools"
  if [[ ! -f "$node_tools_dir/cspell.cmd" || ! -f "$node_tools_dir/markdownlint-cli2.cmd" || ! -f "$node_tools_dir/prettier.cmd" ]]; then
    echo "Node hook tools not found under $node_tools_dir" >&2
    return 1
  fi
  local custom_tools_dir="$install_root/bin"
  if [[ ! -f "$custom_tools_dir/shfmt.exe" || ! -f "$custom_tools_dir/addlicense.exe" ]]; then
    echo "Custom hook tools not found under $custom_tools_dir" >&2
    return 1
  fi
  if [[ ! -f "$CARGO_HOME/bin/cargo-sort.exe" || ! -f "$CARGO_HOME/bin/taplo.exe" || ! -f "$CARGO_HOME/bin/nixpkgs-fmt-rnix.exe" || ! -f "$CARGO_HOME/bin/ah-status-lint.exe" ]]; then
    echo "Cargo hook tools not found under $CARGO_HOME/bin" >&2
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

  export PATH="$custom_tools_dir:$node_tools_dir:$CARGO_HOME/bin:$node_dir:$python_bin:$uv_dir:$clang_bin:$jq_dir:$prek_dir:$neovim_bin:$wt_bin:$PATH"
  export CC="${CC:-clang-cl}"
  export CXX="${CXX:-clang-cl}"
  if ! run_powershell_file "$(to_windows_path "$script_dir/windows-diy-mark-used.ps1")" -InstallRoot "$(to_windows_path "$install_root")" >/dev/null 2>&1; then
    echo "Skipping windows-diy usage marker: PowerShell runtime unavailable" >&2
  fi
  if [[ "$gc" -eq 1 ]]; then
    if ! run_powershell_file "$(to_windows_path "$script_dir/windows-diy-gc.ps1")" -InstallRoot "$(to_windows_path "$install_root")" >/dev/null 2>&1; then
      echo "Skipping windows-diy gc: PowerShell runtime unavailable" >&2
    fi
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
