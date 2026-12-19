#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The clippy hook entry runs cargo without the command-trace shim preloaded.

A cargo forked from a multithreaded parent under the 0.6.16 shim could block
on a shim mutex before it exec'd, holding the build directory's lock, so every
later clippy waited forever
(issues/2026-11-04-a-commit-hook-hangs-on-a-cargo-chain-orphaned-by-a-killed-hook.org).
Until the fleet's shim carries the fix, the shared `clippy-entry` drops the
shim from `LD_PRELOAD` and `DYLD_INSERT_LIBRARIES` and keeps every other
preloaded library.

Each test runs the `clippy-workspace` entry from .pre-commit-config.yaml as
prek does (its argv plus the hook's `args`), in CI mode (`GITHUB_ACTIONS`), so
the push gate plans the whole workspace without git or a cache. `cargo`,
`cargo-clippy` and `rustc` are stubs that satisfy the toolchain check; the
stub `cargo` records the argv and environment of every call. The hook is
started through `env`, so a shim the test runner itself runs under (an Agent
Harbor session) cannot replace the `LD_PRELOAD` the test sets.

Most tests preload empty stand-in libraries, which only check the filtering.
On macOS (arm64) they are built for arm64 and arm64e: the toolchain check is a
`#!/usr/bin/env bash` script, and on a host that lets DYLD_* reach system
binaries (SIP off) dyld aborts an arm64e system binary such as /usr/bin/env
that is asked to insert an arm64-only library.

What cargo receives is recorded by a stub run by the PATH's `bash` and `env`,
which on macOS must lie outside the SIP-protected directories. With SIP on, dyld removes DYLD_*
from the environment of a SIP-protected binary (/bin/sh, /usr/bin/env, ...),
so a recorder run by one would see no DYLD_INSERT_LIBRARIES whatever the
hook did, and every "the shim is absent" assertion would hold vacuously.
`test_a_dyld_insert_libraries_without_the_shim_is_left_alone` is the control:
it fails when the recorder cannot see the variable. The toolchain check's own
cargo calls do go through /usr/bin/env, so on macOS a library kept there may
be pruned before it reaches them; those calls are checked only for the shim's
absence.

`RealShimTests` run the entry under the installed command-trace shim itself,
when `AH_TEST_REAL_CMDTRACE_SHIM` names its library (it is used from that
path, never copied or installed). They first show that the shim does carry
itself across an `exec` that removed it, so its absence from cargo's
environment means something.
On Linux, `REINJECTING_SHIM` also stands in for the shim's behaviour that
makes filtering alone fail: loaded into a process, it puts
`LD_PRELOAD=<itself>` into the environment of every `execve` that process
makes, unless `AH_CMDTRACE_DISABLE_AUTO_PROPAGATION` was set when it loaded.
With `STANDIN_EXECVP_PROPAGATES` it does so for `execvp` too, as the shim does
on macOS, where dyld interposes the `execve` that `execvp` makes inside
libSystem.
"""

from __future__ import annotations

import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

CLIPPY_VERSION = "clippy 0.1.94 (4a4ef493e3 2026-03-02)"
RUSTC_VERSION = "rustc 1.94.0 (4a4ef493e 2026-03-02)"

#: The stub cargo: answers the toolchain check, records every call, and exits
#: with $STUB_CARGO_STATUS for `cargo clippy --locked ...`.
#: Records argv and environment. The interpreter and `env` are filled in with
#: the PATH's, resolved and checked to be outside the SIP-protected
#: directories (see ``unprotected``).
STUB_CARGO = f"""#!@BASH@
n=$$
printf '%s\\0' "$@" > "$STUB_LOG/$n.argv"
@ENV@ -0 > "$STUB_LOG/$n.env"
if [ "$1 $2" = "clippy --version" ]; then echo "{CLIPPY_VERSION}"; exit 0; fi
if [ "$1 $2" = "clippy --locked" ]; then exit "${{STUB_CARGO_STATUS:-0}}"; fi
exit 0
"""
STUB_CARGO_CLIPPY = f'#!/bin/sh\necho "{CLIPPY_VERSION}"\n'
STUB_RUSTC = f'#!/bin/sh\necho "{RUSTC_VERSION}"\n'

#: A stand-in for the command-trace shim's auto-propagation (see the module
#: docstring). Built under the shim's own file name.
REINJECTING_SHIM = r"""
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static char self[4096];
static int propagate = 1;
static int via_execvp = 0;

__attribute__((constructor)) static void standin_init(void) {
    Dl_info info;
    if (dladdr((void *)standin_init, &info) && info.dli_fname)
        strncpy(self, info.dli_fname, sizeof self - 1);
    propagate = getenv("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION") == NULL;
    via_execvp = getenv("STANDIN_EXECVP_PROPAGATES") != NULL;
}

int execve(const char *path, char *const argv[], char *const envp[]) {
    int (*real)(const char *, char *const[], char *const[]) =
        (int (*)(const char *, char *const[], char *const[]))dlsym(RTLD_NEXT, "execve");
    if (!propagate) return real(path, argv, envp);
    size_t count = 0, kept = 0;
    while (envp[count]) count++;
    char **env = malloc((count + 2) * sizeof *env);
    for (size_t i = 0; i < count; i++)
        if (strncmp(envp[i], "LD_PRELOAD=", 11) != 0) env[kept++] = envp[i];
    char *preload = malloc(strlen(self) + 12);
    sprintf(preload, "LD_PRELOAD=%s", self);
    env[kept++] = preload;
    env[kept] = NULL;
    return real(path, argv, env);
}

int execvp(const char *file, char *const argv[]) {
    int (*real)(const char *, char *const[]) = (int (*)(const char *, char *const[]))dlsym(RTLD_NEXT, "execvp");
    if (propagate && via_execvp) setenv("LD_PRELOAD", self, 1);
    return real(file, argv);
}
"""

#: Where macOS keeps SIP-protected binaries, whose DYLD_* dyld discards.
SIP_PROTECTED = ("/bin/", "/sbin/", "/usr/bin/", "/usr/sbin/", "/usr/libexec/", "/System/")


def unprotected(name: str) -> str:
    """The PATH's ``name``, resolved; on macOS, one that DYLD_* can reach.

    The hook runs `bash` and `env` from PATH, and the stub cargo records with
    them. With SIP on, dyld removes DYLD_* from a SIP-protected binary's
    environment, so with /bin/bash or /usr/bin/env the tests could not tell
    what cargo receives.
    """

    found = shutil.which(name)
    if found is None:
        raise unittest.SkipTest(f"{name} is needed on PATH")
    found = os.path.abspath(found)
    # Not the resolved path itself: coreutils' `env` is a link to a
    # multi-call binary that dispatches on its name.
    target = os.path.realpath(found)
    if sys.platform == "darwin" and target.startswith(SIP_PROTECTED):
        raise unittest.SkipTest(f"{target} is SIP-protected, so DYLD_* would not reach it; use the dev shell's {name}")
    return found


#: Copied into the fixture: the scripts the entry runs.
ENTRY_SCRIPTS = (
    "scripts/check-cargo-subcommand-toolchain.sh",
    "scripts/hooks/clippy-push-gate.py",
    "scripts/hooks/cargo_disk_guard.py",
    "scripts/hooks/clippy-lint-args.sh",
)


def clippy_workspace_argv() -> list[str]:
    """The `clippy-workspace` hook's command line, as prek builds it."""

    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    hooks = [h for repo in config["repos"] for h in repo.get("hooks", []) if h.get("id") == "clippy-workspace"]
    assert len(hooks) == 1, "exactly one `clippy-workspace` hook is expected"
    return [*shlex.split(hooks[0]["entry"]), *hooks[0].get("args", [])]


class EntryFixture(unittest.TestCase):
    """A checkout holding the entry's scripts, stub tools that record cargo's calls, and stand-in libraries."""

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-hook-preload-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.repo = self.tmp / "repo"
        for relative in ENTRY_SCRIPTS:
            (self.repo / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, self.repo / relative)
        stubs = self.tmp / "bin"
        stubs.mkdir()
        stub_cargo = STUB_CARGO.replace("@BASH@", unprotected("bash")).replace("@ENV@", unprotected("env"))
        for name, text in (("cargo", stub_cargo), ("cargo-clippy", STUB_CARGO_CLIPPY), ("rustc", STUB_RUSTC)):
            (stubs / name).write_text(text)
            (stubs / name).chmod(0o755)
        self.log = self.tmp / "log"
        self.log.mkdir()
        # Every name is a copy of one empty shared library, so each loads
        # quietly and the toolchain check compares clean version lines.
        self.libs = self.tmp / "libs"
        self.libs.mkdir()
        compiler = shutil.which("cc")
        if compiler is None:
            self.skipTest("a C compiler is needed to build the stand-in libraries; use the dev shell")
        (self.tmp / "empty.c").write_text("int clippy_hook_preload_stand_in;\n")
        self.empty = self.tmp / "empty.so"
        build = [compiler, "-shared", "-fPIC", "-o", str(self.empty), str(self.tmp / "empty.c")]
        # Inside the fixture: a two-architecture clang leaves an empty
        # directory per architecture in TMPDIR.
        cc_env = {**os.environ, "TMPDIR": str(self.tmp)}
        if sys.platform == "darwin" and os.uname().machine == "arm64":
            # Loadable by arm64e system binaries as well (see the module docstring).
            fat = subprocess.run([*build, "-arch", "arm64", "-arch", "arm64e"], capture_output=True, env=cc_env)
            if fat.returncode != 0:
                subprocess.run(build, check=True, env=cc_env)
        else:
            subprocess.run(build, check=True, env=cc_env)
        self.compiler = compiler
        env = scrubbed_git_env()
        for name in list(env):
            if name.startswith("AH_CMDTRACE") or name in ("LD_PRELOAD", "DYLD_INSERT_LIBRARIES", "NIX_BUILD_TOP"):
                env.pop(name)
        env.update(
            {
                "PATH": f"{stubs}{os.pathsep}{env.get('PATH', '')}",
                "STUB_LOG": str(self.log),
                "GITHUB_ACTIONS": "true",
                "CARGO_HOME": str(self.tmp / "cargo-home"),
            }
        )
        self.env = env

    # The cases that supply their own preload start the entry outside any
    # session the runner is in. The runner's shim (an Agent Harbor session)
    # propagates itself into `env`, and `env` would hand it on to the entry
    # next to the preload the case set, so the case would not see the preload
    # it set. The marker has the shim leave `env` out
    # (`stackable_hooks::auto_propagation::LEAVE_MARKER`; a shim without that
    # support still does not propagate from a process that carries it, as the
    # entry itself relies on). A session whose hooks are armed ignores it, by
    # design, and these cases cannot hold there. `RealShimTests` run the real
    # shim and need it to propagate, so they do not set it.
    OUTSIDE_SESSION = True

    def run_entry(self, preload: dict[str, str], status: int = 0) -> subprocess.CompletedProcess[str]:
        assignments = [f"{name}={value}" for name, value in preload.items()]
        marker = {"AH_CMDTRACE_DISABLE_AUTO_PROPAGATION": "1"} if self.OUTSIDE_SESSION else {}
        result = subprocess.run(
            ["env", *assignments, *clippy_workspace_argv()],
            cwd=self.repo,
            env={**self.env, **marker, "STUB_CARGO_STATUS": str(status)},
            capture_output=True,
            text=True,
            timeout=120,
        )
        self.output = result.stdout + result.stderr
        return result

    def cargo_calls(self) -> list[tuple[list[str], dict[str, str]]]:
        calls = []
        for record in sorted(self.log.glob("*.argv")):
            argv = record.read_bytes().decode().split("\0")[:-1]
            pairs = record.with_suffix(".env").read_bytes().decode().split("\0")
            env = dict(pair.split("=", 1) for pair in pairs if "=" in pair)
            calls.append((argv, env))
        return calls

    def clippy_call(self) -> tuple[list[str], dict[str, str]]:
        calls = [c for c in self.cargo_calls() if c[0][:2] == ["clippy", "--locked"]]
        self.assertEqual(len(calls), 1, self.output)
        return calls[0]

    def lib(self, name: str) -> str:
        path = self.libs / name
        if not path.exists():
            shutil.copy2(self.empty, path)
        return str(path)


class ClippyEntryPreloadTests(EntryFixture):
    def test_the_shim_is_dropped_and_the_other_libraries_are_kept(self) -> None:
        # Colon- and space-separated, every spelling the shim ships under.
        preload = (
            f"{self.lib('libah_command_trace_shim.so')} {self.lib('libother.so')}:"
            f"{self.lib('ah-trace-shim.so')}:{self.lib('libsecond.so')}"
        )
        inserted = f"{self.lib('libah_command_trace_shim.dylib')}:{self.lib('libthird.dylib')}"
        result = self.run_entry({"LD_PRELOAD": preload, "DYLD_INSERT_LIBRARIES": inserted})
        self.assertEqual(result.returncode, 0, self.output)
        calls = self.cargo_calls()
        self.assertTrue(calls, self.output)
        # The toolchain check's cargo, too, not only the lint.
        for argv, env in calls:
            self.assertEqual(
                env.get("LD_PRELOAD"), f"{self.lib('libother.so')}:{self.lib('libsecond.so')}", (argv, self.output)
            )
            kept = {self.lib("libthird.dylib")}
            if sys.platform == "darwin" and argv[:2] != ["clippy", "--locked"]:
                # Run from a `#!/usr/bin/env bash` script: with SIP on, dyld
                # has removed DYLD_* by then.
                kept.add(None)
            self.assertIn(env.get("DYLD_INSERT_LIBRARIES"), kept, (argv, self.output))

    def test_a_preload_holding_only_the_shim_is_removed(self) -> None:
        result = self.run_entry(
            {
                "LD_PRELOAD": self.lib("libah_command_trace_shim.so"),
                "DYLD_INSERT_LIBRARIES": self.lib("libah_command_trace_shim.dylib"),
            }
        )
        self.assertEqual(result.returncode, 0, self.output)
        _, env = self.clippy_call()
        self.assertNotIn("LD_PRELOAD", env, self.output)
        self.assertNotIn("DYLD_INSERT_LIBRARIES", env, self.output)

    def test_a_preload_without_the_shim_is_left_alone(self) -> None:
        preload = f"{self.lib('libother.so')} {self.lib('libsecond.so')}"
        result = self.run_entry({"LD_PRELOAD": preload})
        self.assertEqual(result.returncode, 0, self.output)
        _, env = self.clippy_call()
        self.assertEqual(env.get("LD_PRELOAD"), preload, self.output)

    def test_a_dyld_insert_libraries_without_the_shim_is_left_alone(self) -> None:
        # Also the control for the DYLD assertions: the recorder sees the variable.
        inserted = f"{self.lib('libother.dylib')}:{self.lib('libsecond.dylib')}"
        result = self.run_entry({"DYLD_INSERT_LIBRARIES": inserted})
        self.assertEqual(result.returncode, 0, self.output)
        _, env = self.clippy_call()
        self.assertEqual(env.get("DYLD_INSERT_LIBRARIES"), inserted, self.output)

    def reinjecting_shim(self) -> str:
        if not sys.platform.startswith("linux"):
            self.skipTest("the re-injecting stand-in hooks glibc's execve")
        directory = self.tmp / "shim"
        directory.mkdir(exist_ok=True)
        path = directory / "libah_command_trace_shim.so"
        if not path.exists():
            (self.tmp / "shim.c").write_text(REINJECTING_SHIM)
            subprocess.run(
                [self.compiler, "-shared", "-fPIC", "-o", str(path), str(self.tmp / "shim.c"), "-ldl"], check=True
            )
        return str(path)

    def assert_no_cargo_preloads_the_shim(self, kept: str | None) -> None:
        calls = self.cargo_calls()
        self.assertTrue(calls, self.output)
        for argv, env in calls:
            self.assertEqual(env.get("LD_PRELOAD"), kept, (argv, self.output))

    def test_a_shim_that_reinjects_itself_on_execve_is_dropped(self) -> None:
        # Unsetting or filtering the variable in the entry's shell is undone
        # by the shim on the next execve: only a re-run through `env` helps.
        result = self.run_entry({"LD_PRELOAD": f"{self.reinjecting_shim()}:{self.lib('libother.so')}"})
        self.assertEqual(result.returncode, 0, self.output)
        self.assert_no_cargo_preloads_the_shim(self.lib("libother.so"))

    def test_a_shim_whose_execvp_reinjects_too_is_dropped(self) -> None:
        # The macOS behaviour: `env`'s own execvp would carry the shim back.
        result = self.run_entry({"LD_PRELOAD": self.reinjecting_shim(), "STANDIN_EXECVP_PROPAGATES": "1"})
        self.assertEqual(result.returncode, 0, self.output)
        self.assert_no_cargo_preloads_the_shim(None)

    def test_dyld_insert_libraries_is_split_on_colons_only(self) -> None:
        # dyld splits it on colons, so a space belongs to a path.
        spaced = self.libs / "with space"
        spaced.mkdir()
        other = spaced / "libother.dylib"
        shutil.copy2(self.empty, other)
        result = self.run_entry({"DYLD_INSERT_LIBRARIES": f"{other}:{self.lib('libah_command_trace_shim.dylib')}"})
        self.assertEqual(result.returncode, 0, self.output)
        _, env = self.clippy_call()
        self.assertEqual(env.get("DYLD_INSERT_LIBRARIES"), str(other), self.output)

    def test_the_rest_of_the_entry_is_unchanged(self) -> None:
        result = self.run_entry({"LD_PRELOAD": f"{self.lib('libah_command_trace_shim.so')}:{self.lib('libother.so')}"})
        self.assertEqual(result.returncode, 0, self.output)
        argv, env = self.clippy_call()
        features = [] if sys.platform == "darwin" and not Path("/Library/Filesystems/macfuse.fs").is_dir() else [
            "--all-features"
        ]
        self.assertEqual(argv[: argv.index("--tests")], ["clippy", "--locked", "--workspace", *self.workspace_excludes()])
        self.assertEqual(argv[argv.index("--tests"):], ["--tests", "--all-targets", *features, "--no-deps", "--", "-D", "warnings"])
        self.assertEqual(env.get("CARGO_INCREMENTAL"), "0")

    def test_a_failing_clippy_still_fails_the_hook(self) -> None:
        result = self.run_entry({"LD_PRELOAD": f"{self.lib('libah_command_trace_shim.so')}:{self.lib('libother.so')}"}, 3)
        self.assertEqual(result.returncode, 3, self.output)
        self.clippy_call()

    @staticmethod
    def workspace_excludes() -> list[str]:
        excluded = ["agent-client-protocol"]
        if sys.platform == "darwin" and not Path("/Library/Filesystems/macfuse.fs").is_dir():
            excluded += ["agentharborfs-fuse", "agentharborfs-fuse-stress", "loop-driver-poc", "ah-fs-snapshots"]
        return [arg for name in excluded for arg in ("--exclude", name)]


#: The variable the dynamic loader preloads from, per platform.
PRELOAD_VAR = "DYLD_INSERT_LIBRARIES" if sys.platform == "darwin" else "LD_PRELOAD"


class RealShimTests(EntryFixture):
    OUTSIDE_SESSION = False

    """The entry under the installed command-trace shim (``AH_TEST_REAL_CMDTRACE_SHIM``)."""

    def setUp(self) -> None:
        shim = os.environ.get("AH_TEST_REAL_CMDTRACE_SHIM")
        if not shim:
            self.skipTest("set AH_TEST_REAL_CMDTRACE_SHIM to the installed libah_command_trace_shim library")
        if not Path(shim).is_file():
            self.fail(f"AH_TEST_REAL_CMDTRACE_SHIM={shim} is not a file")
        super().setUp()
        # Canonical, as the shim writes itself back (dyld reports a
        # `bin/../lib` path resolved); a spelling the shim never writes would
        # make the absence checks below hold vacuously.
        self.shim = os.path.realpath(shim)
        # No session: the shim neither traces nor connects anywhere, but it
        # still carries itself into every process it starts.
        self.env["HOME"] = str(self.tmp / "home")

    @staticmethod
    def canonical(preload: str | None) -> str | None:
        return None if preload is None else os.path.realpath(preload)

    def recorded(self, script: str) -> dict[str, str]:
        """The environment the stub cargo records when ``script`` runs it under the shim."""

        for stale in self.log.iterdir():
            stale.unlink()
        subprocess.run(
            ["env", f"{PRELOAD_VAR}={self.shim}", unprotected("bash"), "-c", script],
            cwd=self.repo, env=self.env, check=True, capture_output=True, timeout=60,
        )
        calls = self.cargo_calls()
        self.assertEqual(len(calls), 1)
        return calls[0][1]

    def test_the_real_shim_carries_itself_across_an_exec_that_removed_it(self) -> None:
        # Without this the tests below would prove nothing.
        env = self.recorded(f"unset {PRELOAD_VAR}; exec cargo probe")
        self.assertEqual(self.canonical(env.get(PRELOAD_VAR)), self.shim)
        if sys.platform == "darwin":
            # On macOS, also through `env`'s execvp unless the flag was set
            # before `env` loaded it: why the entry sets it.
            env = self.recorded(f"exec env -u {PRELOAD_VAR} cargo probe")
            self.assertEqual(self.canonical(env.get(PRELOAD_VAR)), self.shim)
        env = self.recorded(f"AH_CMDTRACE_DISABLE_AUTO_PROPAGATION=1 exec env -u {PRELOAD_VAR} cargo probe")
        self.assertNotIn(PRELOAD_VAR, env)

    def test_no_cargo_the_entry_runs_has_the_real_shim(self) -> None:
        result = self.run_entry({PRELOAD_VAR: self.shim})
        self.assertEqual(result.returncode, 0, self.output)
        calls = self.cargo_calls()
        self.assertTrue(any(argv[:2] == ["clippy", "--locked"] for argv, _ in calls), self.output)
        for argv, env in calls:
            loaded = [self.canonical(lib) for lib in env.get(PRELOAD_VAR, "").replace(" ", ":").split(":") if lib]
            self.assertNotIn(self.shim, loaded, (argv, self.output))

    def test_the_real_shim_is_dropped_and_another_library_kept(self) -> None:
        other = self.lib("libother.dylib" if sys.platform == "darwin" else "libother.so")
        result = self.run_entry({PRELOAD_VAR: f"{self.shim}:{other}"})
        self.assertEqual(result.returncode, 0, self.output)
        _, env = self.clippy_call()
        self.assertEqual(env.get(PRELOAD_VAR), other, self.output)


if __name__ == "__main__":
    unittest.main()
