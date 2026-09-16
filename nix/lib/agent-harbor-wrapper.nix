# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Builder snippet for the Nix-aware `ah` package wrapper.
#
# The wrapper is intentionally generated from one place so production packages
# and switch-flow integration fixtures exercise the same runtime-root and
# GC-root orchestration.

{
  pkgs,
  ahExecutable,
  sandboxToolsDir,
}:
''
  cat > "$out/bin/ah" <<EOF
  #!${pkgs.runtimeShell}
  set -u

  export AH_RUNTIME_ROOT="\''${AH_RUNTIME_ROOT:-$out}"
  export AH_RUNTIME_ROOT_CHANNEL="\''${AH_RUNTIME_ROOT_CHANNEL:-nix}"
  # Keep wrapper-generated defaults aligned with an activated runtime while
  # preserving a genuinely operator-supplied AH_LIB_DIR. The companion value
  # records provenance across the successor-wrapper exec during hot upgrades.
  if [ "\''${AH_LIB_DIR:-}" = "" ] || \
     [ "\''${AH_LIB_DIR:-}" = "\''${AH_LIB_DIR_PACKAGE_DEFAULT:-}" ]; then
    export AH_LIB_DIR="\$AH_RUNTIME_ROOT/share/agent-harbor/ah-lib"
    export AH_LIB_DIR_PACKAGE_DEFAULT="\$AH_LIB_DIR"
  else
    unset AH_LIB_DIR_PACKAGE_DEFAULT
  fi
  export AH_BIN="\''${AH_BIN:-$out/bin/ah}"
  export AH_NIX_STORE_BIN="\''${AH_NIX_STORE_BIN:-${pkgs.nix}/bin/nix-store}"
  export AH_SANDBOX_TOOLS_DIR="\''${AH_SANDBOX_TOOLS_DIR:-${sandboxToolsDir}}"
  export PATH="$out/bin:\''${PATH:-}"

  if [ "\''${AH_ACTIVATION_STORE:-}" != "" ] && [ "\''${AH_RUNTIME_GC_ROOT:-}" = "" ]; then
    gc_roots_dir="\''${AH_NIX_GC_ROOTS_DIR:-\''${XDG_STATE_HOME:-\''${HOME:-/tmp}/.local/state}/agent-harbor/nix-gcroots}"
    runtime_name="\$(basename "\$AH_RUNTIME_ROOT")"
    candidate_gc_root=""
    if [ "\''${1:-}" = "daemon" ] && [ "\''${2:-}" = "serve" ]; then
      candidate_gc_root="\$gc_roots_dir/daemon-\$runtime_name"
    elif [ "\''${1:-}" = "agent" ] && [ "\''${2:-}" = "record" ]; then
      candidate_gc_root="\$gc_roots_dir/runner-\$runtime_name-\$\$"
    fi
    if [ "\$candidate_gc_root" != "" ] && mkdir -p "\$gc_roots_dir"; then
      rm -f "\$candidate_gc_root"
      if "\$AH_NIX_STORE_BIN" --add-root "\$candidate_gc_root" --indirect --realise "\$AH_RUNTIME_ROOT" >/dev/null 2>&1; then
        export AH_RUNTIME_GC_ROOT="\$candidate_gc_root"
      else
        rm -f "\$candidate_gc_root"
      fi
    fi
  fi

  exec ${ahExecutable} "\$@"
  EOF
  chmod +x "$out/bin/ah"
''
