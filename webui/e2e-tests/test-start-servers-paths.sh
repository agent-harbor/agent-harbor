#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

case "${CARGO_TARGET_DIR:-}" in
"") TEST_TARGET_ROOT="$REPO_ROOT/target" ;;
/* | [A-Za-z]:[/\\]*) TEST_TARGET_ROOT="$CARGO_TARGET_DIR" ;;
*) TEST_TARGET_ROOT="$REPO_ROOT/$CARGO_TARGET_DIR" ;;
esac

LOG_DIR="$TEST_TARGET_ROOT/test-logs"
mkdir -p "$LOG_DIR"
TEST_LOG="${AH_HARNESS_TEST_LOG:-$(mktemp "$LOG_DIR/webui-e2e-harness-paths.XXXXXX.log")}"
ORIGINAL_PATH="$PATH"

report_failure() {
  local message="$1"
  local size=0

  if [ -f "$TEST_LOG" ]; then
    size="$(wc -c <"$TEST_LOG" | tr -d ' ')"
  fi
  echo "FAIL: $message" >&2
  echo "WebUI E2E harness test log: $TEST_LOG ($size bytes)" >&2
  exit 1
}

# Run the cases in a child process so the driver can prove the regression
# suite's own EXIT trap removes its unique fixture tree while its complete log
# remains available under target/test-logs.
if [ "${AH_HARNESS_TEST_CHILD:-0}" != "1" ]; then
  TEST_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/webui-e2e-harness-paths.XXXXXX")"
  CHILD_OUTPUT="$(mktemp "$LOG_DIR/webui-e2e-harness-driver.XXXXXX.log")"
  set +e
  AH_HARNESS_TEST_CHILD=1 \
    AH_HARNESS_TEST_LOG="$TEST_LOG" \
    AH_HARNESS_TEST_ROOT="$TEST_ROOT" \
    "$SCRIPT_DIR/test-start-servers-paths.sh" >"$CHILD_OUTPUT" 2>&1
  child_status=$?
  set -e
  cat "$CHILD_OUTPUT" >>"$TEST_LOG"
  rm -f -- "$CHILD_OUTPUT"

  if [ "$child_status" -ne 0 ]; then
    rm -rf -- "$TEST_ROOT"
    report_failure "E2E harness regression child exited with status $child_status"
  fi
  if [ -e "$TEST_ROOT" ]; then
    rm -rf -- "$TEST_ROOT"
    report_failure "regression fixture tree survived the child EXIT trap"
  fi
  if [ ! -s "$TEST_LOG" ] || ! grep -Fq "all child cases passed" "$TEST_LOG"; then
    report_failure "preserved regression log is missing the completion record"
  fi

  echo "WebUI E2E harness path and browser policy regression checks passed"
  exit 0
fi

TEST_ROOT="${AH_HARNESS_TEST_ROOT:?child fixture root is required}"

cleanup() {
  if [ -n "${TEST_ROOT:-}" ] && [ -d "$TEST_ROOT" ]; then
    rm -rf -- "$TEST_ROOT"
  fi
}
trap cleanup EXIT

fail() {
  report_failure "$1"
}

write_fakes() {
  local fixture_root="$1"
  local fake_bin="$fixture_root/fake-bin"

  mkdir -p "$fake_bin"

  cat >"$fake_bin/fake-server" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

case "$(basename "$0")" in
mock_server | mock_server.exe)
  role=mock
  announcement='[ah-rest-server] Server listening on port 41001'
  ;;
ah-admin-api | ah-admin-api.exe)
  role=admin
  announcement='[ah-admin-api] Server listening on port 41002'
  ;;
*)
  exit 2
  ;;
esac

printf '%s:%s\n' "$role" "$0" >>"$AH_HARNESS_EVENT_LOG"
printf 'pid:%s:%s\n' "$role" "$$" >>"$AH_HARNESS_EVENT_LOG"
echo "$announcement"
trap 'exit 0' TERM INT
while :; do
  sleep 1
done
EOF

  cat >"$fake_bin/yarn" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

if [ "${1:-}" = "workspace" ] && [ "${2:-}" = "ah-webui-ssr-sidecar" ]; then
  printf 'ssr:%s\n' "$PWD" >>"$AH_HARNESS_EVENT_LOG"
  printf 'pid:ssr:%s\n' "$$" >>"$AH_HARNESS_EVENT_LOG"
  case "${AH_FAKE_SSR_OUTPUT:-plain}" in
  plain)
    echo "Local: http://localhost:41003/"
    ;;
  ansi-alternate)
    # Representative Vinxi 0.5 output: colour before the label/URL, underline
    # around the URL, and bold digits embedded between the colon and slash.
    printf '\033[32m  ➜ Local:   \033[39m \033[36m\033[4mhttp://localhost:\033[1m41004\033[22m/\033[24m\033[39m\n'
    ;;
  invalid-exit)
    echo "Local: http://localhost:not-a-port/"
    exit 23
    ;;
  *)
    exit 3
    ;;
  esac
  trap 'exit 0' TERM INT
  while :; do
    sleep 1
  done
elif [ "${1:-}" = "workspace" ] && [ "${2:-}" = "ah-webui-e2e-tests" ]; then
  printf 'browser-install:%s\n' "$*" >>"$AH_HARNESS_EVENT_LOG"
  if [ "${AH_FAKE_PLAYWRIGHT_CREATE_LOCK:-}" = "1" ]; then
    echo "EROFS: read-only file system, mkdir '$PLAYWRIGHT_BROWSERS_PATH/__dirlock'" >&2
    exit 30
  fi
  exit 0
elif [ "${1:-}" = "test" ]; then
  printf 'tests:%s\n' "$PWD" >>"$AH_HARNESS_EVENT_LOG"
  printf 'tests-base-url:%s\n' "${BASE_URL:-unset}" >>"$AH_HARNESS_EVENT_LOG"
  if [ "${AH_FAKE_REPLACE_LOCK_OWNER:-}" = "1" ]; then
    rm -rf -- "$AH_FAKE_LOCK_DIR"
    mkdir "$AH_FAKE_LOCK_DIR"
    echo "peer-after-test" >"$AH_FAKE_LOCK_DIR/owner"
    date +%s >"$AH_FAKE_LOCK_DIR/created-at"
  fi
  exit 0
fi

exit 2
EOF

  cat >"$fake_bin/node" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

if [ "${2:-}" = "install" ] && [ "${3:-}" = "chromium" ]; then
  printf 'harness-browser-install:%s\n' "$*" >>"$AH_HARNESS_EVENT_LOG"
  if [ "${AH_FAKE_PLAYWRIGHT_CREATE_LOCK:-}" = "1" ]; then
    echo "EROFS: read-only file system, mkdir '$PLAYWRIGHT_BROWSERS_PATH/__dirlock'" >&2
    exit 30
  fi
  chromium_dir="$PLAYWRIGHT_BROWSERS_PATH/chromium-fake/chrome-linux64"
  mkdir -p "$chromium_dir"
  printf '#!/usr/bin/env bash\nexit 0\n' >"$chromium_dir/chrome"
  chmod +x "$chromium_dir/chrome"
  exit 0
fi

cat <<'ENV'
AH_E2E_ADMIN_API_KEYS_TENANT_ID='tenant-api-keys'
AH_E2E_ADMIN_QUOTAS_TENANT_ID='tenant-quotas'
AH_E2E_PORTAL_TENANT_ID='tenant-portal'
PORTAL_API_SERVER_TOKEN='portal-token'
ENV
EOF

  cat >"$fake_bin/curl" <<'EOF'
#!/usr/bin/env bash
printf '200'
EOF

  cat >"$fake_bin/pkill" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF

  cat >"$fake_bin/lsof" <<'EOF'
#!/usr/bin/env bash
exit 0
EOF

  cat >"$fake_bin/c++" <<'EOF'
#!/usr/bin/env bash
echo /usr/lib/libstdc++.so.6
EOF

  chmod +x "$fake_bin"/*
}

prepare_fixture() {
  local fixture_root="$1"
  local cargo_target="$2"
  local mock_suffix="$3"

  mkdir -p \
    "$fixture_root/scripts" \
    "$fixture_root/webui/app" \
    "$fixture_root/webui/e2e-tests" \
    "$fixture_root/changed working directory" \
    "$cargo_target/debug"
  cp "$REPO_ROOT/scripts/webui-build-lock.sh" "$fixture_root/scripts/"
  cp "$SCRIPT_DIR/start-servers.sh" "$fixture_root/webui/e2e-tests/"
  chmod +x \
    "$fixture_root/scripts/webui-build-lock.sh" \
    "$fixture_root/webui/e2e-tests/start-servers.sh"

  write_fakes "$fixture_root"
  cp "$fixture_root/fake-bin/fake-server" "$cargo_target/debug/mock_server${mock_suffix}"
  chmod +x "$cargo_target/debug/mock_server${mock_suffix}"
}

assert_processes_stopped() {
  local case_name="$1"
  local event_log="$2"
  local marker role pid

  while IFS=: read -r marker role pid; do
    [ "$marker" = "pid" ] || continue
    if kill -0 "$pid" 2>/dev/null; then
      fail "$case_name left the $role server process $pid running"
    fi
  done <"$event_log"
}

run_harness() {
  local case_name="$1"
  local with_admin="$2"
  local target_kind="$3"
  local mock_suffix="$4"
  local admin_suffix="$5"
  local browser_mode="${6:-configured}"
  local lock_mode="${7:-owned}"
  local ssr_output="${8:-plain}"
  local fixture_root="$TEST_ROOT/$case_name repo"
  local cargo_target cargo_target_env invocation_target
  local expected_ssr_base_url
  local expect_ssr_success=1
  local export_cargo_target=1
  local event_log="$fixture_root/events.log"
  local run_log="$fixture_root/harness.log"
  local lock_dir="$fixture_root/webui/app/.webui-build.lock"
  local status

  case "$ssr_output" in
  plain) expected_ssr_base_url="http://localhost:41003" ;;
  ansi-alternate) expected_ssr_base_url="http://localhost:41004" ;;
  invalid-exit)
    expected_ssr_base_url=""
    expect_ssr_success=0
    ;;
  *) fail "$case_name requested unknown SSR output mode $ssr_output" ;;
  esac

  case "$target_kind" in
  default)
    cargo_target="$fixture_root/target"
    cargo_target_env=""
    invocation_target="$cargo_target"
    export_cargo_target=0
    ;;
  absolute)
    cargo_target="$fixture_root/non-default cargo target"
    cargo_target_env="$cargo_target"
    invocation_target="$cargo_target"
    ;;
  relative)
    cargo_target="$fixture_root/relative cargo target"
    cargo_target_env="relative cargo target"
    invocation_target="$cargo_target"
    ;;
  windows-forward)
    cargo_target="$fixture_root/C:/windows cargo target"
    cargo_target_env="C:/windows cargo target"
    invocation_target="$cargo_target_env"
    ;;
  windows-backslash)
    cargo_target="$fixture_root/Z:\\windows cargo target"
    cargo_target_env="Z:\\windows cargo target"
    invocation_target="$cargo_target_env"
    ;;
  *)
    fail "$case_name requested unknown target kind $target_kind"
    ;;
  esac

  prepare_fixture "$fixture_root" "$cargo_target" "$mock_suffix"
  : >"$event_log"

  if [ "$with_admin" = "yes" ]; then
    cp "$fixture_root/fake-bin/fake-server" "$cargo_target/debug/ah-admin-api${admin_suffix}"
    chmod +x "$cargo_target/debug/ah-admin-api${admin_suffix}"
  fi

  mkdir -p "$fixture_root/browsers"
  if [ "$browser_mode" = "managed-empty" ]; then
    chmod a-w "$fixture_root/browsers"
  fi

  set +e
  (
    cd "$fixture_root/changed working directory"
    export PATH="$fixture_root/fake-bin:$ORIGINAL_PATH"
    export PLAYWRIGHT_BROWSERS_PATH="$fixture_root/browsers"
    export AH_HARNESS_EVENT_LOG="$event_log"
    export AH_FAKE_LOCK_DIR="$lock_dir"
    export AH_FAKE_SSR_OUTPUT="$ssr_output"
    if [ "$export_cargo_target" -eq 1 ]; then
      export CARGO_TARGET_DIR="$cargo_target_env"
    else
      unset CARGO_TARGET_DIR
    fi
    case "$browser_mode" in
    configured)
      export PLAYWRIGHT_CHROMIUM_EXECUTABLE="/bin/true"
      ;;
    local-empty)
      unset PLAYWRIGHT_CHROMIUM_EXECUTABLE PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH
      ;;
    managed-empty)
      unset PLAYWRIGHT_CHROMIUM_EXECUTABLE PLAYWRIGHT_LAUNCH_OPTIONS_EXECUTABLE_PATH
      export AH_FAKE_PLAYWRIGHT_CREATE_LOCK=1
      ;;
    *)
      exit 98
      ;;
    esac
    if [ "$lock_mode" = "replaced" ]; then
      export AH_FAKE_REPLACE_LOCK_OWNER=1
    fi
    bash "$fixture_root/webui/e2e-tests/start-servers.sh" --project=browser-tests
  ) >"$run_log" 2>&1
  status=$?
  set -e

  {
    echo "=== $case_name (status $status) ==="
    cat "$run_log"
    echo "=== $case_name events ==="
    cat "$event_log"
  } >>"$TEST_LOG"

  if [ "$lock_mode" = "replaced" ]; then
    if [ ! -d "$lock_dir" ] || [ "$(cat "$lock_dir/owner" 2>/dev/null || true)" != "peer-after-test" ]; then
      fail "$case_name released a replacement lock owned by a peer"
    fi
    rm -rf -- "$lock_dir"
    if ! grep -Fq "refusing to release a WebUI build lock no longer owned" "$run_log"; then
      fail "$case_name did not report the changed lock owner"
    fi
  elif [ -d "$lock_dir" ]; then
    fail "$case_name left its WebUI build lock held after the harness changed directories"
  fi

  if ! grep -Fqx "mock:$invocation_target/debug/mock_server${mock_suffix}" "$event_log"; then
    fail "$case_name did not launch mock_server${mock_suffix} from the $target_kind Cargo target"
  fi

  assert_processes_stopped "$case_name" "$event_log"

  if [ "$with_admin" = "no" ]; then
    if [ "$status" -eq 0 ]; then
      fail "$case_name unexpectedly succeeded without ah-admin-api"
    fi
    if ! grep -Fq "ERROR: $invocation_target/debug/ah-admin-api[.exe] is missing." "$run_log"; then
      fail "$case_name did not reach the relocated ah-admin-api preflight"
    fi
    return
  fi

  if [ "$expect_ssr_success" -eq 0 ]; then
    if [ "$status" -eq 0 ]; then
      fail "$case_name unexpectedly accepted an unusable SSR announcement"
    fi
    if ! grep -Fq "the SSR process exited before announcing its URL" "$run_log"; then
      fail "$case_name did not report the failed SSR process"
    fi
    if grep -Fq "Using BASE_URL=" "$run_log" || grep -Fq "tests:" "$event_log"; then
      fail "$case_name fell back to an unverified URL or launched Playwright"
    fi
    return
  fi

  if ! grep -Fq "Using BASE_URL=$expected_ssr_base_url" "$run_log"; then
    fail "$case_name did not discover the $ssr_output SSR URL"
  fi

  if [ "$browser_mode" = "managed-empty" ]; then
    if [ "$status" -eq 0 ]; then
      fail "$case_name unexpectedly succeeded without a browser in its managed bundle"
    fi
    if ! grep -Fq "refusing to modify $fixture_root/browsers" "$run_log"; then
      fail "$case_name did not fail safely for a read-only configured browser bundle"
    fi
    if grep -Fq "harness-browser-install:" "$event_log"; then
      fail "$case_name invoked Playwright's installer against a read-only browser bundle"
    fi
    return
  fi

  if [ "$status" -ne 0 ]; then
    fail "$case_name failed despite relocated server binaries"
  fi
  if ! grep -Fqx "admin:$invocation_target/debug/ah-admin-api${admin_suffix}" "$event_log"; then
    fail "$case_name did not launch ah-admin-api${admin_suffix} from the $target_kind Cargo target"
  fi
  if ! grep -Fqx "tests:$fixture_root/webui/e2e-tests" "$event_log"; then
    fail "$case_name did not normalize its working directory before running tests"
  fi
  if ! grep -Fqx "tests-base-url:$expected_ssr_base_url" "$event_log"; then
    fail "$case_name did not pass the discovered SSR URL to Playwright"
  fi
  if [ "$browser_mode" = "local-empty" ] && ! grep -Fq "harness-browser-install:" "$event_log"; then
    fail "$case_name did not install Chromium into its writable local browser cache"
  fi
}

run_lock_contention() {
  local fixture_root="$TEST_ROOT/lock-contention repo"
  local cargo_target="$fixture_root/target"
  local event_log="$fixture_root/events.log"
  local run_log="$fixture_root/harness.log"
  local lock_dir="$fixture_root/webui/app/.webui-build.lock"
  local status

  prepare_fixture "$fixture_root" "$cargo_target" ""
  : >"$event_log"
  mkdir "$lock_dir"
  echo "peer-ci-job" >"$lock_dir/owner"
  date +%s >"$lock_dir/created-at"

  set +e
  (
    cd "$fixture_root/changed working directory"
    PATH="$fixture_root/fake-bin:$ORIGINAL_PATH" \
      CARGO_TARGET_DIR="$cargo_target" \
      WEBUI_BUILD_LOCK_TIMEOUT=0 \
      AH_HARNESS_EVENT_LOG="$event_log" \
      bash "$fixture_root/webui/e2e-tests/start-servers.sh"
  ) >"$run_log" 2>&1
  status=$?
  set -e

  {
    echo "=== lock contention (status $status) ==="
    cat "$run_log"
  } >>"$TEST_LOG"

  if [ "$status" -eq 0 ]; then
    fail "lock contention unexpectedly acquired the peer's lock"
  fi
  if [ ! -d "$lock_dir" ] || [ "$(cat "$lock_dir/owner" 2>/dev/null || true)" != "peer-ci-job" ]; then
    fail "failed acquisition removed or replaced the peer's WebUI build lock"
  fi
  if [ -s "$event_log" ]; then
    fail "lock contention launched a server before acquiring the lock"
  fi
}

run_browser_install_policy() {
  local fixture_root="$TEST_ROOT/browser-policy"
  local fake_bin="$fixture_root/fake-bin"
  local managed_browsers="$fixture_root/nix managed browsers"
  local local_browsers="$fixture_root/empty local browsers"
  local event_log="$fixture_root/events.log"
  local run_log="$fixture_root/recipe.log"
  local status

  mkdir -p "$managed_browsers" "$local_browsers"
  chmod a-w "$managed_browsers"
  write_fakes "$fixture_root"
  : >"$event_log"

  set +e
  PATH="$fake_bin:$ORIGINAL_PATH" \
    PLAYWRIGHT_BROWSERS_PATH="$managed_browsers" \
    AH_FAKE_PLAYWRIGHT_CREATE_LOCK=1 \
    AH_HARNESS_EVENT_LOG="$event_log" \
    just --justfile "$REPO_ROOT/Justfile" \
    --clear-shell-args --shell bash \
    --shell-arg=-euo --shell-arg=pipefail --shell-arg=-c \
    webui-install-browsers \
    >"$run_log" 2>&1
  status=$?
  set -e
  {
    echo "=== configured browser policy (status $status) ==="
    cat "$run_log"
  } >>"$TEST_LOG"

  if [ "$status" -ne 0 ]; then
    fail "browser recipe rejected a configured browser directory"
  fi
  if [ -s "$event_log" ]; then
    fail "browser recipe attempted a Playwright install for configured Nix browsers"
  fi
  if ! grep -Fq "Using configured Playwright browsers from $managed_browsers" "$run_log"; then
    fail "browser recipe did not report the configured browser directory"
  fi

  set +e
  PATH="$fake_bin:$ORIGINAL_PATH" \
    PLAYWRIGHT_BROWSERS_PATH="$local_browsers" \
    AH_HARNESS_EVENT_LOG="$event_log" \
    just --justfile "$REPO_ROOT/Justfile" \
    --clear-shell-args --shell bash \
    --shell-arg=-euo --shell-arg=pipefail --shell-arg=-c \
    webui-install-browsers \
    >"$run_log" 2>&1
  status=$?
  set -e
  {
    echo "=== local browser policy (status $status) ==="
    cat "$run_log"
    cat "$event_log"
  } >>"$TEST_LOG"

  if [ "$status" -ne 0 ]; then
    fail "browser recipe failed its local-install fallback"
  fi
  if ! grep -Fqx "browser-install:workspace ah-webui-e2e-tests run install-browsers" "$event_log"; then
    fail "browser recipe did not install when the configured directory was empty"
  fi
}

# Reproduce the original CI early exit: mock_server exists under an absolute,
# non-default target, while ah-admin-api does not. Cleanup must release the lock
# after the script has changed directories and terminate the started mock.
run_harness missing-admin no absolute "" ""

# An unset CARGO_TARGET_DIR must resolve to the checkout's default target, and a
# writable empty non-Nix browser cache must take the explicit install fallback.
run_harness default-target-local-browser yes default "" "" local-empty

# Prove that a Cargo target relative to the repository (not the caller's CWD)
# and .exe fallbacks for both Rust servers work in paths containing spaces.
run_harness relative-both-exe yes relative ".exe" ".exe"

# Vinxi may select a port other than PORT and writes ANSI style sequences in
# the middle of the displayed URL. Exercise the real harness parser and prove
# Playwright receives the discovered alternate URL rather than port 3002.
run_harness ansi-alternate-ssr yes absolute "" "" configured owned ansi-alternate

# An SSR process that exits after printing a non-URL must fail immediately.
# The harness must neither fall back to the requested port nor launch Playwright.
run_harness invalid-ssr-exit yes absolute "" "" configured owned invalid-exit

# Git Bash may expose Cargo target paths in either drive-letter form. Execute
# the real harness from an unrelated CWD for both patterns so neither can be
# accidentally prefixed with the repository root a second time.
run_harness windows-forward-target yes windows-forward ".exe" ""
run_harness windows-backslash-target yes windows-backslash "" ".exe"

# If a configured browser bundle is immutable and lacks Chromium, the harness
# must fail clearly without invoking Playwright's write-oriented installer.
run_harness managed-browser-no-install yes absolute "" "" managed-empty

# Even after this harness acquired the lock, it must not remove a peer lock
# that replaced it before EXIT cleanup.
run_harness changed-lock-owner yes absolute "" "" configured replaced

# A failed acquire must never release a lock owned by another workflow job.
run_lock_contention

# The Nix dev shell already supplies Playwright browsers. The recipe must not
# invoke Playwright's installer against that immutable configured directory,
# while preserving the install fallback for an empty local browser directory.
run_browser_install_policy

echo "all child cases passed"
