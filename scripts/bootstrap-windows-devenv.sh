#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ENABLE_POWERSHELL_DIRENV=0
PIXI_VERSION="0.63.2"
DEVENV="reprobuild"

usage() {
  cat <<'EOF'
Usage: ./scripts/bootstrap-windows-devenv.sh [options]

Options:
  --devenv <reprobuild|pixi|winget|spack>
                                    Select toolchain approach (default: reprobuild)
  --enable-powershell-direnv        Add direnv PowerShell hook snippets
  --disable-powershell-direnv       Do not add direnv PowerShell hook snippets
  -h, --help                        Show this help
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
  --devenv)
    if [[ $# -lt 2 ]]; then
      echo "--devenv requires a value" >&2
      exit 2
    fi
    DEVENV="$2"
    shift 2
    ;;
  --enable-powershell-direnv)
    ENABLE_POWERSHELL_DIRENV=1
    shift
    ;;
  --disable-powershell-direnv)
    ENABLE_POWERSHELL_DIRENV=0
    shift
    ;;
  -h | --help)
    usage
    exit 0
    ;;
  *)
    echo "Unknown argument: $1" >&2
    usage >&2
    exit 2
    ;;
  esac
done

case "$DEVENV" in
diy | pixi | winget | spack) ;;
*)
  echo "Unsupported --devenv value: $DEVENV" >&2
  usage >&2
  exit 2
  ;;
esac

if ! command -v winget.exe >/dev/null 2>&1; then
  echo "winget.exe is required but not found in PATH." >&2
  exit 1
fi

detect_windows_arch() {
  local arch
  arch="$(powershell.exe -NoProfile -Command "(Get-CimInstance Win32_ComputerSystem).SystemType" | tr -d '\r')"
  case "$(echo "$arch" | tr '[:upper:]' '[:lower:]')" in
  *arm64*) echo "aarch64" ;;
  *x64* | *x86_64*) echo "x86_64" ;;
  *) echo "unsupported" ;;
  esac
}

install_pixi() {
  local arch
  arch="$(detect_windows_arch)"
  if [[ "$arch" == "unsupported" ]]; then
    echo "Unsupported Windows architecture for pixi install." >&2
    exit 1
  fi

  if command -v pixi >/dev/null 2>&1; then
    local version
    version="$(pixi --version | awk '{print $2}')"
    if [[ "$version" == "$PIXI_VERSION" ]]; then
      return 0
    fi
  fi

  local url
  url="https://github.com/prefix-dev/pixi/releases/download/v${PIXI_VERSION}/pixi-${arch}-pc-windows-msvc.zip"
  echo "Installing pixi ${PIXI_VERSION} for ${arch} from GitHub releases..."

  local temp_zip
  temp_zip="$(powershell.exe -NoProfile -Command "[IO.Path]::Combine(\$env:TEMP, 'pixi-${PIXI_VERSION}-${arch}-' + [Guid]::NewGuid().ToString('N') + '.zip')" | tr -d '\r')"
  powershell.exe -NoProfile -Command "Invoke-WebRequest -Uri '${url}' -OutFile '${temp_zip}'" >/dev/null

  local pixi_home
  pixi_home="${PIXI_HOME:-$HOME/.pixi}"
  local pixi_bin_windows
  pixi_bin_windows="$(cygpath -w "${pixi_home}/bin")"
  powershell.exe -NoProfile -Command "New-Item -ItemType Directory -Force -Path '${pixi_bin_windows}' | Out-Null"
  powershell.exe -NoProfile -Command "Expand-Archive -Path '${temp_zip}' -DestinationPath '${pixi_bin_windows}' -Force" >/dev/null
}

resolve_pixi_cmd() {
  if command -v pixi >/dev/null 2>&1; then
    echo "pixi"
    return
  fi
  echo "$HOME/.pixi/bin/pixi"
}

install_direnv() {
  if ! command -v direnv >/dev/null 2>&1; then
    echo "Installing direnv via winget..."
    winget.exe install --id direnv.direnv -e --source winget
  fi

  if ! command -v direnv >/dev/null 2>&1; then
    echo "direnv is not available after installation." >&2
    exit 1
  fi
}

run_powershell_script() {
  local ps_script="$1"
  powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$(cygpath -w "$ps_script")"
}

run_selected_devenv_setup() {
  case "$DEVENV" in
  reprobuild)
    # The declared environment. `repro.nim` names the packages and the dev
    # env provisions them; there is nothing to bootstrap here beyond having
    # `repro` itself, which is what this branch checks for.
    echo "Selected devenv: reprobuild"
    if ! command -v repro >/dev/null 2>&1; then
      echo "reprobuild is not installed. Install the 'repro' CLI, then run:" >&2
      echo "  repro exec -- just test-rust" >&2
      echo "See docs/contributors/getting-started-on-windows.md." >&2
      exit 1
    fi
    echo "repro found: $(command -v repro)"
    echo "Materialising the one-time setup steps..."
    repro run setup-python-tools
    repro run setup-agent-tools
    echo "Dev environment ready. Run commands with: repro exec -- <cmd>"
    ;;
  diy)
    echo "The 'diy' toolchain was retired: its provisioning scripts and" >&2
    echo "env.ps1 are gone, replaced by the environment repro.nim declares." >&2
    echo "Use --devenv reprobuild (the default)." >&2
    exit 2
    ;;
  pixi)
    echo "Selected devenv: pixi"
    install_pixi
    local pixi_cmd
    pixi_cmd="$(resolve_pixi_cmd)"
    if [[ ! -x "$pixi_cmd" ]]; then
      echo "pixi not found at $pixi_cmd after install." >&2
      exit 1
    fi
    "$pixi_cmd" install --manifest-path "$SCRIPT_DIR/../pixi.toml"
    "$pixi_cmd" run --manifest-path "$SCRIPT_DIR/../pixi.toml" install-just
    ;;
  winget)
    echo "Selected devenv: winget"
    run_powershell_script "$SCRIPT_DIR/bootstrap-windows-winget.ps1"
    ;;
  spack)
    echo "Selected devenv: spack"
    if command -v spack >/dev/null 2>&1; then
      echo "Spack is available in PATH."
    else
      echo "Spack not found in PATH. Install Spack first, then run setup docs for spack/spack.yaml." >&2
    fi
    ;;
  esac
}

DIRENV_SNIPPET_VERSION=3
PIXI_PATH_SNIPPET_VERSION=1
BASH_PROFILE_SNIPPET_VERSION=1
AUTOENV_SNIPPET_VERSION=2

extract_versions() {
  local file="$1"
  local prefix="$2"
  if [[ ! -f "$file" ]]; then
    return 0
  fi
  grep -Eo "# BEGIN ${prefix} v[0-9]+" "$file" |
    awk '{print $NF}' |
    sed 's/^v//' |
    sort -u || true
}

strip_blocks() {
  local file="$1"
  local prefix="$2"
  local tmp
  tmp="$(mktemp)"
  awk -v prefix="$prefix" '
    $0 ~ "^\\s*# BEGIN " prefix " v[0-9]+" {skip=1; next}
    $0 ~ "^\\s*# END " prefix " v[0-9]+" {skip=0; next}
    skip {next}
    {print}
  ' "$file" >"$tmp"
  mv "$tmp" "$file"
}

ensure_block() {
  local file="$1"
  local prefix="$2"
  local version="$3"
  local block_body="$4"
  local begin_marker="# BEGIN ${prefix} v${version}"
  local end_marker="# END ${prefix} v${version}"

  mkdir -p "$(dirname "$file")"
  [[ -f "$file" ]] || touch "$file"

  local versions
  versions="$(extract_versions "$file" "$prefix")"
  if [[ -n "$versions" ]]; then
    local needs_prompt=0
    while IFS= read -r v; do
      if [[ -n "$v" && "$v" != "$version" ]]; then
        needs_prompt=1
        break
      fi
    done <<<"$versions"

    if [[ "$needs_prompt" -eq 1 ]]; then
      local versions_csv
      versions_csv="$(echo "$versions" | paste -sd ',' -)"
      read -r -p "Found snippet version(s) [$versions_csv] for ${prefix} in $file. Upgrade to v${version}? [Y/n] " reply
      if [[ "$reply" =~ ^(n|no)$ ]]; then
        echo "Skipped updating block in $file"
        return 0
      fi
    fi
  fi

  strip_blocks "$file" "$prefix"

  {
    printf '%s\n' "$begin_marker"
    printf '%s\n' "$block_body"
    printf '%s\n' "$end_marker"
  } >>"$file"

  echo "Ensured block in $file"
}

# Git Bash hook (~/.bashrc)
BASHRC="$HOME/.bashrc"
BASH_BODY='eval "$(direnv hook bash)"'
if [[ "$DEVENV" == "pixi" || "$ENABLE_POWERSHELL_DIRENV" -eq 1 ]]; then
  install_direnv
  ensure_block "$BASHRC" "AGENT-HARBOR DIRENV" "$DIRENV_SNIPPET_VERSION" "$BASH_BODY"
fi

PIXI_PATH_BODY='export PATH="$HOME/.pixi/bin:$PATH"'
if [[ "$DEVENV" == "pixi" ]]; then
  ensure_block "$BASHRC" "AGENT-HARBOR PIXI PATH" "$PIXI_PATH_SNIPPET_VERSION" "$PIXI_PATH_BODY"
fi

AUTOENV_BODY="$(
  cat <<'EOF'
export AGENT_HARBOR_AUTOENV_ALLOW_FILE="${AGENT_HARBOR_AUTOENV_ALLOW_FILE:-$HOME/.config/agent-harbor/autoenv-allow}"

_ah_autoenv_abs_path() {
  local input="${1:-$PWD}"
  if [[ -d "$input" ]]; then
    (cd "$input" && pwd -P)
  else
    local parent
    parent="$(dirname "$input")"
    local base
    base="$(basename "$input")"
    (cd "$parent" 2>/dev/null && printf '%s/%s\n' "$(pwd -P)" "$base")
  fi
}

ah_env_allow() {
  local target
  target="$(_ah_autoenv_abs_path "${1:-$PWD}")" || return 1
  mkdir -p "$(dirname "$AGENT_HARBOR_AUTOENV_ALLOW_FILE")"
  touch "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"
  if ! grep -Fxq "$target" "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"; then
    printf '%s\n' "$target" >> "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"
  fi
  printf 'Allowed auto-env: %s\n' "$target"
}

ah_env_deny() {
  local target
  target="$(_ah_autoenv_abs_path "${1:-$PWD}")" || return 1
  touch "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"
  local tmp
  tmp="$(mktemp)"
  grep -Fxv "$target" "$AGENT_HARBOR_AUTOENV_ALLOW_FILE" > "$tmp" || true
  mv "$tmp" "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"
  printf 'Removed auto-env allow: %s\n' "$target"
}

ah_env_list() {
  if [[ -f "$AGENT_HARBOR_AUTOENV_ALLOW_FILE" ]]; then
    cat "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"
  fi
}

ah_env_reload() {
  __AH_AUTOENV_LAST_PWD=""
  _ah_autoenv_hook
}

ah-env() {
  local cmd="${1:-}"
  case "$cmd" in
    allow)
      shift
      ah_env_allow "${1:-$PWD}"
      ;;
    deny)
      shift
      ah_env_deny "${1:-$PWD}"
      ;;
    reload)
      ah_env_reload
      ;;
    list)
      ah_env_list
      ;;
    *)
      printf 'Usage: ah-env {allow|deny|reload|list} [path]\n' >&2
      return 2
      ;;
  esac
}

_ah_autoenv_find_root() {
  local cwd="$PWD"
  local best=""
  [[ -f "$AGENT_HARBOR_AUTOENV_ALLOW_FILE" ]] || return 0
  while IFS= read -r root || [[ -n "$root" ]]; do
    [[ -n "$root" ]] || continue
    case "$cwd/" in
      "$root/"* )
        if [[ -f "$root/repro.nim" ]]; then
          if [[ ${#root} -gt ${#best} ]]; then
            best="$root"
          fi
        fi
        ;;
    esac
  done < "$AGENT_HARBOR_AUTOENV_ALLOW_FILE"
  printf '%s' "$best"
}

_ah_autoenv_hook() {
  if [[ "${__AH_AUTOENV_LAST_PWD:-}" == "$PWD" ]]; then
    return 0
  fi
  local root
  root="$(_ah_autoenv_find_root)"
  if [[ -n "$root" ]]; then
    if [[ "${__AH_AUTOENV_ACTIVE_ROOT:-}" != "$root" ]]; then
      __AH_AUTOENV_ACTIVE_ROOT="$root"
      # shellcheck disable=SC1090
      . "$root/scripts/windows-devenv/env.sh"
    fi
  else
    __AH_AUTOENV_ACTIVE_ROOT=""
  fi
  __AH_AUTOENV_LAST_PWD="$PWD"
}

if [[ "${PROMPT_COMMAND:-}" != *"_ah_autoenv_hook"* ]]; then
  if [[ -n "${PROMPT_COMMAND:-}" ]]; then
    PROMPT_COMMAND="_ah_autoenv_hook; $PROMPT_COMMAND"
  else
    PROMPT_COMMAND="_ah_autoenv_hook"
  fi
fi
EOF
)"
ensure_block "$BASHRC" "AGENT-HARBOR AUTOENV" "$AUTOENV_SNIPPET_VERSION" "$AUTOENV_BODY"

BASH_PROFILE="$HOME/.bash_profile"
BASH_PROFILE_BODY='if [ -f "$HOME/.bashrc" ]; then . "$HOME/.bashrc"; fi'
ensure_block "$BASH_PROFILE" "AGENT-HARBOR BASHRC" "$BASH_PROFILE_SNIPPET_VERSION" "$BASH_PROFILE_BODY"

run_selected_devenv_setup

if [[ "$ENABLE_POWERSHELL_DIRENV" -eq 1 ]]; then
  install_direnv
  userprofile="$(cmd.exe /c "echo %USERPROFILE%" | tr -d '\r')"
  if [[ -z "$userprofile" ]]; then
    echo "Unable to determine USERPROFILE for PowerShell hooks." >&2
    exit 1
  fi
  ps_profile_5="${userprofile}\\Documents\\WindowsPowerShell\\profile.ps1"
  ps_profile_7="${userprofile}\\Documents\\PowerShell\\Microsoft.PowerShell_profile.ps1"
  ps_profile_5_unix="$(cygpath -u "$ps_profile_5")"
  ps_profile_7_unix="$(cygpath -u "$ps_profile_7")"

  PS_BODY="$(
    cat <<'EOF'
$psv = $PSVersionTable.PSVersion
if ($psv.Major -gt 7 -or ($psv.Major -eq 7 -and $psv.Minor -ge 2)) {
  $hook = & direnv hook pwsh
  if ($hook -is [object[]]) {
    $hook = $hook -join "`n"
  }
  if ($LASTEXITCODE -eq 0 -and $hook) {
    Invoke-Expression $hook
  }
}
EOF
  )"

  ensure_block "$ps_profile_5_unix" "AGENT-HARBOR DIRENV" "$DIRENV_SNIPPET_VERSION" "$PS_BODY"
  ensure_block "$ps_profile_7_unix" "AGENT-HARBOR DIRENV" "$DIRENV_SNIPPET_VERSION" "$PS_BODY"
else
  echo "Skipping PowerShell direnv hook (enable with --enable-powershell-direnv)."
fi

echo "Done. Restart Git Bash and (optional) PowerShell to load updated shell hooks."
