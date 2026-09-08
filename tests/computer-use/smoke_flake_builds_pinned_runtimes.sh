#!/usr/bin/env bash
# Copyright 2025 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Smoke test: verify that the Nix flake provides all pinned computer-use
# runtimes with the expected version strings.
#
# Run inside the Nix dev shell (just computer-use-smoke).

set -euo pipefail

pass=0
fail=0
skip=0

check_output() {
  local label="$1"
  local pattern="$2"
  shift 2
  local out
  if out=$("$@" 2>&1) && echo "$out" | grep -qE "$pattern"; then
    echo "  PASS  $label  ($out)"
    pass=$((pass + 1))
  else
    echo "  FAIL  $label  (got: ${out:-<empty>})"
    fail=$((fail + 1))
  fi
}

check_wlrctl_managed_patch() {
  local log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
  local log_file
  local runtime_dir
  local output
  mkdir -p "$log_dir"
  log_file="$(mktemp "$log_dir/wlrctl-managed-pointer-XXXXXX.log")"
  if ! command -v wlrctl >"$log_file" 2>&1; then
    echo "missing wlrctl executable" >>"$log_file"
    echo "  FAIL  wlrctl managed-pointer patch  (log=$log_file size=$(wc -c <"$log_file") bytes)"
    fail=$((fail + 1))
    return
  fi
  runtime_dir="$(mktemp -d "$log_dir/wlrctl-runtime-XXXXXX")"
  if (
    if wlrctl pointer click-at 1920 1 1920 1080; then
      echo "accepted coordinate equal to pixel extent"
      exit 1
    fi
    if wlrctl pointer scroll-at 1 1 1920 1080 nan 0; then
      echo "accepted non-finite scroll delta"
      exit 1
    fi
    if wlrctl pointer scroll-at 1 1 1920 1080 0 0; then
      echo "accepted zero scroll delta"
      exit 1
    fi
    if wlrctl pointer click-at 1 1 1920 1080 left 3; then
      echo "accepted unsupported click count"
      exit 1
    fi
    if output="$(
      XDG_RUNTIME_DIR="$runtime_dir" WAYLAND_DISPLAY=missing-ah-display \
        wlrctl pointer click-at 1 1 1920 1080 left 1 2>&1
    )"; then
      echo "valid managed pointer action reported success without a Wayland display"
      exit 1
    fi
    if ! grep -q "Could not connect to Wayland display 'missing-ah-display'" <<<"$output"; then
      echo "valid managed pointer action did not reach Wayland connection: $output"
      exit 1
    fi
    echo "managed pointer parser validation passed"
  ) >"$log_file" 2>&1; then
    echo "  PASS  wlrctl managed-pointer patch"
    pass=$((pass + 1))
  else
    echo "  FAIL  wlrctl managed-pointer patch  (log=$log_file size=$(wc -c <"$log_file") bytes)"
    fail=$((fail + 1))
  fi
  rm -rf "$runtime_dir"
}

check_atspi_geometry_patch() {
  local webdriver_py="$1"
  local log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
  local log_file
  mkdir -p "$log_dir"
  log_file="$(mktemp "$log_dir/selenium-webdriver-at-spi-geometry-XXXXXX.log")"
  if python3 - "$webdriver_py" >"$log_file" 2>&1 <<'PY'; then
import ast
import json
import pathlib
import sys
from types import SimpleNamespace

source = pathlib.Path(sys.argv[1]).read_text()
module = ast.parse(source)
function = next(
    node
    for node in module.body
    if isinstance(node, ast.FunctionDef) and node.name == "session_element_rect"
)


class FakeApp:
    def route(self, *_args, **_kwargs):
        return lambda route: route


class FakeComponent:
    def getPosition(self, coordinate_type):
        return {0: (900, 700), 1: (40, 200)}[coordinate_type]

    def getSize(self):
        return (62, 38)


class FakeAccessible:
    def __init__(self, name, role, parent=None):
        self.name = name
        self.role = role
        self.parent = parent

    def getRole(self):
        return self.role


application = FakeAccessible("Fixture", 75)
window = FakeAccessible("Fixture Window", 23, application)
panel = FakeAccessible("Panel", 38, window)
element = FakeAccessible("Login", 42, panel)
element.queryComponent = lambda: FakeComponent()
element.get_process_id = lambda: 4242

namespace = {
    "app": FakeApp(),
    "json": json,
    "pyatspi": SimpleNamespace(XY_SCREEN=0, XY_WINDOW=1, ROLE_APPLICATION=75),
    "sessions": {"session": SimpleNamespace(elements={"element": element})},
}
exec(compile(ast.Module(body=[function], type_ignores=[]), sys.argv[1], "exec"), namespace)
body, status, headers = namespace["session_element_rect"]("session", "element")
assert status == 200, status
assert headers == {"content-type": "application/json"}, headers
actual = json.loads(body)
expected = {
    "value": {
        "x": 900,
        "y": 700,
        "width": 62,
        "height": 38,
        "ah:windowX": 40,
        "ah:windowY": 200,
        "ah:processId": 4242,
        "ah:windowName": "Fixture Window",
    }
}
assert actual == expected, {"actual": actual, "expected": expected}
print("managed window geometry metadata passed")
PY
    echo "  PASS  selenium-webdriver-at-spi managed-window geometry"
    pass=$((pass + 1))
  else
    echo "  FAIL  selenium-webdriver-at-spi managed-window geometry  (log=$log_file size=$(wc -c <"$log_file") bytes)"
    fail=$((fail + 1))
  fi
}

check_atspi_focus_patch() {
  local webdriver_py="$1"
  local out
  local log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
  local log_file
  mkdir -p "$log_dir"
  log_file="$(mktemp "$log_dir/selenium-webdriver-at-spi-focus-XXXXXX.log")"
  if python3 - "$webdriver_py" >"$log_file" 2>&1 <<'PY'; then
import ast
import json
import pathlib
import sys
from types import SimpleNamespace

source = pathlib.Path(sys.argv[1]).read_text()
module = ast.parse(source)
functions = {
    node.name: node
    for node in module.body
    if isinstance(node, ast.FunctionDef)
}

helper = functions["focus_element_for_synthetic_input"]
helper_source = ast.get_source_segment(source, helper)
required_helper_fragments = (
    "component = element.queryComponent()",
    "if component.grabFocus():",
    "action = element.queryAction()",
    "if action.doAction(i):",
    "raise RuntimeError(",
)
for fragment in required_helper_fragments:
    if fragment not in helper_source:
        raise AssertionError(f"focus helper is missing {fragment!r}")

if "org.freedesktop.DBus.ListNames" in source:
    raise AssertionError("driver must not enumerate bus names to reconstruct element identity")


class FakeComponent:
    def __init__(self, result):
        self.result = result
        self.calls = 0

    def grabFocus(self):
        self.calls += 1
        return self.result


class FakeAction:
    def __init__(self, result):
        self.result = result
        self.calls = 0
        self.nActions = 1

    def getName(self, index):
        assert index == 0
        return "SetFocus"

    def doAction(self, index):
        assert index == 0
        self.calls += 1
        return self.result


class FakeElement:
    def __init__(self, component_result, action_result, character_count=3):
        self.component = FakeComponent(component_result)
        self.action = FakeAction(action_result)
        self.text = SimpleNamespace(caretOffset=0, characterCount=character_count)

    def queryComponent(self):
        return self.component

    def queryAction(self):
        return self.action

    def queryText(self):
        return self.text

    def queryEditableText(self):
        raise NotImplementedError


class FakeApp:
    def route(self, *_args, **_kwargs):
        return lambda function: function


class SeleniumSpecialKeyError(Exception):
    pass


generated_inputs = []
namespace = {
    "EVENTLOOP_TIME": 0,
    "SeleniumSpecialKeyError": SeleniumSpecialKeyError,
    "app": FakeApp(),
    "generate_keyboard_event_text": lambda text, element: generated_inputs.append((text, element)),
    "gi": SimpleNamespace(repository=SimpleNamespace(GLib=SimpleNamespace(GError=RuntimeError))),
    "json": json,
    "maybe_special_key_error": lambda _text: None,
    "request": SimpleNamespace(data=b"{}"),
    "sessions": {},
    "time": SimpleNamespace(sleep=lambda _duration: None),
}
route_nodes = [helper, functions["session_element_value"], functions["session_element_clear"]]
exec(compile(ast.Module(body=route_nodes, type_ignores=[]), sys.argv[1], "exec"), namespace)
focus = namespace["focus_element_for_synthetic_input"]
set_value = namespace["session_element_value"]
clear = namespace["session_element_clear"]

component_element = FakeElement(True, False)
assert focus(component_element) is component_element
assert component_element.component.calls == 1
assert component_element.action.calls == 0

action_element = FakeElement(False, True)
assert focus(action_element) is action_element
assert action_element.component.calls == 1
assert action_element.action.calls == 1

refusing_element = FakeElement(False, False)
try:
    focus(refusing_element)
except RuntimeError as error:
    assert "refused focus before synthetic keyboard input" in str(error)
else:
    raise AssertionError("focus helper accepted an element that refused every focus mechanism")

exact_element = FakeElement(True, False)
namespace["sessions"]["session"] = SimpleNamespace(elements={"exact-element": exact_element})
namespace["request"].data = json.dumps({"text": "security boundary"}).encode()
value_body, value_status, value_headers = set_value("session", "exact-element")
assert json.loads(value_body) == {"value": None}
assert value_status == 200
assert value_headers == {"content-type": "application/json"}
assert generated_inputs == [("security boundary", exact_element)]
assert exact_element.component.calls == 1
assert exact_element.action.calls == 0

generated_inputs.clear()
clear_body, clear_status, clear_headers = clear("session", "exact-element")
assert json.loads(clear_body) == {"value": None}
assert clear_status == 200
assert clear_headers == {"content-type": "application/json"}
assert generated_inputs == [("\ue010" + "\ue003" * 3, exact_element)]
assert exact_element.component.calls == 2
assert exact_element.action.calls == 0

for route, request_data in (
    (set_value, {"text": "must-not-be-generated"}),
    (clear, {}),
):
    generated_inputs.clear()
    refusing_element = FakeElement(False, False)
    namespace["sessions"]["session"] = SimpleNamespace(
        elements={"exact-element": refusing_element}
    )
    namespace["request"].data = json.dumps(request_data).encode()
    try:
        route("session", "exact-element")
    except RuntimeError as error:
        assert "refused focus before synthetic keyboard input" in str(error)
    else:
        raise AssertionError(f"{route.__name__} returned HTTP success after focus refusal")
    assert generated_inputs == [], f"{route.__name__} generated process-global input after refusal"

for name in ("session_element_value", "session_element_clear"):
    function_source = ast.get_source_segment(source, functions[name])
    focus_offset = function_source.index("focus_element_for_synthetic_input(element)")
    input_offset = function_source.index("generate_keyboard_event_text(")
    if focus_offset >= input_offset:
        raise AssertionError(f"{name} can generate input before verified focus")

if source.count("focus_element_for_synthetic_input(element)") != 3:
    raise AssertionError("focus helper must be defined once and called by both fallback routes")

print("exact-element AT-SPI focus patch present")
PY
    out="$(<"$log_file")"
    echo "  PASS  selenium-webdriver-at-spi exact-element focus patch  ($out)"
    pass=$((pass + 1))
  else
    echo "  FAIL  selenium-webdriver-at-spi exact-element focus patch  (log=$log_file size=$(wc -c <"$log_file") bytes)"
    fail=$((fail + 1))
  fi
}

check_atspi_wayland_synthesis_patch() {
  local webdriver_py="$1"
  local webdriver_wrapper="$2"
  local wtype_bin_dir="$3"
  local log_dir="${AH_TEST_LOG_DIR:-$PWD/target/test-logs/computer-use}"
  local log_file
  local out
  mkdir -p "$log_dir"
  log_file="$(mktemp "$log_dir/selenium-webdriver-at-spi-wayland-XXXXXX.log")"
  if python3 - "$webdriver_py" "$webdriver_wrapper" "$wtype_bin_dir" >"$log_file" 2>&1 <<'PY'; then
import ast
import json
import os as real_os
import pathlib
import subprocess as real_subprocess
import sys
import tempfile
from types import SimpleNamespace

source = pathlib.Path(sys.argv[1]).read_text()
wrapper = pathlib.Path(sys.argv[2]).read_bytes()
if sys.argv[3].encode() not in wrapper:
    raise AssertionError("built driver wrapper PATH does not contain the pinned wtype bin directory")
module = ast.parse(source)
functions = {
    node.name: node
    for node in module.body
    if isinstance(node, ast.FunctionDef)
}
constant_names = {
    "WTYPE_SPECIAL_KEYS",
    "WTYPE_MAX_EVENTS",
    "WTYPE_TIMEOUT_SECONDS",
    "WTYPE_STARTUP_DELAY_MILLISECONDS",
}
constant_nodes = [
    node
    for node in module.body
    if isinstance(node, ast.Assign)
    and any(isinstance(target, ast.Name) and target.id in constant_names for target in node.targets)
]

required_functions = (
    "wtype_keyboard_event_runs",
    "generate_wtype_keyboard_events",
    "generate_keyboard_event_text",
)
for name in required_functions:
    if name not in functions:
        raise AssertionError(f"built driver is missing {name}")


class FakeRunner:
    def __init__(self):
        self.calls = []
        self.error = None
        self.inputsynth_payload = None

    def reset(self, error=None):
        self.calls.clear()
        self.error = error
        self.inputsynth_payload = None

    def run(self, argv, **kwargs):
        argv = list(argv)
        self.calls.append((argv, dict(kwargs)))
        if argv and argv[0] == "selenium-webdriver-at-spi-inputsynth":
            self.inputsynth_payload = json.loads(pathlib.Path(argv[1]).read_text())
        if self.error is not None:
            raise self.error
        return SimpleNamespace(returncode=0)


class FakeRegistry:
    def __init__(self):
        self.events = []

    def generateKeyboardEvent(self, keyval, text, event_type):
        self.events.append((keyval, text, event_type))


runner = FakeRunner()
registry = FakeRegistry()
fake_os = SimpleNamespace(environ={})
fake_time = SimpleNamespace(sleep=lambda _duration: None)
namespace = {
    "EVENTLOOP_TIME": 0,
    "json": json,
    "os": fake_os,
    "pyatspi": SimpleNamespace(Registry=registry, KEY_SYM="KEY_SYM"),
    "subprocess": runner,
    "tempfile": tempfile,
    "time": fake_time,
    "char_to_keyval": lambda ch: f"keyval:{ch}",
}
exec_nodes = constant_nodes + [functions[name] for name in required_functions]
exec(compile(ast.Module(body=exec_nodes, type_ignores=[]), sys.argv[1], "exec"), namespace)
generate = namespace["generate_keyboard_event_text"]
max_events = namespace["WTYPE_MAX_EVENTS"]
focused_element = object()

# Ordinary text, including whitespace and leading dashes, remains one argv item
# after `--` and is never interpreted as an option.
fake_os.environ = {"WAYLAND_DISPLAY": "wayland-managed"}
runner.reset()
generate("  --literal text ", focused_element)
assert runner.calls == [
    (["wtype", "-s", "100", "--", "  --literal text "], {"check": True, "timeout": 5})
]

# Every Selenium private-use key handled by char_to_keyval maps to the
# corresponding xkbcommon name accepted by wtype.
special_keys = {
    "\uE00C": "Escape",
    "\ue03d": "Meta_L",
    "\ue006": "Return",
    "\ue007": "KP_Enter",
    "\ue003": "BackSpace",
    "\ue010": "End",
    "\ue012": "Left",
    "\ue014": "Right",
    "\ue013": "Up",
    "\ue015": "Down",
    "\ue004": "Tab",
}
runner.reset()
generate("".join(special_keys), focused_element)
expected_special_argv = ["wtype", "-s", "100"]
for key_name in special_keys.values():
    expected_special_argv.extend(["-k", key_name])
assert runner.calls == [(expected_special_argv, {"check": True, "timeout": 5})]

# Mixed input preserves order across process boundaries.
runner.reset()
generate("alpha\ue012 --beta \ue006omega", focused_element)
assert runner.calls == [
    (["wtype", "-s", "100", "--", "alpha"], {"check": True, "timeout": 5}),
    (["wtype", "-s", "100", "-k", "Left"], {"check": True, "timeout": 5}),
    (["wtype", "-s", "100", "--", " --beta "], {"check": True, "timeout": 5}),
    (["wtype", "-s", "100", "-k", "Return"], {"check": True, "timeout": 5}),
    (["wtype", "-s", "100", "--", "omega"], {"check": True, "timeout": 5}),
]

# Clear-style End plus repeated BackSpace is grouped into one process, and the
# global bound is checked before any process can inject partial input.
runner.reset()
generate("\ue010" + "\ue003" * 64, focused_element)
assert len(runner.calls) == 1
clear_argv, clear_kwargs = runner.calls[0]
assert clear_argv[:5] == ["wtype", "-s", "100", "-k", "End"]
assert clear_argv[5:] == ["-k", "BackSpace"] * 64
assert clear_kwargs == {"check": True, "timeout": 5}

runner.reset()
try:
    generate("x" * (max_events + 1), focused_element)
except RuntimeError as error:
    assert "refusing to synthesize" in str(error)
else:
    raise AssertionError("oversized managed-Wayland input was accepted")
assert runner.calls == []

# Managed Wayland must never synthesize keyboard input without the retained
# exact element having passed the focus helper.
runner.reset()
try:
    generate("must-not-run")
except RuntimeError as error:
    assert "exactly focused element" in str(error)
else:
    raise AssertionError("managed-Wayland input was accepted without exact focus")
assert runner.calls == []

runner.reset()
try:
    generate("ok\ue099bad", focused_element)
except RuntimeError as error:
    assert "unsupported Selenium private-use key" in str(error)
else:
    raise AssertionError("unknown Selenium private-use key was typed as text")
assert runner.calls == []

# Missing, failing, and hanging wtype calls all propagate; none can be reported
# as successful input.
for expected_error in (
    FileNotFoundError("wtype"),
    real_subprocess.CalledProcessError(2, ["wtype"]),
    real_subprocess.TimeoutExpired(["wtype"], 5),
):
    runner.reset(expected_error)
    try:
        generate("text", focused_element)
    except type(expected_error):
        pass
    else:
        raise AssertionError(f"driver swallowed {type(expected_error).__name__}")
    assert len(runner.calls) == 1
    assert runner.calls[0][1] == {"check": True, "timeout": 5}

# KWin remains the first branch even when WAYLAND_DISPLAY is present and keeps
# the existing inputsynth payload and invocation.
fake_os.environ = {"KWIN_PID": "123", "WAYLAND_DISPLAY": "wayland-kwin"}
runner.reset()
generate("A\ue006")
assert len(runner.calls) == 1
kwin_argv, kwin_kwargs = runner.calls[0]
assert kwin_argv[0] == "selenium-webdriver-at-spi-inputsynth"
assert kwin_kwargs == {}
assert runner.inputsynth_payload == {
    "actions": [{
        "type": "key",
        "id": "key",
        "actions": [
            {"type": "keyDown", "value": "A"},
            {"type": "keyUp", "value": "A"},
            {"type": "keyDown", "value": "\ue006"},
            {"type": "keyUp", "value": "\ue006"},
        ],
    }]
}

# The non-Wayland fallback remains pyatspi and does not invoke wtype.
fake_os.environ = {}
runner.reset()
registry.events.clear()
generate("a\ue003")
assert runner.calls == []
assert registry.events == [
    ("keyval:a", None, "KEY_SYM"),
    ("keyval:\ue003", None, "KEY_SYM"),
]

print("managed-Wayland wtype synthesis behavior passed")
PY
    out="$(<"$log_file")"
    echo "  PASS  selenium-webdriver-at-spi managed-Wayland synthesis  ($out)"
    pass=$((pass + 1))
  else
    echo "  FAIL  selenium-webdriver-at-spi managed-Wayland synthesis  (log=$log_file size=$(wc -c <"$log_file") bytes)"
    fail=$((fail + 1))
  fi
}

echo "=== Computer-Use Pinned Runtimes Smoke Test ==="
echo ""

# Node.js
check_output "node --version" "^v[0-9]+" node --version

# Appium (npx-based wrapper — first run may download; allow extra time)
check_output "appium --version" "^[0-9]+\." appium --version

# FFmpeg
check_output "ffmpeg -version" "ffmpeg version" ffmpeg -version

# Electron (just check the binary exists and prints a version)
check_output "electron --version" "^v[0-9]+" electron --version

# RustDesk (GUI app — no --version flag in headless mode; verify via Nix store path)
rustdesk_bin="$(command -v rustdesk || true)"
if [[ -n "$rustdesk_bin" ]]; then
  check_output "rustdesk version (store path)" "rustdesk-[0-9]" readlink -f "$rustdesk_bin"
else
  echo "  FAIL  rustdesk version (store path)  (binary not found)"
  fail=$((fail + 1))
fi

# --- Linux-only checks ---

if [[ "$(uname -s)" == "Linux" ]]; then
  # Tesseract OCR
  check_output "tesseract --version" "^tesseract [0-9]" tesseract --version

  # AT-SPI2 via pkg-config
  check_output "pkg-config atspi-2" "^[0-9]" pkg-config --modversion atspi-2

  # wlroots protocol client used for managed Sway pointer injection
  check_output "wlrctl --version" "^wlrctl v[0-9]" wlrctl --version
  check_wlrctl_managed_patch

  webdriver_bin="$(command -v selenium-webdriver-at-spi-run || true)"
  if [[ -n "$webdriver_bin" ]]; then
    webdriver_root="$(dirname "$(dirname "$(readlink -f "$webdriver_bin")")")"
    webdriver_py="$webdriver_root/share/selenium-webdriver-at-spi/selenium-webdriver-at-spi.py"
    check_output \
      "selenium-webdriver-at-spi nullable names patch" \
      'accessible\.name or ""' \
      grep -E 'accessible\.name or ""' "$webdriver_py"
    check_output \
      "selenium-webdriver-at-spi nullable descriptions patch" \
      'accessible\.description or ""' \
      grep -E 'accessible\.description or ""' "$webdriver_py"
    check_atspi_geometry_patch "$webdriver_py"
    check_atspi_focus_patch "$webdriver_py"
    wtype_bin="$(command -v wtype || true)"
    if [[ -n "$wtype_bin" ]]; then
      check_atspi_wayland_synthesis_patch \
        "$webdriver_py" \
        "$(readlink -f "$webdriver_bin")" \
        "$(dirname "$(readlink -f "$wtype_bin")")"
    else
      echo "  FAIL  selenium-webdriver-at-spi managed-Wayland synthesis  (wtype binary not found)"
      fail=$((fail + 1))
    fi
  else
    echo "  FAIL  selenium-webdriver-at-spi patches  (binary not found)"
    fail=$((fail + 1))
  fi
else
  echo "  SKIP  tesseract --version  (not Linux)"
  echo "  SKIP  pkg-config atspi-2   (not Linux)"
  echo "  SKIP  wlrctl --version  (not Linux)"
  echo "  SKIP  wlrctl managed-pointer patch  (not Linux)"
  echo "  SKIP  selenium-webdriver-at-spi patches  (not Linux)"
  echo "  SKIP  selenium-webdriver-at-spi managed-window geometry  (not Linux)"
  echo "  SKIP  selenium-webdriver-at-spi exact-element focus patch  (not Linux)"
  echo "  SKIP  selenium-webdriver-at-spi managed-Wayland synthesis  (not Linux)"
  skip=$((skip + 9))
fi

if [[ "$(uname -s)" == "Linux" ]]; then
  expected_pass=14
  if ((pass != expected_pass)); then
    echo "  FAIL  expected Linux check count  (expected=$expected_pass got=$pass)"
    fail=$((fail + 1))
  fi
  if ((skip != 0)); then
    echo "  FAIL  Linux checks must not skip  (skipped=$skip)"
    fail=$((fail + 1))
  fi
fi

echo ""
echo "--- Results: $pass passed, $fail failed, $skip skipped ---"

if ((fail > 0)); then
  exit 1
fi
