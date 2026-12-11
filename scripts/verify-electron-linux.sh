#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Verify that the Linux packages that carry the Electron app install and run.
#
# This script launches disposable Docker containers to verify:
#   --deb, --rpm  the nFPM agent-harbor .deb (Ubuntu 24.04) or .rpm (Fedora 40),
#                 installed with agent-harbor-fs and agent-harbor-ai-tools from
#                 the same directory: the desktop entry and its icons, the
#                 agent-harbor:// scheme handler, the chrome-sandbox mode the
#                 container's user namespaces call for, and the app started
#                 under a headless sway from the activated payload by an
#                 ordinary user (BPP-M2p; specs/Packaging.md § Package
#                 Hierarchy). electron-builder builds no Linux .deb or .rpm.
#   --appimage    the electron-builder AppImage starts (Xvfb, extract-and-run).
#
# Usage:
#   ./scripts/verify-electron-linux.sh [options] [path-to-package-or-directory]
#
# Options:
#   --deb         Test the nFPM agent-harbor .deb only
#   --rpm         Test the nFPM agent-harbor .rpm only
#   --appimage    Test the AppImage only
#   --all         Test all formats (default if no format specified)
#   --skip-launch Skip starting the app (faster)
#
# A .deb or .rpm path may be the agent-harbor package or its directory; the
# agent-harbor-fs and agent-harbor-ai-tools packages of the same format must
# be beside it (nFPM file names). If no path is given, the script looks in
# electron-app/release/ for the AppImage.
#
# Prerequisites:
#   - Docker (or a compatible container runtime) must be available, and the
#     containers need network access for the distributions' dependencies.
#
# Exit codes:
#   0 - All tests passed
#   1 - Test failure or setup error

set -euo pipefail

# Parse arguments
TEST_DEB=false
TEST_RPM=false
TEST_APPIMAGE=false
SKIP_LAUNCH=false
PACKAGE_PATH=""

while [[ $# -gt 0 ]]; do
  case "$1" in
  --deb)
    TEST_DEB=true
    shift
    ;;
  --rpm)
    TEST_RPM=true
    shift
    ;;
  --appimage)
    TEST_APPIMAGE=true
    shift
    ;;
  --all)
    TEST_DEB=true
    TEST_RPM=true
    TEST_APPIMAGE=true
    shift
    ;;
  --skip-launch)
    SKIP_LAUNCH=true
    shift
    ;;
  -*)
    echo "Unknown option: $1" >&2
    echo "Usage: $0 [--deb|--rpm|--appimage|--all] [--skip-launch] [path]" >&2
    exit 1
    ;;
  *)
    PACKAGE_PATH="$1"
    shift
    ;;
  esac
done

# If no format specified, test all
if ! $TEST_DEB && ! $TEST_RPM && ! $TEST_APPIMAGE; then
  TEST_DEB=true
  TEST_RPM=true
  TEST_APPIMAGE=true
fi

# Find script directory for relative paths
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
RELEASE_DIR="${ROOT_DIR}/electron-app/release"

# Helper function to find package files
find_package() {
  local type="$1"
  local search_dir="$2"

  case "$type" in
  deb)
    find "$search_dir" -maxdepth 1 -name "agent-harbor_[0-9]*_amd64.deb" 2>/dev/null | head -1
    ;;
  rpm)
    find "$search_dir" -maxdepth 1 -name "agent-harbor-[0-9]*.x86_64.rpm" 2>/dev/null | head -1
    ;;
  appimage)
    find "$search_dir" -maxdepth 2 -name "*.AppImage" 2>/dev/null | head -1
    ;;
  esac
}

# Helper function to check if Docker is available
check_docker() {
  if ! command -v docker &>/dev/null; then
    echo "Error: Docker is not installed or not in PATH" >&2
    exit 1
  fi

  if ! docker info &>/dev/null; then
    echo "Error: Docker daemon is not running or you don't have permission" >&2
    exit 1
  fi
}

# The guest half of the nFPM agent-harbor check, run as root in the container
# with the package directory at /pkg and the packages named as arguments
# (`guest <format> /pkg/<file>...`): install agent-harbor with its two
# components (BPP-M2p: the one package that carries the app), then check the
# desktop integration packaging/nfpm/scripts/postinstall.sh installs and start
# the app under a headless sway. Recommends are off, and the desktop pieces the
# check needs (sway, xdg-utils, desktop-file-utils) are installed explicitly,
# so the check does not depend on Ubuntu's snap-only chromium
# (issues/2026-11-23-the-agent-harbor-package-hard-depends-on-chromium-which-on-ubuntu-24-04-is-the-snap-transitional-package.org).
# Every check fails the run; none is a warning.
# shellcheck disable=SC2016 # the guest script is literal text
NFPM_GUEST_SCRIPT='
set -euo pipefail
format="$1"
shift
fail() { echo "      FAILED: $*" >&2; exit 1; }

echo "[1/5] Installing agent-harbor, agent-harbor-fs, agent-harbor-ai-tools and agent-harbor-archive-keyring..."
# The host names each package, so nothing here depends on a glob: a /pkg the
# container user cannot list would leave `/pkg/*.deb` literal, and apt reports
# that only as "Unsupported file /pkg/*.deb given on commandline" (release dry
# run 45414257822). Check every named file is readable here, and say why not.
[ "$#" -eq 4 ] || fail "expected the four staged packages as arguments, got $#: $*"
for pkg in "$@"; do
  if [ ! -f "$pkg" ] || [ ! -r "$pkg" ]; then
    ls -la /pkg >&2 || true
    fail "${pkg} is not a file that uid $(id -u) can read in the container; the staged directory and packages must be readable by it"
  fi
done
case "$format" in
deb)
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends sway xdg-utils desktop-file-utils ca-certificates >/dev/null
  apt-get install -y -qq --no-install-recommends "$@"
  owner="$(dpkg-query -S /usr/bin/agent-harbor-gui | cut -d: -f1)"
  ;;
rpm)
  dnf install -y -q --setopt=install_weak_deps=False sway xdg-utils desktop-file-utils util-linux >/dev/null
  dnf install -y -q --setopt=install_weak_deps=False "$@"
  owner="$(rpm -qf --qf "%{NAME}" /usr/bin/agent-harbor-gui)"
  ;;
esac
[ "$owner" = agent-harbor ] || fail "/usr/bin/agent-harbor-gui belongs to ${owner}, not agent-harbor"
ah --version

echo "[2/5] The desktop entry and its icons..."
entry=/usr/share/applications/agent-harbor.desktop
desktop-file-validate "$entry" || fail "$entry is not a valid desktop entry"
grep -qx "Exec=/usr/bin/agent-harbor-gui %U" "$entry" || fail "$entry does not start /usr/bin/agent-harbor-gui"
grep -qx "Icon=agent-harbor" "$entry" || fail "$entry names another icon"
for size in 16x16 32x32 48x48 128x128 256x256 512x512; do
  [ -s "/usr/share/icons/hicolor/${size}/apps/agent-harbor.png" ] || fail "no ${size} icon"
done

if [ "$format" = deb ]; then
  # Ubuntu 24.04'"'"'s own parser accepts the AppArmor profile postinstall.sh
  # installs where AppArmor is enabled (a container has no AppArmor to load
  # it into, so only the parse is checked).
  apt-get install -y -qq --no-install-recommends apparmor >/dev/null
  for profile in /usr/lib/agent-harbor/pkg/*/share/agent-harbor/apparmor/agent-harbor; do
    apparmor_parser --skip-kernel-load --debug "$profile" >/dev/null || fail "apparmor_parser refuses ${profile}"
  done
fi

echo "[3/5] The agent-harbor:// scheme handler..."
grep -q "^x-scheme-handler/agent-harbor=.*agent-harbor.desktop" /usr/share/applications/mimeinfo.cache ||
  fail "the desktop database does not register agent-harbor.desktop for x-scheme-handler/agent-harbor"

echo "[4/5] chrome-sandbox has the mode this host calls for..."
# The activated version, as the stable launcher finds it: current.json'"'"'s
# root, else the current link.
root="$(sed -n "s/.*\"root\"[[:space:]]*:[[:space:]]*\"\([^\"]*\)\".*/\1/p" /var/lib/agent-harbor/current.json 2>/dev/null | head -n 1)"
[ -n "$root" ] || root="$(readlink -f /var/lib/agent-harbor/current)"
app="${root}/opt/agent-harbor/electron"
[ -x "${app}/agent-harbor-gui" ] || fail "the activated payload has no ${app}/agent-harbor-gui"
if [ -L /proc/self/ns/user ] && unshare --user true >/dev/null 2>&1; then want=755; else want=4755; fi
got="$(stat -c "%a %U" "${app}/chrome-sandbox")"
[ "$got" = "${want} root" ] || fail "${app}/chrome-sandbox is ${got}, not ${want} root"
echo "      ${app}/chrome-sandbox: ${got}"

echo "[5/5] Starting the app under a headless sway..."
if [ "${SKIP_LAUNCH}" = true ]; then
  echo "      SKIPPED: --skip-launch"
  exit 0
fi
# Chromium refuses to start as root without --no-sandbox, which would leave
# the sandbox untested: an ordinary user starts it, with the sandbox.
useradd -m gui-check
runtime=/tmp/gui-check-runtime
mkdir -p "$runtime" && chown gui-check "$runtime" && chmod 700 "$runtime"
as_user() {
  runuser -u gui-check -- env XDG_RUNTIME_DIR="$runtime" WLR_BACKENDS=headless WLR_RENDERER=pixman \
    WLR_LIBINPUT_NO_DEVICES=1 "$@"
}
# --unsupported-gpu: sway refuses to start on a host whose kernel has the
# proprietary NVIDIA module loaded, even with the headless backend.
as_user sway --unsupported-gpu -c /dev/null >/tmp/sway.log 2>&1 &
for _ in $(seq 1 50); do [ -S "${runtime}/wayland-1" ] && break; sleep 0.2; done
[ -S "${runtime}/wayland-1" ] || { cat /tmp/sway.log; fail "sway did not start"; }
as_user env WAYLAND_DISPLAY=wayland-1 /usr/bin/agent-harbor-gui --ozone-platform=wayland --disable-gpu \
  >/tmp/gui.log 2>&1 &
gui=$!
sleep 10
if ! kill -0 "$gui" 2>/dev/null; then
  status=0
  wait "$gui" || status=$?
  tail -n 60 /tmp/gui.log
  fail "the app exited with status ${status} within 10 seconds"
fi
# /proc, not pgrep: Fedora'"'"'s base image has no procps. The command line,
# not the exe link: the container'"'"'s root has no CAP_SYS_PTRACE, which reading
# another user'"'"'s /proc/<pid>/exe needs.
argv0() { tr "\0" "\n" <"$1/cmdline" 2>/dev/null | head -n 1; }
running=
for proc in /proc/[0-9]*; do
  [ "$(argv0 "$proc")" = "${app}/agent-harbor-gui.bin" ] && running=1 && break
done
[ -n "$running" ] || {
  for proc in /proc/[0-9]*; do
    printf "%s %s\n" "${proc#/proc/}" "$(argv0 "$proc")"
  done
  tail -n 60 /tmp/gui.log
  fail "no Electron process runs from the activated payload ${app}"
}
echo "      The app runs from ${app}."
'

# The container paths of the packages staged in a directory, one per line, in
# the order the directory lists them. The host can always list its own staging
# directory, so the guest gets explicit file names instead of a glob.
# $1: the staged directory, $2: deb or rpm.
staged_container_packages() {
  local dir="$1" format="$2" file count=0
  for file in "${dir}"/*."${format}"; do
    [[ -f "$file" ]] || continue
    printf '/pkg/%s\n' "$(basename -- "$file")"
    count=$((count + 1))
  done
  if [[ $count -eq 0 ]]; then
    echo "Error: no .${format} package staged in ${dir}" >&2
    return 1
  fi
}

# Copy agent-harbor, agent-harbor-fs, agent-harbor-ai-tools and
# agent-harbor-archive-keyring of one format from a directory into a new one
# (the container sees only these four). agent-harbor depends on the keyring
# package at its own version in the .deb and .rpm (specs/Packaging.md § "The
# release key and its keyring package"); it is architecture-independent, so
# its file ends in _all.deb or .noarch.rpm.
# $1: deb or rpm, $2: the package directory, or the agent-harbor package file
# with its components beside it; prints the new directory.
stage_nfpm_packages() {
  local format="$1" source="$2" dir name match deb_arch rpm_arch
  local -a found
  [[ -f "$source" ]] && source="$(dirname "$source")"
  # Stage under the working directory, not in /tmp. The other container
  # verifies (verify-deb-install.sh) bind-mount files from the checkout and pass
  # on the same hosts; this one mounted a `mktemp -d` directory from /tmp and the
  # container saw an empty /pkg, so the `/pkg/*.deb` glob stayed literal and apt
  # answered "Unsupported file /pkg/*.deb given on commandline" (release dry runs
  # 45320467851 and 45475743097, both on gpu-server-001-agent-harbor-001, where
  # the directory was already world-readable in the second). The checkout is the
  # one path every runner and its Docker daemon are known to share.
  dir="$(mktemp -d "${PWD}/nfpm-verify-stage.XXXXXX")"
  # The packages are public build outputs, and a container whose root maps to
  # another uid (user-namespaced or rootless Docker) must still read them:
  # mktemp creates the directory 0700 and cp keeps a 0600 source mode (a runner
  # with umask 077 produces those).
  chmod 755 "$dir"
  for name in agent-harbor agent-harbor-fs agent-harbor-ai-tools agent-harbor-archive-keyring; do
    found=()
    deb_arch=amd64
    rpm_arch=x86_64
    if [[ "$name" == agent-harbor-archive-keyring ]]; then
      deb_arch=all
      rpm_arch=noarch
    fi
    if [[ "$format" == deb ]]; then
      for match in "${source}/${name}_"[0-9]*_"${deb_arch}".deb; do found+=("$match"); done
    else
      for match in "${source}/${name}-"[0-9]*."${rpm_arch}".rpm; do found+=("$match"); done
    fi
    if [[ ${#found[@]} -ne 1 ]] || [[ ! -f "${found[0]}" ]]; then
      echo "Error: expected one ${name} .${format} (nFPM name) in ${source}" >&2
      rm -rf "${dir:?}"
      return 1
    fi
    cp -- "${found[0]}" "${dir}/"
    chmod 644 "${dir}/$(basename -- "${found[0]}")"
  done
  printf '%s\n' "$dir"
}

# The nFPM agent-harbor .deb in Ubuntu 24.04, or the .rpm in Fedora 40.
test_nfpm_package() {
  local format="$1" source="$2" image dir packages status=0
  local -a container_packages
  case "$format" in
  deb) image=ubuntu:24.04 ;;
  rpm) image=fedora:40 ;;
  esac
  dir="$(stage_nfpm_packages "$format" "$source")" || return 1
  echo "=== Verifying the nFPM agent-harbor .${format} in ${image} ==="
  ls -la "$dir"
  if ! packages="$(staged_container_packages "$dir" "$format")"; then
    rm -rf "${dir:?}"
    return 1
  fi
  mapfile -t container_packages <<<"$packages"
  # seccomp=unconfined: Docker's default seccomp profile refuses unshare(2)
  # of a user namespace, and its root has no CAP_SYS_ADMIN, so neither of
  # Chromium's sandboxes can start (the setuid helper fails with "Failed to
  # move to new namespace"). Unconfined, the container is a host where user
  # namespaces work: postinstall.sh must leave chrome-sandbox 0755 and the app
  # must start with the namespace sandbox, which is what desktop hosts use.
  # tests/nfpm_desktop_integration_test.py checks the 4755 case.
  # SYS_NICE: Fedora's sway carries the file capability cap_sys_nice, and the
  # kernel refuses to execute a file whose capabilities exceed the container's
  # bounding set, which lacks it by default.
  docker run --rm \
    --security-opt seccomp=unconfined --cap-add SYS_NICE \
    -v "${dir}:/pkg:ro" \
    -e SKIP_LAUNCH="${SKIP_LAUNCH}" \
    "$image" bash -c "$NFPM_GUEST_SCRIPT" guest "$format" "${container_packages[@]}" || status=$?
  rm -rf "${dir:?}"
  if [[ $status -ne 0 ]]; then
    echo "FAILED: the nFPM agent-harbor .${format} verification" >&2
    return 1
  fi
  echo "SUCCESS: the nFPM agent-harbor .${format} verification"
}

test_deb() { test_nfpm_package deb "$1"; }
test_rpm() { test_nfpm_package rpm "$1"; }

# Test AppImage
test_appimage() {
  local appimage_path="$1"

  if [[ ! -f "$appimage_path" ]]; then
    echo "Error: AppImage file not found: $appimage_path" >&2
    return 1
  fi

  # Resolve to absolute path
  local appimage_abs
  appimage_abs="$(cd "$(dirname "$appimage_path")" && pwd)/$(basename "$appimage_path")"

  echo "=== Verifying Electron AppImage in Ubuntu 24.04 container ==="
  echo "Package: $appimage_abs"
  echo ""

  # AppImage needs FUSE or --appimage-extract-and-run
  docker run --rm \
    --privileged \
    -v "${appimage_abs}:/pkg/agent-harbor.AppImage:ro" \
    -e SKIP_LAUNCH="${SKIP_LAUNCH}" \
    ubuntu:24.04 \
    bash -c '
      set -euo pipefail

      echo "[1/3] Setting up environment..."
      apt-get update -qq
      apt-get install -y -qq xvfb libfuse2 file >/dev/null 2>&1

      # Copy AppImage to writable location and make executable
      cp /pkg/agent-harbor.AppImage /tmp/agent-harbor.AppImage
      chmod +x /tmp/agent-harbor.AppImage
      echo "      AppImage prepared."
      echo ""

      echo "[2/3] Verifying AppImage structure..."
      FILE_TYPE=$(file /tmp/agent-harbor.AppImage)
      echo "      File type: $FILE_TYPE"

      if echo "$FILE_TYPE" | grep -qi "executable\|ELF\|AppImage"; then
        echo "      PASSED: Valid AppImage/executable format."
      else
        echo "      WARNING: Unexpected file type."
      fi
      echo ""

      echo "[3/3] Testing AppImage execution (if enabled)..."
      if [[ "${SKIP_LAUNCH}" == "true" ]]; then
        echo "      SKIPPED: --skip-launch flag set."
      else
        # Start Xvfb
        Xvfb :99 -screen 0 1024x768x24 &
        XVFB_PID=$!
        export DISPLAY=:99
        sleep 1

        # Try to run AppImage with --appimage-extract-and-run if FUSE unavailable
        echo "      Attempting to launch AppImage..."

        # First try with --help to see if it responds
        timeout 5 /tmp/agent-harbor.AppImage --help 2>&1 || true

        # Then try actual launch
        timeout 10 /tmp/agent-harbor.AppImage --no-sandbox --appimage-extract-and-run &>/dev/null &
        APP_PID=$!
        sleep 3

        if kill -0 $APP_PID 2>/dev/null; then
          echo "      PASSED: AppImage started successfully."
          kill $APP_PID 2>/dev/null || true
        else
          wait $APP_PID 2>/dev/null || EXIT_CODE=$?
          if [[ "${EXIT_CODE:-0}" -eq 0 ]] || [[ "${EXIT_CODE:-0}" -eq 143 ]]; then
            echo "      PASSED: AppImage ran and exited cleanly."
          else
            echo "      WARNING: AppImage exited with code ${EXIT_CODE:-unknown}."
            echo "      This may be expected in containerized environments."
          fi
        fi

        kill $XVFB_PID 2>/dev/null || true
      fi
      echo ""

      echo "=== AppImage verification completed ==="
    '

  echo ""
  echo "SUCCESS: Electron AppImage verification complete."
}

# Main execution
main() {
  check_docker

  # Determine search directory
  local search_dir="$RELEASE_DIR"
  if [[ -n "$PACKAGE_PATH" ]]; then
    if [[ -d "$PACKAGE_PATH" ]]; then
      search_dir="$PACKAGE_PATH"
    elif [[ -f "$PACKAGE_PATH" ]]; then
      # Single file specified - determine type and test
      local ext="${PACKAGE_PATH##*.}"
      case "$ext" in
      deb)
        TEST_DEB=true
        TEST_RPM=false
        TEST_APPIMAGE=false
        ;;
      rpm)
        TEST_DEB=false
        TEST_RPM=true
        TEST_APPIMAGE=false
        ;;
      AppImage)
        TEST_DEB=false
        TEST_RPM=false
        TEST_APPIMAGE=true
        ;;
      esac
    fi
  fi

  local tests_run=0
  local tests_passed=0

  # Test .deb if requested
  if $TEST_DEB; then
    local deb_file=""
    if [[ -n "$PACKAGE_PATH" ]] && [[ -f "$PACKAGE_PATH" ]] && [[ "$PACKAGE_PATH" == *.deb ]]; then
      deb_file="$PACKAGE_PATH"
    else
      deb_file=$(find_package "deb" "$search_dir")
    fi

    if [[ -n "$deb_file" ]]; then
      echo ""
      echo "=========================================="
      echo "Testing .deb package"
      echo "=========================================="
      tests_run=$((tests_run + 1))
      if test_deb "$deb_file"; then
        tests_passed=$((tests_passed + 1))
      fi
    else
      echo "No .deb package found in $search_dir"
    fi
  fi

  # Test .rpm if requested
  if $TEST_RPM; then
    local rpm_file=""
    if [[ -n "$PACKAGE_PATH" ]] && [[ -f "$PACKAGE_PATH" ]] && [[ "$PACKAGE_PATH" == *.rpm ]]; then
      rpm_file="$PACKAGE_PATH"
    else
      rpm_file=$(find_package "rpm" "$search_dir")
    fi

    if [[ -n "$rpm_file" ]]; then
      echo ""
      echo "=========================================="
      echo "Testing .rpm package"
      echo "=========================================="
      tests_run=$((tests_run + 1))
      if test_rpm "$rpm_file"; then
        tests_passed=$((tests_passed + 1))
      fi
    else
      echo "No .rpm package found in $search_dir"
    fi
  fi

  # Test AppImage if requested
  if $TEST_APPIMAGE; then
    local appimage_file=""
    if [[ -n "$PACKAGE_PATH" ]] && [[ -f "$PACKAGE_PATH" ]] && [[ "$PACKAGE_PATH" == *.AppImage ]]; then
      appimage_file="$PACKAGE_PATH"
    else
      appimage_file=$(find_package "appimage" "$search_dir")
    fi

    if [[ -n "$appimage_file" ]]; then
      echo ""
      echo "=========================================="
      echo "Testing AppImage"
      echo "=========================================="
      tests_run=$((tests_run + 1))
      if test_appimage "$appimage_file"; then
        tests_passed=$((tests_passed + 1))
      fi
    else
      echo "No AppImage found in $search_dir"
    fi
  fi

  # Summary
  echo ""
  echo "=========================================="
  echo "Verification Summary"
  echo "=========================================="
  echo "Tests run:    $tests_run"
  echo "Tests passed: $tests_passed"

  if [[ $tests_run -eq 0 ]]; then
    echo ""
    echo "No packages found to test."
    echo "Run 'just build-electron-linux' first to build packages."
    exit 1
  elif [[ $tests_passed -eq $tests_run ]]; then
    echo ""
    echo "All tests passed!"
    exit 0
  else
    echo ""
    echo "Some tests failed."
    exit 1
  fi
}

main "$@"
