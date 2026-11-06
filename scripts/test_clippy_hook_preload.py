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
STUB_CARGO = f"""#!/bin/sh
n=$$
printf '%s\\0' "$@" > "$STUB_LOG/$n.argv"
env -0 > "$STUB_LOG/$n.env"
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

#: Copied into the fixture: the scripts the entry runs.
ENTRY_SCRIPTS = ("scripts/check-cargo-subcommand-toolchain.sh", "scripts/hooks/clippy-push-gate.py")


def clippy_workspace_argv() -> list[str]:
    """The `clippy-workspace` hook's command line, as prek builds it."""

    config = yaml.safe_load((ROOT / ".pre-commit-config.yaml").read_text(encoding="utf-8"))
    hooks = [h for repo in config["repos"] for h in repo.get("hooks", []) if h.get("id") == "clippy-workspace"]
    assert len(hooks) == 1, "exactly one `clippy-workspace` hook is expected"
    return [*shlex.split(hooks[0]["entry"]), *hooks[0].get("args", [])]


class ClippyEntryPreloadTests(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="clippy-hook-preload-"))
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.repo = self.tmp / "repo"
        for relative in ENTRY_SCRIPTS:
            (self.repo / relative).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(ROOT / relative, self.repo / relative)
        stubs = self.tmp / "bin"
        stubs.mkdir()
        for name, text in (("cargo", STUB_CARGO), ("cargo-clippy", STUB_CARGO_CLIPPY), ("rustc", STUB_RUSTC)):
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
        subprocess.run([compiler, "-shared", "-fPIC", "-o", str(self.empty), str(self.tmp / "empty.c")], check=True)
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

    def run_entry(self, preload: dict[str, str], status: int = 0) -> subprocess.CompletedProcess[str]:
        assignments = [f"{name}={value}" for name, value in preload.items()]
        result = subprocess.run(
            ["env", *assignments, *clippy_workspace_argv()],
            cwd=self.repo,
            env={**self.env, "STUB_CARGO_STATUS": str(status)},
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
            self.assertEqual(env.get("DYLD_INSERT_LIBRARIES"), self.lib("libthird.dylib"), (argv, self.output))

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


if __name__ == "__main__":
    unittest.main()
