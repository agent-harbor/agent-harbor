#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/../.." && pwd)"
worktree_env_dir="$repo_root/.windows-diy"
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
  if [[ -d "/d/" ]]; then
    WINDOWS_DIY_INSTALL_ROOT="/d/blocksense-dev-deps"
  else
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
fi
# Convert from Windows path (e.g. D:\blocksense-dev-deps) to POSIX path when
# the variable was inherited from PowerShell (env.ps1 sets it before calling bash).
if command -v cygpath >/dev/null 2>&1; then
  WINDOWS_DIY_INSTALL_ROOT="$(cygpath -u "$WINDOWS_DIY_INSTALL_ROOT")"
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
  local ps_arch=""
  if ps_arch="$(run_powershell_command "(Get-CimInstance Win32_ComputerSystem).SystemType" 2>/dev/null)"; then
    ps_arch="$(echo "$ps_arch" | tr '[:upper:]' '[:lower:]' | tr -d '\r')"
    case "$ps_arch" in
    *arm64*)
      echo "arm64"
      return
      ;;
    *x64* | *x86_64*)
      echo "x64"
      return
      ;;
    esac
  fi
  local uname_arch
  uname_arch="$(uname -m 2>/dev/null | tr '[:upper:]' '[:lower:]')"
  case "$uname_arch" in
  *aarch64* | *arm64*)
    echo "arm64"
    return
    ;;
  *x86_64* | *amd64*)
    echo "x64"
    return
    ;;
  esac

  local proc_arch="${PROCESSOR_ARCHITECTURE:-} ${PROCESSOR_ARCHITEW6432:-}"
  proc_arch="$(echo "$proc_arch" | tr '[:upper:]' '[:lower:]')"
  case "$proc_arch" in
  *arm64*)
    echo "arm64"
    return
    ;;
  *amd64* | *x86_64*)
    echo "x64"
    return
    ;;
  esac

  echo "Unsupported Windows architecture: $uname_arch / $proc_arch" >&2
  return 1
}

ensure_msvc_env() {
  local msvc_info
  if ! msvc_info="$(run_powershell_file "$(to_windows_path "$script_dir/msvc-env.ps1")")"; then
    echo "Failed to resolve MSVC environment; run scripts/windows-devenv/windows-diy-sync.ps1." >&2
    return 1
  fi
  local vc_bin=""
  local vc_include=""
  local vc_lib=""
  local vs_cmake_bin=""
  local line
  while IFS= read -r line; do
    case "$line" in
    VC_BIN=*) vc_bin="${line#VC_BIN=}" ;;
    VC_INCLUDE=*) vc_include="${line#VC_INCLUDE=}" ;;
    VC_LIB=*) vc_lib="${line#VC_LIB=}" ;;
    VS_CMAKE_BIN=*) vs_cmake_bin="${line#VS_CMAKE_BIN=}" ;;
    esac
  done <<<"$msvc_info"
  if [[ -z "$vc_bin" || -z "$vc_include" || -z "$vc_lib" ]]; then
    echo "MSVC environment discovery returned incomplete data." >&2
    return 1
  fi
  local vc_bin_posix
  vc_bin_posix="$(cygpath -u "$vc_bin")"
  local msvc_path_prefix="$vc_bin_posix"
  # Add VS-bundled CMake to PATH so native build scripts (e.g. whisper-rs-sys) can find it.
  if [[ -n "$vs_cmake_bin" ]]; then
    local vs_cmake_bin_posix
    vs_cmake_bin_posix="$(cygpath -u "$vs_cmake_bin")"
    msvc_path_prefix="$vc_bin_posix:$vs_cmake_bin_posix"
  fi
  export PATH="$msvc_path_prefix:$PATH"
  export INCLUDE="$vc_include"
  export LIB="$vc_lib"
  local windows_arch
  windows_arch="$(detect_windows_arch)"
  local clang_cl=""
  if [[ "$windows_arch" == "arm64" ]]; then
    shopt -s nullglob
    local clang_candidates=("$install_root"/llvm/"$DIY_LLVM_VERSION"/clang+llvm-"$DIY_LLVM_VERSION"-*/bin/clang-cl.exe)
    shopt -u nullglob
    if [[ ${#clang_candidates[@]} -gt 0 ]]; then
      clang_cl="${clang_candidates[0]}"
    fi
  fi
  if [[ -n "$clang_cl" ]]; then
    export CC="clang-cl.exe"
    export CXX="clang-cl.exe"
  else
    export CC="cl.exe"
    export CXX="cl.exe"
  fi
}

ensure_synced() {
  local -
  set -euo pipefail
  local rustc="$install_root/cargo/bin/rustc.exe"
  local node_exe=""
  local yarn_cmd=""
  local python_exe=""
  local windows_arch
  windows_arch="$(detect_windows_arch)"
  case "$windows_arch" in
  arm64)
    node_exe="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-win-arm64/node.exe"
    yarn_cmd="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-win-arm64/yarn.cmd"
    python_exe="$install_root/python/cpython-$PYTHON_VERSION-$WINDOWS_PYTHON_RUNTIME_ARM64/python.exe"
    ;;
  x64)
    node_exe="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-win-x64/node.exe"
    yarn_cmd="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-win-x64/yarn.cmd"
    python_exe="$install_root/python/cpython-$PYTHON_VERSION-$WINDOWS_PYTHON_RUNTIME_X64/python.exe"
    ;;
  *)
    echo "Unsupported Windows architecture: $windows_arch" >&2
    return 1
    ;;
  esac
  local llvm_glob="$install_root/llvm/$DIY_LLVM_VERSION/clang+llvm-$DIY_LLVM_VERSION-*/bin/clang.exe"
  local jq_exe="$install_root/jq/$DIY_JQ_VERSION/jq.exe"
  local node_tools_dir="$worktree_env_dir/node-tools"
  local node_tools_bin="$node_tools_dir/node_modules/.bin"
  local custom_tools_dir="$install_root/bin"
  local python_tools_python="$worktree_env_dir/python-tools/.venv/Scripts/python.exe"
  local cspell_cmd="$node_tools_bin/cspell.cmd"
  local markdownlint_cmd="$node_tools_bin/markdownlint-cli2.cmd"
  local prettier_cmd="$node_tools_bin/prettier.cmd"
  local nextest_exe="$CARGO_HOME/bin/cargo-nextest.exe"
  local cargo_sort_exe="$install_root/cargo/bin/cargo-sort.exe"
  local taplo_exe="$install_root/cargo/bin/taplo.exe"
  local nixfmt_exe="$install_root/cargo/bin/nixpkgs-fmt-rnix.exe"
  local shfmt_exe="$custom_tools_dir/shfmt.exe"
  local addlicense_exe="$custom_tools_dir/addlicense.exe"
  local neovim_glob="$install_root/neovim/$DIY_NEOVIM_VERSION/**/nvim.exe"
  local wt_glob="$install_root/windows-terminal/$DIY_WINDOWS_TERMINAL_VERSION/**/wt.exe"
  local tmux_exe="$install_root/tmux/$DIY_TMUX_VERSION-libevent$DIY_TMUX_LIBEVENT_VERSION-ncurses$DIY_TMUX_NCURSES_VERSION/bin/tmux.exe"
  local wix_candle_exe="$install_root/wix/$DIY_WIX_VERSION/candle.exe"
  local wix_light_exe="$install_root/wix/$DIY_WIX_VERSION/light.exe"
  local piper_exe=""
  local piper_marker=""
  if [[ -n "${DIY_PIPER_VERSION:-}" ]]; then
    piper_exe="$install_root/piper/$DIY_PIPER_VERSION/piper.exe"
    piper_marker="$install_root/piper/$DIY_PIPER_VERSION/piper"
  fi
  local mailpit_exe=""
  if [[ -n "${DIY_MAILPIT_VERSION:-}" ]]; then
    mailpit_exe="$install_root/mailpit/$DIY_MAILPIT_VERSION/mailpit.exe"
  fi
  local ergo_exe=""
  if [[ -n "${DIY_ERGO_VERSION:-}" ]]; then
    ergo_exe="$install_root/ergo/$DIY_ERGO_VERSION/ergo.exe"
  fi
  local initdb_exe=""
  if [[ -n "${DIY_POSTGRESQL_VERSION:-}" ]]; then
    initdb_exe="$install_root/postgresql/$DIY_POSTGRESQL_VERSION/pgsql/bin/initdb.exe"
  fi
  local dendrite_exe=""
  local generate_keys_exe=""
  local generate_config_exe=""
  if [[ -n "${DIY_DENDRITE_VERSION:-}" ]]; then
    dendrite_exe="$install_root/dendrite/$DIY_DENDRITE_VERSION/dendrite.exe"
    generate_keys_exe="$install_root/dendrite/$DIY_DENDRITE_VERSION/generate-keys.exe"
    generate_config_exe="$install_root/dendrite/$DIY_DENDRITE_VERSION/generate-config.exe"
  fi
  if [[ "$sync" -eq 1 || ! -f "$rustc" ]]; then
    run_powershell_file "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
    return
  fi
  shopt -s nullglob
  shopt -s globstar
  local llvm_matches=($llvm_glob)
  local neovim_matches=($neovim_glob)
  local wt_matches=($wt_glob)
  shopt -u globstar nullglob
  if [[ ! -f "$node_exe" || ! -f "$yarn_cmd" || ! -f "$python_exe" || ! -f "$python_tools_python" || ${#llvm_matches[@]} -eq 0 || ! -f "$jq_exe" || ! -f "$cspell_cmd" || ! -f "$markdownlint_cmd" || ! -f "$prettier_cmd" || ! -f "$nextest_exe" || ! -f "$cargo_sort_exe" || ! -f "$taplo_exe" || ! -f "$nixfmt_exe" || ! -f "$shfmt_exe" || ! -f "$addlicense_exe" || ${#neovim_matches[@]} -eq 0 || ${#wt_matches[@]} -eq 0 || ! -f "$tmux_exe" || ! -f "$wix_candle_exe" || ! -f "$wix_light_exe" || (-n "$piper_exe" && (! -f "$piper_exe" || ! -f "$piper_marker")) || (-n "$mailpit_exe" && ! -f "$mailpit_exe") || (-n "$ergo_exe" && ! -f "$ergo_exe") || (-n "$initdb_exe" && ! -f "$initdb_exe") || (-n "$dendrite_exe" && (! -f "$dendrite_exe" || ! -f "$generate_keys_exe" || ! -f "$generate_config_exe")) ]]; then
    run_powershell_file "$(to_windows_path "$script_dir/windows-diy-sync.ps1")" -InstallRoot "$(to_windows_path "$install_root")"
  fi
}

activate_env() {
  local -
  set -euo pipefail
  export RUSTUP_HOME="$install_root/rustup"
  export CARGO_HOME="$install_root/cargo"
  ensure_synced

  local node_dir=""
  local yarn_cmd=""
  local python_exe=""
  local windows_arch
  windows_arch="$(detect_windows_arch)"
  case "$windows_arch" in
  arm64)
    node_dir="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-win-arm64"
    yarn_cmd="$node_dir/yarn.cmd"
    python_exe="$install_root/python/cpython-$PYTHON_VERSION-$WINDOWS_PYTHON_RUNTIME_ARM64/python.exe"
    ;;
  x64)
    node_dir="$install_root/node/$DIY_NODE_VERSION/node-v$DIY_NODE_VERSION-win-x64"
    yarn_cmd="$node_dir/yarn.cmd"
    python_exe="$install_root/python/cpython-$PYTHON_VERSION-$WINDOWS_PYTHON_RUNTIME_X64/python.exe"
    ;;
  *)
    echo "Unsupported Windows architecture: $windows_arch" >&2
    return 1
    ;;
  esac
  if [[ ! -d "$node_dir" ]]; then
    echo "Node directory not found under $install_root/node/$DIY_NODE_VERSION" >&2
    return 1
  fi
  if [[ ! -f "$yarn_cmd" ]]; then
    echo "Yarn $DIY_YARN_VERSION not found under $install_root/node/$DIY_NODE_VERSION" >&2
    return 1
  fi
  if [[ ! -f "$python_exe" ]]; then
    echo "Python $PYTHON_VERSION not found under $install_root/python" >&2
    return 1
  fi
  local python_tools_bin="$worktree_env_dir/python-tools/.venv/Scripts"
  if [[ ! -f "$python_tools_bin/python.exe" ]]; then
    echo "Python tools venv not found under $worktree_env_dir/python-tools" >&2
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
  if ! ensure_msvc_env; then
    return 1
  fi
  local jq_dir="$install_root/jq/$DIY_JQ_VERSION"
  if [[ ! -f "$jq_dir/jq.exe" ]]; then
    echo "jq $DIY_JQ_VERSION not found under $jq_dir" >&2
    return 1
  fi
  local node_tools_dir="$worktree_env_dir/node-tools"
  local node_tools_bin="$node_tools_dir/node_modules/.bin"
  local playwright_browsers_dir="$worktree_env_dir/playwright-browsers"
  if [[ ! -f "$node_tools_bin/cspell.cmd" || ! -f "$node_tools_bin/markdownlint-cli2.cmd" || ! -f "$node_tools_bin/prettier.cmd" ]]; then
    echo "Node hook tools not found under $node_tools_dir" >&2
    return 1
  fi
  local custom_tools_dir="$install_root/bin"
  if [[ ! -f "$custom_tools_dir/shfmt.exe" || ! -f "$custom_tools_dir/addlicense.exe" ]]; then
    echo "Custom hook tools not found under $custom_tools_dir" >&2
    return 1
  fi
  if [[ ! -f "$CARGO_HOME/bin/cargo-sort.exe" || ! -f "$CARGO_HOME/bin/taplo.exe" || ! -f "$CARGO_HOME/bin/nixpkgs-fmt-rnix.exe" ]]; then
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
  local tmux_bin="$install_root/tmux/$DIY_TMUX_VERSION-libevent$DIY_TMUX_LIBEVENT_VERSION-ncurses$DIY_TMUX_NCURSES_VERSION/bin"
  if [[ ! -f "$tmux_bin/tmux.exe" ]]; then
    echo "tmux $DIY_TMUX_VERSION not found at $tmux_bin/tmux.exe" >&2
    return 1
  fi
  # WiX toolset: the 7z extracts flat, so candle.exe/light.exe live directly
  # under wix/<version>; that directory is the WiX bin dir.
  local wix_bin="$install_root/wix/$DIY_WIX_VERSION"
  if [[ ! -f "$wix_bin/candle.exe" || ! -f "$wix_bin/light.exe" ]]; then
    echo "WiX toolset $DIY_WIX_VERSION not found under $wix_bin (candle.exe/light.exe)" >&2
    return 1
  fi
  # Piper TTS Windows runtime: piper.exe + DLLs flattened here, with an
  # extension-less `piper` copy so PATH lookups for the literal name resolve.
  local piper_bin=""
  if [[ -n "${DIY_PIPER_VERSION:-}" ]]; then
    piper_bin="$install_root/piper/$DIY_PIPER_VERSION"
    if [[ ! -f "$piper_bin/piper.exe" || ! -f "$piper_bin/piper" ]]; then
      echo "Piper TTS runtime $DIY_PIPER_VERSION not found under $piper_bin (piper.exe/piper)" >&2
      return 1
    fi
  fi
  # Mailpit and ergo: channel-integration test fixtures spawn these as
  # subprocesses; the fixtures (`crates/ah-rest-server/tests/email_fixtures/
  # mod.rs:75` and `irc_fixtures/mod.rs:79`) panic with install hints if the
  # binaries are missing from PATH. Mirrors `nix/devshell.nix`
  # `pkgs.mailpit` / `pkgs.ergochat`.
  local mailpit_bin=""
  if [[ -n "${DIY_MAILPIT_VERSION:-}" ]]; then
    mailpit_bin="$install_root/mailpit/$DIY_MAILPIT_VERSION"
    if [[ ! -f "$mailpit_bin/mailpit.exe" ]]; then
      echo "mailpit $DIY_MAILPIT_VERSION not found at $mailpit_bin/mailpit.exe" >&2
      return 1
    fi
  fi
  local ergo_bin=""
  if [[ -n "${DIY_ERGO_VERSION:-}" ]]; then
    ergo_bin="$install_root/ergo/$DIY_ERGO_VERSION"
    if [[ ! -f "$ergo_bin/ergo.exe" ]]; then
      echo "ergo $DIY_ERGO_VERSION not found at $ergo_bin/ergo.exe" >&2
      return 1
    fi
  fi
  # PostgreSQL: the multi-tenant dev mode needs `psql`, and the PostgreSQL
  # cases in `crates/ah-local-db/tests/tenant_to_org_migration.rs` stand up an
  # ephemeral cluster by shelling out to `initdb`, `pg_ctl` and `createdb`.
  # The EnterpriseDB binary zip keeps its own `pgsql/` prefix, so `bin` is a
  # sibling of `share` - which is exactly what the server expects when it
  # resolves its share tree relative to the executable.
  # Mirrors `nix/devshell.nix` `pkgs.postgresql_16`.
  local postgresql_bin=""
  if [[ -n "${DIY_POSTGRESQL_VERSION:-}" ]]; then
    postgresql_bin="$install_root/postgresql/$DIY_POSTGRESQL_VERSION/pgsql/bin"
    for exe in initdb.exe pg_ctl.exe psql.exe createdb.exe; do
      if [[ ! -f "$postgresql_bin/$exe" ]]; then
        echo "PostgreSQL $DIY_POSTGRESQL_VERSION missing $exe at $postgresql_bin/$exe" >&2
        return 1
      fi
    done
  fi
  local dendrite_bin=""
  if [[ -n "${DIY_DENDRITE_VERSION:-}" ]]; then
    dendrite_bin="$install_root/dendrite/$DIY_DENDRITE_VERSION"
    for exe in dendrite.exe generate-keys.exe generate-config.exe; do
      if [[ ! -f "$dendrite_bin/$exe" ]]; then
        echo "dendrite $DIY_DENDRITE_VERSION missing $exe at $dendrite_bin/$exe" >&2
        return 1
      fi
    done
  fi
  # MinGW gcc (bench-nim, llvm-subset, chromium). The DIY shim under
  # $install_root/bin only copies gcc.exe and not its libexec siblings, so
  # gcc-from-the-shim cannot spawn cc1. Surface the real install dir here
  # so gcc resolves to mingw-gcc/$ver/mingw64/bin/gcc.exe with cc1.exe etc.
  # reachable via the standard libexec/gcc/... relative search.
  local mingw_gcc_bin=""
  if [[ -n "${DIY_MINGW_GCC_VERSION:-}" ]]; then
    mingw_gcc_bin="$install_root/mingw-gcc/$DIY_MINGW_GCC_VERSION/mingw64/bin"
    if [[ ! -f "$mingw_gcc_bin/gcc.exe" ]]; then
      echo "MinGW gcc $DIY_MINGW_GCC_VERSION not found at $mingw_gcc_bin/gcc.exe" >&2
      return 1
    fi
  fi
  local neovim_bin
  neovim_bin="$(dirname "${neovim_matches[0]}")"
  local wt_bin
  wt_bin="$(dirname "${wt_matches[0]}")"

  # Hoisted yarn workspace `.bin` for the repo root. With
  # `nodeLinker: node-modules` and hoisting, package-local
  # `node_modules/.bin` directories don't exist for workspaces
  # whose deps are all hoisted (e.g. `@agent-harbor/loop-driver`'s
  # `tsc`). When `just build-loop-driver` invokes
  # `yarn workspace … run build`, yarn's "exec script in cmd.exe"
  # path inherits OUR PATH and cmd searches it for the script
  # binary. Without the root `node_modules/.bin` on PATH, cmd
  # cannot find `tsc.cmd` and the recipe fails with
  # `'tsc' is not recognized as an internal or external command`.
  # Adding the dir unconditionally is safe: it is .gitignored,
  # populated by `yarn install`, and missing is a benign
  # PATH-search miss.
  local repo_node_modules_bin="$repo_root/node_modules/.bin"
  # `dev-bin` holds the bash + cmd cargo shims that intercept `cargo test`
  # outside the resource-isolation wrapper (`scripts/run-test-suite.sh`).
  # Prepending it before `$CARGO_HOME/bin` ensures bash invocations resolve
  # `cargo` (no extension) to the shim before the real `cargo.exe`. See
  # `dev-bin/cargo` and `dev-bin/cargo.cmd` for the rationale.
  local dev_bin_dir="$repo_root/dev-bin"
  local path_entries=()
  if [[ -n "$mingw_gcc_bin" ]]; then
    path_entries+=("$mingw_gcc_bin")
  fi
  path_entries+=(
    "$dev_bin_dir"
    "$custom_tools_dir"
    "$node_tools_bin"
    "$repo_node_modules_bin"
    "$CARGO_HOME/bin"
    "$node_dir"
    "$python_tools_bin"
    "$python_bin"
    "$uv_dir"
    "$clang_bin"
    "$jq_dir"
    "$prek_dir"
    "$neovim_bin"
    "$wt_bin"
    "$tmux_bin"
    "$wix_bin"
  )
  if [[ -n "$piper_bin" ]]; then
    path_entries+=("$piper_bin")
  fi
  if [[ -n "$mailpit_bin" ]]; then
    path_entries+=("$mailpit_bin")
  fi
  if [[ -n "$ergo_bin" ]]; then
    path_entries+=("$ergo_bin")
  fi
  if [[ -n "$postgresql_bin" ]]; then
    path_entries+=("$postgresql_bin")
  fi
  if [[ -n "$dendrite_bin" ]]; then
    path_entries+=("$dendrite_bin")
  fi
  local path_prefix
  path_prefix="$(
    IFS=':'
    echo "${path_entries[*]}"
  )"
  export PATH="$path_prefix:$PATH"
  mkdir -p "$playwright_browsers_dir"
  export PLAYWRIGHT_BROWSERS_PATH="$playwright_browsers_dir"

  # Keep build scratch off the system volume.
  #
  # rustc, link.exe and the MSVC toolchain write their intermediates through
  # the Windows-native TEMP/TMP variables, which default to
  # `%LOCALAPPDATA%\Temp` on C:. A cold workspace build moves gigabytes through
  # there. On a dev box whose checkout, toolchain and `target/` all live on the
  # dev drive that is both surprising and the reason a build can die with
  # `error 112: There is not enough space on the disk` while the dev drive
  # still has hundreds of gigabytes free.
  #
  # `.windows-diy` is this dev env's sanctioned home for worktree-local,
  # recreatable state — it already holds the python/node tool venvs and the
  # Playwright browsers — it is gitignored, and it is on the same volume as the
  # checkout by construction.
  #
  # TMPDIR is deliberately NOT set here. MSYS `/tmp` is a fixed mount that does
  # not follow TMP/TEMP, so leaving TMPDIR unset keeps
  # `scripts/cleanup-agent-harbor-test-tempdirs.sh` sweeping the system temp
  # dir for historic Agent Harbor leftovers. Test processes are a separate
  # case: `scripts/run-test-suite.sh` runs later in the recipe chain and points
  # all three variables at a per-run root of its own.
  local build_tmp_dir="$worktree_env_dir/tmp"
  mkdir -p "$build_tmp_dir"
  # Reclaim scratch left behind by crashed or killed builds. Age-gated so a
  # build running concurrently in another shell cannot lose files still in use.
  find "$build_tmp_dir" -mindepth 1 -maxdepth 1 -mmin +240 -exec rm -rf {} + \
    2>/dev/null || true
  local build_tmp_native
  build_tmp_native="$(to_windows_path "$build_tmp_dir")"
  export TEMP="$build_tmp_native"
  export TMP="$build_tmp_native"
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
