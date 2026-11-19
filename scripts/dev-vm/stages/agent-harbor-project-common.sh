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

ah_project_find_agentharborfs_interpose_shim() {
  local source_root="${1:-}"
  local target_root="${CARGO_TARGET_DIR:-$source_root/target}"
  local candidate

  if [[ -n "${AH_HOST_AGENTHARBORFS_INTERPOSE_SHIM_PATH:-}" && -f "$AH_HOST_AGENTHARBORFS_INTERPOSE_SHIM_PATH" ]]; then
    printf '%s\n' "$AH_HOST_AGENTHARBORFS_INTERPOSE_SHIM_PATH"
    return 0
  fi

  for candidate in \
    "$target_root"/debug/libagentharborfs_interpose_shim.so \
    "$target_root"/debug/deps/libagentharborfs_interpose_shim*.so \
    "$target_root"/release/libagentharborfs_interpose_shim.so \
    "$target_root"/release/deps/libagentharborfs_interpose_shim*.so \
    /tmp/ah-vm-build/libagentharborfs_interpose_shim.so \
    /tmp/ah-vm-build/libagentharborfs_interpose_shim*.so; do
    if [[ -f "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done

  return 1
}

ah_project_install_agentharborfs_interpose_shim() {
  local source_root="${1:-}"
  local shim

  if ! shim="$(ah_project_find_agentharborfs_interpose_shim "$source_root")"; then
    echo "WARN: host-built AgentHarborFS interpose shim missing; keeping base-image shim state" >&2
    return 0
  fi
  if ! ah_project_can_sudo; then
    echo "WARN: passwordless sudo unavailable; cannot install AgentHarborFS interpose shim from $shim" >&2
    return 0
  fi

  echo ">>> installing AgentHarborFS interpose shim from $shim" >&2
  sudo -n install -d -m 0755 /usr/local/lib
  sudo -n install -m 0644 "$shim" /usr/local/lib/libagentharborfs_interpose_shim.so
  echo "    agentharborfs shim: /usr/local/lib/libagentharborfs_interpose_shim.so" >&2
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

ah_project_nix_privileged_config() {
  local config="experimental-features = nix-command flakes"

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
  # daemon socket to mediate access. Project shell hooks and commands
  # must remain in the original stage user's security context.
  local state_dir daemon_socket db_dir store_dir
  state_dir="$(ah_project_nix_global_state_dir)"
  daemon_socket="$(ah_project_nix_daemon_socket)"
  db_dir="$state_dir/db"
  store_dir="$(ah_project_nix_store_dir)"

  if [[ -S "$daemon_socket" ]]; then
    return 1
  fi

  if [[ ! -e "$state_dir" ]]; then
    return 0
  fi

  if [[ -e "$db_dir" && ! -w "$db_dir" ]]; then
    return 0
  fi

  if [[ -e "$store_dir" && ! -w "$store_dir" ]]; then
    return 0
  fi

  return 1
}

ah_project_trusted_system_tool() {
  local name="$1"
  local candidate

  for candidate in \
    "/usr/bin/$name" \
    "/bin/$name" \
    "/run/current-system/sw/bin/$name" \
    "/nix/var/nix/profiles/default/bin/$name"; do
    if [[ -x "$candidate" ]]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done

  ah_project_fail "required trusted system tool '$name' is unavailable"
  return 127
}

ah_project_path_owner_uid() {
  local path="$1"
  local stat_bin

  stat_bin="$(ah_project_trusted_system_tool stat)" || return
  "$stat_bin" -c '%u' -- "$path" 2>/dev/null || "$stat_bin" -f '%u' "$path" 2>/dev/null
}

ah_project_realpath() {
  local path="$1"
  local realpath_bin

  realpath_bin="$(ah_project_trusted_system_tool realpath)" || return
  "$realpath_bin" "$path" 2>/dev/null
}

ah_project_path_is_root_controlled() {
  local path="$1"
  local current owner_uid is_target=1

  if [[ "$path" != /* || (! -e "$path" && ! -L "$path") ]]; then
    return 1
  fi

  current="$path"
  while true; do
    owner_uid="$(ah_project_path_owner_uid "$current")" || return
    if [[ "$owner_uid" != "0" ]]; then
      return 1
    fi
    if [[ -w "$current" ]]; then
      # A root-owned sticky parent such as /nix/store or /tmp protects entries
      # owned by other users. The selected path itself must never be writable.
      if [[ "$is_target" == "1" || ! -d "$current" || ! -k "$current" ]]; then
        return 1
      fi
    fi
    if [[ "$current" == "/" ]]; then
      break
    fi
    current="${current%/*}"
    if [[ -z "$current" ]]; then
      current="/"
    fi
    is_target=0
  done
}

ah_project_privileged_nix_executable() {
  local nix_path resolved_nix store_dir resolved_store relative_nix store_item

  nix_path="$(command -v nix 2>/dev/null)" || {
    ah_project_fail "nix is not available on PATH"
    return 127
  }
  if [[ "$nix_path" != /* ]]; then
    ah_project_fail "refusing non-absolute Nix executable '$nix_path' for privileged realization"
    return 126
  fi

  resolved_nix="$(ah_project_realpath "$nix_path")" || resolved_nix=""
  if [[ -z "${resolved_nix:-}" || ! -f "$resolved_nix" || ! -x "$resolved_nix" ]]; then
    ah_project_fail "could not resolve executable Nix binary '$nix_path'"
    return 126
  fi

  store_dir="$(ah_project_nix_store_dir)"
  resolved_store="$(cd "$store_dir" 2>/dev/null && pwd -P)" || {
    ah_project_fail "could not resolve Nix store '$store_dir' for privileged realization"
    return 126
  }
  case "$resolved_nix" in
  "$resolved_store"/*) ;;
  *)
    ah_project_fail "refusing Nix executable outside '$resolved_store': '$resolved_nix'"
    return 126
    ;;
  esac
  relative_nix="${resolved_nix#"$resolved_store"/}"
  store_item="${relative_nix%%/*}"
  if [[ -z "$store_item" || "$relative_nix" != "$store_item/bin/nix" ]]; then
    ah_project_fail "refusing non-canonical Nix store executable '$resolved_nix'"
    return 126
  fi
  if ! ah_project_path_is_root_controlled "$resolved_nix"; then
    ah_project_fail "privileged Nix executable and its path must be root-owned and not replaceable by the stage user: '$resolved_nix'"
    return 126
  fi

  printf '%s\n' "$resolved_nix"
}

ah_project_privileged_nix_path() {
  local nix_bin="$1"
  local safe_path nix_bin_dir path_entry canonical_entry
  local -a path_entries=()

  nix_bin_dir="${nix_bin%/*}"
  nix_bin_dir="$(cd "$nix_bin_dir" && pwd -P)" || return
  safe_path=""
  path_entries=(
    "$nix_bin_dir"
    /nix/var/nix/profiles/default/bin
    /run/current-system/sw/bin
    /usr/local/sbin
    /usr/local/bin
    /usr/sbin
    /usr/bin
    /sbin
    /bin
  )
  for path_entry in "${path_entries[@]}"; do
    if [[ ! -d "$path_entry" ]]; then
      continue
    fi
    canonical_entry="$(cd "$path_entry" 2>/dev/null && pwd -P)" || continue
    if ! ah_project_path_is_root_controlled "$canonical_entry"; then
      continue
    fi
    if [[ -z "$safe_path" ]]; then
      safe_path="$canonical_entry"
    else
      case ":$safe_path:" in
      *":$canonical_entry:"*) ;;
      *) safe_path+=":$canonical_entry" ;;
      esac
    fi
  done

  if [[ -z "$safe_path" ]]; then
    ah_project_fail "could not construct a root-controlled PATH for privileged Nix"
    return 126
  fi

  printf '%s\n' "$safe_path"
}

ah_project_privileged_nix_home() {
  local home="${AH_PROJECT_NIX_SUDO_HOME:-/root}"
  local resolved_home

  if [[ "$home" != /* || ! -d "$home" ]]; then
    ah_project_fail "privileged Nix HOME must be an absolute existing directory: '$home'"
    return 126
  fi
  resolved_home="$(ah_project_realpath "$home")" || resolved_home=""
  if [[ -z "${resolved_home:-}" ]] || ! ah_project_path_is_root_controlled "$resolved_home"; then
    ah_project_fail "privileged Nix HOME must be root-owned and not replaceable by the stage user: '$home'"
    return 126
  fi

  printf '%s\n' "$resolved_home"
}

ah_project_privileged_nix_ca_bundle() {
  local variable candidate resolved_candidate

  if [[ "${NIX_SSL_CERT_FILE+x}" == "x" ]]; then
    variable="NIX_SSL_CERT_FILE"
    candidate="$NIX_SSL_CERT_FILE"
  elif [[ "${SSL_CERT_FILE+x}" == "x" ]]; then
    variable="SSL_CERT_FILE"
    candidate="$SSL_CERT_FILE"
  else
    return 1
  fi

  if [[ -z "$candidate" || "$candidate" != /* ]]; then
    ah_project_fail "refusing unsafe configured $variable: expected an absolute certificate-bundle path, got '${candidate:-<empty>}'"
    return 126
  fi
  resolved_candidate="$(ah_project_realpath "$candidate")" || resolved_candidate=""
  if [[ -z "$resolved_candidate" || "$resolved_candidate" != /* || ! -f "$resolved_candidate" || -L "$resolved_candidate" || ! -s "$resolved_candidate" ]]; then
    ah_project_fail "refusing unsafe configured $variable='$candidate': path must resolve to a canonical, nonempty regular certificate bundle"
    return 126
  fi
  if ! ah_project_path_is_root_controlled "$resolved_candidate"; then
    ah_project_fail "refusing unsafe configured $variable='$candidate': resolved certificate bundle must be root-owned and not replaceable by the stage user: '$resolved_candidate'"
    return 126
  fi

  printf '%s\n' "$resolved_candidate"
}

ah_project_run_nix_once() {
  local nix_config="$1"
  shift

  if [[ "$(ah_project_effective_uid)" == "0" ]]; then
    env "NIX_CONFIG=$nix_config" nix "$@"
  else
    local sudo_status
    if ah_project_should_sudo_nix; then
      # `nix develop --command` evaluates the project's shellHook before
      # running the command. Never move either operation across the privilege
      # boundary: root may only realize and print the environment description.
      if [[ "${1:-}" != "print-dev-env" ]]; then
        ah_project_fail "refusing privileged 'nix ${1:-<missing>}': only 'nix print-dev-env' may run through sudo"
        return 126
      fi
      if [[ "$#" -ne 3 || "${2:-}" == -* || "${3:-}" != "--accept-flake-config" ]]; then
        ah_project_fail "refusing unsafe privileged nix print-dev-env arguments"
        return 126
      fi
      if ! command -v sudo >/dev/null 2>&1; then
        ah_project_fail "Nix needs privileged store access but passwordless sudo is unavailable"
        return 1
      fi
      local nix_bin privileged_path privileged_home privileged_nix_config
      local ca_bundle ca_bundle_status
      local -a privileged_ca_environment=()
      ca_bundle=""
      ca_bundle_status=0
      ca_bundle="$(ah_project_privileged_nix_ca_bundle)" || ca_bundle_status=$?
      if [[ "$ca_bundle_status" -gt 1 ]]; then
        return "$ca_bundle_status"
      fi
      if [[ "$ca_bundle_status" -eq 0 ]]; then
        privileged_ca_environment=(
          "NIX_SSL_CERT_FILE=$ca_bundle"
          "SSL_CERT_FILE=$ca_bundle"
        )
      fi
      nix_bin="$(ah_project_privileged_nix_executable)" || return
      privileged_path="$(ah_project_privileged_nix_path "$nix_bin")" || return
      privileged_home="$(ah_project_privileged_nix_home)" || return
      privileged_nix_config="$(ah_project_nix_privileged_config)" || return
      # Start from an empty environment. The stage sudoers policy preserves
      # variables such as NIX_CONFIG and LD_PRELOAD, so assignment-only env
      # invocation would still permit user config, remote-store, or plugin
      # injection into the root Nix process.
      sudo -n /usr/bin/env -i \
        "PATH=$privileged_path" \
        "HOME=$privileged_home" \
        "NIX_CONFIG=$privileged_nix_config" \
        "${privileged_ca_environment[@]}" \
        "$nix_bin" "$@"
      return
    else
      sudo_status=$?
      if [[ "$sudo_status" -gt 1 ]]; then
        return "$sudo_status"
      fi
    fi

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

ah_project_private_temp_file() {
  local label="${1:-tmp}"
  local temp_dir="${TMPDIR:-/tmp}"
  local temp_path

  case "$label" in
  "" | *[!A-Za-z0-9_.-]*)
    ah_project_fail "invalid private temporary-file label '$label'"
    return 2
    ;;
  esac
  if [[ ! -d "$temp_dir" || ! -w "$temp_dir" ]]; then
    ah_project_fail "temporary directory '$temp_dir' is not writable"
    return 1
  fi

  temp_path="$(umask 077 && mktemp "$temp_dir/ah-project-$label.XXXXXXXXXX")" || return
  if [[ ! -f "$temp_path" || -L "$temp_path" || ! -O "$temp_path" ]]; then
    rm -f -- "$temp_path" 2>/dev/null || true
    ah_project_fail "private temporary file '$temp_path' is not a regular file owned by the stage user"
    return 1
  fi
  chmod 0600 -- "$temp_path" || {
    local status=$?
    rm -f -- "$temp_path" 2>/dev/null || true
    return "$status"
  }
  printf '%s\n' "$temp_path"
}

ah_project_capture_nix_devshell_environment() {
  local env_file="$1"
  local ref="$2"
  local status=0

  if [[ ! -f "$env_file" || -L "$env_file" || ! -O "$env_file" ]]; then
    ah_project_fail "Nix devshell environment target '$env_file' is not a regular file owned by the stage user"
    return 1
  fi

  ah_project_run_nix print-dev-env "$ref" --accept-flake-config >"$env_file" || status=$?
  if [[ "$status" -ne 0 ]]; then
    return "$status"
  fi
  if [[ ! -s "$env_file" || ! -f "$env_file" || -L "$env_file" || ! -O "$env_file" ]]; then
    ah_project_fail "Nix produced an empty or unsafe devshell environment file '$env_file'"
    return 1
  fi
}

ah_project_run_with_nix_devshell_environment() {
  local env_file="$1"
  shift

  (
    local restore_nounset=0
    local source_status=0
    local skip_workspace_setup_was_set=0
    local skip_workspace_setup_value=""

    # The generated script contains shell functions and the shellHook itself;
    # it must be sourced by bash. Keep that code and the requested argv in this
    # unprivileged subshell so neither can mutate the bootstrap shell.
    case "$-" in
    *u*)
      restore_nounset=1
      set +u
      ;;
    esac
    # `print-dev-env` appends `eval "$shellHook"` to this file. Mark that
    # evaluation as command-mode so project devshells can keep interactive
    # workspace initialization out of deterministic command execution. Restore
    # the caller's value before running its argv.
    if [[ "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP+x}" == "x" ]]; then
      skip_workspace_setup_was_set=1
      skip_workspace_setup_value="$AH_DEVSHELL_SKIP_WORKSPACE_SETUP"
    fi
    export AH_DEVSHELL_SKIP_WORKSPACE_SETUP="$BASHPID"
    # shellcheck disable=SC1090
    source "$env_file" || source_status=$?
    if [[ "$skip_workspace_setup_was_set" == "1" ]]; then
      export AH_DEVSHELL_SKIP_WORKSPACE_SETUP="$skip_workspace_setup_value"
    else
      unset AH_DEVSHELL_SKIP_WORKSPACE_SETUP
    fi
    if [[ "$restore_nounset" == "1" ]]; then
      set -u
    fi
    if [[ "$source_status" -ne 0 ]]; then
      return "$source_status"
    fi

    "$@"
  )
}

ah_project_run_nix_develop_from_environment() (
  local ref="$1"
  shift
  local env_tmp realization_status=0 command_status=0 cleanup_status=0

  env_tmp="$(ah_project_private_temp_file nix-dev-env)" || return
  trap 'rm -f -- "$env_tmp" 2>/dev/null || true' EXIT
  ah_project_capture_nix_devshell_environment "$env_tmp" "$ref" || realization_status=$?
  if [[ "$realization_status" -eq 0 ]]; then
    ah_project_run_with_nix_devshell_environment "$env_tmp" "$@" || command_status=$?
  fi
  rm -f -- "$env_tmp" || cleanup_status=$?
  if [[ "$cleanup_status" -eq 0 ]]; then
    env_tmp=""
    trap - EXIT
  fi

  if [[ "$realization_status" -ne 0 ]]; then
    return "$realization_status"
  fi
  if [[ "$command_status" -ne 0 ]]; then
    return "$command_status"
  fi
  if [[ "$cleanup_status" -ne 0 ]]; then
    ah_project_fail "could not remove private Nix devshell environment '$env_tmp'"
    return "$cleanup_status"
  fi
)

ah_project_run_nix_develop() {
  local ref
  if [[ "$#" -eq 0 ]]; then
    ah_project_fail "nix develop helper requires a command"
    return 64
  fi
  ref="$(ah_project_develop_ref)"

  # Source the serialized environment in the same unprivileged Bash process
  # for every command mode. Besides keeping shellHook execution outside the
  # sudo boundary, this lets the process-bound setup marker resist inherited
  # caller values without suppressing any other shellHook behavior.
  ah_project_run_nix_develop_from_environment "$ref" "$@"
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

ah_project_install_cached_devshell() (
  local build_root="$1"
  local shell_name="${AH_AGENT_NIX_DEVSHELL:-${AH_NIX_DEVSHELL:-default}}"
  local safe_name out_dir env_tmp wrapper_tmp wrapper_path

  if [[ ! -f "$build_root/flake.nix" ]]; then
    return 0
  fi

  safe_name="$(printf '%s' "$shell_name" | tr -c 'A-Za-z0-9_.-' '_')"
  out_dir="${AH_AGENT_DEVSHELL_DIR:-/opt/agent-harbor/devshells}"
  env_tmp="$(ah_project_private_temp_file nix-dev-env)" || return
  wrapper_tmp="$(ah_project_private_temp_file cached-devshell-wrapper)" || {
    local status=$?
    rm -f -- "$env_tmp" 2>/dev/null || true
    return "$status"
  }
  trap 'rm -f -- "$env_tmp" "$wrapper_tmp" 2>/dev/null || true' EXIT

  ah_project_log "caching nix develop environment $(ah_project_develop_ref)"
  local capture_status=0
  (cd "$build_root" && ah_project_capture_nix_devshell_environment "$env_tmp" "$(ah_project_develop_ref)") || capture_status=$?
  if [[ "$capture_status" -ne 0 ]]; then
    rm -f -- "$env_tmp" "$wrapper_tmp"
    return "$capture_status"
  fi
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

skip_workspace_setup_was_set=0
skip_workspace_setup_value=""
if [[ "${AH_DEVSHELL_SKIP_WORKSPACE_SETUP+x}" == "x" ]]; then
  skip_workspace_setup_was_set=1
  skip_workspace_setup_value="$AH_DEVSHELL_SKIP_WORKSPACE_SETUP"
fi
export AH_DEVSHELL_SKIP_WORKSPACE_SETUP="$BASHPID"
set +u
# shellcheck disable=SC1090
source "$env_file" >/dev/null
set -u
if [[ "$skip_workspace_setup_was_set" == "1" ]]; then
  export AH_DEVSHELL_SKIP_WORKSPACE_SETUP="$skip_workspace_setup_value"
else
  unset AH_DEVSHELL_SKIP_WORKSPACE_SETUP
fi
export IN_NIX_SHELL="${IN_NIX_SHELL:-cached-ah-agent-devshell}"
# No AH_DEV_MODE: like the dev shell it mirrors, this wrapper runs agents, which
# must reach the production snapshots daemon; tests select the test daemon
# through their own entry points (nix/devshell.nix).

exec "$@"
EOF
  # AH_TEST_NO_SYSTEM_DEVSHELL_INSTALL forces the user install even when
  # sudo works. The test wrapper exports it for every Rust test: without it,
  # a stage test on a machine with passwordless sudo installs the wrapper to
  # /usr/local/bin, and every later starting-point test takes the cached
  # branch against a fixture that has no default.sh (exit 127). Production
  # VM provisioning never sets it, so the system install there is unchanged.
  if ah_project_can_sudo && [[ -z "${AH_TEST_NO_SYSTEM_DEVSHELL_INSTALL:-}" ]]; then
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
  env_tmp=""
  wrapper_tmp=""
  trap - EXIT
  ah_project_install_cached_devshell_tool_shims "$wrapper_path" "$shell_name"
)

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
    (cd "$build_root" && ah_project_run_devshell_command yarn install --immutable)
  elif command -v yarn >/dev/null 2>&1; then
    (cd "$build_root" && yarn install --immutable)
  else
    ah_project_fail "package.json/yarn.lock present but yarn is not available"
    return 1
  fi
  ah_project_chown_if_needed "$build_root/node_modules" "$build_root/.yarn/install-state.gz"
}
