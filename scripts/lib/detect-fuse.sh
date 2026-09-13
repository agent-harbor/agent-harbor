# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Shared FUSE-availability detector.
#
# Source this file (`. scripts/lib/detect-fuse.sh`) to populate the
# environment variable `AH_TEST_FUSE_UNAVAILABLE`. When FUSE cannot be used
# on this host the variable is set (and exported) to a human-readable reason
# string; when FUSE is available it is left unset.
#
# `AH_TEST_FUSE_UNAVAILABLE` is the single source of truth consulted by:
#   * Rust test guards (`ci_skip_tracker::skip_if_env_set!`), which record a
#     tracked skip instead of panicking/hanging on a missing FUSE runtime;
#   * dev-workflow recipes/scripts (daemon start, test-filesystem creation,
#     FUSE mounts) which skip their FUSE work gracefully instead of building a
#     FUSE host and failing at mount time.
#
# The dev shell hook (nix/devshell.nix) sources this once on shell entry so the
# result is *cached* in the interactive environment and inherited by every
# `just` / script child process without re-probing.
#
# Idempotent: an already-set (non-empty) value is honored and never clobbered,
# so a reason established once at shell entry (or by an earlier probe) survives.
# The probe is deliberately cheap — it never builds anything — so it is safe to
# run on every shell entry.

# Detect whether FUSE is usable and, if not, export a reason. Safe to call
# multiple times.
ah_detect_fuse() {
  # Escape hatch: a developer who knows FUSE works (e.g. detection is too
  # conservative for their setup) can force it on.
  case "${AH_FORCE_FUSE:-}" in
  1 | true | yes)
    return 0
    ;;
  esac

  # Honor a reason already established (e.g. exported from the dev shell, or
  # by an earlier/ richer probe such as `ah health --fuse-preflight`).
  if [ -n "${AH_TEST_FUSE_UNAVAILABLE:-}" ]; then
    return 0
  fi

  case "$(uname -s)" in
  Darwin)
    # Two-stage check, because the presence of macFUSE *files* does NOT mean
    # macFUSE can actually mount:
    #
    #   1. The bundle Info.plist (and /usr/local/lib/libfuse*.dylib, fuse.pc)
    #      is installed by the `.pkg` / homebrew cask AND by our dev-VM stub
    #      tooling — so it can be present on a host that has never had a working
    #      kernel extension.
    #   2. macFUSE only mounts when its kernel/system extension is actually
    #      loaded, which requires user approval in System Settings and a reboot
    #      (on Apple Silicon, also reduced security in Recovery). A loaded
    #      extension exposes /dev/macfuse* (macFUSE 4.x) or /dev/osxfuse*
    #      device nodes; without them any mount fails at runtime.
    #
    # We treat FUSE as usable only when a device node exists, which is the
    # cheap, reliable "the kernel side is live" signal. macFUSE pre-creates a
    # pool of numbered device nodes when its extension loads, always starting
    # at 0, so checking the fixed `0` node is enough — and avoids a glob that
    # errors under shells with nomatch semantics (zsh). (Override with
    # AH_FORCE_FUSE=1 if a working install lazily creates nodes on first mount.)
    if [ ! -f /Library/Filesystems/macfuse.fs/Contents/Info.plist ]; then
      export AH_TEST_FUSE_UNAVAILABLE="macFUSE is not installed (no bundle at /Library/Filesystems/macfuse.fs). Install via 'brew install --cask macfuse' and reboot to enable the system extension."
    elif [ ! -e /dev/macfuse0 ] && [ ! -e /dev/osxfuse0 ]; then
      export AH_TEST_FUSE_UNAVAILABLE="macFUSE is installed but its kernel/system extension is not loaded (no /dev/macfuse* device node). Approve macFUSE in System Settings > Privacy & Security and reboot (Apple Silicon also needs reduced security via Recovery). Override with AH_FORCE_FUSE=1 if you know FUSE works."
    fi
    ;;
  Linux)
    # Cheap kernel-level checks only (no `ah health --fuse-preflight` — that is
    # left to run-test-suite.sh, which honors whatever this probe sets first).
    if [ ! -e /dev/fuse ]; then
      export AH_TEST_FUSE_UNAVAILABLE="/dev/fuse is missing (FUSE kernel module not available)"
    elif [ "$(id -u)" != "0" ] && ! grep -Eq '^[[:space:]]*user_allow_other\b' /etc/fuse.conf 2>/dev/null; then
      export AH_TEST_FUSE_UNAVAILABLE="AgentHarborFS mounts use 'allow_other', but 'user_allow_other' is not enabled in /etc/fuse.conf and this process is not root. Remediation: uncomment 'user_allow_other' in /etc/fuse.conf (NixOS: programs.fuse.userAllowOther = true) and rebuild."
    fi
    ;;
  esac
}

# Print a standard skip notice and return 0 when FUSE is unavailable; return 1
# (silently) when FUSE is available. Callers use:
#
#   . "$SCRIPT_DIR/lib/detect-fuse.sh"
#   if ah_fuse_skip "creating FUSE/AgentHarborFS test filesystem"; then
#     # skip the FUSE work
#   else
#     # do the FUSE work
#   fi
ah_fuse_skip() {
  ah_detect_fuse
  if [ -n "${AH_TEST_FUSE_UNAVAILABLE:-}" ]; then
    local what="${1:-FUSE operation}"
    echo "WARN: skipping ${what}: ${AH_TEST_FUSE_UNAVAILABLE}" >&2
    return 0
  fi
  return 1
}

# Return 70 when a purpose-built caller requires FUSE but the shared detector
# found a reason that would normally produce a tracked skip. General host
# workflows leave AH_TEST_FUSE_REQUIRED unset and retain their existing skip
# behavior; VM acceptance paths set it after their stricter device preflight.
ah_require_fuse_if_requested() {
  if [ "${AH_TEST_FUSE_REQUIRED:-0}" = "1" ] && [ -n "${AH_TEST_FUSE_UNAVAILABLE:-}" ]; then
    echo "ERROR: AH_TEST_FUSE_REQUIRED=1 but FUSE preflight reported: ${AH_TEST_FUSE_UNAVAILABLE}" >&2
    return 70
  fi
  return 0
}

# Run detection on source so `AH_TEST_FUSE_UNAVAILABLE` is populated for the
# caller's environment immediately.
ah_detect_fuse
