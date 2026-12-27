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
import re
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
LOG_DIR = (
    Path(os.environ.get("AH_TEST_LOG_DIR") or ROOT / ".result" / "test-logs")
    / "git-hook-install"
)

# The facet composition's listed texts (Reprobuild's hook specification,
# §"Facet Composition"): the current dispatcher revision, the bridge and the
# superseded stub. Earlier dispatcher revisions are never vendored or written.
DISPATCHER_SHA256 = "26bb75665553b4654f23cb2a707a0f1df51ef93b422122c1d3ee5051ba92cc62"
BRIDGE_SHA256 = "d809ac93f2babb7e2a9106f28273ec9892664062f7e3321495488c762eddfc14"
SUPERSEDED_SHA256 = "32ea2f637c1e361e9335163c2ab5a3d7fa6798d161155040dd282bca302781e5"

FACET = "50-agent-harbor"
FACET_MARKER = "# Agent Harbor's facet v1 (scripts/install-git-hooks.sh)"
FACET_CONFIG_LINE = "# facet-config: .pre-commit-config.yaml"
ENTER_FAILURE = "could not enter the Agent Harbor dev shell"
EVENTS = ("pre-commit", "pre-push")

# A loop detector, not a speed check: a hook whose recursion guard regressed
# re-executes itself forever, and any finite bound catches that.
COMMAND_BOUND_SECONDS = 300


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


def k1(event: str) -> str:
    """A fixture of Reprobuild's v0 dispatcher (recogniser K1) for `event`: its
    chained hook `.repro-local`, then its managed body `.repro-managed`, each
    found from its own directory by fixed names."""
    return (
        "#!/bin/sh\n"
        "# reprobuild hook dispatcher protocol=2\n"
        "# (fixture: scripts/test_install_git_hooks.py)\n"
        'd="$(cd "$(dirname "$0")" && pwd)"\n'
        f'if [ -e "$d/{event}.repro-local" ]; then "$d/{event}.repro-local" "$@" || exit $?; fi\n'
        f'if [ -e "$d/{event}.repro-managed" ]; then "$d/{event}.repro-managed" "$@" || exit $?; fi\n'
    )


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
        d.mkdir(mode=0o755, exist_ok=True)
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
                put(d / f"50-{owner}", BRIDGE)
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
        for path in VENDORED.values():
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
        script.write_text(STUB_REPROBUILD, encoding="utf-8")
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
        self.assertFalse(
            (self.repo / ".git" / "ah-install-git-hooks.lock").exists(), self.log.hint()
        )
        self.assertTrue(saved.exists(), "removed only after T1")
        self.assertTrue(mine.exists(), "not a temporary's name")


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
        self.assertIn("is not a kept prek shim", result.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())
        self.run_ok(
            ["sh", "-c", "chmod 0644 .git/hooks/pre-commit"]
        )  # pre-commit off, post-commit on
        result = self.commit()
        self.assertIn("post-commit.agent-harbor-v0", result.stderr, self.log.hint())

    def test_a_replacement_keeping_prek_s_header_is_caught_by_the_installer(
        self,
    ) -> None:
        spoof = "#!/bin/sh\n# File generated by prek: https://github.com/j178/prek\nexit 0\n"
        self.bridged(spoof)
        self.commit()  # the bridge's own header check lets it through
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
                self.bridged(k5("pre-commit", template))
                self.commit()
                self.assertEqual(
                    self.take_marks(), ["prek:pre-commit"], self.log.hint()
                )
                report = self.install_status("--report")
                self.assertNotIn(
                    "agent-harbor-v0 does not match", report.stderr, self.log.hint()
                )


class FacetConfigTests(HookFixture):
    def test_another_facet_declaring_the_configuration_keeps_ours_out(self) -> None:
        other = '#!/bin/sh\n# facet-config: .pre-commit-config.yaml\necho other:pre-commit >>"$AH_TEST_MARKS"\n'
        self.plant("pre-commit.d/50-prek", other)
        result = self.install()
        self.assertFalse(self.hook(f"pre-commit.d/{FACET}").exists(), self.log.hint())
        self.assertIn("50-prek", result.stderr, self.log.hint())
        self.assert_real_facet("pre-push")


class SharedHooksDirectoryTests(HookFixture):
    """A hooks directory more than one checkout runs: nothing new is written."""

    def add_worktree(self) -> Path:
        self.commit()
        self.take_marks()
        worktree = self.tmp / "linked"
        self.run_ok(["git", "worktree", "add", "-q", "-b", "linked", str(worktree)])
        self.copy_installer(worktree)
        write_executable(worktree / "scripts" / "nix-env.sh", STUB_NIX_ENV)
        return worktree

    def assert_interim_warning(
        self, result: subprocess.CompletedProcess[str], worktree: Path
    ) -> None:
        for text in (str(self.repo), str(worktree), "warning", "pinned launcher"):
            self.assertIn(text, result.stderr, self.log.hint())
        self.assertIn("not checking", result.stderr, self.log.hint())
        # The main work tree's body is not run for the other worktree.
        self.assertEqual(self.take_marks(), [], self.log.hint())

    def test_a_later_worktree_commits_and_pushes_with_the_interim_warning(
        self,
    ) -> None:
        """Until the pinned launcher is listed, a mismatch warns and goes on."""
        self.install()
        worktree = self.add_worktree()
        self.assert_interim_warning(self.commit(cwd=worktree), worktree)
        self.assert_interim_warning(self.push(cwd=worktree), worktree)
        # The recorded work tree still runs its checks.
        self.commit()
        self.assertEqual(self.take_marks(), ["prek:pre-commit"], self.log.hint())

    @unittest.expectedFailure
    def test_pending_the_pinned_launcher_a_later_worktree_is_refused(self) -> None:
        """The refusal the spec keeps for later, pending the pinned launcher.

        Expected to fail while the facet only warns: once the launcher is
        listed and a mismatch blocks again, this passes, and unittest reports
        the unexpected success so the decorator is removed with the change.
        """
        self.install()
        worktree = self.add_worktree()
        result = self.commit(cwd=worktree, expect=1)
        self.assertIn("shared", result.stderr, self.log.hint())

    def test_a_later_worktree_is_left_by_the_installer(self) -> None:
        self.install()
        worktree = self.add_worktree()
        before = self.snapshot()
        for _ in range(2):
            result = self.install(cwd=worktree)
            self.assertEqual(self.snapshot(), before, self.log.hint())
            self.assertIn("shared", result.stderr, self.log.hint())
        self.install()
        self.assertEqual(self.snapshot(), before, "nor from the main checkout")

    def test_a_fresh_install_into_a_shared_directory_writes_nothing(self) -> None:
        self.add_worktree()
        before = self.snapshot()
        result = self.install()
        self.assertEqual(self.snapshot(), before, self.log.hint())
        self.assertIn("shared", result.stderr, self.log.hint())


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

    def test_a_linked_worktree_still_gets_the_warning(self) -> None:
        self.install()
        self.commit()
        self.take_marks()
        worktree = self.tmp / "linked"
        self.run_ok(["git", "worktree", "add", "-q", "-b", "linked", str(worktree)])
        result = self.commit(cwd=worktree)
        self.assertIn("pinned launcher", result.stderr, self.log.hint())
        self.assertEqual(self.take_marks(), [], self.log.hint())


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
        script.write_text(STUB_REPROBUILD, encoding="utf-8")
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


class WiringTests(unittest.TestCase):
    """Every path that installs or reports runs this installer."""

    def test_the_real_tools_check_runs_every_real_tool_class(self) -> None:
        check = (ROOT / "nix" / "git-hook-install-checks.nix").read_text(
            encoding="utf-8"
        )
        for name in ("RealPrekFacetTests", "RealPreCommitShimTests"):
            self.assertIn(f"scripts.test_install_git_hooks.{name}", check, name)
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
            *(str(p.relative_to(ROOT)) for p in VENDORED.values()),
        ):
            self.assertTrue(regex.search(rel), rel)


if __name__ == "__main__":
    unittest.main()
