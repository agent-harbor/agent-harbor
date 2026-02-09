#!/usr/bin/env bash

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
  local python_glob="$install_root/python/**/python.exe"
  local llvm_glob="$install_root/llvm/$DIY_LLVM_VERSION/clang+llvm-$DIY_LLVM_VERSION-*/bin/clang.exe"
  if [[ "$sync" -eq 1 || ! -f "$rustc" ]]; then
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
    return
  fi
  shopt -s nullglob
  local node_matches=( $node_glob )
  shopt -s globstar
  local python_matches=( $python_glob )
  local llvm_matches=( $llvm_glob )
  shopt -u globstar nullglob
  if [[ ${#node_matches[@]} -eq 0 || ${#python_matches[@]} -eq 0 || ${#llvm_matches[@]} -eq 0 ]]; then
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
  local node_matches=( "$install_root"/node/"$DIY_NODE_VERSION"/node-v"$DIY_NODE_VERSION"-* )
  shopt -u nullglob
  if [[ ${#node_matches[@]} -eq 0 ]]; then
    echo "Node directory not found under $install_root/node/$DIY_NODE_VERSION" >&2
    return 1
  fi
  local node_dir="${node_matches[0]}"
  local py_suffixes=("windows-x86_64-none")
  local system_type
  system_type="$(powershell.exe -NoProfile -Command "(Get-CimInstance Win32_ComputerSystem).SystemType" | tr -d '\r' | tr '[:upper:]' '[:lower:]')"
  case "$system_type" in
    *arm64*) py_suffixes=("windows-aarch64-none" "windows-x86_64-none") ;;
    *x64*|*x86_64*) py_suffixes=("windows-x86_64-none") ;;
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
  local clang_matches=( "$install_root"/llvm/"$DIY_LLVM_VERSION"/clang+llvm-"$DIY_LLVM_VERSION"-*/bin/clang.exe )
  shopt -u nullglob
  if [[ ${#clang_matches[@]} -eq 0 ]]; then
    echo "LLVM clang not found under $install_root/llvm/$DIY_LLVM_VERSION" >&2
    return 1
  fi
  local clang_bin
  clang_bin="$(dirname "${clang_matches[0]}")"
  local uv_dir="$install_root/uv/$UV_VERSION"
  local prek_dir="$install_root/prek/$PREK_VERSION"
  if [[ ! -f "$prek_dir/prek.exe" ]]; then
    echo "prek $PREK_VERSION not found under $prek_dir" >&2
    return 1
  fi

  export PATH="$CARGO_HOME/bin:$node_dir:$python_bin:$uv_dir:$clang_bin:$prek_dir:$PATH"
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
