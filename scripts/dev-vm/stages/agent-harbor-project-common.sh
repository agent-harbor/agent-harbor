#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Agent Harbor project bootstrap helpers shared by substrate wrappers.
#
# This file is intentionally sourced from the read-only project share by
# VM/devcontainer stage scripts. Keep OS, hypervisor, signing, service-manager,
# and privileged daemon launch details in the thin wrapper scripts; helpers here
# should only describe Agent Harbor project setup that is the same once a guest
# has a readable source checkout and a writable local workspace.

ah_project_log() {
  printf '>>> %s\n' "$*" >&2
}

ah_project_fail() {
  printf 'FAIL: %s\n' "$*" >&2
  return 1
}

ah_project_can_sudo() {
  command -v sudo >/dev/null 2>&1 && sudo -n true >/dev/null 2>&1
}

ah_project_find_agentfs_interpose_shim() {
  local source_root="${1:-}"
  local target_root="${CARGO_TARGET_DIR:-$source_root/target}"
  local candidate

  if [[ -n "${AH_HOST_AGENTFS_INTERPOSE_SHIM_PATH:-}" && -f "$AH_HOST_AGENTFS_INTERPOSE_SHIM_PATH" ]]; then
    printf '%s\n' "$AH_HOST_AGENTFS_INTERPOSE_SHIM_PATH"
    return 0
  fi

  for candidate in \
    "$target_root"/debug/libagentfs_interpose_shim.so \
    "$target_root"/debug/deps/libagentfs_interpose_shim*.so \
    "$target_root"/release/libagentfs_interpose_shim.so \
    "$target_root"/release/deps/libagentfs_interpose_shim*.so \
    /tmp/ah-vm-build/libagentfs_interpose_shim.so \
    /tmp/ah-vm-build/libagentfs_interpose_shim*.so; do
    if [[ -f "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done

  return 1
}

ah_project_install_agentfs_interpose_shim() {
  local source_root="${1:-}"
  local shim

  if ! shim="$(ah_project_find_agentfs_interpose_shim "$source_root")"; then
    echo "WARN: host-built AgentFS interpose shim missing; keeping base-image shim state" >&2
    return 0
  fi
  if ! ah_project_can_sudo; then
    echo "WARN: passwordless sudo unavailable; cannot install AgentFS interpose shim from $shim" >&2
    return 0
  fi

  echo ">>> installing AgentFS interpose shim from $shim" >&2
  sudo -n install -d -m 0755 /usr/local/lib
  sudo -n install -m 0644 "$shim" /usr/local/lib/libagentfs_interpose_shim.so
  echo "    agentfs shim: /usr/local/lib/libagentfs_interpose_shim.so" >&2
}

ah_project_effective_uid() {
  printf '%s' "${AH_PROJECT_EFFECTIVE_UID_FOR_TEST:-$(id -u)}"
}

ah_project_nix_global_state_dir() {
  printf '%s' "${AH_PROJECT_NIX_GLOBAL_STATE_DIR:-/nix/var/nix}"
}

ah_project_nix_daemon_socket() {
  printf '%s' "${AH_PROJECT_NIX_DAEMON_SOCKET:-$(ah_project_nix_global_state_dir)/daemon-socket/socket}"
}

ah_project_nix_store_dir() {
  printf '%s' "${AH_PROJECT_NIX_STORE_DIR:-/nix/store}"
}

ah_project_nix_validate_positive_int() {
  local name="$1"
  local value="$2"

  case "$value" in
  "" | *[!0-9]*)
    ah_project_fail "invalid $name='$value' (expected positive integer)"
    return 2
    ;;
  esac
  if [[ "$value" -lt 1 ]]; then
    ah_project_fail "invalid $name='$value' (expected positive integer)"
    return 2
  fi
}

ah_project_nix_effective_config() {
  local config="${NIX_CONFIG:-experimental-features = nix-command flakes}"

  if [[ -n "${AH_PROJECT_NIX_MAX_JOBS:-}" ]]; then
    ah_project_nix_validate_positive_int AH_PROJECT_NIX_MAX_JOBS "$AH_PROJECT_NIX_MAX_JOBS" ||
      return "$?"
    config+=$'\n'"max-jobs = $AH_PROJECT_NIX_MAX_JOBS"
  fi

  if [[ -n "${AH_PROJECT_NIX_CORES:-}" ]]; then
    ah_project_nix_validate_positive_int AH_PROJECT_NIX_CORES "$AH_PROJECT_NIX_CORES" ||
      return "$?"
    config+=$'\n'"cores = $AH_PROJECT_NIX_CORES"
  fi

  printf '%s\n' "$config"
}

ah_project_should_sudo_nix() {
  local mode="${AH_PROJECT_NIX_USE_SUDO:-auto}"

  case "$mode" in
  1 | true | yes)
    return 0
    ;;
  0 | false | no)
    return 1
    ;;
  auto | "") ;;
  *)
    ah_project_fail "invalid AH_PROJECT_NIX_USE_SUDO='$mode' (expected auto|1|0)"
    return 2
    ;;
  esac

  # NixOS-derived devcontainer images made with dockerTools can ship a
  # populated root-owned /nix/store without a running multi-user daemon.
  # Running `nix develop` as an unprivileged user in that shape either
  # falls back to a per-user chroot store or fails on /nix/var/nix/db
  # locks. Use root-owned Nix store operations only when there is no
  # daemon socket to mediate access, then chown workspace outputs at
  # the call sites.
  local state_dir daemon_socket db_dir store_dir
  state_dir="$(ah_project_nix_global_state_dir)"
  daemon_socket="$(ah_project_nix_daemon_socket)"
  db_dir="$state_dir/db"
  store_dir="$(ah_project_nix_store_dir)"

  if [[ -S "$daemon_socket" ]]; then
    return 1
  fi

  if [[ ! -e "$state_dir" ]]; then
    ah_project_can_sudo
    return
  fi

  if [[ -e "$db_dir" && ! -w "$db_dir" ]]; then
    ah_project_can_sudo
    return
  fi

  if [[ -e "$store_dir" && ! -w "$store_dir" ]]; then
    ah_project_can_sudo
    return
  fi

  return 1
}

ah_project_run_nix_once() {
  local nix_config="$1"
  shift

  if [[ "$(ah_project_effective_uid)" == "0" ]]; then
    env "NIX_CONFIG=$nix_config" nix "$@"
  elif ah_project_should_sudo_nix; then
    if ! ah_project_can_sudo; then
      ah_project_fail "Nix needs privileged store access but passwordless sudo is unavailable"
      return 1
    fi
    sudo -n env \
      "PATH=$PATH" \
      "HOME=${AH_PROJECT_NIX_SUDO_HOME:-/root}" \
      "NIX_CONFIG=$nix_config" \
      nix "$@"
  else
    env "NIX_CONFIG=$nix_config" nix "$@"
  fi
}

ah_project_nix_retry_attempts() {
  local attempts="${AH_PROJECT_NIX_RETRY_ATTEMPTS:-3}"
  case "$attempts" in
  "" | *[!0-9]*)
    ah_project_fail "invalid AH_PROJECT_NIX_RETRY_ATTEMPTS='$attempts'"
    return 2
    ;;
  esac
  if [[ "$attempts" -lt 1 ]]; then
    attempts=1
  fi
  printf '%s\n' "$attempts"
}

ah_project_nix_retry_delay_seconds() {
  local delay="${AH_PROJECT_NIX_RETRY_DELAY_SECONDS:-5}"
  case "$delay" in
  "" | *[!0-9]*)
    ah_project_fail "invalid AH_PROJECT_NIX_RETRY_DELAY_SECONDS='$delay'"
    return 2
    ;;
  esac
  printf '%s\n' "$delay"
}

ah_project_nix_failure_is_retryable() {
  local stdout_log="$1"
  local stderr_log="$2"
  local combined_log
  combined_log="$(mktemp)"
  cat "$stdout_log" "$stderr_log" >"$combined_log" 2>/dev/null || true

  local retryable=1
  if grep -Eqi \
    "unable to download 'https://(github\\.com|codeload\\.github\\.com)/[^']+/archive/[^']+': HTTP error 400|HTTP error (408|409|425|429|5[0-9][0-9])|Temporary failure in name resolution|Could not resolve host|Connection reset by peer|Connection timed out|TLS connection|SSL connect|network is unreachable" \
    "$combined_log"; then
    retryable=0
  fi

  rm -f "$combined_log"
  return "$retryable"
}

ah_project_run_nix() {
  local nix_config
  local attempts delay attempt status stdout_log stderr_log
  nix_config="$(ah_project_nix_effective_config)" || return "$?"
  attempts="$(ah_project_nix_retry_attempts)" || return "$?"
  delay="$(ah_project_nix_retry_delay_seconds)" || return "$?"
  stdout_log="$(mktemp)"
  stderr_log="$(mktemp)"
  attempt=1

  while true; do
    : >"$stdout_log"
    : >"$stderr_log"
    status=0
    ah_project_run_nix_once "$nix_config" "$@" >"$stdout_log" 2>"$stderr_log" || status=$?
    if [[ "$status" -eq 0 ]]; then
      cat "$stdout_log"
      cat "$stderr_log" >&2
      rm -f "$stdout_log" "$stderr_log"
      return 0
    fi

    if [[ "$attempt" -ge "$attempts" ]] ||
      ! ah_project_nix_failure_is_retryable "$stdout_log" "$stderr_log"; then
      cat "$stdout_log"
      cat "$stderr_log" >&2
      rm -f "$stdout_log" "$stderr_log"
      return "$status"
    fi

    echo "WARN: nix command failed with a transient fetch error (attempt $attempt/$attempts); retrying in ${delay}s" >&2
    tail -20 "$stderr_log" >&2 || true
    if [[ "$delay" -gt 0 ]]; then
      sleep "$delay"
    fi
    attempt=$((attempt + 1))
  done
}

ah_project_develop_ref() {
  local flake_ref="${AH_NIX_FLAKE_REF:-path:.}"
  local shell_name="${AH_NIX_DEVSHELL:-default}"
  if [[ -n "$shell_name" && "$shell_name" != "default" ]]; then
    printf '%s#%s' "$flake_ref" "$shell_name"
  else
    printf '%s' "$flake_ref"
  fi
}

ah_project_run_nix_develop() {
  local ref
  ref="$(ah_project_develop_ref)"
  ah_project_run_nix develop "$ref" --accept-flake-config --command "$@"
}

ah_project_run_devshell_command() {
  if command -v ah-agent-devshell-exec >/dev/null 2>&1; then
    local shell_name="${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-default}}"
    env "AH_AGENT_NIX_DEVSHELL=$shell_name" ah-agent-devshell-exec "$@"
  else
    ah_project_run_nix_develop "$@"
  fi
}

ah_project_cached_devshell_required_commands() {
  printf '%s\n' \
    codex \
    cargo \
    cargo-sort \
    cargo-nextest \
    just \
    rg \
    prek \
    prettier \
    addlicense \
    yarn \
    cspell \
    markdownlint-cli2 \
    nixfmt \
    shfmt \
    taplo
}

ah_project_bash_shebang() {
  local bash_path
  bash_path="$(command -v bash 2>/dev/null || true)"
  if [[ "$bash_path" == /* ]]; then
    printf '#!%s\n' "$bash_path"
  else
    printf '#!/usr/bin/env bash\n'
  fi
}

ah_project_codex_sanitized_path() {
  if [[ -n "${AH_PROJECT_CODEX_SANITIZED_PATH:-}" ]]; then
    printf '%s\n' "$AH_PROJECT_CODEX_SANITIZED_PATH"
    return 0
  fi

  local user_name
  user_name="$(id -un 2>/dev/null || printf '%s' "${USER:-agent}")"
  printf '%s\n' "/run/wrappers/bin:$HOME/.nix-profile/bin:/nix/profile/bin:$HOME/.local/state/nix/profile/bin:/etc/profiles/per-user/$user_name/bin:$(ah_project_nix_global_state_dir)/profiles/default/bin:/run/current-system/sw/bin"
}

ah_project_install_dir() {
  local dir="$1"

  if [[ -d "$dir" && -w "$dir" ]]; then
    return 0
  fi

  if [[ "$dir" == "$HOME/"* || "$dir" == "$HOME" ]]; then
    install -d -m 0755 "$dir" 2>/dev/null
    return
  fi

  if ah_project_can_sudo; then
    sudo -n install -d -m 0755 "$dir"
    return
  fi

  return 1
}

ah_project_select_sanitized_tool_bin_dir() {
  local candidate

  if [[ -n "${AH_AGENT_SANITIZED_TOOL_BIN_DIR:-}" ]]; then
    ah_project_install_dir "$AH_AGENT_SANITIZED_TOOL_BIN_DIR" || return 1
    printf '%s\n' "$AH_AGENT_SANITIZED_TOOL_BIN_DIR"
    return 0
  fi

  for candidate in \
    "$HOME/.local/state/nix/profile/bin" \
    "$HOME/.nix-profile/bin" \
    /nix/profile/bin; do
    if ah_project_install_dir "$candidate" >/dev/null 2>&1; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done

  return 1
}

ah_project_install_cached_devshell_tool_shims() {
  local wrapper_path="$1"
  local shell_name="$2"
  local shim_dir wrapper_quoted shell_quoted cmd cmd_quoted shim_tmp

  if ! shim_dir="$(ah_project_select_sanitized_tool_bin_dir)"; then
    ah_project_fail "could not install cached devshell tool shims into a Codex sanitized PATH directory"
    return 1
  fi

  printf -v wrapper_quoted '%q' "$wrapper_path"
  printf -v shell_quoted '%q' "$shell_name"

  while IFS= read -r cmd; do
    [[ -n "$cmd" ]] || continue
    printf -v cmd_quoted '%q' "$cmd"
    shim_tmp="$(mktemp)"
    ah_project_bash_shebang >"$shim_tmp"
    cat >>"$shim_tmp" <<EOF
set -euo pipefail

default_shell=$shell_quoted
export AH_AGENT_NIX_DEVSHELL="\${AH_AGENT_NIX_DEVSHELL:-\${AH_NIX_DEVSHELL:-\$default_shell}}"
exec $wrapper_quoted $cmd_quoted "\$@"
EOF
    chmod 0755 "$shim_tmp"
    if [[ -w "$shim_dir" ]]; then
      install -m 0755 "$shim_tmp" "$shim_dir/$cmd"
    elif ah_project_can_sudo; then
      sudo -n install -m 0755 "$shim_tmp" "$shim_dir/$cmd"
    else
      rm -f "$shim_tmp"
      ah_project_fail "cached devshell shim directory '$shim_dir' is not writable"
      return 1
    fi
    rm -f "$shim_tmp"
  done < <(ah_project_cached_devshell_required_commands)
}

ah_project_install_cached_devshell() {
  local build_root="$1"
  local shell_name="${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-default}}"
  local safe_name out_dir env_tmp wrapper_tmp wrapper_path

  if [[ ! -f "$build_root/flake.nix" ]]; then
    return 0
  fi

  safe_name="$(printf '%s' "$shell_name" | tr -c 'A-Za-z0-9_.-' '_')"
  out_dir="${AH_AGENT_DEVSHELL_DIR:-/opt/agent-harbor/devshells}"
  env_tmp="$(mktemp)"
  wrapper_tmp="$(mktemp)"

  ah_project_log "caching nix develop environment $(ah_project_develop_ref)"
  (cd "$build_root" && ah_project_run_nix print-dev-env "$(ah_project_develop_ref)" --accept-flake-config) >"$env_tmp"
  chmod 0644 "$env_tmp"

  ah_project_bash_shebang >"$wrapper_tmp"
  cat >>"$wrapper_tmp" <<'EOF'
set -euo pipefail

shell_name="${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-default}}"
safe_name="${shell_name//[!A-Za-z0-9_.-]/_}"
env_file="${AH_AGENT_DEVSHELL_ENV_FILE:-${AH_AGENT_DEVSHELL_DIR:-/opt/agent-harbor/devshells}/${safe_name}.sh}"

if [[ "$#" -eq 0 ]]; then
  echo "usage: ah-agent-devshell-exec <command> [args...]" >&2
  exit 64
fi

if [[ ! -r "$env_file" ]]; then
  echo "cached devshell environment not found: $env_file" >&2
  exit 127
fi

set +u
# shellcheck disable=SC1090
source "$env_file" >/dev/null
set -u
export IN_NIX_SHELL="${IN_NIX_SHELL:-cached-ah-agent-devshell}"
export AH_DEV_MODE="${AH_DEV_MODE:-1}"

exec "$@"
EOF
  chmod 0755 "$wrapper_tmp"

  if ah_project_can_sudo; then
    sudo -n install -d -m 0755 "$out_dir"
    sudo -n install -m 0644 "$env_tmp" "$out_dir/$safe_name.sh"
    sudo -n install -d -m 0755 /usr/local/bin
    sudo -n install -m 0755 "$wrapper_tmp" /usr/local/bin/ah-agent-devshell-exec
    wrapper_path="/usr/local/bin/ah-agent-devshell-exec"
  else
    install -d -m 0755 "$out_dir"
    install -m 0644 "$env_tmp" "$out_dir/$safe_name.sh"
    install -d -m 0755 "$HOME/.local/bin"
    install -m 0755 "$wrapper_tmp" "$HOME/.local/bin/ah-agent-devshell-exec"
    wrapper_path="$HOME/.local/bin/ah-agent-devshell-exec"
  fi

  rm -f "$env_tmp" "$wrapper_tmp"
  ah_project_install_cached_devshell_tool_shims "$wrapper_path" "$shell_name"
}

ah_project_verify_devshell_agent_clis() {
  local cached_devshell=0
  local command_surface="development shell"
  if command -v ah-agent-devshell-exec >/dev/null 2>&1; then
    cached_devshell=1
    command_surface="cached agent devshell"
  fi

  ah_project_log "verifying $command_surface command surface"
  local required_commands
  required_commands="$(ah_project_cached_devshell_required_commands | tr "\n" " ")"
  AH_PROJECT_DEVSHELL_COMMAND_SURFACE="$command_surface" \
    AH_PROJECT_CACHED_DEVSHELL_REQUIRED_COMMANDS="$required_commands" \
    ah_project_run_devshell_command bash -c '
    set -euo pipefail
    missing=0
    for cmd in $AH_PROJECT_CACHED_DEVSHELL_REQUIRED_COMMANDS; do
      [[ -n "$cmd" ]] || continue
      if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "FAIL: $AH_PROJECT_DEVSHELL_COMMAND_SURFACE cannot resolve $cmd" >&2
        missing=1
      fi
    done
    exit "$missing"
  ' || return

  if [[ "$cached_devshell" != "1" ]]; then
    return 0
  fi

  ah_project_log "verifying cached agent devshell shims on Codex sanitized PATH"
  local sanitized_path bash_bin
  sanitized_path="$(ah_project_codex_sanitized_path)"
  bash_bin="${BASH:-bash}"
  env \
    "AH_AGENT_NIX_DEVSHELL=${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-default}}" \
    "AH_PROJECT_CACHED_DEVSHELL_REQUIRED_COMMANDS=$required_commands" \
    "PATH=$sanitized_path" \
    "$bash_bin" -c '
      set -euo pipefail
      missing=0
      for cmd in $AH_PROJECT_CACHED_DEVSHELL_REQUIRED_COMMANDS; do
        [[ -n "$cmd" ]] || continue
        if ! command -v "$cmd" >/dev/null 2>&1; then
          echo "FAIL: cached agent devshell sanitized PATH cannot resolve $cmd" >&2
          missing=1
        fi
      done
      exit "$missing"
    '
}

ah_project_verify_cached_devshell_agent_clis() {
  if ! command -v ah-agent-devshell-exec >/dev/null 2>&1; then
    return 0
  fi

  ah_project_verify_devshell_agent_clis
}

ah_project_source_nix_profiles() {
  local user_home="$1"
  local nix_profile
  for nix_profile in \
    "$user_home/.nix-profile/etc/profile.d/nix.sh" \
    /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh \
    /etc/profile.d/nix.sh; do
    if [[ -r "$nix_profile" ]]; then
      # shellcheck disable=SC1090
      source "$nix_profile"
      return 0
    fi
  done
}

ah_project_chown_if_needed() {
  local uid gid
  uid="$(id -u)"
  gid="$(id -g)"
  if [[ "$uid" == "0" ]]; then
    return 0
  fi

  local path owner_ids
  for path in "$@"; do
    [[ -e "$path" ]] || continue

    # Starting-point build caches commonly contain hundreds of thousands of
    # files. Avoid walking the entire tree when its root already has the guest
    # developer's ownership; build tools create descendants as that same user.
    owner_ids="$(stat -c '%u:%g' -- "$path" 2>/dev/null || stat -f '%u:%g' "$path" 2>/dev/null || true)"
    if [[ "$owner_ids" == "$uid:$gid" ]]; then
      continue
    fi

    if ah_project_can_sudo; then
      sudo -n chown -R "$uid:$gid" "$path"
    fi
  done
}

ah_project_path_is_git_checkout() {
  local path="$1"
  if command -v git >/dev/null 2>&1 && git -C "$path" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    return 0
  fi
  [[ -d "$path/.git" || -f "$path/.git" || -L "$path/.git" ]]
}

ah_project_mark_git_source_safe() {
  local path="$1"
  if ! command -v git >/dev/null 2>&1; then
    return 0
  fi

  local candidates=("$path" "$path/.git")
  if [[ -f "$path/.git" ]]; then
    local gitdir_line gitdir gitdir_target gitdir_abs
    IFS= read -r gitdir_line <"$path/.git" || gitdir_line=""
    if [[ "$gitdir_line" == gitdir:* ]]; then
      gitdir="${gitdir_line#gitdir:}"
      gitdir="${gitdir#"${gitdir%%[![:space:]]*}"}"
      gitdir="${gitdir%"${gitdir##*[![:space:]]}"}"
      case "$gitdir" in
      /*)
        gitdir_target="$gitdir"
        ;;
      *)
        gitdir_target="$path/$gitdir"
        ;;
      esac
      if [[ -d "$gitdir_target" ]]; then
        gitdir_abs="$(cd "$gitdir_target" && pwd -P)"
        candidates+=("$gitdir_abs")
      fi
    fi
  fi

  local candidate
  for candidate in "${candidates[@]}"; do
    if [[ ! -e "$candidate" && ! -L "$candidate" ]]; then
      continue
    fi
    if ! git config --global --add safe.directory "$candidate" >/dev/null 2>&1; then
      echo "WARN: could not mark git source '$candidate' as a safe.directory" >&2
    fi
  done
}

ah_project_verify_source_root() {
  local source_root="$1"
  if [[ ! -d "$source_root" ]]; then
    ah_project_fail "project source root '$source_root' is missing"
    return 1
  fi
  ah_project_mark_git_source_safe "$source_root" || return 1
  if ! ah_project_path_is_git_checkout "$source_root"; then
    ah_project_fail "project source root '$source_root' is not a git checkout"
    return 1
  fi
}

ah_project_validate_build_root() {
  local source_root="$1"
  local build_root="$2"

  if [[ -z "$build_root" || "$build_root" == "/" ]]; then
    ah_project_fail "refusing to use unsafe project build root '$build_root'"
    return 1
  fi

  case "$build_root" in
  /bin | /boot | /dev | /etc | /home | /mnt | /nix | /opt | /private | /root | /run | /sbin | /sys | /tmp | /usr | /Users | /var | /Volumes | /workspaces)
    ah_project_fail "refusing to use unsafe project build root '$build_root'"
    return 1
    ;;
  /home/* | /Users/*)
    # A project checkout under a user's home is expected; the home
    # directory itself is not a valid disposable checkout root.
    if [[ "$(dirname "$build_root")" == "/home" || "$(dirname "$build_root")" == "/Users" ]]; then
      ah_project_fail "refusing to use unsafe project build root '$build_root'"
      return 1
    fi
    ;;
  /workspaces/* | /mnt/*)
    # Likewise, /workspaces/<project> is valid for devcontainers, but
    # /workspaces or /mnt/workspaces would delete mounted source roots.
    if [[ "$(dirname "$build_root")" == "/" || "$(dirname "$build_root")" == "/mnt" ]]; then
      ah_project_fail "refusing to use unsafe project build root '$build_root'"
      return 1
    fi
    ;;
  esac

  local source_real build_real
  source_real="$(cd "$source_root" && pwd -P)"
  if [[ -e "$build_root" ]]; then
    build_real="$(cd "$build_root" && pwd -P)"
    if [[ "$source_real" == "$build_real"/* ]]; then
      ah_project_fail "refusing to use build root '$build_root' because it contains source root '$source_root'"
      return 1
    fi
  fi
}

ah_project_checkout_from_source() {
  local source_root="$1"
  local build_root="$2"
  local require_platform="${3:-1}"

  ah_project_verify_source_root "$source_root" || return 1
  ah_project_validate_build_root "$source_root" "$build_root" || return 1

  if [[ "${AH_PROJECT_SOURCE_IS_EMBEDDED_CONTEXT:-0}" == "1" && "$source_root" != "$build_root" ]]; then
    local source_real build_real source_is_mount
    source_real="$(cd "$source_root" && pwd -P)"
    build_real="$(cd "$build_root" 2>/dev/null && pwd -P || true)"
    if [[ -n "$build_real" && "$source_real" == "$build_real" ]]; then
      ah_project_log "using embedded project source already materialized at $build_root"
      if [[ "$require_platform" == "1" && ! -e "$build_root/platform/.git" ]]; then
        ah_project_fail "platform submodule is not available at '$build_root/platform'"
        return 1
      fi
      return 0
    fi

    source_is_mount=0
    if command -v mountpoint >/dev/null 2>&1 && mountpoint -q "$source_root"; then
      source_is_mount=1
    fi

    mkdir -p "$(dirname "$build_root")"
    rm -rf "$build_root"
    if [[ "$source_is_mount" != "1" ]] && mv "$source_root" "$build_root"; then
      ah_project_log "moving embedded project source $source_root -> $build_root"
      ln -s "$build_root" "$source_root"
    else
      ah_project_log "materializing embedded mounted project source $source_root -> $build_root"
      ah_project_clone_dirty_tracked_source "$source_root" "$build_root" "$require_platform"
      return
    fi
    ah_project_verify_source_root "$build_root" || return 1
    if [[ "$require_platform" == "1" && ! -e "$build_root/platform/.git" ]]; then
      ah_project_fail "platform submodule is not available at '$build_root/platform'"
      return 1
    fi
    return 0
  fi

  mkdir -p "$(dirname "$build_root")"
  ah_project_mark_git_source_safe "$source_root" || return 1
  if ! ah_project_path_is_git_checkout "$build_root"; then
    ah_project_log "cloning project source $source_root -> $build_root"
    rm -rf "$build_root"
    git clone "$source_root" "$build_root"
  else
    ah_project_log "refreshing project checkout $build_root from $source_root"
    git -C "$build_root" fetch "$source_root"
    git -C "$build_root" reset --hard FETCH_HEAD
  fi

  ah_project_init_submodules_from_source "$source_root" "$build_root" "$require_platform"
}

ah_project_clone_dirty_tracked_source() {
  local source_root="$1"
  local build_root="$2"
  local require_platform="${3:-1}"

  ah_project_mark_git_source_safe "$source_root" || return 1
  git clone "$source_root" "$build_root"
  ah_project_apply_dirty_tracked_diff "$source_root" "$build_root" 1 || return 1
  ah_project_init_submodules_from_source "$source_root" "$build_root" "$require_platform" ||
    return 1
  ah_project_apply_submodule_dirty_tracked_diffs "$source_root" "$build_root" 1 || return 1
  ah_project_verify_source_root "$build_root" || return 1
  if [[ "$require_platform" == "1" && ! -e "$build_root/platform/.git" ]]; then
    ah_project_fail "platform submodule is not available at '$build_root/platform'"
    return 1
  fi
}

ah_project_apply_dirty_tracked_diff() {
  local source_root="$1"
  local build_root="$2"
  local precomputed_only="${3:-0}"
  local diff_file cleanup_diff

  cleanup_diff=0
  diff_file="$source_root/.ah-vm-dirty.patch"
  if [[ ! -r "$diff_file" ]]; then
    if [[ "$precomputed_only" == "1" ]]; then
      return 0
    fi
    diff_file="$(mktemp)"
    cleanup_diff=1
    if ! git -C "$source_root" diff --binary --ignore-submodules=all HEAD -- >"$diff_file"; then
      rm -f "$diff_file"
      ah_project_fail "could not compute dirty tracked diff for '$source_root'"
      return 1
    fi
  fi

  if [[ -s "$diff_file" ]]; then
    ah_project_log "applying dirty tracked diff $source_root -> $build_root"
    if ! git -C "$build_root" apply --binary --whitespace=nowarn "$diff_file"; then
      if [[ "$cleanup_diff" == "1" ]]; then
        rm -f "$diff_file"
      fi
      ah_project_fail "could not apply dirty tracked diff to '$build_root'"
      return 1
    fi
  fi
  if [[ "$cleanup_diff" == "1" ]]; then
    rm -f "$diff_file"
  fi
}

ah_project_apply_submodule_dirty_tracked_diffs() {
  local source_root="$1"
  local build_root="$2"
  local precomputed_only="${3:-0}"

  if [[ ! -f "$source_root/.gitmodules" ]]; then
    return 0
  fi

  local entries
  entries="$(git -C "$source_root" config -f .gitmodules --get-regexp '^submodule\..*\.path$' || true)"
  if [[ -z "$entries" ]]; then
    return 0
  fi

  local key path source_submodule build_submodule
  while IFS= read -r entry; do
    [[ -n "$entry" ]] || continue
    key="${entry%%[[:space:]]*}"
    path="${entry#*[[:space:]]}"
    source_submodule="$source_root/$path"
    build_submodule="$build_root/$path"
    if ah_project_path_is_git_checkout "$source_submodule" &&
      ah_project_path_is_git_checkout "$build_submodule"; then
      ah_project_apply_dirty_tracked_diff "$source_submodule" "$build_submodule" "$precomputed_only" || return 1
    fi
  done <<<"$entries"
}

ah_project_init_submodules_from_source() {
  local source_root="$1"
  local build_root="$2"
  local require_platform="${3:-1}"

  if [[ ! -f "$build_root/.gitmodules" ]]; then
    return 0
  fi

  ah_project_rewrite_submodule_urls_from_source "$source_root" "$build_root" "$require_platform" ||
    return 1

  ah_project_log "initializing submodules from project source"
  git -C "$build_root" -c protocol.file.allow=always submodule update --init --recursive

  if [[ "$require_platform" == "1" && ! -e "$build_root/platform/.git" ]]; then
    ah_project_fail "platform submodule is not available at '$build_root/platform'"
    return 1
  fi
}

ah_project_rewrite_submodule_urls_from_source() {
  local source_root="$1"
  local build_root="$2"
  local require_platform="${3:-1}"

  local entries
  entries="$(git -C "$build_root" config -f .gitmodules --get-regexp '^submodule\..*\.path$' || true)"
  if [[ -z "$entries" ]]; then
    return 0
  fi

  local key path name source_submodule
  while IFS= read -r entry; do
    [[ -n "$entry" ]] || continue
    key="${entry%%[[:space:]]*}"
    path="${entry#*[[:space:]]}"
    name="${key#submodule.}"
    name="${name%.path}"
    source_submodule="$source_root/$path"

    if ah_project_path_is_git_checkout "$source_submodule"; then
      ah_project_mark_git_source_safe "$source_submodule" || return 1
      git -C "$build_root" config "submodule.$name.url" "$source_submodule"
    elif [[ "$name" == "platform" && "$require_platform" == "1" ]]; then
      ah_project_fail "platform submodule source '$source_submodule' is missing"
      return 1
    fi
  done <<<"$entries"
}
ah_project_warm_nix_develop() {
  local build_root="$1"
  if [[ ! -f "$build_root/flake.nix" ]]; then
    ah_project_fail "no flake.nix at $build_root"
    return 1
  fi
  ah_project_log "warming nix develop $(ah_project_develop_ref)"
  (cd "$build_root" && ah_project_run_nix_develop true)
}

ah_project_yarn_install() {
  local build_root="$1"
  local nix_required="${2:-1}"

  if [[ ! -f "$build_root/package.json" || ! -f "$build_root/yarn.lock" ]]; then
    return 0
  fi

  ah_project_log "running yarn install in $build_root"
  if [[ "$nix_required" == "1" ]]; then
    (cd "$build_root" && ah_project_run_nix_develop yarn install --immutable)
  elif command -v yarn >/dev/null 2>&1; then
    (cd "$build_root" && yarn install --immutable)
  else
    ah_project_fail "package.json/yarn.lock present but yarn is not available"
    return 1
  fi
  ah_project_chown_if_needed "$build_root/node_modules" "$build_root/.yarn/install-state.gz"
}
