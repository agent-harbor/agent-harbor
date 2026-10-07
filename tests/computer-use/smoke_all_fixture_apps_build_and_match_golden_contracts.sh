#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify that all computer-use fixture applications have the
# expected source files, that their sources actually build (compiled for the
# AppKit fixture on macOS and the WPF fixture on Windows, syntax-checked for
# the interpreted Electron and GTK fixtures), and that every golden contract
# is well-formed JSON that conforms to the golden-contract schema.
#
# Run inside the Nix dev shell (just computer-use-fixtures-smoke).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
FIXTURES="$REPO_ROOT/fixtures/computer-use"
SCHEMA="$FIXTURES/golden-contract.schema.json"

pass=0
fail=0
skip=0

check_file_exists() {
  local label="$1"
  local path="$2"
  if [[ -f "$path" ]]; then
    echo "  PASS  $label"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label  (file not found: $path)"
    fail=$((fail + 1))
  fi
}

check_valid_json() {
  local label="$1"
  local path="$2"
  if jq empty "$path" 2>/dev/null; then
    echo "  PASS  $label"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label  (invalid JSON: $path)"
    fail=$((fail + 1))
  fi
}

# Validate a golden contract against the schema by checking required fields.
# We use jq rather than a full JSON-Schema validator to keep dependencies minimal.
check_golden_contract() {
  local label="$1"
  local path="$2"
  local errors=""

  # Required top-level keys
  for key in '."$schema"' '.fixture' '.platform' '.version' '.tree' '.requiredRoles' '.requiredStates'; do
    if [[ "$(jq "$key" "$path" 2>/dev/null)" == "null" ]]; then
      errors+="  missing key: $key\n"
    fi
  done

  # Schema value must match
  local schema_val
  schema_val="$(jq -r '."$schema"' "$path" 2>/dev/null)"
  if [[ "$schema_val" != "golden-contract-schema" ]]; then
    errors+="  \$schema must be 'golden-contract-schema', got '$schema_val'\n"
  fi

  # Tree must have role and name
  for key in '.tree.role' '.tree.name'; do
    if [[ "$(jq "$key" "$path" 2>/dev/null)" == "null" ]]; then
      errors+="  missing tree key: $key\n"
    fi
  done

  # requiredRoles and requiredStates must be non-empty arrays
  for key in '.requiredRoles' '.requiredStates'; do
    local len
    len="$(jq "$key | length" "$path" 2>/dev/null)"
    if [[ "$len" == "0" || "$len" == "null" ]]; then
      errors+="  $key must be a non-empty array\n"
    fi
  done

  if [[ -z "$errors" ]]; then
    echo "  PASS  $label"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label"
    printf "%b" "$errors"
    fail=$((fail + 1))
  fi
}

echo "=== Computer-Use Fixture Apps & Golden Contracts Smoke Test ==="
echo ""

# --- Schema file ---
echo "-- Schema --"
check_file_exists "golden-contract.schema.json exists" "$SCHEMA"
check_valid_json "golden-contract.schema.json is valid JSON" "$SCHEMA"
echo ""

# --- Electron fixture (shared, cross-platform) ---
echo "-- Electron fixture --"
check_file_exists "electron/package.json" "$FIXTURES/electron/package.json"
check_file_exists "electron/main.js" "$FIXTURES/electron/main.js"
check_file_exists "electron/index.html" "$FIXTURES/electron/index.html"
check_file_exists "electron/golden-contract.json" "$FIXTURES/electron/golden-contract.json"
check_valid_json "electron/golden-contract.json valid JSON" "$FIXTURES/electron/golden-contract.json"
check_golden_contract "electron/golden-contract.json schema" "$FIXTURES/electron/golden-contract.json"

# Validate main.js is syntactically valid JavaScript
if node --check "$FIXTURES/electron/main.js" 2>/dev/null; then
  echo "  PASS  electron/main.js syntax check"
  pass=$((pass + 1))
else
  echo "  FAIL  electron/main.js syntax check"
  fail=$((fail + 1))
fi
echo ""

# --- GTK fixture (Linux) ---
echo "-- GTK fixture --"
check_file_exists "gtk/fixture.py" "$FIXTURES/gtk/fixture.py"
check_file_exists "gtk/golden-contract.json" "$FIXTURES/gtk/golden-contract.json"
check_valid_json "gtk/golden-contract.json valid JSON" "$FIXTURES/gtk/golden-contract.json"
check_golden_contract "gtk/golden-contract.json schema" "$FIXTURES/gtk/golden-contract.json"

# Validate fixture.py is syntactically valid Python
if python3 -c "import py_compile; py_compile.compile('$FIXTURES/gtk/fixture.py', doraise=True)" 2>/dev/null; then
  echo "  PASS  gtk/fixture.py syntax check"
  pass=$((pass + 1))
else
  echo "  FAIL  gtk/fixture.py syntax check"
  fail=$((fail + 1))
fi
echo ""

# --- AppKit fixture (macOS) ---
echo "-- AppKit fixture --"
check_file_exists "appkit/fixture.m" "$FIXTURES/appkit/fixture.m"
check_file_exists "appkit/Info.plist" "$FIXTURES/appkit/Info.plist"
check_file_exists "appkit/golden-contract.json" "$FIXTURES/appkit/golden-contract.json"
check_valid_json "appkit/golden-contract.json valid JSON" "$FIXTURES/appkit/golden-contract.json"
check_golden_contract "appkit/golden-contract.json schema" "$FIXTURES/appkit/golden-contract.json"

# The AppKit fixture's root accessibility node is named by LaunchServices from
# CFBundleName, so Info.plist's CFBundleName must equal the golden contract's
# top-level tree name.  This check is platform-independent (plutil is macOS
# only, so parse the plist with grep/sed rather than a plist tool).
appkit_plist_name="$(tr -d '\n' <"$FIXTURES/appkit/Info.plist" |
  sed -n 's/.*<key>CFBundleName<\/key>[[:space:]]*<string>\([^<]*\)<\/string>.*/\1/p')"
appkit_contract_name="$(jq -r '.tree.name' "$FIXTURES/appkit/golden-contract.json")"
if [[ -n "$appkit_plist_name" && "$appkit_plist_name" == "$appkit_contract_name" ]]; then
  echo "  PASS  appkit/Info.plist CFBundleName matches golden contract tree name"
  pass=$((pass + 1))
else
  echo "  FAIL  appkit/Info.plist CFBundleName matches golden contract tree name"
  echo "    Info.plist CFBundleName: '${appkit_plist_name}'"
  echo "    golden contract .tree.name: '${appkit_contract_name}'"
  fail=$((fail + 1))
fi

# Actually build the AppKit fixture on macOS, exactly the way it is meant to be
# built: as a minimal `.app` bundle.  Two guarantees ride on this.
#
# 1. The fixture is deliberately Objective-C rather than Swift so that it builds
#    with the dev shell's clang against the Nix-pinned macOS SDK, with no Xcode
#    toolchain involved.  A real compile is the only check that keeps that
#    honest.
# 2. The bundle layout is what makes LaunchServices report the application as
#    "Agent Harbor Test Fixture" instead of "fixture"; a bare executable (even
#    one carrying the same plist in a `-sectcreate __TEXT __info_plist`
#    section) does not satisfy the golden contract's root node.  Building the
#    bundle here keeps the tested artifact identical to the working one.
if [[ "$(uname -s)" == "Darwin" ]]; then
  appkit_build_dir="$(mktemp -d)"
  appkit_app="$appkit_build_dir/Fixture.app"
  appkit_build_log="$appkit_build_dir/build.log"
  mkdir -p "$appkit_app/Contents/MacOS"
  cp "$FIXTURES/appkit/Info.plist" "$appkit_app/Contents/Info.plist"
  if clang -Wall -o "$appkit_app/Contents/MacOS/fixture" "$FIXTURES/appkit/fixture.m" \
    -framework Cocoa -fobjc-arc >"$appkit_build_log" 2>&1 &&
    [[ -x "$appkit_app/Contents/MacOS/fixture" ]]; then
    echo "  PASS  appkit fixture builds as Fixture.app"
    pass=$((pass + 1))
  else
    echo "  FAIL  appkit fixture builds as Fixture.app"
    sed 's/^/    /' "$appkit_build_log"
    fail=$((fail + 1))
  fi

  # The built bundle must link only against system frameworks: no Xcode paths
  # and no /nix/store paths may leak into the artifact.
  if [[ -x "$appkit_app/Contents/MacOS/fixture" ]]; then
    appkit_bad_libs="$(otool -L "$appkit_app/Contents/MacOS/fixture" |
      tail -n +2 | awk '{print $1}' | grep -E '^(/nix/store|/Applications/Xcode|.*/Xcode\.app)' || true)"
    if [[ -z "$appkit_bad_libs" ]]; then
      echo "  PASS  appkit fixture links only system libraries"
      pass=$((pass + 1))
    else
      echo "  FAIL  appkit fixture links only system libraries"
      printf '    %s\n' $appkit_bad_libs
      fail=$((fail + 1))
    fi
  fi

  rm -rf "$appkit_build_dir"
else
  echo "  SKIP  appkit fixture builds as Fixture.app  (not macOS)"
  skip=$((skip + 1))
  echo "  SKIP  appkit fixture links only system libraries  (not macOS)"
  skip=$((skip + 1))
fi
echo ""

# --- WPF fixture (Windows) ---
echo "-- WPF fixture --"
check_file_exists "wpf/Fixture.csproj" "$FIXTURES/wpf/Fixture.csproj"
check_file_exists "wpf/App.xaml" "$FIXTURES/wpf/App.xaml"
check_file_exists "wpf/App.xaml.cs" "$FIXTURES/wpf/App.xaml.cs"
check_file_exists "wpf/MainWindow.xaml" "$FIXTURES/wpf/MainWindow.xaml"
check_file_exists "wpf/MainWindow.xaml.cs" "$FIXTURES/wpf/MainWindow.xaml.cs"
check_file_exists "wpf/golden-contract.json" "$FIXTURES/wpf/golden-contract.json"
check_valid_json "wpf/golden-contract.json valid JSON" "$FIXTURES/wpf/golden-contract.json"
check_golden_contract "wpf/golden-contract.json schema" "$FIXTURES/wpf/golden-contract.json"

# The Ctrl+S accelerator must resolve to a command the fixture implements.
#
# This is not a style check.  The fixture shipped for months with
# `Command="{Binding SaveCommand}"` against a window that has no DataContext
# and a code-behind with no SaveCommand: WPF resolved the binding to null and
# swallowed it, so the shortcut silently did nothing and no build error, no
# warning and no runtime message said so.  M4.a's
# e2e_windows_current_user_form_fill_and_shortcut drives Ctrl+S through the
# production input path, so a dead accelerator is a dead milestone.  Checking
# the wiring statically is what catches the next regression of that shape on
# every host, including the ones that cannot run a Windows application.
wpf_ctrl_s_command="$(sed -n 's/.*<KeyBinding[^>]*Key="S"[^>]*Modifiers="Control"[^>]*Command="\([^"]*\)".*/\1/p' \
  "$FIXTURES/wpf/MainWindow.xaml" | head -n1)"
wpf_save_handler="$(sed -n 's/.*<CommandBinding[^>]*Command="ApplicationCommands.Save"[^>]*Executed="\([^"]*\)".*/\1/p' \
  "$FIXTURES/wpf/MainWindow.xaml" | head -n1)"
wpf_shortcut_errors=""
if [[ "$wpf_ctrl_s_command" != "ApplicationCommands.Save" ]]; then
  wpf_shortcut_errors+="  Ctrl+S KeyBinding Command is '${wpf_ctrl_s_command:-<absent>}', expected 'ApplicationCommands.Save'\n"
fi
if [[ -z "$wpf_save_handler" ]]; then
  wpf_shortcut_errors+="  MainWindow.xaml has no <CommandBinding Command=\"ApplicationCommands.Save\" Executed=\"...\">\n"
elif ! grep -qE "void[[:space:]]+${wpf_save_handler}[[:space:]]*\(" "$FIXTURES/wpf/MainWindow.xaml.cs"; then
  wpf_shortcut_errors+="  Executed handler '${wpf_save_handler}' is not defined in MainWindow.xaml.cs\n"
fi
if [[ -z "$wpf_shortcut_errors" ]]; then
  echo "  PASS  wpf Ctrl+S is bound to a command the code-behind implements"
  pass=$((pass + 1))
else
  echo "  FAIL  wpf Ctrl+S is bound to a command the code-behind implements"
  printf "%b" "$wpf_shortcut_errors"
  fail=$((fail + 1))
fi

# The Save shortcut's observable effect must be the same on both fixtures.
#
# The WPF and AppKit fixtures are asserted against the same frozen contract
# and are driven by the same cross-platform tools, so "what does Save do" must
# not have two answers.  Both strings are read out of the sources rather than
# hardcoded here, so changing either fixture alone fails this check instead of
# quietly forking the behaviour.
wpf_saved_status="$(awk '/SaveCommand_Executed/ { f = 1 }
  f && match($0, /SetStatus\("[^"]*"\)/) { print substr($0, RSTART + 11, RLENGTH - 13); exit }' \
  "$FIXTURES/wpf/MainWindow.xaml.cs")"
appkit_saved_status="$(awk '/- \(void\)saveAction/ { f = 1 }
  f && match($0, /setStatusText:@"[^"]*"/) { print substr($0, RSTART + 16, RLENGTH - 17); exit }' \
  "$FIXTURES/appkit/fixture.m")"
if [[ -n "$wpf_saved_status" && "$wpf_saved_status" == "$appkit_saved_status" ]]; then
  echo "  PASS  wpf and appkit Save shortcuts set the same status ('$wpf_saved_status')"
  pass=$((pass + 1))
else
  echo "  FAIL  wpf and appkit Save shortcuts set the same status"
  echo "    wpf MainWindow.xaml.cs SaveCommand_Executed: '${wpf_saved_status:-<not found>}'"
  echo "    appkit fixture.m saveAction:                 '${appkit_saved_status:-<not found>}'"
  fail=$((fail + 1))
fi

# The status label's *accessible name* — not merely its displayed text — is
# what a tree reader matches against golden-contract.json's
# `{ "role": "label", "name": "Status: Ready" }`, and the name is exactly what
# the fixture used to get wrong: the label carried a constant
# `AutomationProperties.Name="Status"` that nothing ever overwrote, so the
# displayed text was right and the exposed name was not.  A check that read
# `Text=` alone would have pronounced that fixture healthy — it did, which is
# why this one reads more than `Text=`.
#
# WPF resolves a TextBlock's initial UIA name in a fixed order, so it is
# computable from the sources: a name set in the constructor wins, else a
# literal `AutomationProperties.Name` in the markup, else the `Text`.  This
# check evaluates that order and compares the result with the contract.  It
# then requires the code-behind to feed `StatusText.Text` and
# `AutomationProperties.SetName(StatusText, ...)` from the same value, because
# a name that is merely correct at startup still goes stale the first time the
# status changes — and M4.a reads the status back after Ctrl+S.
#
# What this does *not* prove: nothing here reads a live UIA tree.  It is a
# source-level model of WPF's naming rules, so it would miss a name supplied
# by a style, a trigger or an attached behaviour, and it cannot tell you what
# Windows actually exposes.  That is a deliberate trade: the WPF fixture has
# no runtime tree assertion anywhere yet, and most hosts (this suite runs on
# all of them) cannot run a Windows application at all.
#
# The AppKit fixture needs no twin of this check.  Its CFBundleName check
# above reads the very property it names, so it has no equivalent gap, and its
# status label is asserted against the real accessibility tree by
# crates/ah-cli/tests/desktop_macos_current_user.rs — an observation, which
# beats any model.  M4.a's e2e_windows_current_user_form_fill_and_shortcut is
# what will eventually give the WPF side the same.
wpf_contract_label="$(jq -r '[.. | objects | select(.role? == "label") | .name] | first // ""' \
  "$FIXTURES/wpf/golden-contract.json")"
wpf_status_text="$(awk '/Name="StatusText"/ { f = 1 }
  f && match($0, /Text="[^"]*"/) { print substr($0, RSTART + 6, RLENGTH - 7); exit }
  f && /\/>|<\/TextBlock>/ { exit }' \
  "$FIXTURES/wpf/MainWindow.xaml")"
wpf_status_markup_name="$(awk '/Name="StatusText"/ { f = 1 }
  f && match($0, /AutomationProperties\.Name="[^"]*"/) { print substr($0, RSTART + 27, RLENGTH - 28); exit }
  f && /\/>|<\/TextBlock>/ { exit }' \
  "$FIXTURES/wpf/MainWindow.xaml")"
# Bounded to the constructor body by brace depth: a SetStatus call in
# LoginButton_Click must not be mistaken for one that runs at startup.
wpf_status_ctor_name="$(awk '/public[[:space:]]+MainWindow\(\)/ { f = 1 }
  f && match($0, /SetStatus\("[^"]*"\)/) { print substr($0, RSTART + 11, RLENGTH - 13); exit }
  f {
    opens = gsub(/\{/, "{")
    closes = gsub(/\}/, "}")
    if (opens > 0) seen = 1
    depth += opens - closes
    if (seen && depth <= 0) exit
  }' "$FIXTURES/wpf/MainWindow.xaml.cs")"
wpf_status_text_arg="$(sed -n 's/.*StatusText\.Text[[:space:]]*=[[:space:]]*\([A-Za-z_][A-Za-z0-9_]*\)[[:space:]]*;.*/\1/p' \
  "$FIXTURES/wpf/MainWindow.xaml.cs" | head -n1)"
wpf_status_name_arg="$(sed -n 's/.*AutomationProperties\.SetName([[:space:]]*StatusText[[:space:]]*,[[:space:]]*\([A-Za-z_][A-Za-z0-9_]*\)[[:space:]]*).*/\1/p' \
  "$FIXTURES/wpf/MainWindow.xaml.cs" | head -n1)"

if [[ -n "$wpf_status_ctor_name" ]]; then
  wpf_status_name="$wpf_status_ctor_name"
  wpf_status_name_src="MainWindow() constructor"
elif [[ -n "$wpf_status_markup_name" ]]; then
  wpf_status_name="$wpf_status_markup_name"
  wpf_status_name_src="MainWindow.xaml AutomationProperties.Name"
else
  wpf_status_name="$wpf_status_text"
  wpf_status_name_src="MainWindow.xaml Text, no explicit name"
fi

wpf_status_errors=""
if [[ -z "$wpf_contract_label" ]]; then
  wpf_status_errors+="  wpf/golden-contract.json has no { \"role\": \"label\" } node to check against\n"
fi
if [[ -z "$wpf_status_text" || "$wpf_status_text" != "$wpf_contract_label" ]]; then
  wpf_status_errors+="  StatusText displayed text is '${wpf_status_text:-<not found>}', expected '${wpf_contract_label:-<not found>}'\n"
fi
if [[ -z "$wpf_status_name" || "$wpf_status_name" != "$wpf_contract_label" ]]; then
  wpf_status_errors+="  StatusText initial UIA name is '${wpf_status_name:-<not found>}' (from ${wpf_status_name_src}), expected '${wpf_contract_label:-<not found>}'\n"
fi
if [[ -z "$wpf_status_text_arg" || "$wpf_status_text_arg" != "$wpf_status_name_arg" ]]; then
  wpf_status_errors+="  MainWindow.xaml.cs must set StatusText.Text and AutomationProperties.SetName(StatusText, ...)\n"
  wpf_status_errors+="  from one value so the name tracks the text; got '${wpf_status_text_arg:-<none>}' and '${wpf_status_name_arg:-<none>}'\n"
fi
if [[ -z "$wpf_status_errors" ]]; then
  echo "  PASS  wpf status label's UIA name matches the golden contract's label node"
  pass=$((pass + 1))
else
  echo "  FAIL  wpf status label's UIA name matches the golden contract's label node"
  printf "%b" "$wpf_status_errors"
  fail=$((fail + 1))
fi

# Actually build the WPF fixture on Windows, through the same script
# `just computer-use-wpf-fixture-build` runs — the counterpart of the clang
# build the AppKit fixture gets on macOS.
#
# Worth a real compile for the same reason that one is: the fixture is a
# declaration of intent until something links it.  This one was never linked
# by anyone, and three independent defects were waiting in it, the first of
# which (no ApplicationDefinition, hence no entry point) turns into a hard
# `error CS5001` the moment a compiler is pointed at it.
#
# `dotnet` is not probed for separately: the build script fails with an
# explicit message when it is missing, and that message is the right failure —
# a Windows host without the declared toolchain is a misconfigured host, not a
# reason to skip.
case "$(uname -s)" in
MINGW* | MSYS* | CYGWIN* | Windows_NT)
  wpf_build_dir="$(mktemp -d)"
  wpf_build_log="$wpf_build_dir/build.log"
  if AH_WPF_FIXTURE_OUT="$wpf_build_dir/out" \
    "$REPO_ROOT/scripts/build-computer-use-wpf-fixture.sh" >"$wpf_build_log" 2>&1 &&
    [[ -f "$wpf_build_dir/out/Fixture.exe" ]]; then
    echo "  PASS  wpf fixture builds as Fixture.exe"
    pass=$((pass + 1))
  else
    echo "  FAIL  wpf fixture builds as Fixture.exe"
    sed 's/^/    /' "$wpf_build_log"
    fail=$((fail + 1))
  fi
  rm -rf "$wpf_build_dir"
  ;;
*)
  echo "  SKIP  wpf fixture builds as Fixture.exe  (not Windows; needs the .NET SDK repro.nim pins)"
  skip=$((skip + 1))
  ;;
esac
echo ""

# --- Summary ---
echo "--- Results: $pass passed, $fail failed, $skip skipped ---"

if ((fail > 0)); then
  exit 1
fi
