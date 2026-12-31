#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Tests for `scripts/install-git-hooks.sh` under facet composition.

specs/Repository-Git-Hooks.md is the specification; its "Key Integration
Tests" section lists what is tested here. The installer writes only Agent
Harbor's own facet, `H/<event>.d/50-agent-harbor`, beside the shared
facet-dispatcher in the slot `H/<event>`; migrates Agent Harbor's earlier
shapes (its wrapper, recogniser K5) by the facet composition's
transformations; reports, and leaves in place, every shape another owner's
installer converts; and refuses the layouts the facet composition refuses.

Each test builds a throwaway repository with its own HOME, XDG directories
and git configuration (`hook_test_env.fixture_env`: `env -i` plus an exact
list of names), holding a copy of the installer and its vendored facet texts,
a stub `prek` on PATH (it writes shims in prek 0.3's format, and its
`hook-impl` runs `<hook-dir>/<type>.legacy` first, as the real prek does,
then records the call), a stub `scripts/nix-env.sh`, and stub `tmux` and
`fleet-*` commands that fail if anything calls them. Where the other owner is
needed, `STUB_REPROBUILD` is Reprobuild's installer written from Reprobuild's
hook specification, §"Facet Composition"; no real Reprobuild runs.

Every gate a fixture body stands for appends one marker line to
`$AH_TEST_MARKS`, so "each check once, in today's order" is a comparison of
marker lists.

Logs: every test writes its commands and their output to its own file under
`$AH_TEST_LOG_DIR` (default `.result/test-logs/git-hook-install/`); a failure
message names the file and its size.

Run with `just test-git-hook-install`, or
`python3 -m unittest scripts.test_install_git_hooks`.
"""

from __future__ import annotations

import hashlib
import json
import os
import pty
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from hook_test_env import fixture_env  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
INSTALLER = ROOT / "scripts" / "install-git-hooks.sh"
NIX_ENV = ROOT / "scripts" / "nix-env.sh"
VENDORED = {
    "dispatcher": ROOT / "scripts" / "hooks" / "facet-dispatcher-v1.sh",
    "bridge": ROOT / "scripts" / "hooks" / "facet-bridge-v1.sh",
    "superseded": ROOT / "scripts" / "hooks" / "facet-superseded-v1.sh",
}
FIXTURES = ROOT / "scripts" / "fixtures" / "git-hook-facets"
# Agent Harbor's pinned launcher: its template, the library that
# substitutes it, reads closure rows and checks a body, and this repository's
# rows file. Not in VENDORED: the installer does not write it yet.
LAUNCHER_NAME = "agent-harbor-prek-v2"
# The earlier listed template: older checkouts still write it.
OLDER_LAUNCHER_NAME = "agent-harbor-prek-v1"
LAUNCHER_TEMPLATE = ROOT / "scripts" / "hooks" / f"{LAUNCHER_NAME}.sh"
OLDER_LAUNCHER_TEMPLATE = ROOT / "scripts" / "hooks" / f"{OLDER_LAUNCHER_NAME}.sh"
LAUNCHER_LIB = ROOT / "scripts" / "hooks" / "pinned-launcher-lib.sh"
WRITER_LIB = ROOT / "scripts" / "hooks" / "facet-writer-lib.sh"
LAUNCHER_ROWS = ROOT / "hook-launchers" / f"{LAUNCHER_NAME}.closures"
LOG_DIR = (
    Path(os.environ.get("AH_TEST_LOG_DIR") or ROOT / ".result" / "test-logs")
    / "git-hook-install"
)

# The facet composition's listed texts (Reprobuild's hook specification,
# §"Facet Composition"): the current dispatcher revision, the bridge and the
# superseded stub. Earlier dispatcher revisions are never vendored or written.
DISPATCHER_SHA256 = "03169c54b3308cef3f9c6189505e795a05f2af1e6f7a073316df3f6c05e6a81a"
# The earlier published revisions, which an install replaces: 4, and 3, which
# refuses the name `<event>.repro-local`.
REVISION_4_SHA256 = "ecd7f422af26466bcbb34e69eaa2bedd769602821235f3c05c91ef3122b6d62c"
OLDER_DISPATCHER_SHA256 = "26bb75665553b4654f23cb2a707a0f1df51ef93b422122c1d3ee5051ba92cc62"
BRIDGE_SHA256 = "e52cde5c42c37f6267df0953537595d82a65b13a4d471ebade22cf12707696db"
SUPERSEDED_SHA256 = "32ea2f637c1e361e9335163c2ab5a3d7fa6798d161155040dd282bca302781e5"
# The pinned launcher's template, with its two per-install lines written as
# placeholders (Reprobuild's hook specification, §"Facet Composition", "A
# template with per-system closures"), and the one configuration path it
# lists. Proposed for the facet composition's list of launcher templates.
LAUNCHER_TEMPLATE_SHA256 = "0b1b79702b75aca89ba14e64ddc3a609ee589c25652a0aedefd61c680f1c4943"
OLDER_LAUNCHER_TEMPLATE_SHA256 = "65e6177f7c15577dfb96ae0628d3e0ae82f8bbf2ee56e3ab1305d8ed13a8a9de"
LAUNCHER_PREK_PLACEHOLDER = "PREK=@PREK@"
LAUNCHER_CONFIG_PLACEHOLDER = "# facet-config: -"
LAUNCHER_CONFIG = ".pre-commit-config.yaml"

FACET = "50-agent-harbor"
FACET_MARKER = "# Agent Harbor's facet v1 (scripts/install-git-hooks.sh)"
FACET_CONFIG_LINE = "# facet-config: .pre-commit-config.yaml"
ENTER_FAILURE = "could not enter the Agent Harbor dev shell"
EVENTS = ("pre-commit", "pre-push")

# A loop detector, not a speed check: a hook whose recursion guard regressed
# re-executes itself forever, and any finite bound catches that.
COMMAND_BOUND_SECONDS = 300

# The tools `path_without_nix` keeps from a PATH entry that also holds a
# nix-store: what the installer, its library, the launcher, git, prek and the
# fixture stubs run.
NO_NIX_TOOLS = (
    "awk basename bash cat chmod cmp cp cut date diff dirname env expr find "
    "flock git grep head id kill ln ls mkdir mktemp mv od printf ps "
    "python3 readlink realpath rm rmdir sed sh sha256sum shasum sleep sort "
    "stat tail tee touch tr true false uname wc xargs"
).split()


def _real_tool(name: str) -> str | None:
    """The real tool: `$AH_TEST_REAL_<NAME>` when set (the flake check), else PATH."""
    return os.environ.get(
        f"AH_TEST_REAL_{name.upper().replace('-', '_')}"
    ) or shutil.which(name)


def dead_pid() -> int:
    """The pid of a process that has exited and been reaped."""
    process = subprocess.Popen(["true"])
    process.wait()
    return process.pid


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


# A stand-in for prek 0.3.
#
#   * `install [--git-dir D] [--hook-type T]...` writes prek's shim, byte for
#     byte in prek 0.3.11's format, to `D/hooks/<T>` (default: the
#     repository's hooks directory; types default to the configuration's
#     `default_install_hook_types`, read in its one-line form).
#     AH_TEST_PREK_INSTALL_STATUS makes it fail with that status first.
#   * `hook-impl --hook-dir D ... --hook-type=T -- ARGS` runs `D/T.legacy`
#     first when it exists, as the real prek does ("migration mode"; measured
#     with prek 0.3.11), then appends `prek:<T>` to $AH_TEST_MARKS, records the
#     call, and exits with $AH_TEST_PREK_STATUS.
# The stubs' interpreter, as an absolute path resolved when the tests run:
# the nix build sandbox (checks.git-hook-install-real-tools) has no
# /usr/bin/env, so a `#!/usr/bin/env bash` stub fails there with "bad
# interpreter" (status 126). /bin/sh exists there and everywhere else.
def _absolute_bash() -> str:
    found = shutil.which("bash")
    if not found:
        raise RuntimeError("the hook tests need bash on PATH")
    return os.path.realpath(found)


BASH = _absolute_bash()

STUB_PREK = r"""#!__BASH__
set -euo pipefail
self="$(cd "$(dirname "$0")" && pwd)/prek"
render_shim() {
  cat <<EOF
#!/bin/sh
# File generated by prek: https://github.com/j178/prek
# ID: 182c10f181da4464a3eec51b83331688

HERE="\$(cd "\$(dirname "\$0")" && pwd)"
PREK="$self"

# Check if the full path to prek is executable, otherwise fallback to PATH
if [ ! -x "\$PREK" ]; then
    PREK="prek"
fi

exec "\$PREK" hook-impl --hook-dir "\$HERE" --script-version 4 --hook-type=$1 -- "\$@"
EOF
}
case "${1:-}" in
install)
  shift
  types=()
  git_dir=
  while [ $# -gt 0 ]; do
    case "$1" in
    --hook-type | -t) types+=("$2"); shift 2 ;;
    --hook-type=*) types+=("${1#--hook-type=}"); shift ;;
    --git-dir) git_dir="$2"; shift 2 ;;
    --config | -c) shift 2 ;;
    *) shift ;;
    esac
  done
  [ -z "${AH_TEST_PREK_INSTALL_STATUS:-}" ] || exit "$AH_TEST_PREK_INSTALL_STATUS"
  if [ ${#types[@]} -eq 0 ]; then
    # The configuration's own types, in its one-line flow form.
    line="$(grep -m1 '^default_install_hook_types:' .pre-commit-config.yaml 2>/dev/null || true)"
    line="${line#*[}"; line="${line%]*}"
    IFS=', ' read -r -a types <<<"$line"
    [ ${#types[@]} -gt 0 ] || types=(pre-commit)
  fi
  if [ -n "$git_dir" ]; then hooks="$git_dir/hooks"; else hooks="$(git rev-parse --git-path hooks)"; fi
  mkdir -p "$hooks"
  for t in "${types[@]}"; do
    render_shim "$t" >"$hooks/$t"
    chmod +x "$hooks/$t"
    echo "prek installed at \`$hooks/$t\`"
  done
  ;;
hook-impl)
  shift
  hook_dir= type=
  while [ $# -gt 0 ]; do
    case "$1" in
    --hook-dir) hook_dir="$2"; shift 2 ;;
    --hook-type=*) type="${1#--hook-type=}"; shift ;;
    --) shift; break ;;
    *) shift ;;
    esac
  done
  if [ -f "$hook_dir/$type.legacy" ]; then
    "$hook_dir/$type.legacy" "$@" || exit $?
  fi
  printf 'prek:%s\n' "$type" >>"$AH_TEST_MARKS"
  "__PYTHON__" "$(dirname "$0")/record.py" "$hook_dir" "$type" "$@"
  exit "${AH_TEST_PREK_STATUS:-0}"
  ;;
prepare-hooks) exit 0 ;;
*)
  echo "stub prek: unexpected arguments: $*" >&2
  exit 64
  ;;
esac
""".replace("__BASH__", BASH)

# The stub prek's recorder: what one `hook-impl` call saw. Only whether
# FACET_DISPATCHER is set is recorded, never its value.
STUB_RECORDER = r"""import json, os, sys
stdin = sys.stdin.read() if os.environ.get("AH_TEST_READ_STDIN") else ""
entry = {
    "hook_dir": sys.argv[1],
    "type": sys.argv[2],
    "args": sys.argv[3:],
    "stdin": stdin,
    "cwd": os.getcwd(),
    "marker": os.environ.get("AH_GIT_HOOK_IN_DEV_SHELL", ""),
    "facet_dispatcher_set": "FACET_DISPATCHER" in os.environ,
}
with open(os.environ["AH_TEST_PREK_RECORD"], "a", encoding="utf-8") as fh:
    fh.write(json.dumps(entry) + "\n")
"""

# A stand-in for scripts/nix-env.sh: records the call (the checkout it belongs
# to, and whether it was asked to accept the flake's configuration), then runs
# its arguments as the real one does inside the dev shell. It does NOT set
# IN_NIX_SHELL, so only the facet's own marker stops a second entry.
STUB_NIX_ENV = r"""#!__BASH__
set -euo pipefail
printf 'entered %s\n' "$(cd "$(dirname "$0")/.." && pwd -P)" >>"$AH_TEST_NIX_ENV_RECORD"
exec bash -euo pipefail "$@"
""".replace("__BASH__", BASH)

# tmux and the fleet tools must never be reached from a hook test.
STUB_FORBIDDEN = """#!/bin/sh
echo "stub: $(basename "$0") must not be called from a hook test" >&2
echo "$(basename "$0")" >>"$AH_TEST_FORBIDDEN"
exit 97
"""


# A stand-in for `nix-store` over a fixture Nix state, so that no test ever
# registers a root in, or fetches into, the host's real store. It is first on
# PATH in every fixture. Its state is the directory $AH_TEST_NIX_STATE:
#
#   * `valid`: the store paths it treats as present, one per line;
#   * `substitutable`: the paths a substituter holds; realising one appends it
#     to `valid` and records `substituted <path>` in `events`;
#   * `calls`: one JSON line per call, its arguments and, for each path named
#     in $AH_TEST_NIX_WATCH (colon-separated), what that path held at the time
#     of the call (`absent`, `link:<target>` or the sha256 of its bytes): the
#     tests read the order of the installer's writes from it;
#   * `events`: `substituted <path>` and `root <link> <path>` lines.
#
# It serves the two calls an installer makes, with real nix-store's meaning:
#
#   * `--check-validity <path>...`: exit 0 when every path is valid, else 1
#     with `error: path '<path>' is not valid`;
#   * `--realise <path> [--add-root <link>]`: realises an output path by
#     substitution only (an invalid, unsubstitutable path fails with nix's
#     "no substituter" error and exit 1), then makes `<link>` a symlink to it,
#     replacing one already there (its directory must exist), records it, and
#     prints `<link>`. AH_TEST_NIX_ROOT_STATUS makes the root fail.
#
# Any other call is recorded as forbidden and fails with status 97.
STUB_NIX_STORE = r'''#!__PYTHON__
import hashlib, json, os, sys

state = os.environ["AH_TEST_NIX_STATE"]


def lines(name):
    try:
        with open(os.path.join(state, name), encoding="utf-8") as fh:
            return [line.rstrip("\n") for line in fh]
    except FileNotFoundError:
        return []


def append(name, text):
    with open(os.path.join(state, name), "a", encoding="utf-8") as fh:
        fh.write(text + "\n")


def held(path):
    if os.path.islink(path):
        return "link:" + os.readlink(path)
    if os.path.isfile(path):
        with open(path, "rb") as fh:
            return hashlib.sha256(fh.read()).hexdigest()
    return "absent"


def forbidden(why):
    print(f"stub nix-store: {why}", file=sys.stderr)
    append_to = os.environ.get("AH_TEST_FORBIDDEN")
    if append_to:
        with open(append_to, "a", encoding="utf-8") as fh:
            fh.write("nix-store\n")
    sys.exit(97)


args = sys.argv[1:]
watch = [p for p in os.environ.get("AH_TEST_NIX_WATCH", "").split(":") if p]
append("calls", json.dumps({"args": args, "watch": {p: held(p) for p in watch}}))

if args[:1] == ["--check-validity"]:
    status = 0
    for path in args[1:]:
        if path not in lines("valid"):
            print(f"error: path '{path}' is not valid", file=sys.stderr)
            status = 1
    sys.exit(status)

if args[:1] in (["--realise"], ["-r"]):
    path, root, rest = None, None, args[1:]
    while rest:
        arg = rest.pop(0)
        if arg == "--add-root" and rest:
            root = rest.pop(0)
        elif arg.startswith("-") or path is not None:
            forbidden(f"unexpected argument {arg!r} in {args}")
        else:
            path = arg
    if path is None:
        forbidden(f"no path in {args}")
    if path not in lines("valid"):
        if path not in lines("substitutable"):
            print(
                f"error: path '{path}' is required, but there is no substituter that can build it",
                file=sys.stderr,
            )
            sys.exit(1)
        append("valid", path)
        append("events", f"substituted {path}")
    if root is None:
        print(path)
        sys.exit(0)
    if os.environ.get("AH_TEST_NIX_ROOT_STATUS"):
        print(f"error: cannot add indirect root '{root}' (fixture failure)", file=sys.stderr)
        sys.exit(int(os.environ["AH_TEST_NIX_ROOT_STATUS"]))
    root = os.path.abspath(root)
    temp = f"{root}.stub-tmp.{os.getpid()}"
    os.symlink(path, temp)
    os.replace(temp, root)
    append("events", f"root {root} {path}")
    print(root)
    sys.exit(0)

forbidden(f"unexpected call: {args}")
'''.replace("__PYTHON__", sys.executable)


def k1(event: str) -> str:
    """A fixture of Reprobuild's v0 dispatcher (recogniser K1) for `event`: its
    chained hook `.repro-local`, then its managed body `.repro-managed`, each
    found from its own directory by fixed names."""
    return (
        "#!/bin/sh\n"
        "# reprobuild hook dispatcher protocol=2\n"
        "# (fixture: scripts/test_install_git_hooks.py)\n"
        # The real one looks for a framework's shim behind it with such a pattern.
        "is_shim() { grep -Eq '^ *exec .*prek +hook-impl ' \"$1\"; }\n"
        'd="$(cd "$(dirname "$0")" && pwd)"\n'
        f'if [ -e "$d/{event}.repro-local" ]; then "$d/{event}.repro-local" "$@" || exit $?; fi\n'
        f'if [ -e "$d/{event}.repro-managed" ]; then "$d/{event}.repro-managed" "$@" || exit $?; fi\n'
    )


def stub_reprobuild() -> str:
    """`STUB_REPROBUILD` with the sha256 of each fixture v0 dispatcher in its
    bridge's list."""
    rows = "|".join(
        "reprobuild:" + hashlib.sha256(k1(event).encode()).hexdigest()
        for event in (*EVENTS, "post-commit", "post-checkout", "post-merge")
    )
    return STUB_REPROBUILD.replace("@K1_ROWS@", rows)


def k2(event: str) -> str:
    """A fixture of Reprobuild's managed body (recogniser K2)."""
    return f'#!/bin/sh\n# managed-by: reprobuild hooks ensure\necho managed:{event} >>"$AH_TEST_MARKS"\n'


def foreign(event: str, name: str = "local") -> str:
    """A hand-written hook: unknown content."""
    return f'#!/bin/sh\necho {name}:{event} >>"$AH_TEST_MARKS"\n'


def k5(event: str, template: str = "current") -> str:
    """Agent Harbor's earlier wrapper (recogniser K5), as the earlier installer
    rendered it, byte for byte. Its PREK= names no file, so it falls back to
    the stub prek on PATH."""
    return (FIXTURES / f"k5-{template}.{event}").read_text(encoding="utf-8")


def k8(event: str) -> str:
    """prek's plain generated shim (recogniser K8)."""
    return (FIXTURES / f"k8.{event}").read_text(encoding="utf-8")


# python pre-commit's generated shim (recogniser K4), its 4.x template. Its
# `#!/usr/bin/env bash` is pre-commit's own and part of the recognised bytes;
# the tests only plant it as data and never execute it.
K4 = """#!/usr/bin/env bash
# File generated by pre-commit: https://pre-commit.com
# ID: 138fd403232d2ddd5efb44317e38bf03

# start templated
INSTALL_PYTHON=/usr/bin/python3
ARGS=(hook-impl --config=.pre-commit-config.yaml --hook-type=pre-commit)
# end templated

HERE="$(cd "$(dirname "$0")" && pwd)"
ARGS+=(--hook-dir "$HERE" -- "$@")

if [ -x "$INSTALL_PYTHON" ]; then
    exec "$INSTALL_PYTHON" -mpre_commit "${ARGS[@]}"
elif command -v pre-commit > /dev/null; then
    exec pre-commit "${ARGS[@]}"
else
    echo '`pre-commit` not found.  Did you forget to activate your virtualenv?' 1>&2
    exit 1
fi
"""

# Reprobuild's installer, reduced to what Reprobuild's hook specification,
# §"Facet Composition", has every installer do to a hooks directory, for the
# events pre-commit and pre-push:
#
#   * the shared lock `H/.facets.lock` (a directory, its `owner` record);
#   * the slot: absent -> the canonical dispatcher; the current revision is
#     left; a `# facet-dispatcher v1` marker with no listed sha -> moved to
#     `.d/.unlisted-dispatcher` and the canonical text written; a known shape
#     migrated first (T1: Reprobuild's v0 dispatcher, K1, in the slot or at
#     `.legacy` -> `<event>.reprobuild-v0` with the bridge as `90-reprobuild`;
#     T2: a framework shim in the slot -> `<event>.<owner>-v0` with the bridge
#     as `50-<owner>`); anything else adopted into the first free
#     `80-local`..`89-local`;
#   * its own facet `90-reprobuild`: the bridge while a v0 dispatcher remains,
#     else its managed body (a fixture that appends `managed:<event>`).
#
# Every write is a whole file renamed into place. It recognises K5 by its
# header and marker lines (the stub's own, looser reading; the fixtures carry
# only exact renderings) and K8 by prek's header and ID.
STUB_REPROBUILD = r"""
import os, pathlib, subprocess, sys, time

ROOT = pathlib.Path(sys.argv[1])
DISPATCHER = (ROOT / "facet-dispatcher-v1.sh").read_bytes()
BRIDGE = (ROOT / "facet-bridge-v1.sh").read_bytes()
# The canonical bridge runs only listed bodies, and the fixture's v0 dispatchers
# are not Reprobuild's real ones: this installer's bridge lists them as well.
LAST_ROW = b'*) bad "is not a listed '
assert BRIDGE.count(LAST_ROW) == 1
BRIDGE = BRIDGE.replace(LAST_ROW, b"@K1_ROWS@) ;;\n" + LAST_ROW)

def git(*args):
    return subprocess.run(["git", *args], check=True, capture_output=True, text=True).stdout.strip()

H = pathlib.Path(os.path.realpath(git("rev-parse", "--git-path", "hooks")))
H.mkdir(exist_ok=True)

def line(path, n):
    try:
        lines = path.read_bytes().split(b"\n")
    except OSError:
        return b""
    return lines[n - 1] if len(lines) >= n else b""

def is_k1(p):
    l2 = line(p, 2)
    return p.is_file() and not p.is_symlink() and line(p, 1).startswith(b"#!") and l2.startswith(b"# reprobuild hook dispatcher protocol=") and l2.split(b"=", 1)[1].isdigit()

def shim_owner(p):
    if not p.is_file() or p.is_symlink():
        return None
    head = b"\n".join(p.read_bytes().split(b"\n")[:4])
    if b"# File generated by prek: https://github.com/j178/prek" in head:
        return "agent-harbor" if b"# Agent Harbor dev-shell hook wrapper v1" in head else "prek"
    if b"# File generated by pre-commit: https://pre-commit.com" in head:
        return "pre-commit"
    return None

def put(path, data, mode=0o755):
    tmp = path.parent / f".{path.name}.tmp.{os.getpid()}"
    tmp.write_bytes(data)
    tmp.chmod(mode)
    os.replace(tmp, path)

lock = H / ".facets.lock"
deadline = time.monotonic() + 60
while True:
    try:
        lock.mkdir()
        break
    except FileExistsError:
        if time.monotonic() > deadline:
            sys.exit("stub reprobuild: lock timeout")
        time.sleep(0.05)
try:
    (lock / "owner").write_text(f"reprobuild {os.getpid()} {time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime())}\n")
    for event in ("pre-commit", "pre-push"):
        slot, d = H / event, H / f"{event}.d"
        if not d.exists():
            d.mkdir()
            d.chmod(0o755)  # whatever the umask is
        for legacy in [H / f"{event}.legacy", *sorted(H.glob(f"{event}.legacy.[0-9]*"))]:
            if is_k1(legacy) and not (H / f"{event}.reprobuild-v0").exists():
                os.replace(legacy, H / f"{event}.reprobuild-v0")
        if slot.is_symlink():
            continue
        if slot.exists() and slot.read_bytes() != DISPATCHER:
            owner = shim_owner(slot)
            if is_k1(slot) and not (H / f"{event}.reprobuild-v0").exists():
                os.replace(slot, H / f"{event}.reprobuild-v0")
            elif owner and not (H / f"{event}.{owner}-v0").exists():
                os.replace(slot, H / f"{event}.{owner}-v0")
                put(d / f"50-{owner}", BRIDGE.replace(b"# facet-config: -\n", b"# facet-config: .pre-commit-config.yaml\n", 1))
            elif line(slot, 2).startswith(b"# facet-dispatcher v1"):
                n, target = 0, d / ".unlisted-dispatcher"
                while target.exists():
                    n += 1
                    target = d / f".unlisted-dispatcher.{n}"
                os.replace(slot, target)
            else:
                for n in range(80, 90):
                    if not (d / f"{n}-local").exists() and not (d / f".disabled-{n}-local").exists():
                        name = f"{n}-local" if os.access(slot, os.X_OK) else f".disabled-{n}-local"
                        os.replace(slot, d / name)
                        break
                else:
                    sys.exit(f"stub reprobuild: no free 8x-local for {event}")
        if not slot.exists():
            put(slot, DISPATCHER)
        if (H / f"{event}.reprobuild-v0").exists():
            body = BRIDGE
        else:
            body = f'#!/bin/sh\n# reprobuild managed facet (fixture)\necho managed:{event} >>"$AH_TEST_MARKS"\n'.encode()
        if not (d / "90-reprobuild").exists() or (d / "90-reprobuild").read_bytes() != body:
            put(d / "90-reprobuild", body)
finally:
    (lock / "owner").unlink(missing_ok=True)
    lock.rmdir()
"""


class LogFile:
    """One test's log: every command with its exit status and output."""

    def __init__(self, test_id: str):
        LOG_DIR.mkdir(parents=True, exist_ok=True)
        self.path = LOG_DIR / f"{re.sub(r'[^A-Za-z0-9_.-]', '_', test_id)}.log"
        self.path.write_text(f"# {test_id}\n", encoding="utf-8")

    def write(self, text: str) -> None:
        with self.path.open("a", encoding="utf-8") as handle:
            handle.write(text if text.endswith("\n") else text + "\n")

    def command(
        self, command: list[str], result: subprocess.CompletedProcess[str]
    ) -> None:
        self.write(
            f"$ {' '.join(command)}\n[exit {result.returncode}]\n"
            f"--- stdout\n{result.stdout}--- stderr\n{result.stderr}"
        )

    def hint(self) -> str:
        size = self.path.stat().st_size if self.path.exists() else 0
        return f"log: {self.path} ({size} bytes)"


def write_executable(path: Path, text: str, mode: int = 0o755) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")
    path.chmod(mode)


class HookFixture(unittest.TestCase):
    """A throwaway repository with the installer, a stub prek and a stub shell."""

    nix_env: str | None = STUB_NIX_ENV
    config = "default_install_hook_types: [pre-commit, pre-push]\nrepos:\n  - repo: local\n    hooks: []\n"

    def setUp(self) -> None:
        self._tempdir = tempfile.TemporaryDirectory(prefix="git-hook-install-")
        self.addCleanup(self._tempdir.cleanup)
        self.tmp = Path(self._tempdir.name).resolve()
        self.log = LogFile(self.id())
        self.repo = self.tmp / "repo"
        self.bin = self.tmp / "bin"
        self.prek_record = self.tmp / "prek-calls.jsonl"
        self.nix_env_record = self.tmp / "nix-env-calls.txt"
        self.marks = self.tmp / "marks.txt"
        self.forbidden = self.tmp / "forbidden.txt"

        write_executable(
            self.bin / "prek", STUB_PREK.replace("__PYTHON__", sys.executable)
        )
        (self.bin / "record.py").write_text(STUB_RECORDER, encoding="utf-8")
        for name in ("tmux", "fleet-ask", "fleet-campaign", "fleet-review"):
            write_executable(self.bin / name, STUB_FORBIDDEN)
        # The fixture Nix state: nothing valid, nothing substitutable.
        write_executable(self.bin / "nix-store", STUB_NIX_STORE)
        self.nix_state = self.tmp / "nix-state"
        self.nix_state.mkdir()
        for name in ("valid", "substitutable"):
            (self.nix_state / name).write_text("", encoding="utf-8")
        self.repo.mkdir()
        self.run_ok(["git", "init", "-q", "-b", "main"])
        self.copy_installer(self.repo)
        if self.nix_env is not None:
            write_executable(self.repo / "scripts" / "nix-env.sh", self.nix_env)
        (self.repo / ".pre-commit-config.yaml").write_text(
            self.config, encoding="utf-8"
        )

    def tearDown(self) -> None:
        if self.forbidden.exists():
            self.fail(
                f"a hook test reached {self.forbidden.read_text().split()}; {self.log.hint()}"
            )

    @staticmethod
    def copy_installer(checkout: Path) -> None:
        write_executable(
            checkout / "scripts" / "install-git-hooks.sh",
            INSTALLER.read_text(encoding="utf-8"),
        )
        for path in (
            *VENDORED.values(), LAUNCHER_TEMPLATE, OLDER_LAUNCHER_TEMPLATE, LAUNCHER_LIB,
            WRITER_LIB
        ):
            if path.exists():
                target = checkout / "scripts" / "hooks" / path.name
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(path, target)
                target.chmod(0o644)

    def env(self, **extra: str) -> dict[str, str]:
        """A terminal OUTSIDE the dev shell: the fixture environment, stub tools first on PATH."""
        env = fixture_env(
            self.tmp / "env",
            extra={
                "AH_TEST_PREK_RECORD": str(self.prek_record),
                "AH_TEST_NIX_ENV_RECORD": str(self.nix_env_record),
                "AH_TEST_MARKS": str(self.marks),
                "AH_TEST_FORBIDDEN": str(self.forbidden),
                "AH_TEST_NIX_STATE": str(self.nix_state),
            },
        )
        env["PATH"] = f"{self.bin}{os.pathsep}{env.get('PATH', '')}"
        env.update(extra)
        return env

    def run_cmd(
        self,
        command: list[str],
        *,
        stdin: str = "",
        cwd: Path | None = None,
        env: dict[str, str] | None = None,
        **extra: str,
    ) -> subprocess.CompletedProcess[str]:
        # Its own process group, killed whole on a timeout.
        with subprocess.Popen(
            command,
            cwd=cwd or self.repo,
            env=env if env is not None else self.env(**extra),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        ) as process:
            try:
                stdout, stderr = process.communicate(
                    stdin, timeout=COMMAND_BOUND_SECONDS
                )
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                stdout, stderr = process.communicate()
                self.log.command(
                    command, subprocess.CompletedProcess(command, -9, stdout, stderr)
                )
                self.fail(f"{command} timed out; {self.log.hint()}")
        result = subprocess.CompletedProcess(
            command, process.returncode, stdout, stderr
        )
        self.log.command(command, result)
        return result

    def run_ok(self, command: list[str], **kwargs) -> subprocess.CompletedProcess[str]:
        result = self.run_cmd(command, **kwargs)
        self.assertEqual(result.returncode, 0, f"{command} failed; {self.log.hint()}")
        return result

    def install(
        self, *args: str, cwd: Path | None = None, **extra: str
    ) -> subprocess.CompletedProcess[str]:
        return self.run_ok(
            [str((cwd or self.repo) / "scripts" / "install-git-hooks.sh"), *args],
            cwd=cwd,
            **extra,
        )

    def install_status(
        self, *args: str, cwd: Path | None = None, **extra: str
    ) -> subprocess.CompletedProcess[str]:
        return self.run_cmd(
            [str((cwd or self.repo) / "scripts" / "install-git-hooks.sh"), *args],
            cwd=cwd,
            **extra,
        )

    def reprobuild(self, cwd: Path | None = None) -> subprocess.CompletedProcess[str]:
        """Reprobuild's side: the stub installer, written from the facet composition."""
        script = self.tmp / "stub-reprobuild.py"
        script.write_text(stub_reprobuild(), encoding="utf-8")
        return self.run_ok(
            [sys.executable, str(script), str(ROOT / "scripts" / "hooks")], cwd=cwd
        )

    @property
    def hooks(self) -> Path:
        return self.repo / ".git" / "hooks"

    def hook(self, name: str) -> Path:
        return self.hooks / name

    def plant(self, name: str, text: str, mode: int = 0o755) -> Path:
        """Plant a fixture file in the hooks directory and check it landed."""
        path = self.hook(name)
        write_executable(path, text, mode)
        self.assertEqual(
            path.read_text(encoding="utf-8"), text, f"the plant of {name} did not land"
        )
        return path

    def snapshot(self, root: Path | None = None) -> dict[str, tuple[int, bytes | str]]:
        """Every file under the hooks directory: mode and bytes (a link's target)."""
        root = root or self.hooks
        result: dict[str, tuple[int, bytes | str]] = {}
        for path in sorted(root.rglob("*")):
            rel = str(path.relative_to(root))
            if path.is_symlink():
                result[rel] = (0, os.readlink(path))
            elif path.is_file():
                result[rel] = (stat.S_IMODE(path.stat().st_mode), path.read_bytes())
            elif path.is_dir():
                result[rel] = (stat.S_IMODE(path.stat().st_mode), b"<dir>")
        return result

    def without_samples(self, snapshot: dict) -> dict:
        return {k: v for k, v in snapshot.items() if not k.endswith(".sample")}

    # Another owner's framework facet for the same configuration.
    PREK_FACET = (
        "#!/bin/sh\n# facet-config: .pre-commit-config.yaml\n"
        'echo other:pre-commit >>"$AH_TEST_MARKS"\n'
    )

    def take_marks(self) -> list[str]:
        if not self.marks.exists():
            return []
        lines = self.marks.read_text(encoding="utf-8").splitlines()
        self.marks.unlink()
        return lines

    def prek_calls(self) -> list[dict]:
        if not self.prek_record.exists():
            return []
        return [
            json.loads(line)
            for line in self.prek_record.read_text(encoding="utf-8").splitlines()
        ]

    def nix_env_entered_from(self) -> list[str]:
        if not self.nix_env_record.exists():
            return []
        return [
            line.split(" ", 1)[1]
            for line in self.nix_env_record.read_text(encoding="utf-8").splitlines()
        ]

    def nix_mark(self, path: str, kind: str = "valid") -> None:
        """Make `path` valid, or substitutable, in the fixture Nix state."""
        with (self.nix_state / kind).open("a", encoding="utf-8") as handle:
            handle.write(path + "\n")

    def nix_reset(self) -> None:
        for name in ("valid", "substitutable", "calls", "events"):
            (self.nix_state / name).write_text("", encoding="utf-8")

    def nix_calls(self) -> list[dict]:
        calls = self.nix_state / "calls"
        if not calls.exists():
            return []
        return [json.loads(line) for line in calls.read_text(encoding="utf-8").splitlines()]

    def nix_events(self) -> list[str]:
        events = self.nix_state / "events"
        return events.read_text(encoding="utf-8").splitlines() if events.exists() else []

    @property
    def state_dir(self) -> Path:
        """Agent Harbor's state folder in the fixture's XDG_STATE_HOME."""
        return Path(self.env()["XDG_STATE_HOME"]) / "agent-harbor"

    @property
    def rows_copy(self) -> Path:
        return self.state_dir / "hook-launchers" / f"{LAUNCHER_NAME}.closures"

    def gc_root(self, path: str) -> Path:
        return self.state_dir / "gcroots" / f"prek-{hashlib.sha256(path.encode()).hexdigest()}"

    def path_without_nix(self) -> str:
        """The fixture's PATH with no `nix-store` on it: a host with no Nix
        store. Each PATH entry that holds a `nix-store` is replaced by a
        directory linking only the tools of an explicit list from it (what
        the installer, git, prek and the checks run); every other entry stays
        where it was, and the fixture's stubs, but the stub nix-store, stay
        first."""
        stubs = self.tmp / "no-nix-stubs"
        tools = self.tmp / "no-nix-tools"
        if not stubs.exists():
            stubs.mkdir()
            tools.mkdir()
            for entry in self.bin.iterdir():
                if entry.name != "nix-store":
                    (stubs / entry.name).symlink_to(entry)
        entries = [str(stubs)]
        for entry in self.env()["PATH"].split(os.pathsep):
            if not entry or Path(entry) == self.bin:
                continue
            if not (Path(entry) / "nix-store").exists():
                entries.append(entry)
                continue
            for name in NO_NIX_TOOLS:
                if (Path(entry) / name).exists() and not (tools / name).exists():
                    (tools / name).symlink_to(Path(entry) / name)
            if str(tools) not in entries:
                entries.append(str(tools))
        path = os.pathsep.join(entries)
        self.assertIsNone(shutil.which("nix-store", path=path), "the PATH has a nix-store")
        return path

    def reprobuild_v0(self, events=("pre-commit", "pre-push"), managed: bool = True) -> None:
        """`repro hooks ensure` of Reprobuild 0.2.38, for `events`:
        whatever holds the slot becomes `.repro-local` behind its dispatcher."""
        for event in events:
            if self.hook(event).exists():
                os.replace(self.hook(event), self.hook(f"{event}.repro-local"))
            self.plant(event, k1(event))
            if managed:
                self.plant(f"{event}.repro-managed", k2(event))

    def revision_4(self) -> str:
        """Revision 4's text: revision 5 without the journal check and with
        the caller's PATH for its own commands."""
        text = (ROOT / "scripts" / "hooks" / "facet-dispatcher-v1.sh").read_text()

        def cut(text: str, start: str, end: str) -> str:
            head, found, rest = text.partition(start)
            self.assertTrue(found, start)
            _, found, tail = rest.partition(end)
            self.assertTrue(found, end)
            return head + end + tail

        text = text.replace("v1 revision 5", "v1 revision 4", 1)
        text = cut(text, "# An open journal:", '[ -L "$self" ]')
        text = cut(text, "# The dispatcher's own commands", "uid=$(id -u)")
        text = cut(text, '    if ! [ "$realtop" -ef "$tree" ]', "    case $realhooks/ in")
        text = text.replace("CDPATH= command cd -- ", "cd ", 1)
        text = text.replace(
            "bare=$(git", 'abs() { (cd -P -- "$1" 2>/dev/null && pwd -P) ; }\nbare=$(git', 1
        )
        text = text.replace("PATH=$callpath ", "")
        self.assertEqual(hashlib.sha256(text.encode()).hexdigest(), REVISION_4_SHA256)
        return text

    def older_dispatcher(self) -> str:
        """Revision 3's text: revision 4 without the chained name."""
        text = self.revision_4()
        text = text.replace("v1 revision 4", "v1 revision 3", 1)
        text = text.replace("event=${event%.repro-local}\n", "", 1)
        self.assertEqual(
            hashlib.sha256(text.encode()).hexdigest(), OLDER_DISPATCHER_SHA256
        )
        return text

    def install_fails(self, *args: str) -> subprocess.CompletedProcess[str]:
        result = self.run_cmd(
            [str(self.repo / "scripts" / "install-git-hooks.sh"), *args]
        )
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        return result

    def commit(
        self, *, cwd: Path | None = None, expect: int = 0, **extra: str
    ) -> subprocess.CompletedProcess[str]:
        where = cwd or self.repo
        (where / "file.txt").write_text(f"{time.monotonic_ns()}\n", encoding="utf-8")
        self.run_ok(["git", "add", "file.txt"], cwd=where)
        result = self.run_cmd(
            ["git", "commit", "-q", "-m", "change"], cwd=where, **extra
        )
        self.assertEqual(result.returncode, expect, f"commit: {self.log.hint()}")
        return result

    def push(
        self, *, cwd: Path | None = None, expect: int = 0, **extra: str
    ) -> subprocess.CompletedProcess[str]:
        remote = self.tmp / "remote.git"
        if not remote.exists():
            self.run_ok(["git", "init", "-q", "--bare", str(remote)])
            self.run_ok(["git", "remote", "add", "origin", f"file://{remote}"])
        # Each work tree pushes its own branch, so a second push is no rejection.
        branch = "main" if cwd is None else cwd.name
        result = self.run_cmd(
            ["git", "push", "-q", "origin", f"HEAD:refs/heads/{branch}"],
            cwd=cwd,
            **extra,
        )
        self.assertEqual(result.returncode, expect, f"push: {self.log.hint()}")
        return result

    def assert_dispatcher(self, event: str) -> None:
        self.assertEqual(
            sha256(self.hook(event)), DISPATCHER_SHA256, f"{event}: {self.log.hint()}"
        )

    def assert_real_facet(self, event: str, hooks: Path | None = None) -> str:
        facet = (hooks or self.hooks) / f"{event}.d" / FACET
        self.assertTrue(facet.is_file(), f"no {facet}; {self.log.hint()}")
        text = facet.read_text(encoding="utf-8")
        self.assertIn(FACET_MARKER, text, self.log.hint())
        return text


class VendoredTextTests(unittest.TestCase):
    """The vendored dispatcher, bridge and stub each match their listed sha256."""

    def test_the_vendored_texts_match_their_listed_sha256(self) -> None:
        self.assertEqual(sha256(VENDORED["dispatcher"]), DISPATCHER_SHA256)
        self.assertEqual(sha256(VENDORED["bridge"]), BRIDGE_SHA256)
        self.assertEqual(sha256(VENDORED["superseded"]), SUPERSEDED_SHA256)

    def test_the_installer_checks_the_same_sha256(self) -> None:
        text = INSTALLER.read_text(encoding="utf-8")
        for name, digest in (
            ("AH_FACET_DISPATCHER_SHA256", DISPATCHER_SHA256),
            ("AH_FACET_BRIDGE_SHA256", BRIDGE_SHA256),
            ("AH_FACET_SUPERSEDED_SHA256", SUPERSEDED_SHA256),
        ):
            self.assertRegex(text, rf"readonly {name}={digest}\n", name)


class FacetTests(HookFixture):
    """The facet: written beside the canonical dispatcher, run once."""

    def test_installs_the_dispatcher_and_the_facet_for_every_event(self) -> None:
        self.install()
        for event in EVENTS:
            self.assert_dispatcher(event)
            text = self.assert_real_facet(event)
            lines = text.splitlines()
            self.assertEqual(lines[0], "#!/bin/sh", self.log.hint())
            self.assertEqual(lines[1], FACET_CONFIG_LINE, self.log.hint())
            self.assertEqual(
                lines[2], f"# facet-worktree: {self.repo}", self.log.hint()
            )
            self.assertIn(f"--hook-type={event}", text, self.log.hint())
            self.assertEqual(
                stat.S_IMODE(self.hook(f"{event}.d").stat().st_mode), 0o755
            )
            self.assertEqual(
                stat.S_IMODE(self.hook(f"{event}.d/{FACET}").stat().st_mode), 0o755
            )
            self.assertNotIn("--accept-flake-config", text, self.log.hint())
        # Nothing but the slot and the facet is written, and nothing is left.
        names = sorted(self.without_samples(self.snapshot()))
        self.assertEqual(
            names,
            [
                "pre-commit",
                "pre-commit.d",
                f"pre-commit.d/{FACET}",
                "pre-push",
                "pre-push.d",
                f"pre-push.d/{FACET}",
            ],
            self.log.hint(),
        )

    def test_reinstalling_is_byte_stable(self) -> None:
        self.install()
        before = self.snapshot()
        inode = self.hook(f"pre-commit.d/{FACET}").stat().st_ino
        self.install()
        self.assertEqual(self.snapshot(), before, self.log.hint())
        # Written only when its bytes differ.
        self.assertEqual(
            self.hook(f"pre-commit.d/{FACET}").stat().st_ino, inode, self.log.hint()
        )

    def test_facet_runs_once_outside_dev_shell(self) -> None:
        self.install()
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())
        self.assertEqual(self.nix_env_entered_from(), [str(self.repo)], self.log.hint())
        calls = self.prek_calls()
        self.assertEqual(len(calls), 1, self.log.hint())
        self.assertEqual(calls[0]["marker"], "1", self.log.hint())
        self.assertEqual(Path(calls[0]["cwd"]), self.repo, self.log.hint())
        # prek's hook dir is the facet's own `.d`: prek finds its hook from $0,
        # and `<event>.legacy` in H is never run by it from a facet.
        self.assertEqual(
            Path(calls[0]["hook_dir"]), self.hook("pre-commit.d"), self.log.hint()
        )
        self.assertTrue(calls[0]["facet_dispatcher_set"], self.log.hint())

    def test_inside_the_dev_shell_the_facet_runs_prek_directly(self) -> None:
        self.install()
        self.commit(IN_NIX_SHELL="impure")
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())
        self.assertEqual(self.nix_env_entered_from(), [], self.log.hint())

    def test_a_real_push_runs_the_facet_once_with_its_input(self) -> None:
        self.install()
        self.commit()
        self.take_marks()
        self.prek_record.unlink()
        self.push(AH_TEST_READ_STDIN="1")
        self.assertEqual(self.take_marks(), ["prek:pre-push"], self.log.hint())
        calls = self.prek_calls()
        self.assertEqual(len(calls), 1, self.log.hint())
        self.assertRegex(
            calls[0]["stdin"],
            r"^HEAD [0-9a-f]{40} refs/heads/main 0{40}\n$",
            self.log.hint(),
        )
        self.assertEqual(calls[0]["args"][0], "origin", self.log.hint())

    def test_a_failing_check_blocks_the_commit_with_its_status(self) -> None:
        self.install()
        self.commit(expect=1, AH_TEST_PREK_STATUS="1")

    def test_a_facet_for_an_event_no_longer_installed_is_removed(self) -> None:
        self.install()
        (self.repo / ".pre-commit-config.yaml").write_text(
            self.config.replace("pre-commit, pre-push", "pre-commit")
        )
        self.install("--hook-type", "pre-commit")
        self.assertTrue(
            self.hook(f"pre-push.d/{FACET}").exists(),
            "an explicit hook type prunes nothing",
        )
        self.install()
        self.assertFalse(self.hook(f"pre-push.d/{FACET}").exists(), self.log.hint())
        self.assert_dispatcher("pre-push")
        self.assert_real_facet("pre-commit")


class EnterFailureTests(HookFixture):
    """A dev shell that cannot be entered is reported as that, not as a failed check."""

    nix_env = "#!/bin/sh\necho 'error: flake evaluation failed (stub)' >&2\nexit 1\n"

    def test_a_failure_to_enter_the_shell_is_reported_clearly(self) -> None:
        self.install()
        result = self.commit(expect=1)
        self.assertIn(ENTER_FAILURE, result.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())


class MissingEntryPointTests(HookFixture):
    nix_env = None

    def test_a_missing_entry_point_is_reported_clearly(self) -> None:
        self.install()
        result = self.commit(expect=1)
        self.assertIn(
            "cannot enter it: no executable scripts/nix-env.sh",
            result.stderr,
            self.log.hint(),
        )


class SubmoduleRecurseNoticeTests(HookFixture):
    """The notice about the pair an older installer wrote (kept, never changed)."""

    def set_pair(self, marker: bool = False) -> None:
        self.run_ok(["git", "config", "--local", "submodule.recurse", "true"])
        self.run_ok(["git", "config", "--local", "push.recurseSubmodules", "no"])
        if marker:
            self.run_ok(
                ["git", "config", "--local", "ah.submoduleRecurseOptIn", "true"]
            )

    def test_the_old_installers_pair_gets_one_notice_and_is_kept(self) -> None:
        self.set_pair()
        result = self.install()
        self.assertEqual(
            result.stderr.count("submodule.recurse=true"), 1, self.log.hint()
        )
        self.assertEqual(
            self.run_ok(
                ["git", "config", "--local", "submodule.recurse"]
            ).stdout.strip(),
            "true",
        )

    def test_the_pair_with_the_opt_in_marker_gets_no_notice(self) -> None:
        self.set_pair(marker=True)
        self.assertNotIn(
            "submodule.recurse=true", self.install().stderr, self.log.hint()
        )

    def test_an_install_sets_neither_key(self) -> None:
        self.install()
        names = self.run_ok(
            ["git", "config", "--local", "--name-only", "--list"]
        ).stdout.splitlines()
        self.assertNotIn("submodule.recurse", names, self.log.hint())
        self.assertNotIn("push.recursesubmodules", names, self.log.hint())


class ListedRevisionTests(HookFixture):
    """A slot is a dispatcher only when its sha256 is listed."""

    SPOOF = "#!/bin/sh\n# facet-dispatcher v1 revision 99\nexit 0\n"

    def test_a_marker_only_slot_is_moved_aside_and_every_facet_still_runs(self) -> None:
        self.plant("pre-commit", self.SPOOF)
        result = self.install()
        self.assert_dispatcher("pre-commit")
        self.assertEqual(
            self.hook("pre-commit.d/.unlisted-dispatcher").read_text(),
            self.SPOOF,
            self.log.hint(),
        )
        self.assertIn(".unlisted-dispatcher", result.stderr, self.log.hint())
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())

    def test_a_second_spoof_is_kept_under_a_numbered_name(self) -> None:
        self.plant("pre-commit", self.SPOOF)
        self.install()
        self.plant("pre-commit", self.SPOOF.replace("99", "100"))
        self.install()
        self.assertEqual(
            self.hook("pre-commit.d/.unlisted-dispatcher").read_text(), self.SPOOF
        )
        self.assertIn(
            "revision 100", self.hook("pre-commit.d/.unlisted-dispatcher.1").read_text()
        )


class AdoptionTests(HookFixture):
    """Unknown content in the slot is adopted into `80-local`, unchanged."""

    def test_unknown_content_is_adopted_and_runs_exactly_once(self) -> None:
        self.plant("pre-commit", foreign("pre-commit"))
        self.install()
        adopted = self.hook("pre-commit.d/80-local")
        self.assertEqual(adopted.read_text(), foreign("pre-commit"), self.log.hint())
        self.assertEqual(stat.S_IMODE(adopted.stat().st_mode), 0o755, self.log.hint())
        self.assert_dispatcher("pre-commit")
        self.commit()
        self.assertEqual(
            self.take_marks(), ["prek:pre-commit", "local:pre-commit"], self.log.hint()
        )

    def test_a_second_adoption_takes_81_local(self) -> None:
        self.plant("pre-commit", foreign("pre-commit"))
        self.install()
        self.plant("pre-commit", foreign("pre-commit", "second"))
        self.install()
        self.assertEqual(
            self.hook("pre-commit.d/81-local").read_text(),
            foreign("pre-commit", "second"),
        )

    def test_a_disabled_hook_is_adopted_disabled(self) -> None:
        self.plant("pre-commit", foreign("pre-commit"), mode=0o644)
        self.install()
        self.assertEqual(
            self.hook("pre-commit.d/.disabled-80-local").read_text(),
            foreign("pre-commit"),
        )
        self.assertFalse(self.hook("pre-commit.d/80-local").exists(), self.log.hint())
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())

    def test_no_free_local_name_refuses_that_event_only(self) -> None:
        for n in range(80, 90):
            self.plant(f"pre-commit.d/{n}-local", foreign("pre-commit", str(n)))
        self.plant("pre-commit", foreign("pre-commit"))
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("pre-commit", result.stderr, self.log.hint())
        self.assertEqual(
            self.hook("pre-commit").read_text(), foreign("pre-commit"), self.log.hint()
        )
        self.assertFalse(self.hook(f"pre-commit.d/{FACET}").exists(), self.log.hint())
        self.assert_dispatcher("pre-push")
        self.assert_real_facet("pre-push")


class MigrationTests(HookFixture):
    """Agent Harbor's own shapes, by the facet composition's transformations."""

    def test_the_wrapper_in_the_slot_becomes_the_facet(self) -> None:
        for template in ("current", "5024f17908"):
            with self.subTest(template=template):
                for event in EVENTS:
                    self.plant(event, k5(event, template))
                    shutil.rmtree(self.hook(f"{event}.d"), ignore_errors=True)
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )
                self.install()
                for event in EVENTS:
                    self.assert_dispatcher(event)
                    self.assert_real_facet(event)
                    self.assertFalse(
                        self.hook(f"{event}.agent-harbor-v0").exists(), self.log.hint()
                    )
                self.assertFalse(
                    any(self.hooks.glob("*.d/8?-local")),
                    "K5 is a known shape, never adopted",
                )
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )

    def test_a_near_miss_of_the_wrapper_is_unknown_content(self) -> None:
        edited = k5("pre-commit").replace(
            'exit "$ah_hook_status"', 'exit "$ah_hook_status" # mine', 1
        )
        self.assertNotEqual(edited, k5("pre-commit"))
        self.plant("pre-commit", edited)
        self.install()
        self.assertEqual(
            self.hook("pre-commit.d/80-local").read_text(), edited, self.log.hint()
        )

    def test_the_wrapper_with_reprobuilds_dispatcher_at_legacy_is_left(self) -> None:
        for legacy in ("pre-commit.legacy", "pre-commit.legacy.1"):
            with self.subTest(legacy=legacy):
                for path in list(self.hooks.glob("pre-commit*")):
                    shutil.rmtree(path) if path.is_dir() else path.unlink()
                self.plant("pre-commit", k5("pre-commit"))
                self.plant(legacy, k1("pre-commit"))
                self.plant("pre-commit.repro-managed", k2("pre-commit"))
                before = self.snapshot()
                result = self.install()
                after = {
                    k: v
                    for k, v in self.snapshot().items()
                    if not k.startswith("pre-push")
                }
                self.assertEqual(
                    after,
                    {k: v for k, v in before.items() if not k.startswith("pre-push")},
                )
                self.assertIn("pre-commit", result.stderr, self.log.hint())
                self.assertIn("left as it is", result.stderr, self.log.hint())
                if legacy == "pre-commit.legacy":
                    # prek runs `.legacy` (K1, its managed body) first, then the configuration.
                    self.commit()
                    self.assertEqual(
                        self.take_marks(),
                        ["managed:pre-commit", "prek:pre-commit"],
                        self.log.hint(),
                    )

    def test_no_facet_before_the_dispatcher(self) -> None:
        # Reprobuild's earlier dispatcher in the slot, Agent Harbor's wrapper
        # chained behind it: no `50-agent-harbor`, the wrapper stays.
        self.plant("pre-commit", k1("pre-commit"))
        self.plant("pre-commit.repro-local", k5("pre-commit"))
        self.plant("pre-commit.repro-managed", k2("pre-commit"))
        before = self.snapshot()
        result = self.install()
        pre_commit = {
            k: v for k, v in self.snapshot().items() if k.startswith("pre-commit")
        }
        self.assertEqual(
            pre_commit, {k: v for k, v in before.items() if k.startswith("pre-commit")}
        )
        self.assertIn("Reprobuild", result.stderr, self.log.hint())
        self.commit()
        self.assertEqual(
            self.take_marks(),
            ["prek:pre-commit", "managed:pre-commit"],
            self.log.hint(),
        )
        # After Reprobuild's T1, the facet is written and the wrapper becomes
        # the superseded stub: still once each, in the same order.
        self.reprobuild()
        self.install()
        self.assert_dispatcher("pre-commit")
        self.assert_real_facet("pre-commit")
        self.assertEqual(
            sha256(self.hook("pre-commit.repro-local")),
            SUPERSEDED_SHA256,
            self.log.hint(),
        )
        self.commit()
        self.assertEqual(
            self.take_marks(),
            ["prek:pre-commit", "managed:pre-commit"],
            self.log.hint(),
        )

    def test_another_owners_shim_in_the_slot_is_reported_and_left(self) -> None:
        for shim, owner in ((k8("pre-commit"), "prek"), (K4, "pre-commit")):
            with self.subTest(owner=owner):
                self.plant("pre-commit", shim)
                result = self.install()
                self.assertEqual(
                    self.hook("pre-commit").read_text(), shim, self.log.hint()
                )
                self.assertFalse(
                    self.hook(f"pre-commit.d/{FACET}").exists(), self.log.hint()
                )
                self.assertFalse(
                    any(self.hooks.glob("pre-commit.d/8?-local")), self.log.hint()
                )
                self.assertIn(f"{owner}'s", result.stderr, self.log.hint())

    def test_known_shapes_never_adopted(self) -> None:
        layouts = {
            "K1 in the slot": {
                "pre-commit": k1("pre-commit"),
                "pre-commit.repro-managed": k2("pre-commit"),
            },
            "K4 in the slot": {"pre-commit": K4},
            "K8 in the slot": {"pre-commit": k8("pre-commit")},
            "K5 with K1 at .legacy": {
                "pre-commit": k5("pre-commit"),
                "pre-commit.legacy": k1("pre-commit"),
            },
            "K1 left in an 8x-local": {"pre-commit.d/80-local": k1("pre-commit")},
        }
        for label, files in layouts.items():
            with self.subTest(layout=label):
                for path in list(self.hooks.glob("pre-commit*")):
                    shutil.rmtree(path) if path.is_dir() else path.unlink()
                for name, text in files.items():
                    self.plant(name, text)
                before = {
                    k: v
                    for k, v in self.snapshot().items()
                    if k.startswith("pre-commit")
                }
                result = self.install()
                after = {
                    k: v
                    for k, v in self.snapshot().items()
                    if k.startswith("pre-commit")
                }
                if label == "K1 left in an 8x-local":
                    self.assertEqual(
                        after["pre-commit.d/80-local"], before["pre-commit.d/80-local"]
                    )
                    self.assertIn("80-local", result.stderr, self.log.hint())
                    self.assert_real_facet("pre-commit")
                    continue
                self.assertEqual(after, before, f"{label}: {self.log.hint()}")
                self.assertFalse(any(self.hooks.glob("pre-commit.d/8?-local")), label)

    def test_after_a_bare_prek_install_the_double_run_is_named(self) -> None:
        self.install()
        # A bare `prek install`: the dispatcher moved to `.legacy`, prek's shim in the slot.
        os.replace(self.hook("pre-commit"), self.hook("pre-commit.legacy"))
        self.plant("pre-commit", k8("pre-commit"))
        before = self.snapshot()
        result = self.install()
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.assertIn("twice", result.stderr, self.log.hint())
        report = self.install("--report")
        self.assertIn("twice", report.stderr, self.log.hint())
        self.commit()
        self.assertEqual(
            self.take_marks(), ["prek:pre-commit", "prek:pre-commit"], self.log.hint()
        )

    def test_its_own_leftovers_are_removed(self) -> None:
        old = time.time() - 2 * 3600
        pid = dead_pid()
        temp = self.plant(f"pre-commit.ah-wrap.{pid}.AbC123", "x")
        os.utime(temp, (old, old))
        young = self.plant(f"pre-push.ah-wrap.{pid}.XyZ789", "x")
        scratch = self.hook(f".ah-install.{pid}.Qw3rTy")
        scratch.mkdir()
        lock_d = self.repo / ".git" / "ah-install-git-hooks.lock.d"
        lock_d.mkdir()
        (lock_d / "pid").write_text(f"{pid}\n")
        (self.repo / ".git" / "ah-install-git-hooks.lock").write_text("")
        saved = self.plant("pre-commit.repro-dispatcher.saved", k1("pre-commit"))
        mine = self.plant("pre-commit.ah-wrap.bak", "mine")
        self.install()
        self.assertFalse(temp.exists(), self.log.hint())
        self.assertTrue(young.exists(), "a temporary younger than an hour is kept")
        self.assertFalse(scratch.exists(), self.log.hint())
        self.assertFalse(lock_d.exists(), self.log.hint())
        # Without flock(1) (macOS) nothing can tell that it is free, so it stays.
        self.assertEqual(
            (self.repo / ".git" / "ah-install-git-hooks.lock").exists(),
            shutil.which("flock") is None,
            self.log.hint(),
        )
        self.assertTrue(saved.exists(), "removed only after T1")
        self.assertTrue(mine.exists(), "not a temporary's name")


class OlderLayoutTests(HookFixture):
    """Layouts that older installers and a bare `prek install` left behind:
    each converges, or is named, and no check is lost or runs twice."""

    def test_the_dispatcher_behind_the_wrapper_goes_back_into_the_slot(self) -> None:
        current = VENDORED["dispatcher"].read_text(encoding="utf-8")
        for revision, text in (("5", current), ("4", self.revision_4())):
            for facet_there in (False, True):
                with self.subTest(revision=revision, facet_there=facet_there):
                    shutil.rmtree(self.hooks)
                    self.hooks.mkdir()
                    if facet_there:
                        self.install()
                    self.plant("pre-commit.legacy", text)
                    self.plant("pre-commit", k5("pre-commit"))
                    self.commit()
                    self.assertEqual(
                        self.take_marks(),
                        ["prek:pre-commit"] * (2 if facet_there else 1),
                        f"fixture: {self.log.hint()}",
                    )
                    before = self.snapshot()
                    report = self.install("--report")
                    self.assertIn("(T2)", report.stderr, self.log.hint())
                    self.assertIn("would remove pre-commit.legacy,", report.stderr)
                    self.assertEqual(self.snapshot(), before, self.log.hint())
                    self.install()
                    self.assert_dispatcher("pre-commit")
                    self.assert_real_facet("pre-commit")
                    for name in ("pre-commit.legacy", "pre-commit.agent-harbor-v0"):
                        self.assertFalse(self.hook(name).exists(), self.log.hint())
                    self.commit()
                    self.assertEqual(
                        self.take_marks(), ["prek:pre-commit"], self.log.hint()
                    )

    def test_the_wrapper_goes_where_another_facet_runs_the_configuration(self) -> None:
        self.plant("pre-commit.d/50-other", self.PREK_FACET)
        self.plant("pre-commit.legacy", VENDORED["dispatcher"].read_text())
        self.plant("pre-commit.legacy.1", VENDORED["dispatcher"].read_text())
        self.plant("pre-commit", k5("pre-commit"))
        self.commit()
        self.assertEqual(
            self.take_marks(), ["other:pre-commit", "prek:pre-commit"], self.log.hint()
        )
        before = self.snapshot()
        report = self.install("--report")
        self.assertIn("twice", report.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.install()
        self.assert_dispatcher("pre-commit")
        for name in ("legacy", "legacy.1", "agent-harbor-v0", f"d/{FACET}"):
            self.assertFalse(self.hook(f"pre-commit.{name}").exists(), self.log.hint())
        self.commit()
        self.assertEqual(self.take_marks(), ["other:pre-commit"], self.log.hint())

    def test_a_second_copy_of_the_dispatcher_is_removed(self) -> None:
        dispatcher = VENDORED["dispatcher"].read_text(encoding="utf-8")
        for slot in ("current", "absent"):
            with self.subTest(slot=slot):
                self.install()
                if slot == "absent":
                    self.hook("pre-commit").unlink()
                copies = ("pre-commit.legacy", "pre-commit.legacy.2")
                kept = {
                    "pre-commit.legacy.old": dispatcher,
                    "pre-commit.legacy.3": foreign("pre-commit"),
                }
                self.plant(copies[0], dispatcher)
                self.plant(copies[1], self.older_dispatcher())
                for name, text in kept.items():
                    self.plant(name, text)
                before = self.snapshot()
                report = self.install("--report")
                self.assertEqual(self.snapshot(), before, self.log.hint())
                result = self.install()
                self.assert_dispatcher("pre-commit")
                for name in copies:
                    self.assertIn(f"would remove {name},", report.stderr)
                    self.assertIn(f"removed {name},", result.stderr, self.log.hint())
                    self.assertFalse(self.hook(name).exists(), self.log.hint())
                for name, text in kept.items():
                    self.assertEqual(self.hook(name).read_text(), text)

    def test_an_unlisted_dispatcher_at_legacy_fails_the_install(self) -> None:
        spoof = "#!/bin/sh\n# facet-dispatcher v1 revision 99\nexit 0\n"
        for slot in (VENDORED["dispatcher"].read_text(), k5("pre-commit")):
            for arguments in ((), ("--report",)):
                with self.subTest(slot=slot[:60], arguments=arguments):
                    self.plant("pre-commit", slot)
                    self.plant("pre-commit.legacy", spoof)
                    result = self.install_fails(*arguments)
                    named = [
                        line
                        for line in result.stderr.splitlines()
                        if "FAIL" in line and "pre-commit.legacy" in line
                    ]
                    self.assertEqual(len(named), 1, self.log.hint())
                    self.assertEqual(self.hook("pre-commit").read_text(), slot)
                    self.assertEqual(
                        self.hook("pre-commit.legacy").read_text(), spoof
                    )

    def test_an_adopted_hook_others_can_write_to_still_runs(self) -> None:
        for mode in (0o775, 0o757):
            with self.subTest(mode=oct(mode)):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                self.plant("pre-commit", foreign("pre-commit"), mode=mode)
                self.hook("pre-commit").chmod(mode)
                report = self.install("--report")
                self.assertIn("write bits", report.stderr, self.log.hint())
                result = self.install()
                self.assertIn("write bits", result.stderr, self.log.hint())
                adopted = self.hook("pre-commit.d/80-local")
                self.assertEqual(adopted.read_text(), foreign("pre-commit"))
                self.assertEqual(stat.S_IMODE(adopted.stat().st_mode), 0o755)
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit", "local:pre-commit"]
                )

    def test_a_hook_of_another_user_is_not_adopted(self) -> None:
        """No second user in a test: `find` answers for the slot as it would there."""
        real = shutil.which("find")
        write_executable(
            self.bin / "find",
            "#!/bin/sh\n"
            f'case "$1 $3" in "{self.hooks}/pre-commit -user") exit 0 ;; esac\n'
            f'exec {real} "$@"\n',
        )
        self.plant("pre-commit", foreign("pre-commit"))
        for arguments in (("--report",), ()):
            with self.subTest(arguments=arguments):
                result = self.install_fails(*arguments)
                self.assertIn("not owned", result.stderr, self.log.hint())
                self.assertEqual(
                    self.hook("pre-commit").read_text(), foreign("pre-commit")
                )
                self.assertFalse(self.hook("pre-commit.d").exists(), self.log.hint())
        self.assert_real_facet("pre-push")

    def test_a_framework_hook_behind_reprobuilds_bridge_keeps_ours_out(self) -> None:
        k6 = (
            "#!/usr/bin/env bash\n"
            "# git-hooks: generated by scripts/install-git-hooks.sh\n"
            "exec prek hook-impl --config .pre-commit-config.yaml "
            '--hook-type=pre-commit --hook-dir "${0%/*}" -- "$@"\n'
        )
        other_file = k6.replace(".pre-commit-config.yaml", "other.yaml")
        self.assertNotEqual(k6, other_file)
        subproject = k8("pre-commit").replace(' -- "$@"', ' --cd="platform" -- "$@"')
        self.assertNotEqual(k8("pre-commit"), subproject)
        for label, chained, ours in (
            ("K8", k8("pre-commit"), False),
            ("K8, of a subproject", subproject, True),
            ("K4", K4, False),
            ("K6", k6, False),
            ("K6, another configuration", other_file, True),
            ("K5, its own", k5("pre-commit"), True),
        ):
            with self.subTest(chained=label):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                self.plant("pre-commit", k1("pre-commit"))
                self.plant("pre-commit.repro-managed", k2("pre-commit"))
                self.plant("pre-commit.repro-local", chained)
                self.reprobuild()
                for arguments in (("--report",), ()):
                    result = self.install(*arguments)
                    self.assertEqual(
                        "pre-commit.repro-local already runs" in result.stderr,
                        not ours,
                        self.log.hint(),
                    )
                self.assertEqual(self.hook(f"pre-commit.d/{FACET}").exists(), ours)
                if label in ("K8", "K6", "K5, its own"):
                    self.commit()
                    self.assertEqual(
                        self.take_marks(),
                        ["prek:pre-commit", "managed:pre-commit"],
                        self.log.hint(),
                    )

    def test_a_framework_hook_nothing_runs_keeps_nothing_out(self) -> None:
        self.install()
        self.hook(f"pre-commit.d/{FACET}").unlink()
        self.plant("pre-commit.repro-local", k8("pre-commit"))
        self.install()
        self.assert_real_facet("pre-commit")

        # Nor does Reprobuild's kept dispatcher without the bridge that runs it.
        self.hook(f"pre-commit.d/{FACET}").unlink()
        self.plant("pre-commit.reprobuild-v0", k1("pre-commit"))
        self.install()
        self.assert_real_facet("pre-commit")
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())

    def test_an_adopted_hook_made_writable_later_runs_again(self) -> None:
        self.plant("pre-commit", foreign("pre-commit"))
        self.install()
        adopted = self.hook("pre-commit.d/80-local")
        adopted.chmod(0o775)
        self.commit(expect=1)
        self.take_marks()
        self.install()
        self.assertEqual(stat.S_IMODE(adopted.stat().st_mode), 0o755)
        self.commit()
        self.assertEqual(
            self.take_marks(), ["prek:pre-commit", "local:pre-commit"], self.log.hint()
        )

    def test_our_facet_stays_current_beside_another_that_runs_the_same(self) -> None:
        """A stale facet refuses commits and says to run the installer."""
        wrapper = k8("pre-commit").replace("# ID: ", "# My ID: ", 1)
        for name, text in (
            ("80-local", wrapper),
            ("50-prek", self.PREK_FACET),
            ("50-other", self.PREK_FACET),
        ):
            with self.subTest(other=name):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                self.install()
                current = self.assert_real_facet("pre-commit")
                self.plant(f"pre-commit.d/{name}", text)
                self.plant(f"pre-commit.d/{FACET}", current + "# stale\n")
                for arguments in (("--report",), ()):
                    result = self.install(*arguments)
                    self.assertIn("runs twice", result.stderr, self.log.hint())
                    self.assertIn(name, result.stderr, self.log.hint())
                    self.assertEqual(
                        "Remove the one you do not want" in result.stderr,
                        name == "50-other",
                        self.log.hint(),
                    )
                self.assertEqual(self.assert_real_facet("pre-commit"), current)

    def test_the_wrapper_beside_an_adopted_one_becomes_our_facet(self) -> None:
        wrapper = k8("pre-commit").replace("# ID: ", "# My ID: ", 1)
        self.plant("pre-commit.d/80-local", wrapper)
        self.plant("pre-commit", k5("pre-commit"))
        result = self.install()
        self.assertIn("runs twice", result.stderr, self.log.hint())
        self.assert_dispatcher("pre-commit")
        self.assert_real_facet("pre-commit")
        self.assertFalse(self.hook("pre-commit.agent-harbor-v0").exists())

    def test_reprobuilds_repository_hook_is_left(self) -> None:
        text = (
            "#!/usr/bin/env bash\n"
            "# git-hooks: generated by scripts/install-git-hooks.sh\n"
            'echo repository:pre-commit >>"$AH_TEST_MARKS"\n'
        )
        self.plant("pre-commit", text)
        result = self.install()
        self.assertIn("Reprobuild's repository", result.stderr, self.log.hint())
        self.assertEqual(self.hook("pre-commit").read_text(), text)
        self.assertFalse(self.hook("pre-commit.d").exists(), self.log.hint())
        self.commit()
        self.assertEqual(self.take_marks(), ["repository:pre-commit"])

    def test_which_adopted_hooks_run_the_configuration(self) -> None:
        run = "exec prek hook-impl {} --hook-type=pre-commit -- \"$@\"\n"
        cases = {
            run.format(""): True,
            run.format("--config .pre-commit-config.yaml"): True,
            run.format("--config=./.pre-commit-config.yaml"): True,
            run.format(f'-c "{self.repo}/.pre-commit-config.yaml"'): True,
            "exec prek \\\n  hook-impl \\\n  --hook-type=pre-commit\n": True,
            "ARGS=(hook-impl --hook-type=pre-commit)\n": True,
            run.format("--config platform/.pre-commit-config.yaml"): False,
            run.format('--config "$other"'): False,
            run.format("-c other.yaml"): False,
            run.format("-cother.yaml"): False,
            run.format("-c=other.yaml"): False,
            run.format('--hook-type=pre-commit --cd="platform"'): False,
            run.format("-C platform"): False,
            "exec prek \\\n  hook-impl \\\n  --config other.yaml\n": False,
            "ARGS=(hook-impl --config=other.yaml)\n": False,
            'echo "prek hook-impl is not used here"\n': False,
            "# exec prek hook-impl --\n": False,
        }
        self.install()
        for text, claims in cases.items():
            with self.subTest(hook=text):
                self.hook(f"pre-commit.d/{FACET}").unlink(missing_ok=True)
                self.plant("pre-commit.d/80-local", "#!/bin/sh\n" + text)
                self.install()
                self.assertEqual(
                    self.hook(f"pre-commit.d/{FACET}").exists(),
                    not claims,
                    self.log.hint(),
                )

    def test_an_adopted_framework_wrapper_is_not_run_beside_our_facet(self) -> None:
        wrapper = k8("pre-commit").replace("# ID: ", "# My ID: ", 1)
        elsewhere = wrapper.replace("hook-impl ", "hook-impl --config=other.yaml ", 1)
        comment = foreign("pre-commit") + "# once ran prek hook-impl\n"
        for label, text, ours, marks in (
            ("the configuration", wrapper, False, ["prek:pre-commit"]),
            ("another one", elsewhere, True, ["prek:pre-commit"] * 2),
            ("a comment", comment, True, ["prek:pre-commit", "local:pre-commit"]),
        ):
            with self.subTest(runs=label):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                self.plant("pre-commit", text)
                for arguments in (("--report",), (), ()):
                    result = self.install(*arguments)
                    self.assertEqual(
                        "already runs .pre-commit-config.yaml" in result.stderr,
                        not ours,
                        self.log.hint(),
                    )
                self.assertEqual(
                    self.hook("pre-commit.d/80-local").read_text(), text
                )
                self.assertEqual(self.hook(f"pre-commit.d/{FACET}").exists(), ours)
                self.commit()
                self.assertEqual(self.take_marks(), marks, self.log.hint())


class BridgeTests(HookFixture):
    """Agent Harbor's kept body `.agent-harbor-v0` behind the bridge."""

    def bridged(self, body: str, events: tuple[str, ...] = ("pre-commit",)) -> None:
        for event in events:
            self.plant(event, VENDORED["dispatcher"].read_text())
            self.plant(f"{event}.d/{FACET}", VENDORED["bridge"].read_text())
            self.plant(f"{event}.agent-harbor-v0", body)

    def test_a_replaced_kept_body_is_refused_on_pre_commit_and_reported_on_post_commit(
        self,
    ) -> None:
        self.bridged(foreign("pre-commit"), ("pre-commit", "post-commit"))
        result = self.commit(expect=1)
        self.assertIn("pre-commit.agent-harbor-v0", result.stderr, self.log.hint())
        self.assertIn("is not a listed agent-harbor body", result.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())
        self.run_ok(
            ["sh", "-c", "chmod 0644 .git/hooks/pre-commit"]
        )  # pre-commit off, post-commit on
        result = self.commit()
        self.assertIn("post-commit.agent-harbor-v0", result.stderr, self.log.hint())

    def test_a_replacement_keeping_prek_s_header_is_refused_and_caught(
        self,
    ) -> None:
        spoof = "#!/bin/sh\n# File generated by prek: https://github.com/j178/prek\nexit 0\n"
        self.bridged(spoof)
        refused = self.commit(expect=1)
        self.assertIn("pre-commit.agent-harbor-v0", refused.stderr, self.log.hint())
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("pre-commit.agent-harbor-v0", result.stderr, self.log.hint())
        self.assertEqual(
            self.hook("pre-commit.agent-harbor-v0").read_text(), spoof, "left in place"
        )
        report = self.install_status("--report")
        self.assertNotEqual(report.returncode, 0, self.log.hint())
        self.assertIn("pre-commit.agent-harbor-v0", report.stderr, self.log.hint())

    def test_every_k5_rendering_passes_both_checks(self) -> None:
        for template in ("current", "5024f17908"):
            with self.subTest(template=template):
                for event in EVENTS:
                    self.bridged(k5(event, template), (event,))
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )
                self.push()
                self.assertEqual(self.take_marks(), ["prek:pre-push"], self.log.hint())
                report = self.install_status("--report")
                self.assertNotIn(
                    "agent-harbor-v0 does not match", report.stderr, self.log.hint()
                )
                for event in EVENTS:
                    self.bridged(k5(event, template) + "# one more line\n", (event,))
                self.commit(expect=1)
                self.push(expect=1)
                self.assertEqual(self.take_marks(), [], self.log.hint())

    def test_an_install_declares_the_configuration_in_the_bridge(self) -> None:
        """The bridge is in place only until the facet is: it is read as the
        installer writes it."""
        self.plant("pre-commit", k5("pre-commit", "current"))
        seen = self.tmp / "bridge"
        tools = self.tmp / "tools"
        tools.mkdir()
        path = self.env()["PATH"]
        real = shutil.which("mv", path=path)
        write_executable(
            tools / "mv",
            '#!/bin/sh\nfor f; do case "$f" in *.50-agent-harbor.tmp.*) '
            f'grep -q facet-bridge "$f" && cp "$f" {shlex.quote(str(seen))} ;; esac; done\n'
            f'exec {real} "$@"\n',
        )
        self.install(PATH=f"{tools}:{path}")
        lines = seen.read_text().splitlines(keepends=True)
        self.assertEqual(lines[3], "# facet-config: .pre-commit-config.yaml\n")
        lines[3] = "# facet-config: -\n"
        self.assertEqual(
            hashlib.sha256("".join(lines).encode()).hexdigest(), BRIDGE_SHA256
        )
        self.assert_real_facet("pre-commit")


class FailedPreparationTests(HookFixture):
    def test_a_migration_that_cannot_be_prepared_changes_nothing(self) -> None:
        """One step of it fails, after others changed the prepared copy."""
        tools = self.tmp / "tools"
        tools.mkdir()
        path = self.env()["PATH"]
        for name in ("cp", "chmod", "rm"):
            write_executable(
                tools / name,
                f'#!/bin/sh\nfor f; do case "{name} $f" in $AH_TEST_FAILS) '
                f'echo "{name}: made to fail" >&2; exit 1 ;; esac; done\n'
                f'exec {shutil.which(name, path=path)} "$@"\n',
            )
        wrapper = k5("pre-commit", "current")
        adopted = '#!/bin/sh\necho user >>"$AH_TEST_MARKS"\n'
        unlisted = "#!/bin/sh\n# facet-dispatcher v1 revision 99\nexit 0\n"
        current = VENDORED["dispatcher"].read_text()
        dispatcher = "cp *.pre-commit.facet-dispatcher.tmp.*"
        facet = "cp */pre-commit.facet"
        for slot, body, mode, fails in (
            ("wrapper", wrapper, 0o755, dispatcher),
            ("adopted", adopted, 0o755, dispatcher),
            ("unlisted", unlisted, 0o755, dispatcher),
            ("wrapper", wrapper, 0o755, facet),
            ("adopted", adopted, 0o755, facet),
            ("wrapper", wrapper, 0o755, "rm */pre-commit.agent-harbor-v0"),
            ("not executable", current, 0o644, "chmod *.facet-stage.*/pre-commit"),
            ("chained", current, 0o755, "cp *.pre-commit.repro-local.tmp.*"),
        ):
            with self.subTest(slot=slot, fails=fails):
                self.plant("pre-commit", body, mode)
                if slot == "chained":
                    self.plant("pre-commit.repro-local", wrapper)
                before = self.snapshot()
                failed = self.install_status(
                    PATH=f"{tools}:{path}", AH_TEST_FAILS=fails
                )
                self.assertNotEqual(failed.returncode, 0, self.log.hint())
                self.assertIn("made to fail", failed.stderr, self.log.hint())
                self.assertIn("FAIL: pre-commit:", failed.stderr, self.log.hint())
                self.assertIn(
                    "stopped before anything was written", failed.stderr, self.log.hint()
                )
                self.assertEqual(self.snapshot(), before, self.log.hint())


class FacetConfigTests(HookFixture):
    def test_another_facet_declaring_the_configuration_keeps_ours_out(self) -> None:
        other = '#!/bin/sh\n# facet-config: .pre-commit-config.yaml\necho other:pre-commit >>"$AH_TEST_MARKS"\n'
        self.plant("pre-commit.d/50-other", other)
        result = self.install()
        self.assertFalse(self.hook(f"pre-commit.d/{FACET}").exists(), self.log.hint())
        self.assertIn("50-other", result.stderr, self.log.hint())
        self.assert_real_facet("pre-push")

    def ensure(self) -> None:
        """What Reprobuild's installer does with `50-prek`: written where no
        other real facet declares the configuration, removed where one does."""
        for event in ("pre-commit", "pre-push"):
            ours = self.hook(f"{event}.d/{FACET}")
            declares = ours.exists() and "# facet-config: .pre-commit-config.yaml" in (
                ours.read_text().split("\n")[1:4]
            )
            if declares:
                self.hook(f"{event}.d/50-prek").unlink(missing_ok=True)
            else:
                self.plant(f"{event}.d/50-prek", self.PREK_FACET)

    def test_reprobuild_s_default_facet_yields_in_either_order(self) -> None:
        ends = []
        for first, second in ((self.ensure, self.install), (self.install, self.ensure)):
            with self.subTest(first=first.__name__):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                first()
                result = second()
                if first == self.ensure:
                    self.assertIn(
                        "runs twice for now: from 50-agent-harbor and from "
                        "pre-commit.d/50-prek",
                        result.stderr,
                        self.log.hint(),
                    )
                    self.commit()
                    self.assertEqual(
                        self.take_marks(),
                        ["prek:pre-commit", "other:pre-commit"],
                        self.log.hint(),
                    )
                first()
                second()
                self.assert_real_facet("pre-commit")
                self.assertFalse(self.hook("pre-commit.d/50-prek").exists())
                self.assertNotIn("twice", self.install().stderr, self.log.hint())
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )
                ends.append(self.snapshot())
        self.assertEqual(ends[0], ends[1], self.log.hint())

    def test_the_report_names_the_double_run_only_once_it_is_there(self) -> None:
        self.ensure()
        before = self.snapshot()
        report = self.install("--report")
        self.assertIn("would write 50-agent-harbor", report.stderr, self.log.hint())
        self.assertNotIn("twice", report.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.install()
        self.assertIn(
            "twice for now", self.install("--report").stderr, self.log.hint()
        )

        self.hook("pre-commit").unlink()
        report = self.install("--report").stderr
        self.assertIn("once the facet-dispatcher is in the slot", report)
        self.assertNotIn("twice for now: from 50-agent-harbor and from pre-commit", report)

    def test_a_default_facet_the_dispatcher_refuses_is_named(self) -> None:
        for shape in ("link", "group-writable"):
            with self.subTest(shape=shape):
                self.hook("pre-commit.d/50-prek").unlink(missing_ok=True)
                if shape == "link":
                    self.plant("prek-body", self.PREK_FACET)
                    self.hook("pre-commit.d").mkdir(exist_ok=True)
                    self.hook("pre-commit.d/50-prek").symlink_to("../prek-body")
                else:
                    self.plant("pre-commit.d/50-prek", self.PREK_FACET, 0o775)
                for arguments in ((), ("--report",)):
                    result = self.install(*arguments)
                    self.assertIn(
                        "refuses pre-commit.d/50-prek", result.stderr, self.log.hint()
                    )
                    self.assertNotIn("twice", result.stderr, self.log.hint())
                self.commit(expect=1)
                self.take_marks()
                self.hook("pre-commit.d/50-prek").unlink()
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )

    def test_the_default_facet_behind_reprobuild_s_bridge(self) -> None:
        for label, chained, ours in (
            ("K5, its own", k5("pre-commit"), True),
            ("K8", k8("pre-commit"), False),
        ):
            with self.subTest(chained=label):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                self.plant("pre-commit", k1("pre-commit"))
                self.plant("pre-commit.repro-managed", k2("pre-commit"))
                self.plant("pre-commit.repro-local", chained)
                self.reprobuild()
                self.plant("pre-commit.d/50-prek", self.PREK_FACET)
                result = self.install()
                self.assertEqual(self.hook(f"pre-commit.d/{FACET}").exists(), ours)
                self.assertEqual(
                    "runs twice for now" in result.stderr, ours, self.log.hint()
                )
                self.assertTrue(self.hook("pre-commit.d/50-prek").exists())

    def test_the_wrapper_beside_reprobuild_s_default_becomes_our_facet(self) -> None:
        for legacy in (False, True):
            with self.subTest(dispatcher_at_legacy=legacy):
                self.plant("pre-commit.d/50-prek", self.PREK_FACET)
                self.plant("pre-commit", k5("pre-commit"))
                if legacy:
                    self.plant(
                        "pre-commit.legacy", VENDORED["dispatcher"].read_text()
                    )
                result = self.install()
                self.assertIn("twice for now", result.stderr, self.log.hint())
                self.assert_dispatcher("pre-commit")
                self.assert_real_facet("pre-commit")
                self.assertEqual(
                    self.hook("pre-commit.d/50-prek").read_text(), self.PREK_FACET
                )
                for name in ("pre-commit.legacy", "pre-commit.agent-harbor-v0"):
                    self.assertFalse(self.hook(name).exists(), self.log.hint())
                self.commit()
                self.assertEqual(
                    self.take_marks(),
                    ["prek:pre-commit", "other:pre-commit"],
                    self.log.hint(),
                )

    def test_another_owner_s_bridge_declaring_it_keeps_ours_out(self) -> None:
        bridge = VENDORED["bridge"].read_text()
        for line, ours in ((".pre-commit-config.yaml", False), ("-", True)):
            with self.subTest(declares=line):
                self.plant(
                    "pre-commit.d/50-prek",
                    bridge.replace("# facet-config: -\n", f"# facet-config: {line}\n", 1),
                )
                self.install()
                self.assertEqual(
                    self.hook(f"pre-commit.d/{FACET}").exists(), ours, self.log.hint()
                )

    def test_the_first_declaration_counts(self) -> None:
        ours, other = ".pre-commit-config.yaml", "other.yaml"
        for first, second in ((other, ours), (ours, other)):
            with self.subTest(first=first):
                self.plant(
                    "pre-commit.d/50-other",
                    f"#!/bin/sh\n# facet-config: {first}\n# facet-config: {second}\n",
                )
                self.install()
                self.assertEqual(
                    self.hook(f"pre-commit.d/{FACET}").exists(),
                    first == other,
                    self.log.hint(),
                )
                self.hook(f"pre-commit.d/{FACET}").unlink(missing_ok=True)

    def test_a_file_the_dispatcher_skips_is_no_other_owner(self) -> None:
        """Counted as one, it would leave the event with no check at all."""
        other = "#!/bin/sh\n# facet-config: .pre-commit-config.yaml\nexit 0\n"
        for name in ("50-prek.orig", "50-Prek", "50-prek-", "50-7prek", "50-"):
            for slot in (None, k5("pre-commit", "current")):
                with self.subTest(name=name, wrapper=slot is not None):
                    self.plant(f"pre-commit.d/{name}", other)
                    self.hook("pre-commit").unlink(missing_ok=True)
                    self.hook(f"pre-commit.d/{FACET}").unlink(missing_ok=True)
                    if slot is not None:
                        self.plant("pre-commit", slot)
                    self.install()
                    self.assert_real_facet("pre-commit")
                    self.commit()
                    self.assertEqual(
                        self.take_marks(), ["prek:pre-commit"], self.log.hint()
                    )
                    self.hook(f"pre-commit.d/{name}").unlink()

    def test_the_wrapper_stays_beside_another_owner_s_facet(self) -> None:
        """Converted, it would stay behind the bridge, which refuses the one
        it does not list, and every commit with it."""
        listed = k5("pre-commit", "current")
        unlisted = listed.replace(
            "--hook-type=pre-commit", "--config other.yaml --hook-type=pre-commit"
        )
        self.assertNotEqual(listed, unlisted)
        other = '#!/bin/sh\n# facet-config: .pre-commit-config.yaml\necho other >>"$AH_TEST_MARKS"\n'
        for body in (listed, unlisted):
            with self.subTest(listed=body == listed):
                self.plant("pre-commit.d/50-other", other)
                self.plant("pre-commit", body)
                for arguments in (("--report",), (), ()):
                    result = self.install_status(*arguments)
                    self.assertEqual(result.returncode, 0, self.log.hint())
                    self.assertIn("50-other", result.stderr, self.log.hint())
                    self.assertEqual(self.hook("pre-commit").read_text(), body)
                self.assertFalse(self.hook("pre-commit.agent-harbor-v0").exists())
                self.assertFalse(self.hook(f"pre-commit.d/{FACET}").exists())
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )
                self.hook("pre-commit").unlink()
                self.install()
                self.commit()
                self.assertEqual(self.take_marks(), ["other"], self.log.hint())

    def test_a_revision_2_bridge_to_a_framework_shim_keeps_ours_out(self) -> None:
        """Revision 2 declares nothing; its owner's name says what it runs."""
        old = (FIXTURES / "bridge-r2").read_text(encoding="utf-8")
        self.assertNotIn("# facet-config:", old)
        for text, ours in ((old, False), (old + "# one more line\n", True)):
            with self.subTest(ours=ours):
                self.plant("pre-commit.d/50-prek", text)
                self.install()
                self.assertEqual(
                    self.hook(f"pre-commit.d/{FACET}").exists(), ours, self.log.hint()
                )


class SharedHooksDirectoryTests(HookFixture):
    """A hooks directory more than one checkout runs, where the pinned
    launcher cannot be written: this fixture commits no closure rows, so the
    installer changes nothing there and says why. (LauncherInstallTests has
    the installer write the launcher.)"""

    NO_ROWS = "the closure rows are not committed"

    def add_worktree(self) -> Path:
        self.commit()
        self.take_marks()
        worktree = self.tmp / "linked"
        self.run_ok(["git", "worktree", "add", "-q", "-b", "linked", str(worktree)])
        self.copy_installer(worktree)
        write_executable(worktree / "scripts" / "nix-env.sh", STUB_NIX_ENV)
        return worktree

    def assert_refused(
        self, result: subprocess.CompletedProcess[str], worktree: Path
    ) -> None:
        for text in (
            f"installed for the work tree {self.repo} only",
            f"git runs it in {worktree}, a worktree that shares the hooks directory",
            f"Run scripts/install-git-hooks.sh in {self.repo}, with an up-to-date",
        ):
            self.assertIn(text, result.stderr, self.log.hint())
        # The main work tree's body is not run for the other worktree.
        self.assertEqual(self.take_marks(), [], self.log.hint())

    def test_reprobuild_s_default_facet_stays_where_ours_cannot_be_written(
        self,
    ) -> None:
        self.add_worktree()
        self.plant("pre-commit.d/50-prek", self.PREK_FACET)
        before = self.snapshot()
        result = self.install()
        self.assertIn(self.NO_ROWS, result.stderr, self.log.hint())
        self.assertNotIn("twice", result.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())

    def test_a_later_worktree_is_refused_on_commit_and_push(self) -> None:
        """The single-checkout body cannot check another worktree: it refuses
        there."""
        self.install()
        worktree = self.add_worktree()
        self.assert_refused(self.commit(cwd=worktree, expect=1), worktree)
        self.assert_refused(self.push(cwd=worktree, expect=1), worktree)
        # The recorded work tree still runs its checks.
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())

    def test_a_post_event_in_a_later_worktree_only_reports(self) -> None:
        """`git worktree add` exits with the status of its post-checkout."""
        config = self.repo / ".pre-commit-config.yaml"
        config.write_text(
            self.config.replace("pre-push]", "pre-push, post-checkout]"),
            encoding="utf-8",
        )
        self.run_ok(["git", "add", ".pre-commit-config.yaml"])
        self.install()
        self.commit()
        self.take_marks()
        worktree = self.tmp / "linked"
        result = self.run_cmd(
            ["git", "worktree", "add", "-q", "-b", "linked", str(worktree)]
        )
        self.assertEqual(result.returncode, 0, self.log.hint())
        self.assertIn("git hook post-checkout", result.stderr, self.log.hint())
        self.assertIn("shares the hooks directory", result.stderr, self.log.hint())
        self.assertNotIn("again", result.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())

    def test_without_committed_rows_a_later_worktree_is_left_by_the_installer(
        self,
    ) -> None:
        self.install()
        worktree = self.add_worktree()
        before = self.snapshot()
        for _ in range(2):
            result = self.install(cwd=worktree)
            self.assertEqual(self.snapshot(), before, self.log.hint())
            self.assertIn("shared", result.stderr, self.log.hint())
            self.assertIn(self.NO_ROWS, result.stderr, self.log.hint())
        self.install()
        self.assertEqual(self.snapshot(), before, "nor from the main checkout")

    def test_without_committed_rows_a_fresh_install_into_a_shared_directory_writes_nothing(
        self,
    ) -> None:
        self.add_worktree()
        before = self.snapshot()
        result = self.install()
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.assertIn("shared", result.stderr, self.log.hint())
        self.assertIn(self.NO_ROWS, result.stderr, self.log.hint())


class ChainedDispatcherTests(HookFixture):
    """Reprobuild's earlier installer moved the facet-dispatcher to
    `<event>.repro-local` behind its own dispatcher (K1): it is judged,
    repaired and given its facets there as in the slot."""

    BOTH = ["prek:pre-commit", "managed:pre-commit"]

    def assert_checked(self, cwd: Path | None = None) -> None:
        self.commit(cwd=cwd)
        self.assertEqual(self.take_marks(), self.BOTH, self.log.hint())

    def test_an_older_dispatcher_in_the_slot_is_replaced(self) -> None:
        self.install()
        self.plant("pre-commit", self.older_dispatcher())
        report = self.install("--report")
        self.assertIn("older revision", report.stderr, self.log.hint())
        self.install()
        self.assert_dispatcher("pre-commit")
        self.assertFalse(self.hook("pre-commit.d/.unlisted-dispatcher").exists())

    def test_reprobuild_after_agent_harbor_keeps_the_checks(self) -> None:
        self.install()
        self.reprobuild_v0()
        for again in (False, True):
            with self.subTest(installed_again=again):
                if again:
                    before = self.snapshot()
                    result = self.install()
                    self.assertEqual(self.snapshot(), before, self.log.hint())
                    self.assertIn(f"runs {FACET}", result.stderr, self.log.hint())
                self.assert_checked()
                self.push()
                self.assertEqual(
                    self.take_marks(),
                    ["prek:pre-push", "managed:pre-push"],
                    self.log.hint(),
                )

    def test_agent_harbor_after_reprobuild_says_its_checks_do_not_run(self) -> None:
        self.reprobuild_v0()
        before = self.snapshot()
        result = self.install()
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.assertIn("checks do not run", result.stderr, self.log.hint())
        self.commit()
        self.assertEqual(self.take_marks(), ["managed:pre-commit"], self.log.hint())

    def test_an_older_revision_is_named_then_replaced(self) -> None:
        self.install()
        for event in ("pre-commit", "pre-push"):
            self.plant(event, self.older_dispatcher())
        self.reprobuild_v0()
        refused = self.commit(expect=1)
        self.assertIn("is not an event this dispatcher serves", refused.stderr)
        self.take_marks()
        before = self.snapshot()
        report = self.install_fails("--report")
        self.assertIn("every pre-commit is refused", report.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.install()
        self.assertEqual(
            sha256(self.hook("pre-commit.repro-local")), DISPATCHER_SHA256
        )
        self.assert_checked()

    def test_revision_4_there_still_runs_and_is_replaced(self) -> None:
        """Unlike revision 3 it serves the name, so a report is no failure."""
        self.install()
        for event in ("pre-commit", "pre-push"):
            self.plant(event, self.revision_4())
        self.reprobuild_v0()
        self.commit()
        self.take_marks()
        report = self.install("--report")
        self.assertIn("would replace the older", report.stderr, self.log.hint())
        self.assertNotIn("refused", report.stderr, self.log.hint())
        self.install()
        self.assertEqual(
            sha256(self.hook("pre-commit.repro-local")), DISPATCHER_SHA256
        )
        self.assert_checked()

    def test_an_unlisted_one_is_moved_aside_and_replaced(self) -> None:
        self.install()
        spoof = self.older_dispatcher() + "exit 0\n"
        self.plant("pre-commit", spoof)
        self.reprobuild_v0()
        before = self.snapshot()
        report = self.install_fails("--report")
        self.assertIn("not listed", report.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.install()
        aside = self.hook("pre-commit.d/.unlisted-dispatcher")
        self.assertEqual(aside.read_text(), spoof, self.log.hint())
        self.assert_checked()

    def test_an_unlisted_one_in_a_shared_directory_without_a_launcher_fails(self) -> None:
        self.install()
        self.plant("pre-commit", self.older_dispatcher() + "exit 0\n")
        self.reprobuild_v0()
        self.run_ok(["git", "worktree", "add", "-q", str(self.tmp / "linked")])
        before = self.snapshot()
        for args in (("--report",), ()):
            result = self.install_fails(*args)
            self.assertIn("not listed", result.stderr, self.log.hint())
            self.assertEqual(self.snapshot(), before, self.log.hint())

    def test_a_leftover_nothing_runs_is_not_a_failure(self) -> None:
        for text in (self.older_dispatcher(), self.older_dispatcher() + "exit 0\n"):
            with self.subTest(sha256=hashlib.sha256(text.encode()).hexdigest()):
                self.install()
                self.plant("pre-commit.repro-local", text)
                before = self.snapshot()
                report = self.install("--report")
                self.assertNotIn("refused", report.stderr, self.log.hint())
                self.install()
                self.assertEqual(self.snapshot(), before, self.log.hint())

    def test_behind_a_framework_shim_it_is_judged_too(self) -> None:
        """prek's shim in the slot runs Reprobuild's dispatcher at `.legacy`."""
        for extra, word in (("", "every pre-commit is refused"), ("exit 0\n", "not listed")):
            with self.subTest(unlisted=bool(extra)):
                self.plant("pre-commit.repro-local", self.older_dispatcher() + extra)
                self.plant("pre-commit.legacy", k1("pre-commit"))
                self.plant("pre-commit", k8("pre-commit"))
                report = self.install_fails("--report")
                self.assertIn(word, report.stderr, self.log.hint())

    def test_a_listed_dispatcher_moved_aside_is_not_a_failure(self) -> None:
        """An installer that lists only an older revision moves the current one there."""
        self.install()
        current = self.hook("pre-commit").read_text()
        self.plant("pre-commit.d/.unlisted-dispatcher", current)
        self.install("--report")
        self.plant("pre-commit.d/.unlisted-dispatcher", current + "exit 0\n")
        self.install_fails("--report")

    def test_a_missing_facet_is_named_and_written(self) -> None:
        self.install()
        self.reprobuild_v0()
        self.hook(f"pre-commit.d/{FACET}").unlink()
        report = self.install("--report")
        self.assertIn(f"would write {FACET}", report.stderr, self.log.hint())
        self.install()
        self.assert_checked()

    def test_a_moved_checkout_gets_its_facet_again(self) -> None:
        self.install()
        self.reprobuild_v0()
        moved = self.tmp / "moved-checkout"
        self.repo.rename(moved)
        try:
            self.commit(cwd=moved, expect=1)
            self.take_marks()
            self.install(cwd=moved)
            self.assert_checked(cwd=moved)
        finally:
            moved.rename(self.repo)

    def test_one_that_is_not_executable_is_made_executable(self) -> None:
        self.install()
        self.reprobuild_v0()
        self.hook("pre-commit.repro-local").chmod(0o644)
        report = self.install("--report")
        self.assertIn("not executable", report.stderr, self.log.hint())
        self.install()
        self.assert_checked()

    def test_a_symbolic_link_to_one_is_named(self) -> None:
        self.install()
        self.reprobuild_v0()
        real = self.hook("pre-commit.repro-local")
        real.rename(self.hook("elsewhere"))
        real.symlink_to("elsewhere")
        result = self.install_fails()
        self.assertIn("symbolic link", result.stderr, self.log.hint())
        self.assertIn("every pre-commit is refused", result.stderr, self.log.hint())
        self.commit(expect=1)

    def test_one_for_an_event_no_longer_configured_is_replaced(self) -> None:
        self.install("--hook-type", "commit-msg")
        self.plant("commit-msg", self.older_dispatcher())
        self.reprobuild_v0(events=("commit-msg",))
        self.commit(expect=1)
        self.take_marks()
        report = self.install_fails("--report")
        self.assertIn("every commit-msg is refused", report.stderr, self.log.hint())
        self.install()
        self.commit()

    def test_a_post_event_is_not_said_to_be_refused(self) -> None:
        self.install("--hook-type", "post-commit")
        self.plant("post-commit", self.older_dispatcher())
        self.reprobuild_v0(events=("post-commit",))
        report = self.install_fails("--report")
        self.assertIn("no facet runs for post-commit", report.stderr, self.log.hint())
        self.assertNotIn("every post-commit", report.stderr, self.log.hint())

    def test_in_a_shared_directory_without_a_launcher_only_it_is_replaced(self) -> None:
        self.install()
        for event in ("pre-commit", "pre-push"):
            self.plant(event, self.older_dispatcher())
        self.reprobuild_v0()
        self.commit(expect=1)
        self.take_marks()
        self.run_ok(["git", "worktree", "add", "-q", str(self.tmp / "linked")])
        before = self.snapshot()
        report = self.install_fails("--report")
        self.assertIn("every pre-commit is refused", report.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.install()
        after = self.snapshot()
        self.assertEqual(
            {name for name in after if after[name] != before.get(name)},
            {"pre-commit.repro-local", "pre-push.repro-local"},
            self.log.hint(),
        )
        self.assert_checked()


class MovedCheckoutTests(HookFixture):
    """A facet naming another path in a checkout that is not a linked worktree."""

    def relocate(self, how: str) -> Path:
        self.commit()
        self.take_marks()
        moved = self.tmp / f"{how}-checkout"
        if how == "moved":
            self.repo.rename(moved)
        else:
            shutil.copytree(self.repo, moved, symlinks=True)
        return moved

    def test_a_moved_or_copied_main_checkout_is_refused(self) -> None:
        for how in ("moved", "copied"):
            with self.subTest(how=how):
                self.install()
                old = self.repo
                moved = self.relocate(how)
                try:
                    result = self.commit(cwd=moved, expect=1)
                    for text in (str(old), str(moved), "scripts/install-git-hooks.sh"):
                        self.assertIn(text, result.stderr, self.log.hint())
                    self.assertNotIn("warning", result.stderr, self.log.hint())
                    self.assertEqual(self.take_marks(), [], self.log.hint())
                    # Re-running the installer there records the new path.
                    self.install(cwd=moved)
                    self.commit(cwd=moved)
                    self.assertEqual(
                        self.take_marks(), ["prek:pre-commit"], self.log.hint()
                    )
                finally:
                    self.take_marks()
                    if how == "moved":
                        moved.rename(old)

    def test_a_linked_worktree_is_not_told_it_was_moved(self) -> None:
        self.install()
        self.commit()
        self.take_marks()
        worktree = self.tmp / "linked"
        self.run_ok(["git", "worktree", "add", "-q", "-b", "linked", str(worktree)])
        result = self.commit(cwd=worktree, expect=1)
        self.assertIn("pinned launcher", result.stderr, self.log.hint())
        self.assertNotIn("moved, renamed or copied", result.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())


class DispatcherPathTests(HookFixture):
    """The dispatcher's own commands never come from the work tree or the
    hooks directory; the facets get the caller's PATH."""

    COMMANDS = ("git", "find", "id", "mktemp", "cat", "rm")

    def setUp(self) -> None:
        super().setUp()
        self.install()
        self.planted_ran = self.tmp / "planted.txt"
        self.facet_path_seen = self.tmp / "facet-path.txt"
        for event in ("pre-commit", "pre-push"):
            # The dispatcher starts a facet with an interpreter argument on a
            # line of its own: one of each kind.
            for name, first in (("80-local", "#!/bin/sh"), ("81-local", "#!/bin/sh -e")):
                self.plant(
                    f"{event}.d/{name}",
                    f'{first}\nprintf "%s\\n" "$PATH" >>"{self.facet_path_seen}"\n',
                )
            # Only the dispatcher and this probe run: the other facets start
            # git themselves, through the PATH they are given.
            self.hook(f"{event}.d/{FACET}").unlink()

    def plant_commands(self, folder: Path) -> Path:
        """Stand-ins that record their run and then do the real command's work."""
        for name in self.COMMANDS:
            real = shutil.which(name)
            self.assertIsNotNone(real, name)
            write_executable(
                folder / name,
                f'#!/bin/sh\necho {name} >>"{self.planted_ran}"\nexec {real} "$@"\n',
            )
        return folder

    def run_hook(
        self, event: str, path: str, *, name: str | None = None, **extra: str
    ) -> subprocess.CompletedProcess[str]:
        """The hook as git starts it: at the top of the work tree."""
        self.facet_path_seen.unlink(missing_ok=True)
        self.planted_ran.unlink(missing_ok=True)
        return self.run_cmd([str(self.hook(name or event))], PATH=path, **extra)

    def test_a_command_in_the_checkout_is_not_run(self) -> None:
        tree = self.plant_commands(self.repo / "dev-bin")
        inside_hooks = self.plant_commands(self.hook("tools"))
        link = self.tmp / "looks-outside"
        link.symlink_to(tree)
        system = self.env()["PATH"]
        cases = {
            "in the work tree": str(tree),
            "in the hooks directory": str(inside_hooks),
            "through a link": str(link),
            "through dots": f"{self.bin}/../repo/dev-bin",
            "relative": "dev-bin",
        }
        for label, entry in cases.items():
            for event in ("pre-commit", "pre-push"):
                with self.subTest(entry=label, event=event):
                    path = f"{entry}:{system}"
                    result = self.run_hook(event, path)
                    self.assertEqual(result.returncode, 0, self.log.hint())
                    self.assertFalse(self.planted_ran.exists(), self.log.hint())
                    self.assertEqual(
                        self.facet_path_seen.read_text(), f"{path}\n" * 2, self.log.hint()
                    )

    def test_revision_4_runs_it(self) -> None:
        """The control: the same stand-ins do run under revision 4."""
        tree = self.plant_commands(self.repo / "dev-bin")
        self.plant("pre-push", self.revision_4())
        result = self.run_hook("pre-push", f"{tree}:{self.env()['PATH']}")
        self.assertEqual(result.returncode, 0, self.log.hint())
        ran = set(self.planted_ran.read_text().split())
        self.assertLessEqual({"git", "find", "id", "mktemp"}, ran, self.log.hint())

    def test_the_current_folder_is_not_searched(self) -> None:
        """An empty entry means the current folder, which is the work tree."""
        self.plant_commands(self.repo)
        for path in (f":{self.env()['PATH']}", f"{self.env()['PATH']}:"):
            with self.subTest(path=path[:1] or "end"):
                result = self.run_hook("pre-commit", path)
                self.assertEqual(result.returncode, 0, self.log.hint())
                self.assertFalse(self.planted_ran.exists(), self.log.hint())

    def test_with_nothing_left_it_refuses_and_runs_nothing(self) -> None:
        tree = self.plant_commands(self.repo / "dev-bin")
        for path in (str(tree), "", "dev-bin"):
            with self.subTest(path=path):
                result = self.run_hook("pre-commit", path)
                self.assertEqual(result.returncode, 1, self.log.hint())
                self.assertIn("PATH names no directory outside", result.stderr)
                self.assertFalse(self.planted_ran.exists(), self.log.hint())
                self.assertFalse(self.facet_path_seen.exists(), self.log.hint())

    def test_a_push_from_outside_a_configured_work_tree(self) -> None:
        """With core.worktree (every submodule has it) git starts the hook
        where it was called, not at the top. The push goes on; it is refused
        only when PATH names a folder inside the work tree git names."""
        self.run_ok(["git", "config", "core.worktree", str(self.repo)])
        no_hooks = self.tmp / "no-hooks"
        no_hooks.mkdir()
        self.run_ok(["git", "-c", f"core.hooksPath={no_hooks}", "commit", "-q",
                     "--allow-empty", "-m", "x"])
        remote = self.tmp / "remote.git"
        self.run_ok(["git", "init", "-q", "--bare", str(remote)])
        git_dir = str(self.repo / ".git")
        push = ["push", "-q", f"file://{remote}"]
        for n, (command, cwd) in enumerate((
            (["git", *push], self.repo / ".git"),
            (["git", f"--git-dir={git_dir}", *push], self.tmp),
            (["git", f"--git-dir={git_dir}", f"--work-tree={self.repo}", *push], self.tmp),
        )):
            with self.subTest(command=command[1], cwd=cwd.name, n=n):
                self.facet_path_seen.unlink(missing_ok=True)
                self.run_ok([*command, f"HEAD:refs/heads/b{n}"], cwd=cwd)
                self.assertTrue(self.facet_path_seen.exists(), self.log.hint())
        tree = self.plant_commands(self.repo / "dev-bin")
        path = f"{tree}:{self.env()['PATH']}"
        self.facet_path_seen.unlink(missing_ok=True)
        elsewhere = self.tmp / "elsewhere"
        elsewhere.mkdir()
        refused = self.run_cmd(
            ["git", f"--git-dir={git_dir}", *push, "HEAD:refs/heads/no"], cwd=elsewhere, PATH=path
        )
        self.assertNotEqual(refused.returncode, 0, self.log.hint())
        self.assertIn("inside the work tree", refused.stderr, self.log.hint())
        self.assertFalse(self.facet_path_seen.exists(), self.log.hint())
        # Named in GIT_WORK_TREE, the tree is known before any command runs.
        self.planted_ran.unlink(missing_ok=True)
        result = self.run_cmd(
            [str(self.hook("pre-commit"))], cwd=elsewhere, PATH=path,
            GIT_DIR=git_dir, GIT_WORK_TREE=str(self.repo),
        )
        self.assertEqual(result.returncode, 0, self.log.hint())
        self.assertFalse(self.planted_ran.exists(), self.log.hint())

    def test_another_spelling_of_the_work_tree(self) -> None:
        """Where names ignore case (macOS), the checkout entered under
        another spelling commits, and its tools are still left out."""
        other = self.tmp / "REPO"
        if not other.exists():
            self.skipTest("this file system tells upper and lower case apart")
        self.plant_commands(self.repo / "dev-bin")
        git, system = shutil.which("git"), self.env()["PATH"]
        for shell in ("sh", "bash", "dash"):
            if not shutil.which(shell):
                continue
            for cwd, tools in ((other, self.repo / "DEV-BIN"), (self.repo, other / "dev-bin")):
                for command in (f"{shell} .git/hooks/pre-commit",
                                f"{git} commit -q --allow-empty -m x"):
                    with self.subTest(shell=shell, cwd=cwd.name, command=command.split()[0]):
                        self.facet_path_seen.unlink(missing_ok=True)
                        self.run_ok(
                            [shell, "-c", f'cd "{cwd}" && {command}'],
                            cwd=self.tmp, PATH=f"{tools}:{system}",
                        )
                        self.assertTrue(self.facet_path_seen.exists(), self.log.hint())
                        # git itself starts no command of PATH here.
                        self.assertFalse(self.planted_ran.exists(), self.log.hint())

    def test_an_exported_cd_function_does_not_stop_a_commit(self) -> None:
        """bash as sh imports a caller's functions: a `cd` that prints must
        neither end up in a path nor keep the hook running."""
        bash = shutil.which("bash")
        self.assertIsNotNone(bash)
        result = subprocess.run(
            [bash, "-c", 'cd() { builtin cd "$@" && echo "now in $PWD"; }; '
             "pwd() { echo elsewhere; }; export -f cd pwd; "
             'exec "$0" "$1"', bash, str(self.hook("pre-commit"))],
            cwd=self.repo, env=self.env(), stdin=subprocess.DEVNULL,
            capture_output=True, text=True, timeout=60, check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.facet_path_seen.exists(), result.stderr)

    def test_with_nothing_left_a_post_event_only_reports(self) -> None:
        self.plant_commands(self.repo / "dev-bin")
        self.plant("post-commit", self.hook("pre-commit").read_text(encoding="utf-8"))
        self.plant("post-commit.d/80-local", f'#!/bin/sh\n: >"{self.facet_path_seen}"\n')
        self.facet_path_seen.unlink(missing_ok=True)
        shell = shutil.which("bash")
        result = self.run_cmd([shell, str(self.hook("post-commit"))], PATH="dev-bin")
        self.assertEqual(result.returncode, 0, self.log.hint())
        self.assertIn("no facet is run", result.stderr, self.log.hint())
        self.assertFalse(self.facet_path_seen.exists(), self.log.hint())

    def test_under_dash_too(self) -> None:
        dash = shutil.which("dash")
        if not dash:
            self.skipTest("no dash on PATH")
        tree = self.plant_commands(self.repo / "dev-bin")
        path = f"{tree}:{self.env()['PATH']}"
        self.run_ok([dash, str(self.hook("pre-push"))], PATH=path)
        self.assertFalse(self.planted_ran.exists(), self.log.hint())
        self.assertEqual(self.facet_path_seen.read_text(), f"{path}\n" * 2)
        self.hook(".facets.journal").write_text(
            "# facet-journal v1 x run \\033[2J\\c now\n", encoding="utf-8"
        )
        refused = self.run_cmd([dash, str(self.hook("pre-push"))])
        self.assertEqual(refused.returncode, 1, self.log.hint())
        self.assertIn("run \\033[2J\\c now", refused.stderr, self.log.hint())

    def test_commits_from_every_place_git_allows_still_run_the_facets(self) -> None:
        """From a subdirectory, a linked worktree, another directory (-C, and
        --git-dir with a relative --work-tree), and with CDPATH set."""
        sub = self.repo / "sub"
        sub.mkdir()
        # `cd` looks here first for a relative folder: no facet in it.
        decoy = self.tmp / "decoy"
        (decoy / ".git" / "hooks" / "pre-commit.d").mkdir(parents=True)
        linked = self.tmp / "linked tree"
        no_hooks = self.tmp / "no-hooks"
        no_hooks.mkdir()
        off = ["-c", f"core.hooksPath={no_hooks}"]
        self.run_ok(["git", *off, "commit", "-q", "--allow-empty", "-m", "base"])
        self.run_ok(["git", *off, "worktree", "add", "-q", str(linked), "-b", "linked"])
        commit = ["commit", "-q", "--allow-empty", "-m", "x"]
        for label, command, cwd, extra in (
            ("subdirectory", ["git", *commit], sub, {}),
            ("linked worktree", ["git", *commit], linked, {}),
            ("-C", ["git", "-C", "repo", *commit], self.tmp, {}),
            ("--work-tree", ["git", "--git-dir=repo/.git", "--work-tree=repo", *commit],
             self.tmp, {}),
            ("CDPATH", ["git", *commit], self.repo, {"CDPATH": str(decoy)}),
            ("CDPATH with .", ["git", *commit], self.repo, {"CDPATH": f".:{decoy}"}),
        ):
            with self.subTest(place=label):
                self.facet_path_seen.unlink(missing_ok=True)
                self.run_ok(command, cwd=cwd, **extra)
                self.assertTrue(self.facet_path_seen.exists(), self.log.hint())


class DispatcherJournalTests(HookFixture):
    """While an installer's journal is open, no facet runs."""

    def test_an_open_journal_refuses_a_commit_and_only_reports_after_one(self) -> None:
        self.install()
        for event in ("pre-commit", "post-commit"):
            slot = self.hook(event)
            if not slot.exists():
                self.plant(event, self.hook("pre-commit").read_text())
            self.plant(
                f"{event}.d/80-local",
                f'#!/bin/sh\necho ran:{event} >>"$AH_TEST_MARKS"\n',
            )
        journal = self.hook(".facets.journal")
        named = "# facet-journal v1 reprobuild repro hooks ensure --resume\n"
        for label, text, words in (
            ("named", named, "reprobuild repro hooks ensure --resume"),
            ("no first line", "", "does not say which installer"),
            ("escape codes", "# facet-journal v1 x \x1b[2J\x07run\n", "not printable"),
        ):
            with self.subTest(journal=label):
                journal.write_text(text, encoding="utf-8")
                before = self.snapshot()
                refused = self.commit(expect=1)
                self.assertIn(words, refused.stderr, self.log.hint())
                self.assertNotIn("\x1b", refused.stderr, self.log.hint())
                self.assertIn(str(journal.name), refused.stderr, self.log.hint())
                post = self.run_cmd([str(self.hook("post-commit"))])
                self.assertEqual(post.returncode, 0, self.log.hint())
                self.assertIn(words, post.stderr, self.log.hint())
                self.assertEqual(self.take_marks(), [], self.log.hint())
                self.assertEqual(self.snapshot(), before, self.log.hint())
        journal.unlink()
        journal.symlink_to("gone")
        self.commit(expect=1)
        # Before every other check: a slot that is a link, no `.d`, re-entry.
        self.hook("pre-merge-commit").symlink_to(self.hook("pre-commit"))
        self.plant("pre-rebase", self.hook("pre-commit").read_text())
        for event, extra in (
            ("pre-merge-commit", {}),
            ("pre-rebase", {}),
            ("pre-commit", {"FACET_DISPATCHER": f"v1:{self.hooks}:pre-commit"}),
        ):
            with self.subTest(first=event):
                result = self.run_cmd([str(self.hook(event))], **extra)
                self.assertEqual(result.returncode, 1, self.log.hint())
                self.assertIn("was interrupted", result.stderr, self.log.hint())
        self.hook("pre-merge-commit").unlink()
        self.hook("pre-rebase").unlink()
        journal.unlink()
        self.commit()
        self.assertIn("ran:pre-commit", self.take_marks(), self.log.hint())


class DispatcherModeTests(HookFixture):
    """A current dispatcher git would not run: its execute bit is clear."""

    def test_a_non_executable_current_dispatcher_is_made_executable(self) -> None:
        self.install()
        slot = self.hook("pre-commit")
        slot.chmod(0o644)
        report = self.install("--report")
        self.assertEqual(
            stat.S_IMODE(slot.stat().st_mode), 0o644, "report writes nothing"
        )
        self.assertIn("not executable", report.stderr, self.log.hint())
        self.install()
        self.assertEqual(stat.S_IMODE(slot.stat().st_mode), 0o755, self.log.hint())
        self.assertEqual(sha256(slot), DISPATCHER_SHA256, self.log.hint())
        self.take_marks()
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())


class RefusalTests(HookFixture):
    """The layouts the installer refuses, writing nothing."""

    def assert_refused(
        self, result: subprocess.CompletedProcess[str], before: dict, *words: str
    ) -> None:
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertEqual(self.snapshot(), before, f"a refusal wrote; {self.log.hint()}")
        for word in words:
            self.assertIn(word, result.stderr, self.log.hint())
        self.assertFalse(
            self.hook(".facets.lock").exists(), "the lock is released after a refusal"
        )

    def test_a_hooks_path_outside_the_local_scope_is_refused(self) -> None:
        elsewhere = f"{self.tmp}/elsewhere"
        system = self.tmp / "system-gitconfig"
        system.write_text(f"[core]\n\thooksPath = {elsewhere}\n")
        global_config = Path(self.env()["GIT_CONFIG_GLOBAL"])
        base = global_config.read_text()
        cases = {
            "global": {},
            "system": {"GIT_CONFIG_NOSYSTEM": "0", "GIT_CONFIG_SYSTEM": str(system)},
            "command": {
                "GIT_CONFIG_COUNT": "1",
                "GIT_CONFIG_KEY_0": "core.hooksPath",
                "GIT_CONFIG_VALUE_0": elsewhere,
            },
        }
        for scope, extra in cases.items():
            with self.subTest(scope=scope):
                if scope == "global":
                    global_config.write_text(
                        base + f"[core]\n\thooksPath = {elsewhere}\n"
                    )
                before = self.snapshot()
                try:
                    result = self.install_status(**extra)
                finally:
                    global_config.write_text(base)
                self.assert_refused(result, before, "core.hooksPath", scope)
                self.assertFalse(
                    Path(elsewhere).exists(), "nothing is written there either"
                )

    def test_a_worktree_scoped_hooks_path_is_refused(self) -> None:
        self.run_ok(["git", "config", "extensions.worktreeConfig", "true"])
        self.run_ok(["git", "config", "--worktree", "core.hooksPath", str(self.hooks)])
        before = self.snapshot()
        self.assert_refused(self.install_status(), before, "core.hooksPath", "worktree")

    def test_a_hooks_directory_in_the_work_tree_is_refused(self) -> None:
        self.run_ok(["git", "config", "core.hooksPath", ".githooks"])
        (self.repo / ".githooks").mkdir()
        before = self.snapshot(self.repo / ".githooks")
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertEqual(
            self.snapshot(self.repo / ".githooks"), before, self.log.hint()
        )
        self.assertIn("work tree", result.stderr, self.log.hint())

    def test_a_hooks_directory_outside_the_git_directory_is_refused(self) -> None:
        outside = self.tmp / "outside-hooks"
        outside.mkdir()
        self.run_ok(["git", "config", "core.hooksPath", str(outside)])
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertEqual(list(outside.iterdir()), [], self.log.hint())

    def test_a_symbolic_link_hooks_directory_is_refused(self) -> None:
        real = self.repo / ".git" / "real-hooks"
        shutil.rmtree(self.hooks)
        real.mkdir()
        self.hooks.symlink_to(real)
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertEqual(list(real.iterdir()), [], self.log.hint())
        self.assertIn("symbolic link", result.stderr, self.log.hint())

    def test_an_unresolvable_hooks_directory_is_refused(self) -> None:
        self.run_ok(
            [
                "git",
                "config",
                "core.hooksPath",
                str(self.repo / ".git" / "no" / "such" / "hooks"),
            ]
        )
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertFalse((self.repo / ".git" / "no").exists(), self.log.hint())

    def test_per_event_refusals_leave_the_other_events_installed(self) -> None:
        cases = {
            "a symbolic-link slot": lambda: self.hook("pre-commit").symlink_to(
                self.tmp / "mine"
            ),
            "a symbolic-link .d": lambda: self.hook("pre-commit.d").symlink_to(
                self.tmp
            ),
            "a group-writable .d": lambda: (
                self.hook("pre-commit.d").mkdir(),
                self.hook("pre-commit.d").chmod(0o775),
            ),
        }
        for label, make in cases.items():
            with self.subTest(case=label):
                for path in list(self.hooks.glob("pre-*")):
                    if path.is_symlink() or path.is_file():
                        path.unlink()
                    else:
                        shutil.rmtree(path)
                make()
                result = self.install_status()
                self.assertNotEqual(result.returncode, 0, self.log.hint())
                self.assertIn("pre-commit", result.stderr, self.log.hint())
                self.assertFalse(
                    (self.hooks / "pre-commit.d" / FACET).exists(), self.log.hint()
                )
                self.assert_dispatcher("pre-push")
                self.assert_real_facet("pre-push")

    def test_the_recipe_leaves_every_hooks_path_setting_in_place(self) -> None:
        justfile = (ROOT / "Justfile").read_text(encoding="utf-8")
        recipe = justfile.split("\nreinstall-pre-commit-hooks:\n", 1)[1].split(
            "\n\n", 1
        )[0]
        self.assertIn("./scripts/install-git-hooks.sh", recipe)
        self.assertNotIn("core.hooksPath", recipe)


class ConfigHookTests(HookFixture):
    """Mode A is off: nothing registers, and a registration changes nothing."""

    def test_its_own_earlier_registration_is_removed_and_nothing_registered(
        self,
    ) -> None:
        facets = self.repo / ".git" / "facets"
        facets.mkdir()
        (facets / "agent-harbor.gitconfig").write_text(
            '[hook "agent-harbor-pre-commit"]\n\tcommand = true\n'
        )
        self.run_ok(
            [
                "git",
                "config",
                "--add",
                "include.path",
                str(facets / "agent-harbor.gitconfig"),
            ]
        )
        self.run_ok(["git", "config", "hook.agent-harbor-pre-push.command", "true"])
        self.run_ok(["git", "config", "hook.other-pre-commit.command", "true"])
        self.install()
        self.assertFalse((facets / "agent-harbor.gitconfig").exists(), self.log.hint())
        names = self.run_ok(
            ["git", "config", "--local", "--name-only", "--list"]
        ).stdout.splitlines()
        self.assertNotIn("include.path", names, self.log.hint())
        self.assertFalse(
            [n for n in names if n.startswith("hook.agent-harbor-")], self.log.hint()
        )
        self.assertIn(
            "hook.other-pre-commit.command",
            names,
            "another owner's registration is not ours",
        )

    def test_a_registration_in_any_scope_changes_nothing(self) -> None:
        self.install()
        self.commit(
            GIT_CONFIG_COUNT="2",
            GIT_CONFIG_KEY_0="hook.agent-harbor-pre-commit.command",
            GIT_CONFIG_VALUE_0="true",
            GIT_CONFIG_KEY_1="hook.agent-harbor-pre-commit.event",
            GIT_CONFIG_VALUE_1="pre-commit",
        )
        self.assertEqual(
            self.take_marks(), ["prek:pre-commit"], "the dispatcher skips nothing"
        )


class LockTests(HookFixture):
    """The shared lock `H/.facets.lock`."""

    def test_the_lock_is_released_after_an_error(self) -> None:
        result = self.install_status(AH_TEST_PREK_INSTALL_STATUS="2")
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertFalse(self.hook(".facets.lock").exists(), self.log.hint())

    def test_a_held_lock_times_out_naming_its_holder(self) -> None:
        self.hooks.mkdir(exist_ok=True)
        lock = self.hook(".facets.lock")
        lock.mkdir()
        (lock / "owner").write_text(f"reprobuild {os.getpid()} 2026-12-24T00:00:00Z\n")
        before = self.snapshot()
        result = self.install_status(AH_GIT_HOOKS_LOCK_TIMEOUT="1")
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn(f"reprobuild {os.getpid()}", result.stderr, self.log.hint())
        self.assertEqual(self.snapshot(), before, self.log.hint())

    def test_a_stale_lock_is_taken_over_and_named(self) -> None:
        self.hooks.mkdir(exist_ok=True)
        lock = self.hook(".facets.lock")
        lock.mkdir()
        owner = lock / "owner"
        owner.write_text(f"reprobuild {dead_pid()} 2026-12-24T00:00:00Z\n")
        old = time.time() - 11 * 60
        os.utime(owner, (old, old))
        result = self.install(AH_GIT_HOOKS_LOCK_TIMEOUT="5")
        self.assertIn("stale", result.stderr, self.log.hint())
        self.assert_real_facet("pre-commit")

    def test_a_live_but_old_holder_is_not_taken_over(self) -> None:
        self.hooks.mkdir(exist_ok=True)
        lock = self.hook(".facets.lock")
        lock.mkdir()
        owner = lock / "owner"
        owner.write_text(f"reprobuild {os.getpid()} 2026-12-24T00:00:00Z\n")
        old = time.time() - 11 * 60
        os.utime(owner, (old, old))
        result = self.install_status(AH_GIT_HOOKS_LOCK_TIMEOUT="1")
        self.assertNotEqual(result.returncode, 0, self.log.hint())

    def test_the_earlier_private_lock_is_not_taken(self) -> None:
        lock_d = self.repo / ".git" / "ah-install-git-hooks.lock.d"
        lock_d.mkdir()
        (lock_d / "pid").write_text(f"{os.getpid()}\n")
        self.install(AH_GIT_HOOKS_LOCK_TIMEOUT="1")
        self.assertTrue(lock_d.exists(), "a live holder's lock is not removed")
        self.assert_real_facet("pre-commit")

    def test_two_installers_at_once_overwrite_nothing(self) -> None:
        script = self.tmp / "stub-reprobuild.py"
        script.write_text(stub_reprobuild(), encoding="utf-8")
        for round_ in range(3):
            with self.subTest(round=round_):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                self.plant("pre-commit", foreign("pre-commit"))
                env = self.env()
                procs = [
                    subprocess.Popen(
                        [str(self.repo / "scripts" / "install-git-hooks.sh")],
                        cwd=self.repo,
                        env=env,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    ),
                    subprocess.Popen(
                        [sys.executable, str(script), str(ROOT / "scripts" / "hooks")],
                        cwd=self.repo,
                        env=env,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.PIPE,
                        text=True,
                    ),
                ]
                for proc in procs:
                    out, err = proc.communicate(timeout=COMMAND_BOUND_SECONDS)
                    self.log.write(f"[exit {proc.returncode}]\n{out}{err}")
                    self.assertEqual(proc.returncode, 0, self.log.hint())
                self.assertEqual(
                    self.hook("pre-commit.d/80-local").read_text(),
                    foreign("pre-commit"),
                )
                self.assertFalse(
                    self.hook("pre-commit.d/81-local").exists(), self.log.hint()
                )
                self.assert_dispatcher("pre-commit")
                self.assert_real_facet("pre-commit")
                leftovers = [
                    p.name
                    for p in self.hooks.rglob("*")
                    if ".tmp." in p.name or p.name == ".facets.lock"
                ]
                self.assertEqual(leftovers, [], self.log.hint())


class JournalTests(HookFixture):
    """The journal `H/.facets.journal` and the stage beside the hooks directory."""

    def setUp(self) -> None:
        super().setUp()
        self.journal = self.hook(".facets.journal")
        self.new_hooks()

    def stages(self) -> list[Path]:
        return sorted(self.hooks.parent.glob(f"{self.hooks.name}.facet-stage.*"))

    def new_hooks(self) -> None:
        shutil.rmtree(self.hooks, ignore_errors=True)
        self.hooks.mkdir()
        self.plant("pre-commit", foreign("pre-commit"))

    def stub_tools(self, body: str, *names: str) -> str:
        """A PATH on which each tool runs `body` first, with H in $H."""
        tools = self.tmp / f"tools-{'-'.join(names)}"
        tools.mkdir(exist_ok=True)
        path = self.env()["PATH"]
        for name in names:
            real = shutil.which(name, path=path)
            assert real, name
            write_executable(
                tools / name,
                f"#!/bin/sh\nH={shlex.quote(str(self.hooks))}\n{body}\n"
                f'exec {shlex.quote(real)} "$@"\n',
            )
        return f"{tools}:{path}"

    def files(self) -> dict[str, tuple[bytes, int]]:
        return {
            str(p.relative_to(self.hooks)): (p.read_bytes(), p.stat().st_mode & 0o777)
            for p in self.hooks.rglob("*")
            if p.is_file() and ".facets.lock" not in str(p)
        }

    def kill_at(self, step: int) -> bool:
        """Install, killed before its `step`-th change in H once the files are
        being put in place; whether it got that far."""
        count = self.tmp / "count"
        count.write_text(str(step))
        path = self.stub_tools(
            'case "$*" in *"$H/.facets.lock"*) ;; *" $H/"*)\n'
            f"n=$(cat {shlex.quote(str(count))}); echo $((n - 1)) > {shlex.quote(str(count))}\n"
            '[ "$n" != 0 ] || { kill -9 $PPID; exit 1; } ;; esac',
            "mv",
            "rm",
            "mkdir",
        )
        result = self.install_status(PATH=path)
        killed = int(count.read_text()) < 0
        self.assertEqual(result.returncode == 0, not killed, self.log.hint())
        return killed

    def interrupt(self) -> None:
        """An install killed with its journal open, before its first change."""
        path = self.stub_tools(
            '[ ! -e "$H/.facets.journal" ] || { kill -9 $PPID; exit 1; }', "mv"
        )
        self.assertNotEqual(self.install_status(PATH=path).returncode, 0)
        self.assertTrue(self.journal.exists(), self.log.hint())

    def test_an_install_killed_at_any_step_is_finished_by_the_next(self) -> None:
        self.install()
        wanted = self.files()
        self.assertEqual(
            wanted["pre-commit.d/80-local"][0].decode(), foreign("pre-commit")
        )
        self.assertEqual(self.stages(), [], self.log.hint())
        journals = 0
        for step in range(40):
            with self.subTest(step=step):
                self.new_hooks()
                if not self.kill_at(step):
                    break
                journals += self.journal.exists()
                self.install(AH_GIT_HOOKS_LOCK_TIMEOUT="5")
                self.assertEqual(self.files(), wanted, self.log.hint())
                self.assertEqual(self.stages(), [], self.log.hint())
        else:
            self.fail("every step was killed: the count is wrong")
        self.assertGreaterEqual(journals, 4, self.log.hint())

    def test_another_writer_s_open_journal_stops_the_install(self) -> None:
        self.journal.write_text(
            "# facet-journal v1 reprobuild repro hooks ensure\n"
            f"pre-commit - {'0' * 64}\n"
        )
        before = self.files()
        for arguments in ((), ("--report",)):
            result = self.install_status(*arguments)
            self.assertNotEqual(result.returncode, 0, self.log.hint())
            self.assertIn(str(self.journal), result.stderr, self.log.hint())
            self.assertIn("repro hooks ensure", result.stderr, self.log.hint())
            self.assertEqual(self.files(), before, self.log.hint())

    def test_a_file_changed_after_the_interruption_is_kept(self) -> None:
        self.interrupt()
        rows = [
            line.split(" ") for line in self.journal.read_text().splitlines()[1:]
        ]
        self.assertIn("pre-commit", [row[0] for row in rows])
        self.hook("pre-commit").write_text("#!/bin/sh\n# someone's\n")
        before = self.files()
        result = self.install_status(AH_GIT_HOOKS_LOCK_TIMEOUT="5")
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn(str(self.hook("pre-commit")), result.stderr, self.log.hint())
        self.assertEqual(self.files(), before, self.log.hint())
        self.assertEqual(len(self.stages()), 1, self.log.hint())
        self.assertIn(
            str(self.stages()[0] / "pre-commit"), result.stderr, self.log.hint()
        )

    def test_a_change_made_while_the_install_was_prepared_is_kept(self) -> None:
        path = self.stub_tools(
            'case "$*" in *facet-dispatcher-v1.sh*) echo late > "$H/late" ;; esac',
            "cp",
        )
        before = self.files()
        result = self.install_status(PATH=path)
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("nothing was written", result.stderr, self.log.hint())
        self.assertEqual(
            {k: v for k, v in self.files().items() if k != "late"}, before
        )
        self.assertEqual(self.hook("late").read_text(), "late\n")
        self.assertEqual(self.stages(), [], self.log.hint())
        self.install()
        self.assertEqual(self.hook("late").read_text(), "late\n")

    def test_an_edit_before_the_journal_is_kept_and_nothing_written(self) -> None:
        path = self.stub_tools(
            'case "$*" in *" $H/.facets.journal.tmp."*) echo "# edited" >> "$H/pre-commit" ;; esac',
            "cp",
        )
        result = self.install_status(PATH=path)
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("nothing was written", result.stderr, self.log.hint())
        edited = foreign("pre-commit") + "# edited\n"
        self.assertEqual(self.hook("pre-commit").read_text(), edited)
        self.assertFalse(self.journal.exists(), self.log.hint())
        self.assertEqual(self.stages(), [], self.log.hint())
        self.install()
        self.assertEqual(self.hook("pre-commit.d/80-local").read_text(), edited)

    def test_an_edit_as_the_journal_lands_outlives_the_next_install(self) -> None:
        for stop in ("", "; kill -9 $PPID; exit 1"):
            with self.subTest(stop=stop):
                self.new_hooks()
                path = self.stub_tools(
                    'case "$*" in *" $H/.facets.journal") '
                    f'echo "# edited" >> "$H/pre-commit"{stop} ;; esac',
                    "mv",
                )
                self.assertNotEqual(self.install_status(PATH=path).returncode, 0)
                self.install_status(AH_GIT_HOOKS_LOCK_TIMEOUT="5")
                kept = [
                    p.read_text(errors="replace")
                    for p in self.hooks.rglob("*")
                    if p.is_file()
                ]
                self.assertIn(
                    foreign("pre-commit") + "# edited\n", kept, self.log.hint()
                )
                for stage in self.stages():
                    shutil.rmtree(stage)

    def test_an_install_stopped_in_the_middle_names_the_journal(self) -> None:
        path = self.stub_tools(
            '[ ! -e "$H/.facets.journal" ] || { kill -TERM $PPID; exit 1; }', "mv"
        )
        result = self.install_status(PATH=path)
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn(f"{self.journal} is open", result.stderr, self.log.hint())
        self.assertIn("To finish: cd ", result.stderr, self.log.hint())
        self.install()
        self.assert_real_facet("pre-commit")

    def test_a_change_made_while_files_are_put_in_place_is_kept(self) -> None:
        # Each edit comes after the file's new content was copied beside it.
        for name, temporary in (
            ("pre-commit", "/.pre-commit.tmp."),
            ("pre-commit.d/80-local", "/.80-local.tmp."),
        ):
            with self.subTest(changed=name):
                self.new_hooks()
                path = self.stub_tools(
                    f'[ ! -e "$H/.facets.journal" ] || case "$*" in *{temporary}*) '
                    f'echo "# edited" >> "$H/{name}" ;; esac',
                    "cp",
                )
                result = self.install_status(PATH=path)
                self.assertNotEqual(result.returncode, 0, self.log.hint())
                self.assertIn(
                    f"{self.hook(name)} is in neither", result.stderr, self.log.hint()
                )
                self.assertTrue(
                    self.hook(name).read_text().endswith("# edited\n"),
                    self.log.hint(),
                )
                self.assertIn(
                    foreign("pre-commit"), self.hook("pre-commit").read_text()
                )
                shutil.rmtree(self.stages()[0])

    def test_a_file_missing_from_the_stage_is_never_removed(self) -> None:
        self.plant("pre-rebase", foreign("pre-rebase"))
        self.interrupt()
        [stage] = self.stages()
        (stage / "pre-rebase").unlink()
        (stage / "pre-commit").unlink()
        # The killed install's temporary is cleaned up, and nothing else.
        before = {k: v for k, v in self.files().items() if ".tmp." not in k}
        result = self.install_status()
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("is gone", result.stderr, self.log.hint())
        self.assertEqual(self.files(), before, self.log.hint())

    def test_after_an_interruption_the_next_commit_names_the_command(self) -> None:
        self.install()
        self.commit()
        self.take_marks()
        # Something for the next install to write.
        facet = self.hook("pre-commit.d/50-agent-harbor")
        facet.write_text(facet.read_text() + "# older\n")
        self.interrupt()
        command = self.journal.read_text().splitlines()[0].split(" agent-harbor ", 1)[1]
        refused = self.commit(expect=1)
        self.assertIn(command, refused.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())
        self.run_ok(["bash", "-c", command], cwd=Path("/"), env=self.env())
        self.commit()
        self.assertEqual(len(self.prek_calls()), 2, self.log.hint())
        self.assertEqual(
            self.take_marks(), ["prek:pre-commit", "local:pre-commit"], self.log.hint()
        )

    def test_a_stage_that_loses_files_during_the_apply_removes_nothing(self) -> None:
        self.plant("pre-rebase", foreign("pre-rebase"))
        path = self.stub_tools(
            '[ ! -e "$H/.facets.journal" ] || case "$*" in *".50-agent-harbor.tmp."*) '
            'rm -f "$H".facet-stage.*/pre-rebase "$H".facet-stage.*/pre-commit ;; esac',
            "cp",
        )
        result = self.install_status(PATH=path)
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("is gone from", result.stderr, self.log.hint())
        for event in ("pre-rebase", "pre-commit"):
            self.assertEqual(self.hook(event).read_text(), foreign(event))

    def test_the_journal_s_command_finishes_the_install_from_anywhere(self) -> None:
        self.interrupt()
        line = self.journal.read_text().splitlines()[0]
        command = line.removeprefix("# facet-journal v1 agent-harbor ")
        self.assertNotEqual(command, line)
        self.run_ok(["bash", "-c", command], cwd=Path("/"), env=self.env())
        self.assertFalse(self.journal.exists(), self.log.hint())
        self.assert_real_facet("pre-commit")
        self.assertEqual(
            self.hook("pre-commit.d/80-local").read_text(), foreign("pre-commit")
        )

    def test_an_install_stopped_while_it_prepares_says_nothing_was_written(
        self,
    ) -> None:
        before = self.files()
        path = self.stub_tools(
            'case "$*" in *facet-dispatcher-v1.sh*) kill -TERM $PPID; exit 1 ;; esac',
            "cp",
        )
        result = self.install_status(PATH=path)
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn(
            f"before anything was written into {self.hooks}:",
            result.stderr,
            self.log.hint(),
        )
        self.assertEqual(self.files(), before, self.log.hint())
        self.assertEqual(self.stages(), [], self.log.hint())


class WriterLockTests(unittest.TestCase):
    """The lock's record rules, on scripts/hooks/facet-writer-lib.sh itself."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="facet-writer-"))
        self.addCleanup(shutil.rmtree, self.tmp)
        self.hooks = self.tmp / "hooks"
        self.hooks.mkdir()
        self.lock = self.hooks / ".facets.lock"

    def writer(self, body: str, **extra: str) -> list[str]:
        """Bash with the library sourced and the hooks directory in $1."""
        return [
            "env",
            *(f"{key}={value}" for key, value in extra.items()),
            "bash",
            "-c",
            f'. "$0"; {body}',
            str(WRITER_LIB),
            str(self.hooks),
        ]

    def run_writer(self, body: str, **extra: str) -> str:
        return subprocess.run(
            self.writer(body, **extra),
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=COMMAND_BOUND_SECONDS,
            check=False,
        ).stdout.strip()

    def take(self, seconds: int = 1) -> str:
        return self.run_writer(
            f'facet_lock_take "$1" me {seconds} && facet_lock_check && '
            "facet_lock_release && echo taken || echo refused"
        )

    def record(self, *fields: str, old: bool = False) -> None:
        shutil.rmtree(self.lock, ignore_errors=True)
        self.lock.mkdir()
        owner = self.lock / "owner"
        owner.write_text(" ".join(fields) + "\n")
        if old:
            then = time.time() - 11 * 60
            os.utime(owner, (then, then))

    def held(self, **extra: str) -> tuple[subprocess.Popen, list[str]]:
        """A running holder, and its record."""
        proc = subprocess.Popen(
            self.writer(
                'facet_lock_take "$1" holder 5; echo up; sleep 60', **extra
            ),
            stdout=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )

        def stop() -> None:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()
            proc.stdout.close()

        self.addCleanup(stop)
        self.assertEqual(proc.stdout.readline(), "up\n")
        return proc, (self.lock / "owner").read_text().split()

    def test_a_living_holder_keeps_its_lock_however_old(self) -> None:
        self.held()
        then = time.time() - 11 * 60
        os.utime(self.lock / "owner", (then, then))
        self.assertEqual(self.take(), "refused")

    def test_a_killed_holder_s_lock_is_taken_at_once(self) -> None:
        proc, record = self.held()
        self.assertEqual(len(record), 6)
        proc.kill()
        proc.wait()
        self.assertEqual(self.take(3), "taken")
        self.assertEqual(list(self.hooks.iterdir()), [])

    def test_a_reused_process_number_is_not_the_holder(self) -> None:
        _, record = self.held()
        record[4] = "another-start"
        self.record(*record)
        self.assertEqual(self.take(3), "taken")

    def test_a_holder_elsewhere_is_judged_by_age_only(self) -> None:
        _, (writer, pid, host, namespace, start, nonce) = self.held()
        for fields in (
            (writer, "999999", "elsewhere", namespace, start, nonce),
            (writer, "999999", host, "1", start, nonce),
        ):
            with self.subTest(fields=fields[2:4]):
                self.record(*fields)
                self.assertEqual(self.take(), "refused")
                self.record(*fields, old=True)
                self.assertEqual(self.take(3), "taken")

    def test_a_lock_without_a_record_is_claimed_when_old(self) -> None:
        self.lock.mkdir()
        self.assertEqual(self.take(), "refused")
        then = time.time() - 11 * 60
        os.utime(self.lock, (then, then))
        self.assertEqual(self.take(3), "taken")

    def test_a_holder_renews_its_lock(self) -> None:
        self.held(FACET_LOCK_RENEW_SECONDS="0.2")
        owner = self.lock / "owner"
        then = time.time() - 11 * 60
        os.utime(owner, (then, then))
        deadline = time.monotonic() + 20
        while owner.stat().st_mtime < then + 60 and time.monotonic() < deadline:
            time.sleep(0.05)
        self.assertGreater(owner.stat().st_mtime, then + 60)

    def test_a_writer_that_lost_its_lock_stops_and_leaves_the_other_s(self) -> None:
        said = self.run_writer(
            'facet_lock_take "$1" me 5; l="$1/.facets.lock"; rm "$l"/owner*; '
            'echo "other 1 h - s 00000000000000aa" > "$l/owner"; '
            "facet_lock_check || printf 'lost '; facet_lock_release || echo failed"
        )
        self.assertEqual(said, "lost failed")
        self.assertEqual(
            (self.lock / "owner").read_text(), "other 1 h - s 00000000000000aa\n"
        )

    def test_a_removal_that_finds_another_record_puts_it_back(self) -> None:
        said = self.run_writer(
            'facet_lock_take "$1" me 5; l="$1/.facets.lock"; rm "$l"/owner*; '
            'echo "other 1 h - s 00000000000000aa" > "$l/owner"; '
            '_facet_remove "$l" release "$facet_lock_record"; echo "rc $?"; '
            'kill "$facet_lock_renewer"'
        )
        self.assertEqual(said, "rc 2")
        for name in ("owner", "owner.00000000000000aa"):
            self.assertEqual(
                (self.lock / name).read_text(), "other 1 h - s 00000000000000aa\n"
            )

    def stale(self) -> list[str]:
        """The lock, left by a holder that was killed; its record."""
        proc, record = self.held()
        proc.kill()
        proc.wait()
        return record

    def test_a_breaker_at_work_is_left_alone(self) -> None:
        self.stale()
        breaker = self.hooks / ".facets.lock.break"
        proc = subprocess.Popen(
            self.writer(
                'mkdir "$1/../other"; facet_lock_take "$1/../other" breaker 5; '
                'mkdir "$1/.facets.lock.break"; _facet_link "$1/.facets.lock.break"; '
                "echo up; sleep 60"
            ),
            stdout=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        self.addCleanup(proc.stdout.close)
        self.addCleanup(proc.wait)
        self.addCleanup(os.killpg, proc.pid, signal.SIGKILL)
        self.assertEqual(proc.stdout.readline(), "up\n")
        before = (breaker / "owner").read_text()
        # However long it is paused.
        then = time.time() - 11 * 60
        os.utime(breaker / "owner", (then, then))
        self.assertEqual(self.take(), "refused")
        self.assertEqual((breaker / "owner").read_text(), before)
        # Once it is gone, its breaker is broken and then the lock.
        proc.kill()
        self.assertEqual(self.take(5), "taken")
        self.assertFalse(breaker.exists())
        self.assertFalse(self.lock.exists())

    def test_waiters_that_judge_one_stale_record_take_turns(self) -> None:
        for _ in range(3):
            self.stale()
            log = self.tmp / "log"
            log.write_text("")
            body = (
                'facet_lock_take "$1" me 30 || exit 1; '
                f'echo in >> "{log}"; sleep 0.1; echo out >> "{log}"; '
                "facet_lock_release"
            )
            procs = [subprocess.Popen(self.writer(body)) for _ in range(4)]
            for proc in procs:
                self.assertEqual(proc.wait(timeout=COMMAND_BOUND_SECONDS), 0)
            self.assertEqual(log.read_text().split(), ["in", "out"] * 4)

    def test_only_one_of_many_writers_holds_the_lock(self) -> None:
        count = self.tmp / "count"
        count.write_text("0\n")
        body = (
            'for _ in 1 2 3 4 5; do facet_lock_take "$1" me 60 || exit 1; '
            f'n=$(cat "{count}"); sleep 0.01; echo $((n + 1)) > "{count}"; '
            "facet_lock_release || exit 1; done"
        )
        procs = [subprocess.Popen(self.writer(body)) for _ in range(6)]
        for proc in procs:
            self.assertEqual(proc.wait(timeout=COMMAND_BOUND_SECONDS), 0)
        self.assertEqual(count.read_text(), "30\n")


class LayoutConvergenceTests(HookFixture):
    """From each layout found in checkouts today, Agent Harbor's installer and
    Reprobuild's, in either order and three times each, reach the same final
    hooks directory, and a commit and a push run every check once, in today's
    order (Reprobuild's hook specification, §"Migration", its tests)."""

    def layouts(self) -> dict[str, dict[str, str]]:
        both_chained = {}
        for event in EVENTS:
            both_chained.update(
                {
                    event: k1(event),
                    f"{event}.repro-local": k5(event),
                    f"{event}.repro-managed": k2(event),
                }
            )
        return {
            "empty": {},
            "Agent Harbor first: its wrapper alone in the slot": {
                e: k5(e) for e in EVENTS
            },
            "both chained: Reprobuild's dispatcher, the wrapper as .repro-local": both_chained,
            "a hand-written hook in the slot": {e: foreign(e) for e in EVENTS},
        }

    # What each layout runs today, and must still run after (per event).
    EXPECTED = {
        "empty": ([], []),
        "Agent Harbor first: its wrapper alone in the slot": (
            ["prek:pre-commit"],
            ["prek:pre-push"],
        ),
        "both chained: Reprobuild's dispatcher, the wrapper as .repro-local": (
            ["prek:pre-commit", "managed:pre-commit"],
            ["prek:pre-push", "managed:pre-push"],
        ),
        "a hand-written hook in the slot": (["local:pre-commit"], ["local:pre-push"]),
    }

    def reset(self, files: dict[str, str]) -> None:
        shutil.rmtree(self.hooks)
        self.hooks.mkdir()
        for name, text in files.items():
            self.plant(name, text)

    def run_checks(self) -> tuple[list[str], list[str]]:
        self.take_marks()
        self.commit()
        commit_marks = self.take_marks()
        self.push()
        push_marks = self.take_marks()
        return commit_marks, push_marks

    def test_held_transformations_keep_every_check_running_once(self) -> None:
        # Agent Harbor's installer alone: with the owner-named transformations
        # held back, every check that ran before still runs exactly once.
        for label, files in self.layouts().items():
            with self.subTest(layout=label):
                self.reset(files)
                before = self.run_checks()
                self.install()
                after = self.run_checks()
                expected = self.EXPECTED[label]
                self.assertEqual(before, expected, f"fixture: {self.log.hint()}")
                if label in ("empty", "a hand-written hook in the slot"):
                    # Agent Harbor's checks are new there (nothing ran them before).
                    expected = tuple(
                        [f"prek:{e}", *m] for e, m in zip(EVENTS, expected)
                    )
                self.assertEqual(after, expected, f"{label}: {self.log.hint()}")

    def test_two_installers_either_order_converge(self) -> None:
        for label, files in self.layouts().items():
            finals = {}
            for order in ("ah-first", "reprobuild-first"):
                with self.subTest(layout=label, order=order):
                    self.reset(files)
                    states = []
                    for _ in range(3):
                        steps = (
                            (self.install, self.reprobuild)
                            if order == "ah-first"
                            else (self.reprobuild, self.install)
                        )
                        for step in steps:
                            step()
                        states.append(self.without_samples(self.snapshot()))
                    self.assertEqual(
                        states[1], states[2], f"not stable; {self.log.hint()}"
                    )
                    finals[order] = states[2]
                    marks = self.run_checks()
                    for event, got in zip(EVENTS, marks):
                        self.assertEqual(
                            got.count(f"prek:{event}"),
                            1,
                            f"{label} {order}: {self.log.hint()}",
                        )
                        self.assertEqual(
                            got.count(f"managed:{event}"),
                            1,
                            f"{label} {order}: {self.log.hint()}",
                        )
                        self.assertEqual(
                            got[0],
                            f"prek:{event}",
                            "the repository's checks run before Reprobuild's",
                        )
            self.assertEqual(
                finals["ah-first"],
                finals["reprobuild-first"],
                f"{label}: {self.log.hint()}",
            )


class ReportTests(HookFixture):
    """Report mode (dev-shell entry): names everything, writes nothing."""

    def test_report_writes_nothing_and_names_every_event(self) -> None:
        before = self.snapshot(self.repo / ".git")
        result = self.install("--report")
        self.assertEqual(self.snapshot(self.repo / ".git"), before, self.log.hint())
        for event in EVENTS:
            self.assertIn(f"{event}:", result.stderr, self.log.hint())

    def test_report_fails_on_each_named_state(self) -> None:
        spoof = "#!/bin/sh\n# facet-dispatcher v1 revision 99\nexit 0\n"
        states = {
            "a marker-only slot": {"pre-commit": spoof},
            "a present .unlisted-dispatcher": {
                "pre-commit": VENDORED["dispatcher"].read_text(),
                "pre-commit.d/.unlisted-dispatcher": spoof,
            },
            "a non-K5 .agent-harbor-v0": {
                "pre-commit": VENDORED["dispatcher"].read_text(),
                f"pre-commit.d/{FACET}": VENDORED["bridge"].read_text(),
                "pre-commit.agent-harbor-v0": "#!/bin/sh\n# File generated by prek: https://github.com/j178/prek\n",
            },
            "an unlisted dispatcher at .legacy": {
                "pre-commit": k8("pre-commit"),
                "pre-commit.legacy": spoof,
            },
        }
        for label, files in states.items():
            with self.subTest(state=label):
                shutil.rmtree(self.hooks)
                self.hooks.mkdir()
                for name, text in files.items():
                    self.plant(name, text)
                before = self.snapshot()
                result = self.install_status("--report")
                self.assertNotEqual(result.returncode, 0, f"{label}: {self.log.hint()}")
                self.assertIn("FAIL", result.stderr, self.log.hint())
                self.assertEqual(self.snapshot(), before, self.log.hint())
                ci = self.install_status("--report", GITHUB_ACTIONS="true")
                self.assertNotEqual(ci.returncode, 0, self.log.hint())

    def test_shell_entry_writes_nothing(self) -> None:
        devshell = (ROOT / "nix" / "devshell.nix").read_text(encoding="utf-8")
        body = devshell.split("      prekHookInstaller = ''\n", 1)[1].split(
            "\n      '';\n", 1
        )[0]
        function = body.replace("''$", "$").replace("'''", "''")
        script = self.tmp / "shell-hook.sh"
        script.write_text(
            f'{function}\nah_install_prek_hooks || exit "$?"\necho shell-opened\n'
        )
        before = self.snapshot(self.repo / ".git")
        result = self.run_ok(["bash", "--norc", "--noprofile", str(script)])
        self.assertIn("shell-opened", result.stdout, self.log.hint())
        self.assertEqual(self.snapshot(self.repo / ".git"), before, self.log.hint())
        for event in EVENTS:
            self.assertIn(f"{event}:", result.stderr, self.log.hint())
        # In CI the report's failure fails the entry.
        self.plant(
            "pre-commit", "#!/bin/sh\n# facet-dispatcher v1 revision 99\nexit 0\n"
        )
        result = self.run_cmd(
            ["bash", "--norc", "--noprofile", str(script)], GITHUB_ACTIONS="true"
        )
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        result = self.run_ok(["bash", "--norc", "--noprofile", str(script)])
        self.assertIn("shell-opened", result.stdout, "a developer's shell still opens")


class NixEnvTests(unittest.TestCase):
    """Entering the shell from a hook passes no --accept-flake-config."""

    def test_the_hook_path_of_nix_env_passes_no_accept_flake_config(self) -> None:
        with tempfile.TemporaryDirectory(prefix="nix-env-") as name:
            tmp = Path(name)
            checkout = tmp / "checkout"
            for rel in (
                "scripts/nix-env.sh",
                "scripts/lib/suid-wrappers-path.sh",
                "scripts/rustc-workspace-wrapper.sh",
            ):
                target = checkout / rel
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(ROOT / rel, target)
                target.chmod(0o755)
            bin_dir = tmp / "bin"
            record = tmp / "nix-args"
            write_executable(
                bin_dir / "nix", f'#!/bin/sh\nprintf "%s\\n" "$@" >"{record}"\n'
            )
            for marker, expected in (("1", False), ("", True)):
                env = fixture_env(
                    tmp / "env",
                    extra={"AH_GIT_HOOK_IN_DEV_SHELL": marker} if marker else {},
                )
                env["PATH"] = f"{bin_dir}{os.pathsep}{env['PATH']}"
                subprocess.run(
                    [str(checkout / "scripts" / "nix-env.sh"), "-c", "true"],
                    cwd=checkout,
                    env=env,
                    check=True,
                )
                args = record.read_text().splitlines()
                self.assertIn("develop", args)
                self.assertEqual(
                    "--accept-flake-config" in args,
                    expected,
                    f"hook path={bool(marker)}: {args}",
                )


class NestedCheckoutTests(HookFixture):
    """A declared submodule with its own configuration gets its own dispatcher and facet."""

    def nested_repo(self) -> Path:
        nested = self.repo / "nested"
        nested.mkdir()
        self.run_ok(["git", "init", "-q", "-b", "main"], cwd=nested)
        (nested / ".pre-commit-config.yaml").write_text(self.config, encoding="utf-8")
        (self.repo / ".gitmodules").write_text(
            '[submodule "nested"]\n\tpath = nested\n\turl = https://example.invalid/n.git\n',
            encoding="utf-8",
        )
        return nested

    def test_the_submodule_gets_its_own_dispatcher_and_facet(self) -> None:
        nested = self.nested_repo()
        self.install()
        hooks = nested / ".git" / "hooks"
        for event in EVENTS:
            self.assertEqual(sha256(hooks / event), DISPATCHER_SHA256, self.log.hint())
            text = self.assert_real_facet(event, hooks)
            self.assertIn(f"# facet-worktree: {nested}", text, self.log.hint())
        self.assert_real_facet("pre-commit")

    def test_the_submodule_facet_enters_the_parent_shell_in_its_own_work_tree(
        self,
    ) -> None:
        nested = self.nested_repo()
        self.install()
        self.commit(cwd=nested)
        self.assertEqual(self.nix_env_entered_from(), [str(self.repo)], self.log.hint())
        calls = self.prek_calls()
        self.assertEqual(len(calls), 1, self.log.hint())
        self.assertEqual(Path(calls[0]["cwd"]), nested, self.log.hint())

    def test_a_worktree_of_the_submodule_is_sent_to_the_parent_s_installer(
        self,
    ) -> None:
        nested = self.nested_repo()
        self.install()
        self.commit(cwd=nested)
        self.take_marks()
        worktree = self.tmp / "nested-linked"
        self.run_ok(
            ["git", "worktree", "add", "-q", "-b", "linked", str(worktree)], cwd=nested
        )
        result = self.commit(cwd=worktree, expect=1)
        self.assertIn(
            f"Run scripts/install-git-hooks.sh in {self.repo}, with",
            result.stderr,
            self.log.hint(),
        )
        self.assertEqual(self.take_marks(), [], self.log.hint())

    def test_the_recursion_guard_makes_the_walk_depth_one(self) -> None:
        nested = self.nested_repo()
        self.install(AH_GIT_HOOKS_NESTED="1")
        self.assertFalse(
            (nested / ".git" / "hooks" / "pre-commit.d").exists(), self.log.hint()
        )
        self.assert_real_facet("pre-commit")

    def test_an_undeclared_nested_checkout_is_left_alone(self) -> None:
        stray = self.repo / "stray"
        stray.mkdir()
        self.run_ok(["git", "init", "-q", "-b", "main"], cwd=stray)
        (stray / ".pre-commit-config.yaml").write_text(self.config, encoding="utf-8")
        self.install()
        self.assertFalse(
            (stray / ".git" / "hooks" / "pre-commit.d").exists(), self.log.hint()
        )

    def test_a_gitmodules_declaring_no_paths_does_not_fail_the_install(self) -> None:
        (self.repo / ".gitmodules").write_text("", encoding="utf-8")
        self.install()
        self.assert_real_facet("pre-commit")


class InstallArgumentTests(HookFixture):
    def test_a_git_dir_argument_is_refused(self) -> None:
        result = self.install_status("--git-dir", str(self.tmp))
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("--git-dir", result.stderr, self.log.hint())

    def test_an_event_the_dispatcher_does_not_serve_is_refused(self) -> None:
        result = self.install_status(
            "--hook-type", "pre-commit", "--hook-type", "proc-receive"
        )
        self.assertNotEqual(result.returncode, 0, self.log.hint())
        self.assertIn("proc-receive", result.stderr, self.log.hint())
        self.assertFalse(self.hook("proc-receive").exists(), self.log.hint())
        self.assert_real_facet("pre-commit")


class StubInterpreterTests(HookFixture):
    """Every script a fixture executes names an interpreter the sandbox has."""

    def test_no_executed_stub_uses_usr_bin_env(self) -> None:
        scripts = [p for p in self.bin.iterdir() if os.access(p, os.X_OK)]
        scripts.append(self.repo / "scripts" / "nix-env.sh")
        self.assertGreater(len(scripts), 3, "the fixture writes its stubs")
        for script in scripts:
            with self.subTest(script=script.name):
                first = script.read_text(encoding="utf-8").split("\n", 1)[0]
                self.assertTrue(first.startswith("#!/"), first)
                interpreter = first[2:].split()[0]
                self.assertNotEqual(interpreter, "/usr/bin/env", script)
                self.assertTrue(os.access(interpreter, os.X_OK), interpreter)


class FixtureEnvironmentTests(unittest.TestCase):
    """The hook-test environment is built positively."""

    def test_inherited_names_do_not_reach_a_fixture(self) -> None:
        planted = {
            "FACET_DISPATCHER": "v1:/x:pre-commit",
            "TMUX": "/tmp/t,1,0",
            "TMUX_PANE": "%1",
            "GIT_DIR": "/host/.git",
            "GIT_INDEX_FILE": "/host/.git/index",
            "PRE_COMMIT_TO_REF": "abc",
            "X-TOKEN": "v",
        }
        saved = {key: os.environ.get(key) for key in planted}
        os.environ.update(planted)
        try:
            with tempfile.TemporaryDirectory(prefix="fixture-env-") as name:
                env = fixture_env(Path(name))
                for key in planted:
                    self.assertNotIn(key, env)
                # Positive control: the names it does set are there.
                self.assertEqual(env["HOME"], str(Path(name) / "home"))
                self.assertEqual(env["GIT_CONFIG_NOSYSTEM"], "1")
                with self.assertRaises(ValueError):
                    fixture_env(Path(name), extra={"X-TOKEN": "v"})
        finally:
            for key, value in saved.items():
                if value is None:
                    os.environ.pop(key, None)
                else:
                    os.environ[key] = value


@unittest.skipUnless(_real_tool("prek"), "the real prek is not on PATH")
class RealPrekFacetTests(HookFixture):
    """The real prek: it finds its hook with $0 in `H/<event>.d/`, and its
    real shim is recognised (K8) and left for its owner."""

    config = (
        "default_install_hook_types: [pre-commit, pre-push]\n"
        "repos:\n  - repo: local\n    hooks:\n"
        "      - id: mark\n        name: mark\n"
        "        entry: sh -c 'echo real-prek >>\"$AH_TEST_MARKS\"'\n"
        "        language: system\n        pass_filenames: false\n        always_run: true\n"
        "        stages: [pre-commit, pre-push]\n"
    )

    def setUp(self) -> None:
        super().setUp()
        real = _real_tool("prek")
        assert real
        (self.bin / "prek").unlink()
        (self.bin / "prek").symlink_to(real)

    def test_the_facet_runs_the_real_prek_once(self) -> None:
        self.install()
        self.commit(IN_NIX_SHELL="impure")
        self.assertEqual(self.take_marks(), ["real-prek"], self.log.hint())

    def test_the_real_prek_shim_is_recognised(self) -> None:
        self.run_ok(["prek", "install", "--hook-type", "pre-commit"])
        result = self.install()
        self.assertIn("prek's", result.stderr, self.log.hint())
        self.assertFalse(any(self.hooks.glob("pre-commit.d/8?-local")), self.log.hint())


@unittest.skipUnless(
    _real_tool("pre-commit"), "the real python pre-commit is not on PATH"
)
class RealPreCommitShimTests(HookFixture):
    def test_the_real_pre_commit_shim_is_recognised(self) -> None:
        self.run_ok(
            [_real_tool("pre-commit") or "pre-commit", "install", "-t", "pre-commit"]
        )
        result = self.install()
        self.assertIn("pre-commit's", result.stderr, self.log.hint())
        self.assertFalse(any(self.hooks.glob("pre-commit.d/8?-local")), self.log.hint())


# The pinned launcher's tests need the real prek from a store path: the
# launcher runs a framework from a pinned closure, never one found on PATH.
def _real_prek_store_path() -> str | None:
    """The store path of the real prek (`/nix/store/<hash>-<name>`), or None."""
    real = _real_tool("prek")
    if not real:
        return None
    match = re.match(r"^(/nix/store/[0-9a-z]{32}-[^/]+)/", os.path.realpath(real))
    return match.group(1) if match else None


REAL_PREK_STORE_PATH = _real_prek_store_path()

# A store path that does not exist: the pinned prek of a closure that is gone.
MISSING_PREK_STORE_PATH = "/nix/store/" + "0" * 32 + "-prek-0.0.0-gone"

# The events the worktree fixtures install: two blocking ones and a post-* one.
LAUNCHER_EVENTS = ("pre-commit", "pre-push", "post-commit")
MISSING_TOOL = "ah-test-missing-tool"


def worktree_config(label: str, *, missing_tool: bool = False) -> str:
    """A `.pre-commit-config.yaml` whose every check appends
    `<label>:<stage>:<the directory it ran in>` to $AH_TEST_MARKS: the label
    says which configuration ran, the directory which work tree ran it."""
    hooks = []
    for stage in LAUNCHER_EVENTS:
        hooks.append(
            f"      - id: {label.lower()}-{stage}\n"
            f"        name: {label} {stage}\n"
            f"        entry: sh -c 'echo \"{label}:{stage}:$(pwd -P)\" >>\"$AH_TEST_MARKS\"'\n"
            "        language: system\n        pass_filenames: false\n        always_run: true\n"
            f"        stages: [{stage}]\n"
        )
    if missing_tool:
        hooks.append(
            f"      - id: {label.lower()}-tool\n"
            f"        name: {label} tool\n"
            f"        entry: {MISSING_TOOL} --check\n"
            "        language: system\n        pass_filenames: false\n        always_run: true\n"
            f"        stages: [{', '.join(LAUNCHER_EVENTS)}]\n"
        )
    return (
        f"default_install_hook_types: [{', '.join(LAUNCHER_EVENTS)}]\n"
        "repos:\n  - repo: local\n    hooks:\n" + "".join(hooks)
    )


def launcher_lib(
    function: str, *args: str, env: dict[str, str] | None = None
) -> subprocess.CompletedProcess[bytes]:
    """`function` of scripts/hooks/pinned-launcher-lib.sh, sourced by bash, run
    with `args`; stdout is kept as bytes, since a launcher is compared byte for
    byte."""
    return subprocess.run(
        [BASH, "-c", '. "$1" && shift && "$@"', "bash", str(LAUNCHER_LIB), function, *args],
        capture_output=True,
        env=env if env is not None else {"PATH": os.environ.get("PATH", "")},
        timeout=COMMAND_BOUND_SECONDS,
        check=False,
    )


def render_launcher(
    store_path: str,
    config: str = LAUNCHER_CONFIG,
    template: Path = LAUNCHER_TEMPLATE,
) -> bytes:
    """The launcher for `store_path` and `config`, written by the library."""
    result = launcher_lib("ah_launcher_render", store_path, config, str(template))
    if result.returncode != 0:
        raise AssertionError(
            f"ah_launcher_render {store_path} failed: {result.stderr.decode(errors='replace')}"
        )
    return result.stdout


def row_sha256(launcher: bytes) -> str:
    """The sha256 a closure row of the current template holds: the launcher's
    with its configuration line put back to the placeholder."""
    first, _, rest = launcher.split(b"\n", 2)
    return hashlib.sha256(
        b"\n".join((first, LAUNCHER_CONFIG_PLACEHOLDER.encode(), rest))
    ).hexdigest()


def store_path(name: str, hash_char: str = "a") -> str:
    """A well-formed store path that need not exist."""
    return f"/nix/store/{hash_char * 32}-{name}"


REVISION_LINE = "# revision " + "1" * 40 + "\n"


class PinnedLauncherTemplateTests(unittest.TestCase):
    """The launcher's template, its listed sha256, the substitution, the
    closure rows' reader and the checker (Reprobuild's hook specification,
    §"Facet Composition", "A template with per-system closures")."""

    def setUp(self) -> None:
        self._tempdir = tempfile.TemporaryDirectory(prefix="pinned-launcher-")
        self.addCleanup(self._tempdir.cleanup)
        self.tmp = Path(self._tempdir.name).resolve()
        self.env = fixture_env(self.tmp / "env")

    def lib(self, function: str, *args: str) -> subprocess.CompletedProcess[bytes]:
        return launcher_lib(function, *args, env=self.env)

    def file(self, name: str, data: bytes | str) -> Path:
        path = self.tmp / name
        path.write_bytes(data.encode() if isinstance(data, str) else data)
        return path

    @staticmethod
    def row(system: str, path: str, config: str = LAUNCHER_CONFIG) -> str:
        digest = row_sha256(render_launcher(path, config))
        return f"{system} 0.3.11 {path} {digest}"

    # --- the template

    def test_the_template_matches_its_listed_sha256(self) -> None:
        self.assertEqual(sha256(LAUNCHER_TEMPLATE), LAUNCHER_TEMPLATE_SHA256)
        lib = LAUNCHER_LIB.read_text(encoding="utf-8")
        self.assertIn(f"readonly AH_LAUNCHER_TEMPLATE_SHA256={LAUNCHER_TEMPLATE_SHA256}\n", lib)
        self.assertIn(f"readonly AH_LAUNCHER_TEMPLATE_NAME={LAUNCHER_NAME}\n", lib)
        self.assertEqual(sha256(OLDER_LAUNCHER_TEMPLATE), OLDER_LAUNCHER_TEMPLATE_SHA256)
        self.assertIn(
            f"readonly AH_LAUNCHER_OLDER_TEMPLATE={OLDER_LAUNCHER_NAME}={OLDER_LAUNCHER_TEMPLATE_SHA256}\n",
            lib,
        )
        self.assertRegex(LAUNCHER_NAME, r"^[a-z][a-z0-9-]*$")
        self.assertEqual(LAUNCHER_TEMPLATE.name, f"{LAUNCHER_NAME}.sh")

    def test_the_template_holds_both_placeholders_once(self) -> None:
        lines = LAUNCHER_TEMPLATE.read_text(encoding="utf-8").split("\n")
        self.assertEqual(lines[0], "#!/bin/sh")
        self.assertEqual(lines[1], LAUNCHER_CONFIG_PLACEHOLDER)
        self.assertEqual(lines.count(LAUNCHER_CONFIG_PLACEHOLDER), 1)
        self.assertEqual(
            [line for line in lines if line.startswith("PREK=")], [LAUNCHER_PREK_PLACEHOLDER]
        )
        self.assertEqual(
            [line for line in lines if line.startswith("# facet-config:")],
            [LAUNCHER_CONFIG_PLACEHOLDER],
        )
        self.assertEqual(lines[-1], "", "the template ends with a newline")

    def test_the_template_and_the_library_list_the_same_configuration_paths(
        self,
    ) -> None:
        lib = LAUNCHER_LIB.read_text(encoding="utf-8")
        self.assertIn(f'readonly AH_LAUNCHER_CONFIG_PATHS="{LAUNCHER_CONFIG}"\n', lib)
        text = LAUNCHER_TEMPLATE.read_text(encoding="utf-8")
        self.assertEqual(
            re.findall(r"^'# facet-config: ([^']+)'\)", text, re.M), [LAUNCHER_CONFIG]
        )
        self.assertIn(f"may declare: `{LAUNCHER_CONFIG}`.", text)

    def test_the_template_enters_no_dev_shell(self) -> None:
        """No code line names a way into a dev shell, but the message that
        prints one; the worktree tests check that none is entered."""
        code = [
            line
            for line in LAUNCHER_TEMPLATE.read_text(encoding="utf-8").splitlines()
            if not line.lstrip().startswith(("#", 'printf "\\n    cd \'%s\' && nix develop'))
        ]
        for word in ("nix-env.sh", "nix develop", "nix-shell", "direnv", "IN_NIX_SHELL", ".envrc"):
            self.assertFalse([line for line in code if word in line], word)

    # --- the substitution

    def test_substitution_replaces_only_the_two_placeholder_lines(self) -> None:
        path = store_path("prek-0.3.11")
        template = LAUNCHER_TEMPLATE.read_bytes()
        prek_line = f"\n{LAUNCHER_PREK_PLACEHOLDER}\n".encode()
        self.assertEqual(template.count(prek_line), 1)
        first_line, rest = template.split(b"\n", 1)
        self.assertTrue(rest.startswith(f"{LAUNCHER_CONFIG_PLACEHOLDER}\n".encode()))
        expected = (
            first_line
            + f"\n# facet-config: {LAUNCHER_CONFIG}\n".encode()
            + rest.split(b"\n", 1)[1]
        ).replace(prek_line, f"\nPREK={path}\n".encode())
        first = render_launcher(path)
        self.assertEqual(first, expected)
        self.assertEqual(render_launcher(path), first, "rendering is deterministic")
        self.assertNotEqual(render_launcher(store_path("prek-0.3.11", "b")), first)

    def test_substitution_refuses_a_template_that_is_not_listed(self) -> None:
        template = LAUNCHER_TEMPLATE.read_bytes()
        for name, data in (
            ("extra-line", template + b"exit 0\n"),
            ("edited", template.replace(b"exit 1", b"exit 0", 1)),
            ("no-final-newline", template[:-1]),
            (
                "config-line-filled-in",
                template.replace(
                    LAUNCHER_CONFIG_PLACEHOLDER.encode(),
                    f"# facet-config: {LAUNCHER_CONFIG}".encode(),
                    1,
                ),
            ),
        ):
            with self.subTest(name=name):
                result = self.lib(
                    "ah_launcher_render",
                    store_path("prek-0.3.11"),
                    LAUNCHER_CONFIG,
                    str(self.file(name, data)),
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")
                self.assertIn(b"not the listed", result.stderr)

    def test_substitution_refuses_a_path_that_is_not_a_store_path(self) -> None:
        good = "a" * 32
        for path in (
            "",
            "prek",
            "nix/store/" + good + "-prek",
            "/usr/bin/prek",
            f"/nix/store/{good}-prek/bin/prek",
            f"/nix/store/{good[:31]}-prek",
            f"/nix/store/{'e' * 32}-prek",
            f"/nix/store/{good}-",
            f"/nix/store/{good}-prek x",
            f"/nix/store/{good}-prek'",
            f"/nix/store/{good}-prek$(id)",
            f"/nix/store/{good}-prek\nexit 0",
            f"/nix/store/{good}-prek;exit",
        ):
            with self.subTest(path=path):
                result = self.lib("ah_launcher_render", path, LAUNCHER_CONFIG)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")

    def test_substitution_refuses_a_configuration_the_template_does_not_list(
        self,
    ) -> None:
        for config in ("", "-", ".pre-commit-config.yml", "../.pre-commit-config.yaml",
                       "/abs/.pre-commit-config.yaml", ".pre-commit-config.yaml x"):
            with self.subTest(config=config):
                result = self.lib("ah_launcher_render", store_path("prek-0.3.11"), config)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, b"")

    # --- the closure rows

    def test_the_rows_file_of_this_repository_lists_each_system_once(
        self,
    ) -> None:
        """This repository's rows read whole and name a prek for each of the
        four systems; each row's sha256 is that of the launcher the library
        writes with its store path (the earlier template's: as written; the
        current one's: its configuration line as the placeholder), and its
        version is the store name's."""
        self.assertEqual(
            LAUNCHER_ROWS, ROOT / "hook-launchers" / f"{LAUNCHER_NAME}.closures"
        )
        older_rows = LAUNCHER_ROWS.with_name(f"{OLDER_LAUNCHER_NAME}.closures")
        for file, template, digest in (
            (LAUNCHER_ROWS, LAUNCHER_TEMPLATE, row_sha256),
            (older_rows, OLDER_LAUNCHER_TEMPLATE, lambda b: hashlib.sha256(b).hexdigest()),
        ):
            result = self.lib("ah_launcher_read_rows", str(file))
            self.assertEqual(result.returncode, 0, result.stderr)
            rows = [line.split(" ") for line in result.stdout.decode().splitlines()]
            self.assertEqual(
                sorted({system for system, *_ in rows}), sorted(LAUNCHER_SYSTEMS)
            )
            for system, version, path, sha in rows:
                with self.subTest(file=file.name, system=system, path=path):
                    self.assertTrue(path.endswith(f"-prek-{version}"), path)
                    self.assertEqual(
                        digest(render_launcher(path, template=template)), sha
                    )

    def test_the_reader_returns_every_well_formed_row(self) -> None:
        rows = [
            self.row("x86_64-linux", store_path("prek-0.3.11", "a")),
            self.row("aarch64-darwin", store_path("prek-0.3.11", "b")),
            self.row("x86_64-linux", store_path("prek-0.3.12", "c")),
        ]
        text = "# a comment\n\n" + rows[0] + "\n#\n" + "\n".join(rows[1:])  # no final newline
        result = self.lib("ah_launcher_read_rows", str(self.file("rows", text)))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.decode().splitlines(), rows)

    def test_one_malformed_line_rejects_the_whole_file(self) -> None:
        good = self.row("x86_64-linux", store_path("prek-0.3.11"))
        system, version, path, digest = good.split(" ")
        for name, bad in (
            ("an unknown system", f"riscv64-linux {version} {path} {digest}"),
            ("a fifth field", f"{good} extra"),
            ("an owner field", f"agent-harbor {good}"),
            ("three fields", f"{system} {path} {digest}"),
            ("two spaces", f"{system}  {version} {path} {digest}"),
            ("a tab", f"{system}\t{version} {path} {digest}"),
            ("a leading space", f" {good}"),
            ("a trailing space", f"{good} "),
            ("a carriage return", f"{good}\r"),
            ("upper-case hex", f"{system} {version} {path} {digest.upper()}"),
            ("a short sha256", f"{system} {version} {path} {digest[:63]}"),
            ("a relative path", f"{system} {version} prek {digest}"),
            ("a path below the store path", f"{system} {version} {path}/bin/prek {digest}"),
            ("a line of spaces", "   "),
            ("an indented comment", f"  # {good}"),
            ("the same system and path twice", f"{system} 0.3.12 {path} {'0' * 64}"),
            ("a NUL byte", f"{system} {version} {path}\0junk {digest}"),
        ):
            with self.subTest(name=name):
                result = self.lib(
                    "ah_launcher_read_rows", str(self.file("rows", f"{good}\n{bad}\n"))
                )
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(result.stdout, b"")
                self.assertIn(b"rejecting the file", result.stderr)

    def test_the_same_path_for_two_systems_is_two_rows(self) -> None:
        path = store_path("prek-0.3.11")
        text = f"{self.row('x86_64-linux', path)}\n{self.row('aarch64-linux', path)}\n"
        result = self.lib("ah_launcher_read_rows", str(self.file("rows", text)))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(result.stdout.splitlines()), 2)

    def test_the_installers_copy_must_name_its_revision(self) -> None:
        row = self.row("x86_64-linux", store_path("prek-0.3.11"))
        ok = self.lib("ah_launcher_read_rows", str(self.file("copy", REVISION_LINE + row + "\n")), "copy")
        self.assertEqual((ok.returncode, ok.stdout), (0, f"{row}\n".encode()), ok.stderr)
        for name, text in (
            ("no revision line", f"{row}\n"),
            ("a comment first", f"# copy\n{REVISION_LINE}{row}\n"),
            ("a short commit", f"# revision {'1' * 39}\n{row}\n"),
            ("upper-case hex", f"# revision {'A' * 40}\n{row}\n"),
            ("empty", ""),
        ):
            with self.subTest(name=name):
                result = self.lib("ah_launcher_read_rows", str(self.file("copy", text)), "copy")
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(result.stdout, b"")
        missing = self.lib("ah_launcher_read_rows", str(self.tmp / "absent"), "copy")
        self.assertEqual(missing.returncode, 1)
        self.assertIn(b"unreadable", missing.stderr)

    # --- the checker

    def test_a_checker_accepts_only_a_listed_row_for_the_host_system(self) -> None:
        here, other = "x86_64-linux", "aarch64-darwin"
        listed, elsewhere, unlisted = (store_path("prek-0.3.11", c) for c in "abd")
        copy = self.file(
            "copy", REVISION_LINE + f"{self.row(here, listed)}\n{self.row(other, elsewhere)}\n"
        )
        accepted = self.lib(
            "ah_launcher_accepts", str(self.file("body", render_launcher(listed))), here, str(copy)
        )
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        listed_body = render_launcher(listed)
        for name, data, rows in (
            ("another system's row", render_launcher(elsewhere), copy),
            ("an unlisted path", render_launcher(unlisted), copy),
            ("an extra byte", listed_body + b"\n", copy),
            ("the template itself", LAUNCHER_TEMPLATE.read_bytes(), copy),
            (
                "a configuration the template does not list",
                listed_body.replace(
                    f"# facet-config: {LAUNCHER_CONFIG}\n".encode(),
                    b"# facet-config: .pre-commit-config.yml\n",
                    1,
                ),
                copy,
            ),
            (
                "a row whose launcher sha256 differs",
                listed_body,
                self.file("copy-bad-sha", REVISION_LINE + f"{here} 0.3.11 {listed} {'0' * 64}\n"),
            ),
            (
                "a copy with a malformed line",
                listed_body,
                self.file("copy-bad", REVISION_LINE + f"{self.row(here, listed)}\nnot a row\n"),
            ),
            (
                "a copy without its revision line",
                listed_body,
                self.file("copy-no-revision", f"{self.row(here, listed)}\n"),
            ),
            ("no copy at all", listed_body, self.tmp / "absent"),
        ):
            with self.subTest(name=name):
                result = self.lib(
                    "ah_launcher_accepts", str(self.file("body", data)), here, str(rows)
                )
                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertIn(b"not listed", result.stderr)

    def test_a_checker_accepts_the_earlier_template_from_its_own_rows(self) -> None:
        """An older checkout's launcher in a shared hooks directory stays
        listed, by its own copy of the rows and never by the current one's."""
        here, path = "x86_64-linux", store_path("prek-0.3.11")
        older = render_launcher(path, template=OLDER_LAUNCHER_TEMPLATE)
        body = self.file("body", older)
        older_row = f"{here} 0.3.11 {path} {hashlib.sha256(older).hexdigest()}\n"
        folder = Path(self.env["XDG_STATE_HOME"]) / "agent-harbor" / "hook-launchers"
        folder.mkdir(parents=True)
        (folder / f"{LAUNCHER_NAME}.closures").write_text(
            REVISION_LINE + self.row(here, path) + "\n" + older_row.replace("prek-0.3.11 ", "prek-0.3.12 "),
            encoding="utf-8",
        )
        self.assertEqual(self.lib("ah_launcher_accepts", str(body), here).returncode, 1)
        (folder / f"{OLDER_LAUNCHER_NAME}.closures").write_text(
            REVISION_LINE + older_row, encoding="utf-8"
        )
        accepted = self.lib("ah_launcher_accepts", str(body), here)
        self.assertEqual(accepted.returncode, 0, accepted.stderr)
        body.write_bytes(older + b"\n")
        self.assertEqual(self.lib("ah_launcher_accepts", str(body), here).returncode, 1)

    def test_a_checker_reads_the_installers_copy_never_the_tree(self) -> None:
        """A checkout whose own rows file lists the body changes nothing: the
        library and template are copied into a checkout layout beside a
        `hook-launchers/<name>.closures` that lists it, and the checker still
        refuses until the copy in Agent Harbor's state folder lists it."""
        here = "x86_64-linux"
        path = store_path("prek-0.3.11")
        body = self.file("body", render_launcher(path))
        checkout = self.tmp / "checkout"
        (checkout / "scripts" / "hooks").mkdir(parents=True)
        (checkout / "hook-launchers").mkdir()
        lib = checkout / "scripts" / "hooks" / LAUNCHER_LIB.name
        shutil.copyfile(LAUNCHER_LIB, lib)
        shutil.copyfile(LAUNCHER_TEMPLATE, checkout / "scripts" / "hooks" / LAUNCHER_TEMPLATE.name)
        rows = checkout / "hook-launchers" / f"{LAUNCHER_NAME}.closures"
        rows.write_text(f"{self.row(here, path)}\n", encoding="utf-8")

        def accepts() -> subprocess.CompletedProcess[bytes]:
            return subprocess.run(
                [BASH, "-c", '. "$1" && shift && "$@"', "bash", str(lib),
                 "ah_launcher_accepts", str(body), here],
                capture_output=True, env=self.env, cwd=checkout,
                timeout=COMMAND_BOUND_SECONDS, check=False,
            )

        # The copied library names that rows file as its repository's ...
        named = subprocess.run(
            [BASH, "-c", '. "$1" && printf %s "$AH_LAUNCHER_ROWS_FILE"', "bash", str(lib)],
            capture_output=True, env=self.env, timeout=COMMAND_BOUND_SECONDS, check=False,
        )
        self.assertEqual(named.stdout.decode(), str(rows))
        # ... and the checker does not read it.
        refused = accepts()
        self.assertEqual(refused.returncode, 1, refused.stderr)
        copy = Path(self.lib("ah_launcher_rows_copy").stdout.decode().strip())
        self.assertEqual(
            copy,
            Path(self.env["XDG_STATE_HOME"]) / "agent-harbor" / "hook-launchers" / f"{LAUNCHER_NAME}.closures",
        )
        self.assertIn(str(copy).encode(), refused.stderr)
        copy.parent.mkdir(parents=True)
        copy.write_text(REVISION_LINE + rows.read_text(encoding="utf-8"), encoding="utf-8")
        self.assertEqual(accepts().returncode, 0)

    def test_the_host_system_is_one_a_row_can_name(self) -> None:
        result = self.lib("ah_launcher_system")
        if result.returncode != 0:
            self.skipTest("this host has no system a closure row names")
        self.assertIn(
            result.stdout.decode().strip(),
            ("x86_64-linux", "aarch64-linux", "x86_64-darwin", "aarch64-darwin"),
        )


@unittest.skipUnless(
    REAL_PREK_STORE_PATH, "the real prek, from a /nix/store path, is not on PATH"
)
class WorktreeFixture(HookFixture):
    """A hooks directory several work trees run, with the real prek, and the
    helpers that tell which configuration a commit or a push ran. It holds no
    test of its own.

    The fixture: the main checkout (configuration `M`) and three linked
    worktrees, each on a branch whose committed configuration differs: `wt1`
    (`L1`) and `wt2` (`L2`) beside it, and `wt3` (`L3`) inside it, at
    `<main>/.worktrees/wt3`, where sessions often place theirs. Each work
    tree holds a stub `scripts/nix-env.sh` that records an entry, so a
    dev-shell entry is seen.
    """

    config = worktree_config("M")
    LABELS = {"wt1": "L1", "wt2": "L2", "wt3": "L3"}
    TREES = ("wt1", "wt2", "wt3", "main")

    def tree_path(self, name: str) -> Path:
        if name == "main":
            return self.repo
        if name == "wt3":
            return self.repo / ".worktrees" / name
        return self.tmp / name

    def setUp(self) -> None:
        super().setUp()
        real = _real_tool("prek")
        assert real
        (self.bin / "prek").unlink()
        (self.bin / "prek").symlink_to(real)
        # The base commit, then a branch per linked worktree with its own
        # configuration, all before any hook is installed.
        self.run_ok(["git", "add", ".pre-commit-config.yaml"])
        self.run_ok(["git", "commit", "-q", "-m", "base"])
        for name, label in self.LABELS.items():
            self.run_ok(["git", "checkout", "-q", "-b", name])
            (self.repo / ".pre-commit-config.yaml").write_text(
                worktree_config(label), encoding="utf-8"
            )
            self.run_ok(["git", "commit", "-q", "-am", f"{label} configuration"])
            self.run_ok(["git", "checkout", "-q", "main"])

    def add_worktrees(self) -> dict[str, Path]:
        trees = {}
        for name in self.LABELS:
            tree = self.tree_path(name)
            self.run_ok(["git", "worktree", "add", "-q", str(tree), name])
            write_executable(tree / "scripts" / "nix-env.sh", STUB_NIX_ENV)
            trees[name] = tree
        return trees

    def install_shared(self, prek_store_path: str | None = None) -> None:
        """Agent Harbor's hooks for this hooks directory: the installer, run in
        the main checkout before the worktrees are added, writes the
        dispatcher; then each `<event>.d/50-agent-harbor` is the launcher
        rendered from the template with `prek_store_path`, which is what the
        installer is to write there."""
        assert prek_store_path
        self.install()
        for event in LAUNCHER_EVENTS:
            self.assert_dispatcher(event)
            self.place_facet(event, render_launcher(prek_store_path))

    def place_facet(self, event: str, body: bytes) -> None:
        facet = self.hook(f"{event}.d/{FACET}")
        facet.write_bytes(body)
        facet.chmod(0o755)

    def shared_fixture(self, prek_store_path: str | None = None) -> dict[str, Path]:
        self.install_shared(prek_store_path or REAL_PREK_STORE_PATH)
        trees = {"main": self.repo, **self.add_worktrees()}
        self.take_marks()
        return trees

    def label(self, tree: Path) -> str:
        return "M" if tree == self.repo else self.LABELS[tree.name]

    def remote_args(self, tree: Path) -> tuple[list[str], str]:
        """git's arguments and input for a pre-push run directly in `tree`:
        the remote, its URL, and one ref line pushing HEAD to a new branch."""
        head = self.run_ok(["git", "rev-parse", "HEAD"], cwd=tree).stdout.strip()
        ref = f"refs/heads/{tree.name}"
        return ["origin", f"file://{self.tmp / 'remote.git'}"], f"{ref} {head} {ref} {'0' * 40}\n"

    def take_dev_shell_entries(self) -> list[str]:
        entries = self.nix_env_entered_from()
        self.nix_env_record.unlink(missing_ok=True)
        return entries

    def run_dispatcher(
        self, event: str, tree: Path, stdin: str = "", **extra: str
    ) -> subprocess.CompletedProcess[str]:
        """The slot `H/<event>` run directly in `tree`, as git runs it: its
        status is the launcher's own, which `git commit` (1 for any refusal)
        and `git push` do not pass on, and git ignores a post-* status."""
        args: list[str] = []
        if event == "pre-push":
            args, stdin = self.remote_args(tree)
        return self.run_cmd(
            [str(self.hook(event)), *args], cwd=tree, stdin=stdin, **extra
        )

    def commit_without_hooks(self, tree: Path) -> None:
        """A new commit in `tree` that runs no hook (an empty hooks path for
        this one command), so a push that follows has a commit to check:
        prek skips a pre-push whose commits the remote already has."""
        no_hooks = self.tmp / "no-hooks"
        no_hooks.mkdir(exist_ok=True)
        self.run_ok(
            ["git", "-c", f"core.hooksPath={no_hooks}", "commit", "-q",
             "--allow-empty", "-m", f"to push from {tree.name}"],
            cwd=tree,
        )

    def assert_commit_runs_own_checks(self, tree: Path, cwd: Path | None = None) -> None:
        """A commit made in `tree`, or in its subdirectory `cwd`."""
        self.commit(cwd=cwd or tree)
        label = self.label(tree)
        self.assertEqual(
            self.take_marks(),
            [f"{label}:pre-commit:{tree}", f"{label}:post-commit:{tree}"],
            f"a commit in {tree.name}; {self.log.hint()}",
        )
        self.assertEqual(
            self.take_dev_shell_entries(),
            [],
            f"a commit in {tree.name} entered a dev shell; {self.log.hint()}",
        )

    def assert_push_runs_own_checks(self, tree: Path) -> None:
        self.commit_without_hooks(tree)
        self.push(cwd=None if tree == self.repo else tree)
        self.assertEqual(
            self.take_marks(),
            [f"{self.label(tree)}:pre-push:{tree}"],
            f"a push from {tree.name}; {self.log.hint()}",
        )
        self.assertEqual(
            self.take_dev_shell_entries(),
            [],
            f"a push from {tree.name} entered a dev shell; {self.log.hint()}",
        )


class WorktreeLauncherTests(WorktreeFixture):
    """In a hooks directory several work trees run, every commit and
    push runs the checks of the work tree it is made in, each once, with the
    real prek; a missing configuration, tool or pinned prek fails a blocking
    event by name and is reported on a post-* event
    (specs/Repository-Git-Hooks.md, "Body, where the hooks directory is run by
    more than one checkout"; Reprobuild's hook specification, §"Facet
    Composition", the pinned launcher). The launcher is placed by hand here,
    rendered from the template; LauncherInstallTests has the installer write
    it."""

    def test_a_commit_in_each_work_tree_runs_its_own_checks_once(self) -> None:
        trees = self.shared_fixture()
        for name in self.TREES:
            with self.subTest(tree=name):
                self.assert_commit_runs_own_checks(trees[name])
        # From a subdirectory of the worktree inside the main checkout.
        sub = trees["wt3"] / "sub" / "deeper"
        sub.mkdir(parents=True)
        with self.subTest(tree="wt3", cwd="sub/deeper"):
            self.assert_commit_runs_own_checks(trees["wt3"], cwd=sub)

    def test_a_push_from_each_work_tree_runs_its_own_checks_once(self) -> None:
        trees = self.shared_fixture()
        for name in self.TREES:
            with self.subTest(tree=name):
                self.assert_push_runs_own_checks(trees[name])

    def test_a_missing_configuration_fails_a_blocking_event_by_name(self) -> None:
        trees = self.shared_fixture()
        tree = trees["wt1"]
        config = tree / ".pre-commit-config.yaml"
        config.unlink()
        # The launcher's own refusal, not prek's: prek skips a missing
        # configuration silently when PREK_ALLOW_NO_CONFIG is set.
        named = f"the configuration {config} is missing or unreadable"
        for allow in ("", "1"):
            for event in ("pre-commit", "pre-push"):
                with self.subTest(event=event, PREK_ALLOW_NO_CONFIG=allow):
                    result = self.run_dispatcher(event, tree, PREK_ALLOW_NO_CONFIG=allow)
                    self.assertEqual(result.returncode, 1, self.log.hint())
                    self.assertIn(named, result.stderr, self.log.hint())
            with self.subTest(event="post-commit", PREK_ALLOW_NO_CONFIG=allow):
                result = self.run_dispatcher("post-commit", tree, PREK_ALLOW_NO_CONFIG=allow)
                self.assertEqual(result.returncode, 0, self.log.hint())
                self.assertIn(named, result.stderr, self.log.hint())
        with self.subTest(through="git"):
            self.assertIn(str(config), self.commit(cwd=tree, expect=1).stderr)
            self.commit_without_hooks(tree)
            self.assertIn(str(config), self.push(cwd=tree, expect=1).stderr)
            self.assertEqual(self.take_marks(), [], self.log.hint())
        # The other worktree still runs its own checks.
        with self.subTest(tree="wt2"):
            self.assert_commit_runs_own_checks(trees["wt2"])

    def test_a_missing_tool_fails_a_blocking_event_by_name(self) -> None:
        """Outside the dev shell a check's tool may be missing: the event fails
        and the message names the tool and says to enter the dev shell."""
        trees = self.shared_fixture()
        tree = trees["wt1"]
        (tree / ".pre-commit-config.yaml").write_text(
            worktree_config("L1", missing_tool=True), encoding="utf-8"
        )
        self.run_ok(["git", "add", ".pre-commit-config.yaml"], cwd=tree)
        # No flake.nix in the fixture, so no command to copy.
        fix = "enter the repository's dev shell"
        # The launcher's own sentence: prek names only the check, and its
        # output (passed through) may quote the entry.
        named = f"the check l1-tool could not start: its tool {MISSING_TOOL} is not on PATH"
        with self.subTest(through="git commit"):
            result = self.commit(cwd=tree, expect=1)
            self.assertIn(named, result.stderr, self.log.hint())
            self.assertIn(fix, result.stderr, self.log.hint())
        self.commit_without_hooks(tree)
        for event in ("pre-commit", "pre-push"):
            with self.subTest(event=event):
                result = self.run_dispatcher(event, tree)
                self.assertEqual(result.returncode, 1, self.log.hint())
                self.assertIn(named, result.stderr, self.log.hint())
                self.assertIn(fix, result.stderr, self.log.hint())
        with self.subTest(event="post-commit"):
            result = self.run_dispatcher("post-commit", tree)
            self.assertEqual(result.returncode, 0, self.log.hint())
            self.assertIn(named, result.stderr, self.log.hint())
        with self.subTest(through="git push"):
            result = self.push(cwd=tree, expect=1)
            self.assertIn(named, result.stderr, self.log.hint())
            self.assertIn(fix, result.stderr, self.log.hint())

    def printed(self, result: subprocess.CompletedProcess[str], what: str) -> str:
        """The command a refusal prints: exactly one, alone on its line."""
        lines = [x for x in result.stderr.splitlines() if "nix develop" in x]
        self.assertEqual(len(lines), 1, self.log.hint())
        self.assertRegex(lines[0], rf"^    cd '.*' && nix develop '.*' -c git {what} [.]{{3}}$")
        return lines[0]

    def assert_words_only(self, result: subprocess.CompletedProcess[str], what: str) -> None:
        self.assertNotIn("nix develop", result.stderr, self.log.hint())
        self.assertIn(
            f"enter the repository's dev shell and run the git {what} again",
            result.stderr, self.log.hint(),
        )

    def refusing_tree(self, name: str, config: str | None = None) -> Path:
        """A linked worktree whose commits and pushes are refused: a check's
        tool is missing."""
        tree = self.tmp / name
        self.run_ok(["git", "worktree", "add", "-q", str(tree), "-b", f"for-{name.encode().hex()}"])
        (tree / ".pre-commit-config.yaml").write_text(
            config or worktree_config("L1", missing_tool=True), encoding="utf-8"
        )
        self.run_ok(["git", "add", ".pre-commit-config.yaml"], cwd=tree)
        return tree

    def add_flake(self, tree: Path) -> None:
        (tree / "flake.nix").write_text("{ }\n", encoding="utf-8")
        self.run_ok(["git", "add", "flake.nix"], cwd=tree)

    def test_the_printed_command_makes_the_commit_and_the_push(self) -> None:
        """A check's tool is missing in a work tree whose path holds a space
        and a quote. The refusal prints a command alone on its line; copied,
        with git's arguments in place of the dots, it makes the commit (and the
        push) from any folder, another repository's included. `nix develop` is
        a stand-in that adds the tool to PATH."""
        self.shared_fixture()
        tree = self.refusing_tree("it's a tree")
        shell = self.tmp / "dev-shell"
        write_executable(shell / MISSING_TOOL, "#!/bin/sh\nexit 0\n")
        write_executable(
            self.bin / "nix",
            '#!/bin/sh\n[ "$1" = develop ] && [ -f "$2/flake.nix" ] && [ "$3" = -c ] || exit 98\n'
            f'shift 3\nPATH="{shell}:$PATH" exec "$@"\n',
        )
        self.assert_words_only(self.commit(cwd=tree, expect=1), "commit")
        (tree / "flake.nix").write_text("{ }\n", encoding="utf-8")
        self.assert_words_only(self.commit(cwd=tree, expect=1), "commit")  # not tracked
        self.add_flake(tree)
        self.take_marks()

        def subject(where: Path) -> str:
            return self.run_ok(["git", "log", "-1", "--format=%s"], cwd=where).stdout.strip()

        # Refused through git -C from another repository with staged work, and
        # run again there: that repository is left alone.
        other = self.repo
        (other / "staged-here").write_text("x", encoding="utf-8")
        self.run_ok(["git", "add", "staged-here"], cwd=other)
        before = subject(other)
        refused = self.run_cmd(["git", "-C", str(tree), "commit", "-q", "-m", "x"], cwd=other)
        self.assertEqual(refused.returncode, 1, self.log.hint())
        line = self.printed(refused, "commit")
        self.run_ok(["sh", "-c", line.replace("...", "-q -m 'by the command'")], cwd=other)
        self.assertEqual((subject(tree), subject(other)), ("by the command", before))
        self.assertIn(f"L1:pre-commit:{tree}", self.take_marks(), self.log.hint())

        # Refused in a subfolder: a path given relative to it still fits.
        sub = tree / "sub's"
        sub.mkdir()
        (sub / "file").write_text("x", encoding="utf-8")
        self.run_ok(["git", "add", "file"], cwd=sub)
        refused = self.run_cmd(["git", "commit", "-q", "-m", "x", "file"], cwd=sub)
        self.assertEqual(refused.returncode, 1, self.log.hint())
        line = self.printed(refused, "commit")
        self.run_ok(["sh", "-c", line.replace("...", "-q -m 'of a file' file")], cwd=self.tmp)
        self.assertEqual(subject(tree), "of a file")

        remote = self.tmp / "remote.git"
        self.run_ok(["git", "init", "-q", "--bare", str(remote)])
        self.run_ok(["git", "remote", "add", "origin", f"file://{remote}"])
        push = "-q origin HEAD:refs/heads/spaced"
        refused = self.run_cmd(["git", "push", *push.split()], cwd=tree)
        self.assertEqual(refused.returncode, 1, self.log.hint())
        line = self.printed(refused, "push")
        self.run_ok(["sh", "-c", line.replace("...", push)], cwd=self.tmp)
        self.run_ok(["git", "rev-parse", "--verify", "refs/heads/spaced"], cwd=remote)
        post = self.run_dispatcher("post-commit", tree)
        self.assertEqual(post.returncode, 0, self.log.hint())
        self.assertIn(MISSING_TOOL, post.stderr, self.log.hint())
        self.assertIn("Start git from the repository's dev shell", post.stderr)
        self.assertNotIn("nix develop", post.stderr, "the commit is already made")

    def test_a_check_that_exits_127_gets_the_printed_command(self) -> None:
        """The check starts, and a program it runs is missing: prek reports
        status 127 on its standard output. A check that only prints such a
        line, or fails otherwise, gets no advice."""
        self.shared_fixture()
        for name, entry, advised in (
            ("t-127", f"sh -c {MISSING_TOOL}", True),
            ("t-prints", "sh -c 'echo \"- exit code: 127\"; exit 1'", False),
            ("t-fails-1", "sh -c 'exit 1'", False),
        ):
            with self.subTest(entry=entry):
                config = worktree_config("L1", missing_tool=True).replace(
                    f"entry: {MISSING_TOOL} --check", f"entry: {entry}"
                )
                tree = self.refusing_tree(name, config)
                self.add_flake(tree)
                refused = self.commit(cwd=tree, expect=1)
                self.assertIn("exit code: ", refused.stdout + refused.stderr, self.log.hint())
                if advised:
                    self.assertIn("status 127", refused.stderr, self.log.hint())
                    self.printed(refused, "commit")
                    post = self.run_dispatcher("post-commit", tree)
                    self.assertEqual(post.returncode, 0, self.log.hint())
                else:
                    self.assertNotIn("dev shell", refused.stderr, self.log.hint())

    def test_a_commit_in_a_terminal(self) -> None:
        """git's output is a terminal: the advice after status 127 is printed,
        colour forced or not, and a check's own output is still no terminal."""
        self.shared_fixture()
        for name, entry, advised, env in (
            ("tty-127", f"sh -c {MISSING_TOOL}", True, {}),
            ("tty-127-colour", f"sh -c {MISSING_TOOL}", True, {"PREK_COLOR": "always"}),
            ("tty-check", "sh -c 'test ! -t 1 && test ! -t 2'", False, {}),
        ):
            with self.subTest(name=name):
                config = worktree_config("L1", missing_tool=True).replace(
                    f"entry: {MISSING_TOOL} --check", f"entry: {entry}"
                )
                tree = self.refusing_tree(name, config)
                self.add_flake(tree)
                ours, theirs = pty.openpty()
                with subprocess.Popen(
                    ["git", "commit", "-q", "-m", "x"], cwd=tree, stdin=subprocess.DEVNULL,
                    stdout=theirs, stderr=theirs,
                    env={**self.env(), "TERM": "xterm-256color", **env},
                ) as process:
                    os.close(theirs)
                    output = b""
                    while True:
                        try:
                            chunk = os.read(ours, 65536)
                        except OSError:  # Linux: the other end is closed
                            break
                        if not chunk:
                            break
                        output += chunk
                    status = process.wait(timeout=COMMAND_BOUND_SECONDS)
                os.close(ours)
                text = output.decode(errors="replace")
                self.assertEqual(status, 1 if advised else 0, text)
                self.assertEqual("&& nix develop '" in text, advised, text)

    def test_no_command_is_printed_where_it_could_not_work(self) -> None:
        self.shared_fixture()
        for name in ("a#b", "a?bc", "a\x1b[1mbcd", "a\nbcdef"):
            with self.subTest(tree=name):
                tree = self.refusing_tree(name)
                self.add_flake(tree)
                self.assert_words_only(self.commit(cwd=tree, expect=1), "commit")
        # An event other than a commit or a push: words, and the right ones.
        tree = self.refusing_tree(
            "merging", worktree_config("L1", missing_tool=True).replace(
                f"stages: [{', '.join(LAUNCHER_EVENTS)}]",
                "stages: [pre-merge-commit, pre-rebase]",
            ),
        )
        self.add_flake(tree)
        for event, again in (("pre-merge-commit", "git commit"), ("pre-rebase", "git command")):
            with self.subTest(event=event):
                self.hook(f"{event}.d").mkdir()
                self.place_facet(event, render_launcher(str(REAL_PREK_STORE_PATH)))
                args = ["main"] if event == "pre-rebase" else []
                result = self.run_cmd([str(self.hook(f"{event}.d/{FACET}")), *args], cwd=tree)
                self.assertEqual(result.returncode, 1, self.log.hint())
                self.assertNotIn("nix develop", result.stderr, self.log.hint())
                self.assertIn(f"dev shell and run the {again} again", result.stderr)
        # A script of the tree that is gone is not a tool of the dev shell.
        tree = self.refusing_tree(
            "no-script", worktree_config("L1", missing_tool=True).replace(
                f"entry: {MISSING_TOOL}", "entry: ./scripts/gone.sh"
            ),
        )
        self.add_flake(tree)
        refused = self.commit(cwd=tree, expect=1)
        self.assertIn("./scripts/gone.sh, or the interpreter", refused.stderr, self.log.hint())
        self.assertNotIn("dev shell", refused.stderr, self.log.hint())
        left = [x.name for x in self.tmp.glob("ah-launcher.*")]
        self.assertEqual(left, [], "the launcher leaves no temporary folder")

    def test_a_missing_pinned_prek_fails_closed_with_another_prek_on_path(
        self,
    ) -> None:
        """The pinned closure is gone and a prek is on PATH: a blocking event
        fails naming the path and the fix, a post-* event reports, and the
        prek on PATH never runs (it would append `prek:<event>`)."""
        (self.bin / "prek").unlink()
        write_executable(
            self.bin / "prek", STUB_PREK.replace("__PYTHON__", sys.executable)
        )
        trees = self.shared_fixture(MISSING_PREK_STORE_PATH)
        for name in self.TREES:
            tree = trees[name]
            for event in ("pre-commit", "pre-push", "post-commit"):
                with self.subTest(tree=name, event=event):
                    result = self.run_dispatcher(event, tree)
                    expected = 0 if event.startswith("post-") else 1
                    self.assertEqual(result.returncode, expected, self.log.hint())
                    self.assertIn(MISSING_PREK_STORE_PATH, result.stderr, self.log.hint())
                    for fix in ("repro health --fix", "scripts/install-git-hooks.sh"):
                        self.assertIn(fix, result.stderr, self.log.hint())
                    self.assertEqual(self.take_marks(), [], self.log.hint())
            with self.subTest(tree=name, through="git"):
                result = self.commit(cwd=tree, expect=1)
                self.assertIn(MISSING_PREK_STORE_PATH, result.stderr, self.log.hint())
                self.assertEqual(self.take_marks(), [], self.log.hint())

    def test_no_command_of_the_launcher_comes_from_a_work_tree(self) -> None:
        """A dev shell puts the checkout's own directories first on PATH, as
        absolute entries. Stubs of the launcher's own commands there (in the
        work tree committing, and in the main checkout around the nested
        worktree) are never run, on a commit or on a check whose tool is
        missing. prek and the checks keep the PATH they were given, so `git`
        (which prek runs) is not stubbed."""
        trees = self.shared_fixture()
        commands = ("mktemp", "tee", "cat", "grep", "sed", "awk", "rmdir")
        stub = '#!/bin/sh\necho "tree-file:$0" >>"$AH_TEST_MARKS"\nexit 97\n'
        for name in ("main", "wt1", "wt2", "wt3"):
            for command in commands:
                write_executable(trees[name] / "dev-bin" / command, stub)
        for name in ("wt1", "wt3"):
            tree = trees[name]
            path = f"{tree / 'dev-bin'}:{self.repo / 'dev-bin'}:{self.env()['PATH']}"
            with self.subTest(tree=name):
                self.commit(cwd=tree, PATH=path)
                label = self.label(tree)
                self.assertEqual(
                    self.take_marks(),
                    [f"{label}:pre-commit:{tree}", f"{label}:post-commit:{tree}"],
                    self.log.hint(),
                )
        tree = trees["wt2"]
        (tree / ".pre-commit-config.yaml").write_text(
            worktree_config("L2", missing_tool=True), encoding="utf-8"
        )
        self.run_ok(["git", "add", ".pre-commit-config.yaml"], cwd=tree)
        path = f"{tree / 'dev-bin'}:{self.env()['PATH']}"
        with self.subTest(tree="wt2", tool="missing"):
            result = self.commit(cwd=tree, expect=1, PATH=path)
            self.assertIn(
                f"the check l2-tool could not start: its tool {MISSING_TOOL}",
                result.stderr,
                self.log.hint(),
            )
            self.assertFalse(
                [m for m in self.take_marks() if m.startswith("tree-file:")],
                self.log.hint(),
            )

    def test_a_legacy_file_beside_the_launcher_is_never_run(self) -> None:
        """prek runs `<hook dir>/<event>.legacy` when it exists; a file in
        `<event>.d` is run only by the dispatcher, which skips that name."""
        trees = self.shared_fixture()
        for event in LAUNCHER_EVENTS:
            write_executable(
                self.hook(f"{event}.d/{event}.legacy"),
                f'#!/bin/sh\necho "legacy:{event}" >>"$AH_TEST_MARKS"\n',
            )
        self.assert_commit_runs_own_checks(trees["wt1"])
        self.assert_push_runs_own_checks(trees["wt1"])

    def test_negative_control_a_launcher_running_the_main_configuration_fails(
        self,
    ) -> None:
        """A facet that runs the main work tree's configuration in every work
        tree, through the same pinned prek, must fail the commit and push
        checks above, and fail them on the configuration that ran."""
        trees = self.shared_fixture()
        main_config = self.repo / ".pre-commit-config.yaml"
        mutant = (
            "#!/bin/sh\n# facet-config: .pre-commit-config.yaml\n"
            "# Negative control: the main work tree's configuration everywhere.\n"
            'HERE="$(cd "$(dirname "$0")" && pwd)"\n'
            'event="${HERE##*/}"; event="${event%.d}"\n'
            f'exec {REAL_PREK_STORE_PATH}/bin/prek hook-impl --config "{main_config}" '
            '--hook-dir "$HERE" --script-version 4 --hook-type="$event" -- "$@"\n'
        )
        self.assert_mutant_is_caught(trees, mutant.encode())

    def test_negative_control_the_launcher_with_the_main_configuration_fails(
        self,
    ) -> None:
        """The launcher itself with its one configuration line pointed at the
        main work tree: the same checks catch it."""
        trees = self.shared_fixture()
        line = b"ah_config=$ah_top/$ah_config_rel\n"
        launcher = render_launcher(REAL_PREK_STORE_PATH)
        self.assertEqual(launcher.count(line), 1, "the mutated line moved")
        main_config = self.repo / ".pre-commit-config.yaml"
        self.assert_mutant_is_caught(
            trees, launcher.replace(line, f"ah_config={main_config}\n".encode())
        )

    def assert_mutant_is_caught(self, trees: dict[str, Path], mutant: bytes) -> None:
        for event in LAUNCHER_EVENTS:
            self.place_facet(event, mutant)
        tree = trees["wt1"]
        with self.assertRaises(AssertionError) as caught:
            self.assert_commit_runs_own_checks(tree)
        self.assertIn(f"M:pre-commit:{tree}", str(caught.exception))
        with self.assertRaises(AssertionError) as caught:
            self.assert_push_runs_own_checks(tree)
        self.assertIn(f"M:pre-push:{tree}", str(caught.exception))
        # The same mutant passes in the main work tree: the checks above tell
        # the configurations apart, nothing else.
        self.assert_commit_runs_own_checks(self.repo)

    def test_an_unsubstituted_placeholder_refuses_a_blocking_event(self) -> None:
        """The template written as it is names no pinned prek, and a launcher
        whose line 2 is still the placeholder declares no configuration:
        each is refused by name, and nothing runs."""
        trees = self.shared_fixture()
        launcher = render_launcher(REAL_PREK_STORE_PATH)
        config_line = f"# facet-config: {LAUNCHER_CONFIG}\n".encode()
        self.assertEqual(launcher.count(config_line), 1)
        for name, body, named in (
            ("the template", LAUNCHER_TEMPLATE.read_bytes(), LAUNCHER_PREK_PLACEHOLDER),
            (
                "line 2 unsubstituted",
                launcher.replace(config_line, f"{LAUNCHER_CONFIG_PLACEHOLDER}\n".encode()),
                LAUNCHER_CONFIG_PLACEHOLDER,
            ),
        ):
            for event in LAUNCHER_EVENTS:
                self.place_facet(event, body)
            for event in LAUNCHER_EVENTS:
                with self.subTest(body=name, event=event):
                    result = self.run_dispatcher(event, trees["wt1"])
                    self.assertEqual(
                        result.returncode, 0 if event.startswith("post-") else 1
                    )
                    self.assertIn(named, result.stderr, self.log.hint())
                    self.assertEqual(self.take_marks(), [], self.log.hint())



# The systems a closure row may name (pinned-launcher-lib.sh).
LAUNCHER_SYSTEMS = ("x86_64-linux", "aarch64-linux", "x86_64-darwin", "aarch64-darwin")
# The sentence every report of an unwritten launcher starts from.
NO_LAUNCHER = "no pinned launcher"


class LauncherInstallTests(WorktreeFixture):
    """The installer writes Agent Harbor's pinned launcher into a hooks
    directory several work trees run (specs/Repository-Git-Hooks.md, "The
    pinned launcher"): from the listed template and the closure row for the
    host's system that the installer's own checkout has committed; after its
    copy of the rows and the garbage-collection root of the store path; and
    only where it can. Where it cannot, it writes nothing, says why, and a
    launcher in place stays.

    The fixture repository's committed `hook-launchers/` file lists the real
    prek's store path for this host, and the fixture Nix state (the stub
    nix-store) holds it valid. No test reaches the real store."""

    def setUp(self) -> None:
        super().setUp()
        self.assertIsNotNone(REAL_PREK_STORE_PATH, "the real prek has no store path")
        self.prek = str(REAL_PREK_STORE_PATH)
        system = launcher_lib("ah_launcher_system")
        self.assertEqual(system.returncode, 0, system.stderr)
        self.system = system.stdout.decode().strip()
        self.other_system = next(s for s in LAUNCHER_SYSTEMS if s != self.system)
        self.good_rows = [self.row(self.prek)]
        self.commit_rows(self.good_rows)
        self.nix_mark(self.prek)

    # --- helpers -------------------------------------------------------------

    def row(self, path: str, *, system: str | None = None, sha: str | None = None) -> str:
        """A closure row for `path`: by default for this host, with the
        sha256 of the launcher the library writes with it."""
        if sha is None:
            sha = row_sha256(render_launcher(path))
        return f"{system or self.system} 0.3.11 {path} {sha}"

    def commit_rows(self, rows: list[str]) -> bytes:
        """Commit `rows` as the main checkout's closure rows file, without
        running a hook; returns the file's committed bytes."""
        data = (
            f"# Closure rows of {LAUNCHER_NAME} (fixture)\n" + "".join(r + "\n" for r in rows)
        ).encode()
        rows_file = self.repo / "hook-launchers" / f"{LAUNCHER_NAME}.closures"
        rows_file.parent.mkdir(exist_ok=True)
        rows_file.write_bytes(data)
        no_hooks = self.tmp / "no-hooks"
        no_hooks.mkdir(exist_ok=True)
        self.run_ok(["git", "add", str(rows_file)])
        self.run_ok(
            ["git", "-c", f"core.hooksPath={no_hooks}", "commit", "-q", "--allow-empty",
             "-m", "closure rows"]
        )
        return data

    def head(self) -> str:
        return self.run_ok(["git", "rev-parse", "HEAD"]).stdout.strip()

    def facet_path(self, event: str) -> Path:
        return self.hook(f"{event}.d/{FACET}")

    def assert_launchers(self, path: str | None = None) -> None:
        """Every event's `50-agent-harbor` is the launcher for `path`."""
        expected = render_launcher(path or self.prek)
        for event in LAUNCHER_EVENTS:
            facet = self.facet_path(event)
            self.assertTrue(facet.is_file(), f"no {facet}; {self.log.hint()}")
            self.assertEqual(facet.read_bytes(), expected, f"{event}: {self.log.hint()}")
            self.assertEqual(stat.S_IMODE(facet.stat().st_mode), 0o755, self.log.hint())

    def assert_no_facet(self) -> None:
        self.assertEqual(sorted(self.hooks.glob(f"*.d/{FACET}")), [], self.log.hint())

    def reset_hooks(self) -> None:
        shutil.rmtree(self.hooks)
        self.hooks.mkdir()

    def state(self) -> dict:
        return self.snapshot(self.state_dir) if self.state_dir.exists() else {}

    def add_root_calls(self) -> list[dict]:
        return [c for c in self.nix_calls() if "--add-root" in c["args"]]

    def marks_of(self, action, tree: Path) -> list[str]:
        action(tree)
        return self.take_marks()

    def commit_in(self, tree: Path) -> None:
        self.commit(cwd=tree)

    def push_from(self, tree: Path) -> None:
        self.commit_without_hooks(tree)
        self.push(cwd=None if tree == self.repo else tree)

    def assert_each_tree_runs_its_own_checks(self, trees: dict[str, Path]) -> None:
        for name in self.TREES:
            with self.subTest(tree=name):
                self.assert_commit_runs_own_checks(trees[name])
                self.assert_push_runs_own_checks(trees[name])

    # --- writing the launcher ---------------------------------------------------

    def test_the_launcher_is_written_beside_reprobuild_s_default_facet(self) -> None:
        self.add_worktrees()
        self.plant("pre-commit.d/50-prek", self.PREK_FACET)
        result = self.install()
        self.assert_launchers()
        self.assertIn("runs twice for now", result.stderr, self.log.hint())
        self.assertEqual(self.hook("pre-commit.d/50-prek").read_text(), self.PREK_FACET)

    def test_a_fresh_install_with_worktrees_checks_each_work_tree_once(self) -> None:
        """The worktrees exist before the first install."""
        trees = {"main": self.repo, **self.add_worktrees()}
        self.install()
        self.assert_launchers()
        for event in LAUNCHER_EVENTS:
            self.assert_dispatcher(event)
        self.assert_each_tree_runs_its_own_checks(trees)

    def test_behind_reprobuilds_dispatcher_each_work_tree_is_checked_once(self) -> None:
        """Reprobuild's installer moved the dispatcher, then a worktree was added."""
        for older in (False, True):
            with self.subTest(older_revision=older):
                if older:
                    for event in LAUNCHER_EVENTS:
                        self.plant(f"{event}.repro-local", self.older_dispatcher())
                else:
                    self.install()
                    self.reprobuild_v0(events=LAUNCHER_EVENTS, managed=False)
                    trees = {"main": self.repo, **self.add_worktrees()}
                self.install()
                self.assert_launchers()
                self.assert_each_tree_runs_its_own_checks(trees)

    def test_an_install_after_a_worktree_was_added_replaces_the_single_checkout_body(
        self,
    ) -> None:
        self.install()
        for event in LAUNCHER_EVENTS:
            self.assert_real_facet(event)
        trees = {"main": self.repo, **self.add_worktrees()}
        # Until the installer runs again, the old body refuses the worktrees.
        for result in (
            self.commit(cwd=trees["wt1"], expect=1),
            self.push(cwd=trees["wt1"], expect=1),
        ):
            self.assertIn(
                f"Run scripts/install-git-hooks.sh in {self.repo}, with", result.stderr
            )
        self.assertEqual(self.take_marks(), [], self.log.hint())
        self.install()
        self.assert_launchers()
        self.assert_each_tree_runs_its_own_checks(trees)

    def test_an_install_in_the_main_tree_serves_a_worktree_with_fewer_events(
        self,
    ) -> None:
        """The refusal names the main work tree for the install: a worktree
        whose configuration installs fewer events is served by it for all."""
        self.install()
        tree = self.add_worktrees()["wt1"]
        config = tree / ".pre-commit-config.yaml"
        text = config.read_text(encoding="utf-8")
        fewer = text.replace(
            "default_install_hook_types: [pre-commit, pre-push, post-commit]",
            "default_install_hook_types: [pre-commit]",
        )
        self.assertNotEqual(fewer, text)
        config.write_text(fewer, encoding="utf-8")
        self.run_ok(["git", "add", ".pre-commit-config.yaml"], cwd=tree)
        self.commit(cwd=tree, expect=1)
        self.push(cwd=tree, expect=1)
        self.assertEqual(self.take_marks(), [], self.log.hint())
        self.install()
        self.assert_launchers()
        self.assert_commit_runs_own_checks(tree)
        self.assert_push_runs_own_checks(tree)

    def test_a_second_install_changes_nothing_byte_for_byte(self) -> None:
        self.add_worktrees()
        self.install()
        self.assert_launchers()
        before = (self.snapshot(), self.state())
        for _ in range(2):
            self.install()
            self.assertEqual((self.snapshot(), self.state()), before, self.log.hint())

    def test_the_rows_copy_and_the_root_come_before_the_launcher_and_are_reasserted(
        self,
    ) -> None:
        self.add_worktrees()
        facets = [self.facet_path(event) for event in LAUNCHER_EVENTS]
        watch = ":".join(str(p) for p in (self.rows_copy, *facets))
        self.install(AH_TEST_NIX_WATCH=watch)
        rows = (self.repo / "hook-launchers" / f"{LAUNCHER_NAME}.closures").read_bytes()
        expected_copy = f"# revision {self.head()}\n".encode() + rows
        root = self.gc_root(self.prek)

        def assert_copy_and_root(calls_before: int) -> dict:
            self.assertEqual(self.rows_copy.read_bytes(), expected_copy, self.log.hint())
            self.assertTrue(root.is_symlink(), f"no root {root}; {self.log.hint()}")
            self.assertEqual(os.readlink(root), self.prek, self.log.hint())
            calls = self.add_root_calls()[calls_before:]
            self.assertEqual(len(calls), 1, f"one root per run; {self.log.hint()}")
            self.assertIn(self.prek, calls[0]["args"], self.log.hint())
            self.assertIn(str(root), calls[0]["args"], self.log.hint())
            self.assertIn(f"root {root} {self.prek}", self.nix_events(), self.log.hint())
            return calls[0]

        self.assertTrue(self.rows_copy.is_file(), f"no {self.rows_copy}; {self.log.hint()}")
        call = assert_copy_and_root(0)
        # When the root was registered, the copy was in place and no launcher was.
        self.assertEqual(
            call["watch"][str(self.rows_copy)],
            hashlib.sha256(expected_copy).hexdigest(),
            self.log.hint(),
        )
        for facet in facets:
            self.assertEqual(call["watch"][str(facet)], "absent", self.log.hint())
        self.assert_launchers()

        # Re-asserted: a copy edited, a root retargeted; then both removed.
        self.rows_copy.write_text("# revision " + "0" * 40 + "\n", encoding="utf-8")
        root.unlink()
        root.symlink_to("/nonexistent")
        self.install()
        assert_copy_and_root(1)
        self.rows_copy.unlink()
        root.unlink()
        self.install()
        assert_copy_and_root(2)
        self.assert_launchers()

    def test_the_launcher_replaces_the_bridge_of_its_earlier_wrapper(self) -> None:
        """Agent Harbor's earlier wrapper (K5) in the slot of a shared hooks
        directory: T2 keeps it behind the bridge, the launcher then replaces
        the bridge, and T5 removes the kept wrapper. Each work tree's checks
        run once."""
        trees = self.add_worktrees()
        for event in EVENTS:
            self.plant(event, k5(event))
        self.install()
        self.assert_launchers()
        for event in EVENTS:
            self.assert_dispatcher(event)
            self.assertFalse(self.hook(f"{event}.agent-harbor-v0").exists(), self.log.hint())
        self.assert_commit_runs_own_checks(trees["wt1"])
        self.assert_push_runs_own_checks(trees["wt2"])

    def test_after_reprobuilds_t1_the_wrapper_behind_it_becomes_the_stub(self) -> None:
        """Reprobuild's earlier dispatcher with Agent Harbor's wrapper chained
        at `.repro-local`; once Reprobuild's installer has converted the slot
        (T1), the launcher is written and the wrapper becomes the superseded
        stub (T3): each check still runs once, the work tree's own first."""
        trees = self.add_worktrees()
        for event in EVENTS:
            self.plant(event, k1(event))
            self.plant(f"{event}.repro-local", k5(event))
            self.plant(f"{event}.repro-managed", k2(event))
        self.reprobuild()
        self.install()
        self.assert_launchers()
        for event in EVENTS:
            self.assertEqual(
                sha256(self.hook(f"{event}.repro-local")), SUPERSEDED_SHA256, self.log.hint()
            )
        tree = trees["wt1"]
        self.assertEqual(
            self.marks_of(self.commit_in, tree),
            [f"L1:pre-commit:{tree}", "managed:pre-commit", f"L1:post-commit:{tree}"],
            self.log.hint(),
        )
        self.assertEqual(
            self.marks_of(self.push_from, tree),
            [f"L1:pre-push:{tree}", "managed:pre-push"],
            self.log.hint(),
        )

    # --- one copy of the rows for every checkout ---------------------------------

    def other_row(self, name: str, hash_char: str) -> str:
        """A row for another system: it changes which rows are listed, not
        which row this host's launcher is written from."""
        return self.row(store_path(name, hash_char), system=self.other_system)

    def test_an_older_branch_after_a_newer_one_leaves_the_rows_copy(self) -> None:
        self.add_worktrees()
        self.commit_rows([*self.good_rows, self.other_row("prek-0.4.0", "c")])
        self.install()
        self.assert_launchers()
        before = (self.snapshot(), self.state())
        # An older branch's rows, committed later: they lack the newer row.
        self.commit_rows(self.good_rows)
        self.install()
        self.assertEqual((self.snapshot(), self.state()), before, self.log.hint())

    def test_a_newer_branch_after_an_older_one_replaces_the_rows_copy(self) -> None:
        self.add_worktrees()
        self.install()
        data = self.commit_rows([*self.good_rows, self.other_row("prek-0.4.0", "c")])
        self.install()
        self.assertEqual(
            self.rows_copy.read_bytes(),
            f"# revision {self.head()}\n".encode() + data,
            self.log.hint(),
        )
        self.assert_launchers()

    def test_a_diverged_rows_copy_is_kept_and_the_install_fails(self) -> None:
        """Two branches each added a row: the copy stays, the install fails
        naming both revisions, and a launcher is written only from a row the
        copy holds."""
        self.add_worktrees()
        self.commit_rows([*self.good_rows, self.other_row("prek-0.4.0", "c")])
        first = self.head()
        self.install()
        copy = self.rows_copy.read_bytes()
        with self.subTest(row="this host's row is in the copy"):
            self.commit_rows([*self.good_rows, self.other_row("prek-0.4.1", "d")])
            second = self.head()
            self.reset_hooks()
            result = self.install_status()
            self.assertNotEqual(result.returncode, 0, self.log.hint())
            for text in (first, second, "diverged"):
                self.assertIn(text, result.stderr, self.log.hint())
            self.assertEqual(self.rows_copy.read_bytes(), copy, self.log.hint())
            self.assert_launchers()
        with self.subTest(row="this host's row is not in the copy"):
            self.commit_rows([*self.good_rows, self.row(store_path("prek-0.4.2", "f"))])
            third = self.head()
            before = self.snapshot()
            result = self.install_status()
            self.assertNotEqual(result.returncode, 0, self.log.hint())
            for text in (first, third, "diverged", NO_LAUNCHER):
                self.assertIn(text, result.stderr, self.log.hint())
            self.assertEqual(self.rows_copy.read_bytes(), copy, self.log.hint())
            self.assertEqual(self.snapshot(), before, self.log.hint())
            self.assert_launchers()

    def test_an_uncommitted_edit_of_the_rows_is_not_used(self) -> None:
        """The copy names a commit and holds what that commit holds: a row
        added to the working-tree file and not committed changes nothing."""
        self.add_worktrees()
        self.install()
        before = (self.snapshot(), self.state())
        rows_file = self.repo / "hook-launchers" / f"{LAUNCHER_NAME}.closures"
        with rows_file.open("a", encoding="utf-8") as handle:
            handle.write(self.row(store_path("prek-0.4.4", "h")) + "\n")
        self.install()
        self.assertEqual((self.snapshot(), self.state()), before, self.log.hint())

    def test_a_kept_copy_gives_its_own_newest_row_whichever_branch_installs(
        self,
    ) -> None:
        """A newer branch lists a newer prek for this host; an install from an
        older branch afterwards keeps the copy and writes the launcher from
        the copy's newest row for this host, so the hooks directory does not
        depend on which worktree installed last."""
        self.add_worktrees()
        newer = store_path("prek-0.4.0", "c")
        self.nix_mark(newer, "substitutable")
        self.commit_rows([*self.good_rows, self.row(newer)])
        self.install()
        self.assert_launchers(newer)
        before = (self.snapshot(), self.state())
        self.commit_rows(self.good_rows)
        self.install()
        self.assertEqual((self.snapshot(), self.state()), before, self.log.hint())

    def test_an_event_one_configuration_does_not_install_keeps_its_launcher(
        self,
    ) -> None:
        """Each work tree's configuration names its own events, and the
        launcher serves them all: an install whose configuration drops an
        event removes no launcher from a shared hooks directory."""
        self.add_worktrees()
        self.install()
        self.assert_launchers()
        config = self.repo / ".pre-commit-config.yaml"
        config.write_text(
            config.read_text(encoding="utf-8").replace(
                "default_install_hook_types: [pre-commit, pre-push, post-commit]",
                "default_install_hook_types: [pre-commit, pre-push]",
            ),
            encoding="utf-8",
        )
        self.assertIn(
            "default_install_hook_types: [pre-commit, pre-push]\n",
            config.read_text(encoding="utf-8"),
        )
        self.install()
        self.assert_launchers()

    def test_a_listed_closure_not_on_the_host_is_fetched_then_rooted(self) -> None:
        self.nix_reset()
        self.nix_mark(self.prek, "substitutable")
        trees = self.add_worktrees()
        self.install()
        self.assertEqual(
            self.nix_events(),
            [f"substituted {self.prek}", f"root {self.gc_root(self.prek)} {self.prek}"],
            self.log.hint(),
        )
        self.assert_launchers()
        self.assert_commit_runs_own_checks(trees["wt1"])

    def test_report_mode_names_the_launcher_and_writes_nothing(self) -> None:
        self.add_worktrees()
        before = (self.snapshot(), self.state())
        result = self.install("--report")
        self.assertIn("would write the pinned launcher", result.stderr, self.log.hint())
        self.assertEqual((self.snapshot(), self.state()), before, self.log.hint())
        self.assertEqual(self.add_root_calls(), [], "report mode registers no root")
        self.assertEqual(self.nix_events(), [], "report mode fetches nothing")

    def test_a_hooks_directory_no_longer_shared_gets_the_single_checkout_body(
        self,
    ) -> None:
        trees = self.add_worktrees()
        self.install()
        self.assert_launchers()
        for tree in trees.values():
            self.run_ok(["git", "worktree", "remove", "--force", str(tree)])
        self.install()
        for event in LAUNCHER_EVENTS:
            self.assert_real_facet(event)
        self.assertTrue(self.gc_root(self.prek).is_symlink(), "the root stays")
        self.assertTrue(self.rows_copy.is_file(), "the copy stays")

    def test_either_launcher_of_an_event_no_longer_installed_is_removed(self) -> None:
        """In a hooks directory one checkout runs: the current template's
        launcher and the earlier one's are both its own."""
        config = self.repo / ".pre-commit-config.yaml"
        for template in (LAUNCHER_TEMPLATE, OLDER_LAUNCHER_TEMPLATE):
            with self.subTest(template=template.name):
                config.write_text(worktree_config("M"), encoding="utf-8")
                self.install()
                self.place_facet("pre-push", render_launcher(self.prek, template=template))
                config.write_text(
                    worktree_config("M").replace(
                        f"default_install_hook_types: [{', '.join(LAUNCHER_EVENTS)}]",
                        "default_install_hook_types: [pre-commit]",
                    ),
                    encoding="utf-8",
                )
                self.install("--report")
                self.assertTrue(self.facet_path("pre-push").exists(), self.log.hint())
                self.install()
                self.assertFalse(self.facet_path("pre-push").exists(), self.log.hint())
                self.assertTrue(self.facet_path("pre-commit").exists(), self.log.hint())

    # --- where it cannot be written ------------------------------------------------

    def test_no_launcher_is_written_and_one_in_place_stays(self) -> None:
        """Each case, from nothing installed and from a listed launcher in
        place: no launcher is written, the reason is named, the hooks
        directory is unchanged, and the exit status says whether it failed."""
        self.add_worktrees()
        other_system = next(s for s in LAUNCHER_SYSTEMS if s != self.system)
        unfetchable = store_path("prek-9.9.9", "b")
        (self.repo / ".pre-commit-config.yml").write_text(
            (self.repo / ".pre-commit-config.yaml").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        cases = (
            # (case, rows to commit, install arguments, environment, named, failure)
            ("no row for this system", [self.row(self.prek, system=other_system)], [], {},
             [f"the closure rows list no row for {self.system}"], False),
            ("a closure that cannot be fetched", [*self.good_rows, self.row(unfetchable)], [], {},
             [unfetchable, "no substituter"], True),
            ("no Nix store", None, [], {"PATH": self.path_without_nix()},
             ["this host has no Nix store"], False),
            ("a configuration path the template does not list", None,
             ["--config", ".pre-commit-config.yml"], {},
             [".pre-commit-config.yml is not a configuration path the launcher template"], False),
            ("a malformed row", [*self.good_rows, f"{self.system} not-a-row"], [], {},
             ["rejecting the file"], True),
            ("a root that cannot be registered", None, [], {"AH_TEST_NIX_ROOT_STATUS": "1"},
             ["cannot fetch or root the pinned prek", "cannot add indirect root"], True),
            ("a row whose sha256 is not the launcher's",
             [*self.good_rows, self.row(store_path("prek-0.4.3", "g"), sha="0" * 64)],
             [], {}, ["is not that of the launcher it names"], True),
        )
        for case, rows, args, env, named, failure in cases:
            for start in ("nothing installed", "a listed launcher in place"):
                with self.subTest(case=case, start=start):
                    self.reset_hooks()
                    shutil.rmtree(self.state_dir, ignore_errors=True)
                    self.nix_reset()
                    self.nix_mark(self.prek)
                    self.commit_rows(self.good_rows)
                    if start == "a listed launcher in place":
                        self.install()
                        self.assert_launchers()
                    if rows is not None:
                        self.commit_rows(rows)
                    before = self.snapshot()
                    calls = len(self.nix_calls())
                    result = self.install_status(*args, **env)
                    if failure:
                        self.assertNotEqual(result.returncode, 0, self.log.hint())
                    else:
                        self.assertEqual(result.returncode, 0, self.log.hint())
                    for text in (NO_LAUNCHER, *named):
                        self.assertIn(text, result.stderr, self.log.hint())
                    self.assertEqual(self.snapshot(), before, self.log.hint())
                    if start == "nothing installed":
                        self.assert_no_facet()
                    if case == "no Nix store":
                        self.assertEqual(len(self.nix_calls()), calls, "nix-store was run")

    # --- with Reprobuild's installer -------------------------------------------------

    def test_reprobuilds_installer_before_and_after_ours(self) -> None:
        """Reprobuild's stub installer and ours, in either order and three
        rounds each, in the shared hooks directory: the same final bytes, and
        a commit and a push in each work tree run each check once, the work
        tree's own first."""
        trees = {"main": self.repo, **self.add_worktrees()}
        finals = {}
        for order in ("ah-first", "reprobuild-first"):
            with self.subTest(order=order):
                self.reset_hooks()
                steps = (self.install, self.reprobuild)
                if order == "reprobuild-first":
                    steps = steps[::-1]
                states = []
                for _ in range(3):
                    for step in steps:
                        step()
                    states.append(self.without_samples(self.snapshot()))
                self.assertEqual(states[1], states[2], f"not stable; {self.log.hint()}")
                finals[order] = states[2]
                self.assert_launchers()
                for name in self.TREES:
                    tree, label = trees[name], self.label(trees[name])
                    self.assertEqual(
                        self.marks_of(self.commit_in, tree),
                        [f"{label}:pre-commit:{tree}", "managed:pre-commit",
                         f"{label}:post-commit:{tree}"],
                        f"{order}, a commit in {name}; {self.log.hint()}",
                    )
                    self.assertEqual(
                        self.marks_of(self.push_from, tree),
                        [f"{label}:pre-push:{tree}", "managed:pre-push"],
                        f"{order}, a push from {name}; {self.log.hint()}",
                    )
        self.assertEqual(finals["ah-first"], finals["reprobuild-first"], self.log.hint())

    def test_an_older_checkout_and_this_one_install_in_either_order(self) -> None:
        """One checkout's installer writes the earlier template, another's the
        current one, into the same hooks directory: each install succeeds and
        leaves its own launcher, never a `80-local` or an unlisted copy; both
        launchers stay listed; and each keeps its own copy of the rows."""
        older_body = render_launcher(self.prek, template=OLDER_LAUNCHER_TEMPLATE)
        trees = self.add_worktrees()
        older_tree = trees["wt1"]
        older_rows = older_tree / "hook-launchers" / f"{OLDER_LAUNCHER_NAME}.closures"
        older_rows.parent.mkdir(exist_ok=True)
        older_rows.write_text(
            f"{self.system} 0.3.11 {self.prek} {hashlib.sha256(older_body).hexdigest()}\n",
            encoding="utf-8",
        )
        self.run_ok(["git", "add", str(older_rows)], cwd=older_tree)
        self.commit_without_hooks(older_tree)
        self.copy_installer(older_tree)
        lib = older_tree / "scripts" / "hooks" / LAUNCHER_LIB.name
        text = lib.read_text(encoding="utf-8")
        for current, earlier in (
            (f"_NAME={LAUNCHER_NAME}\n", f"_NAME={OLDER_LAUNCHER_NAME}\n"),
            (f"_SHA256={LAUNCHER_TEMPLATE_SHA256}\n", f"_SHA256={OLDER_LAUNCHER_TEMPLATE_SHA256}\n"),
            (f"={OLDER_LAUNCHER_NAME}={OLDER_LAUNCHER_TEMPLATE_SHA256}\n", "=none=none\n"),
        ):
            self.assertEqual(text.count(current), 1, current)
            text = text.replace(current, earlier)
        lib.write_text(text, encoding="utf-8")
        current_body = render_launcher(self.prek)
        steps = {"older": (older_tree, older_body), "current": (None, current_body)}
        for order in (("older", "current"), ("current", "older")):
            self.reset_hooks()
            if self.state_dir.exists():
                shutil.rmtree(self.state_dir)
            for name in order * 2:
                with self.subTest(order=order, installs=name):
                    cwd, body = steps[name]
                    self.install(cwd=cwd)
                    for event in LAUNCHER_EVENTS:
                        self.assertEqual(self.facet_path(event).read_bytes(), body)
                        self.assertEqual(
                            sorted(p.name for p in self.hook(f"{event}.d").iterdir()),
                            [FACET], self.log.hint(),
                        )
                    accepted = launcher_lib(
                        "ah_launcher_accepts", str(self.facet_path("pre-commit")),
                        env=self.env(),
                    )
                    self.assertEqual(accepted.returncode, 0, accepted.stderr)
                    self.assert_commit_runs_own_checks(trees["wt2"])
        copies = sorted(p.name for p in self.rows_copy.parent.iterdir())
        self.assertEqual(
            copies, [f"{OLDER_LAUNCHER_NAME}.closures", f"{LAUNCHER_NAME}.closures"]
        )

    def test_with_reprobuilds_earlier_dispatcher_in_the_slot_nothing_is_written(
        self,
    ) -> None:
        """Reprobuild's earlier dispatcher (K1) in the slot, Agent Harbor's
        earlier wrapper (K5) chained behind it: nothing is written for that
        event, and the wrapper keeps running its work tree's checks once. An
        event whose slot is free gets the launcher."""
        trees = self.add_worktrees()
        for event in EVENTS:
            self.plant(event, k1(event))
            self.plant(f"{event}.repro-local", k5(event))
            self.plant(f"{event}.repro-managed", k2(event))

        def held() -> dict:
            return {k: v for k, v in self.snapshot().items() if k.startswith(EVENTS)}

        before = held()
        result = self.install()
        self.assertEqual(held(), before, self.log.hint())
        self.assertIn("Reprobuild's earlier dispatcher", result.stderr, self.log.hint())
        self.assertTrue(self.facet_path("post-commit").is_file(), self.log.hint())
        self.assertEqual(
            self.facet_path("post-commit").read_bytes(),
            render_launcher(self.prek),
            self.log.hint(),
        )
        tree = trees["wt1"]
        self.assertEqual(
            self.marks_of(self.commit_in, tree),
            [f"L1:pre-commit:{tree}", "managed:pre-commit", f"L1:post-commit:{tree}"],
            self.log.hint(),
        )
        self.assertEqual(
            self.marks_of(self.push_from, tree),
            [f"L1:pre-push:{tree}", "managed:pre-push"],
            self.log.hint(),
        )


class WiringTests(unittest.TestCase):
    """Every path that installs or reports runs this installer."""

    def test_the_real_tools_check_runs_every_real_tool_class(self) -> None:
        check = (ROOT / "nix" / "git-hook-install-checks.nix").read_text(
            encoding="utf-8"
        )
        for name in (
            "RealPrekFacetTests",
            "RealPreCommitShimTests",
            "WorktreeLauncherTests",
            "LauncherInstallTests",
            "PinnedLauncherTemplateTests",
        ):
            self.assertIn(f"scripts.test_install_git_hooks.{name}", check, name)
        for path in (LAUNCHER_TEMPLATE, OLDER_LAUNCHER_TEMPLATE, LAUNCHER_LIB):
            self.assertIn(f"../scripts/hooks/{path.name}", check, path.name)
        self.assertIn("../hook-launchers\n", check)
        # A skipped real-tool class fails the check: the tools must be found.
        self.assertIn("grep -q 'skipped'", check)
        for path in VENDORED.values():
            self.assertIn(f"../scripts/hooks/{path.name}", check, path.name)
        self.assertIn("../scripts/fixtures/git-hook-facets", check)

    def test_the_dev_shell_reports_and_the_recipe_installs(self) -> None:
        devshell = (ROOT / "nix" / "devshell.nix").read_text(encoding="utf-8")
        function = devshell.split("      prekHookInstaller = ''\n", 1)[1].split(
            "\n      '';\n", 1
        )[0]
        self.assertIn('"$installer" --report', function)
        self.assertNotIn("prek install", function, "shell entry writes no hook")
        justfile = (ROOT / "Justfile").read_text(encoding="utf-8")
        recipe = justfile.split("\nreinstall-pre-commit-hooks:\n", 1)[1].split(
            "\n\n", 1
        )[0]
        self.assertIn("./scripts/install-git-hooks.sh", recipe)

    def test_no_formatter_rewrites_the_launcher_template(self) -> None:
        """shfmt indents a compound command's body, which would move the
        template's `PREK=@PREK@` line and its listed sha256."""
        config = (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
        entry = config.split("      - id: shfmt\n", 1)[1].split("\n      - id:", 1)[0]
        pattern = re.search(r"exclude: (\S+)", entry)
        assert pattern
        for template in (LAUNCHER_TEMPLATE, OLDER_LAUNCHER_TEMPLATE):
            self.assertTrue(
                re.search(pattern.group(1), str(template.relative_to(ROOT)))
            )

    def test_the_hook_s_files_filter_names_every_file_it_tests(self) -> None:
        config = (ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8")
        entry = config.split("      - id: verify-git-hook-install\n", 1)[1].split(
            "\n      - id:", 1
        )[0]
        pattern = re.search(r"files: (\S+)", entry)
        assert pattern
        regex = re.compile(pattern.group(1))
        for rel in (
            "scripts/install-git-hooks.sh",
            "scripts/test_install_git_hooks.py",
            "scripts/hook_test_env.py",
            "scripts/nix-env.sh",
            "nix/devshell.nix",
            "Justfile",
            "scripts/fixtures/git-hook-facets/k5-current.pre-commit",
            f"scripts/hooks/{LAUNCHER_NAME}.sh",
            f"scripts/hooks/{OLDER_LAUNCHER_NAME}.sh",
            "scripts/hooks/pinned-launcher-lib.sh",
            f"hook-launchers/{LAUNCHER_NAME}.closures",
            *(str(p.relative_to(ROOT)) for p in VENDORED.values()),
        ):
            self.assertTrue(regex.search(rel), rel)


if __name__ == "__main__":
    unittest.main()
