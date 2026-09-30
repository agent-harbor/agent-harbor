#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests: `cargo <subcommand>` must run the dev environment's tool.

Cargo resolves an external subcommand such as `cargo clippy` by searching
`$CARGO_HOME/bin` BEFORE PATH, unless PATH already contains that exact
directory (`search_directories` in
https://github.com/rust-lang/cargo/blob/0.95.0/src/bin/cargo/main.rs, and
https://doc.rust-lang.org/cargo/reference/external-tools.html#custom-subcommands).
With a rustup install beside the dev environment, that directory holds proxies
for rustup's default toolchain, so `cargo clippy` ran clippy 0.1.98 against a
pinned 1.94 toolchain and the gates reported lints the pinned clippy lacks.

Each test builds a throwaway `CARGO_HOME` whose `bin/` holds a fake
`cargo-clippy` / `cargo-fmt` / `cargo-nextest` that announces itself, keeps
that directory OFF PATH (the shape that triggered the bug), and then asserts:

* the real cargo, unwrapped, dispatches to the fake -- the precondition, and
  the proof that these tests fail without `dev-bin/cargo`'s fix;
* `dev-bin/cargo` (and, on Windows, `dev-bin/cargo.cmd`) dispatches to the
  `cargo-<name>` PATH provides instead;
* `scripts/check-cargo-subcommand-toolchain.sh` exits non-zero when the fake
  wins and zero when the wrapper is in front, and catches a clippy that does
  not match `rustc`.

They need the dev environment (a real `cargo`, `rustc` able to link, and the
`cargo-*` tools on PATH); run them through `repro exec` / `nix develop`.
"""

from __future__ import annotations

import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
DEV_BIN = ROOT / "dev-bin"
GUARD = ROOT / "scripts" / "check-cargo-subcommand-toolchain.sh"
IS_WINDOWS = sys.platform == "win32"
EXE = ".exe" if IS_WINDOWS else ""
FAKE_MARKER = "fake-cargo-home-subcommand"
SUBCOMMANDS = ("clippy", "fmt", "nextest")

#: Bash prologue putting the directory in "$2" first on PATH. Inside an MSYS
#: bash PATH is POSIX-spelled and `:`-separated, so a `D:/...` argument has to
#: be converted first -- its drive colon would otherwise split the entry.
PREPEND_ARG2_TO_PATH = (
    'dir="$2"; if command -v cygpath >/dev/null 2>&1; then dir="$(cygpath -u "$dir")"; fi; '
    'PATH="$dir:$PATH"; '
)

FAKE_SOURCE = f"""
fn main() {{
    let args: Vec<String> = std::env::args().skip(1).collect();
    println!("{FAKE_MARKER} {{}}", args.join(" "));
}}
"""


def _same_dir(a: str, b: Path) -> bool:
    try:
        return Path(a).resolve() == b.resolve()
    except OSError:
        return False


def path_without_dev_bin() -> str:
    """The current PATH minus this repository's `dev-bin` shims."""

    entries = os.environ.get("PATH", "").split(os.pathsep)
    return os.pathsep.join(e for e in entries if e and not _same_dir(e, DEV_BIN))


def find_bash() -> str | None:
    """A POSIX bash, never Windows' WSL launcher at System32\\bash.exe."""

    for entry in os.environ.get("PATH", "").split(os.pathsep):
        candidate = Path(entry) / f"bash{EXE}"
        if not candidate.is_file():
            continue
        if IS_WINDOWS and "system32" in str(candidate).lower():
            continue
        return str(candidate)
    return None


class CargoSubcommandResolutionTests(unittest.TestCase):
    temp: tempfile.TemporaryDirectory[str]
    fake_home: Path
    real_cargo: str
    bash: str

    @classmethod
    def setUpClass(cls) -> None:
        real_cargo = shutil.which("cargo", path=path_without_dev_bin())
        rustc = shutil.which("rustc")
        bash = find_bash()
        missing = [
            name
            for name, found in (("cargo", real_cargo), ("rustc", rustc), ("bash", bash))
            if not found
        ]
        missing += [f"cargo-{s}" for s in SUBCOMMANDS if not shutil.which(f"cargo-{s}")]
        if missing:
            raise unittest.SkipTest(
                "needs the dev environment; missing on PATH: " + ", ".join(missing)
            )
        assert real_cargo is not None and rustc is not None and bash is not None
        cls.real_cargo = real_cargo
        cls.bash = bash

        cls.temp = tempfile.TemporaryDirectory(prefix="ah-cargo-subcommand-")
        work = Path(cls.temp.name)
        source = work / "fake.rs"
        source.write_text(FAKE_SOURCE, encoding="utf-8")
        built = work / f"fake{EXE}"
        compile_result = subprocess.run(
            [rustc, "--edition", "2021", "-o", str(built), str(source)],
            cwd=work,
            capture_output=True,
            text=True,
            check=False,
        )
        if compile_result.returncode != 0:
            cls.temp.cleanup()
            raise RuntimeError(
                "could not build the fake subcommand:\n"
                + compile_result.stdout
                + compile_result.stderr
            )
        cls.fake_home = work / "cargo-home"
        (cls.fake_home / "bin").mkdir(parents=True)
        for sub in SUBCOMMANDS:
            target = cls.fake_home / "bin" / f"cargo-{sub}{EXE}"
            shutil.copy2(built, target)
            target.chmod(target.stat().st_mode | stat.S_IXUSR)

    @classmethod
    def tearDownClass(cls) -> None:
        cls.temp.cleanup()

    def setUp(self) -> None:
        log_dir = ROOT / "target" / "test-logs" / "cargo-subcommand-resolution"
        log_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = log_dir / f"{self._testMethodName}-{uuid.uuid4().hex}.log"
        self.log_path.write_text(f"test={self._testMethodName}\n", encoding="utf-8")

    def context(self) -> str:
        return f"details: {self.log_path} ({self.log_path.stat().st_size} bytes)"

    def env(self, path: str | None = None) -> dict[str, str]:
        env = dict(os.environ)
        # The fake home is deliberately NOT on PATH: that is the shape in which
        # cargo prepends it to its subcommand search.
        env["CARGO_HOME"] = str(self.fake_home)
        if path is not None:
            env["PATH"] = path
        return env

    def run_logged(
        self, argv: list[str], env: dict[str, str]
    ) -> subprocess.CompletedProcess[str]:
        # cwd is the temp dir so no repository `.cargo/config.toml` is read.
        result = subprocess.run(
            argv,
            cwd=self.temp.name,
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        with self.log_path.open("a", encoding="utf-8") as handle:
            handle.write(f"$ {argv}\nexit={result.returncode}\n")
            handle.write(f"--- stdout\n{result.stdout}\n--- stderr\n{result.stderr}\n")
        return result

    def expected_output(self, sub: str) -> str:
        tool = shutil.which(f"cargo-{sub}")
        assert tool is not None
        result = self.run_logged([tool, sub, "--version"], self.env())
        self.assertEqual(result.returncode, 0, self.context())
        self.assertNotIn(FAKE_MARKER, result.stdout, self.context())
        return result.stdout

    def test_unwrapped_cargo_prefers_cargo_home_bin(self) -> None:
        # The precondition: without the fix this is what every gate ran.
        for sub in SUBCOMMANDS:
            with self.subTest(sub=sub):
                result = self.run_logged(
                    [self.real_cargo, sub, "--version"], self.env(path_without_dev_bin())
                )
                self.assertIn(FAKE_MARKER, result.stdout, self.context())

    def test_bash_wrapper_dispatches_to_path_tool(self) -> None:
        for sub in SUBCOMMANDS:
            with self.subTest(sub=sub):
                result = self.run_logged(
                    [self.bash, (DEV_BIN / "cargo").as_posix(), sub, "--version"], self.env()
                )
                self.assertEqual(result.returncode, 0, self.context())
                self.assertNotIn(FAKE_MARKER, result.stdout, self.context())
                self.assertEqual(result.stdout, self.expected_output(sub), self.context())

    def test_bash_wrapper_appends_home_bin_once(self) -> None:
        # Replace the real cargo with a shim that prints the PATH the wrapper
        # hands it, then run the wrapper on its own output: the fake home's
        # bin dir must be appended exactly once, and LAST.
        shim_dir = Path(self.temp.name) / f"print-path-{uuid.uuid4().hex}"
        shim_dir.mkdir()
        shim = shim_dir / "cargo"
        shim.write_text('#!/usr/bin/env bash\nprintf "%s" "$PATH"\n', encoding="utf-8", newline="\n")
        shim.chmod(0o755)
        script = (
            PREPEND_ARG2_TO_PATH
            + 'once="$("$1")"; '
            'twice="$(PATH="$once" "$1")"; '
            'printf "%s\\n%s\\n" "$once" "$twice"'
        )
        result = self.run_logged(
            [self.bash, "-c", script, "probe", (DEV_BIN / "cargo").as_posix(), shim_dir.as_posix()],
            self.env(),
        )
        self.assertEqual(result.returncode, 0, self.context())
        once, twice = result.stdout.splitlines()[:2]
        self.assertEqual(once, twice, self.context())
        entries = once.split(":")
        home_bins = [e for e in entries if e.rstrip("/").lower().endswith("cargo-home/bin")]
        self.assertEqual(len(home_bins), 1, self.context())
        self.assertEqual(entries[-1], home_bins[0], self.context())

    @unittest.skipUnless(IS_WINDOWS, "dev-bin/cargo.cmd is the Windows cmd/PowerShell entry")
    def test_cmd_wrapper_dispatches_to_path_tool(self) -> None:
        for sub in SUBCOMMANDS:
            with self.subTest(sub=sub):
                result = self.run_logged(
                    ["cmd.exe", "/d", "/c", str(DEV_BIN / "cargo.cmd"), sub, "--version"],
                    self.env(),
                )
                self.assertEqual(result.returncode, 0, self.context())
                self.assertNotIn(FAKE_MARKER, result.stdout, self.context())
                self.assertEqual(result.stdout, self.expected_output(sub), self.context())

    def test_guard_fails_when_cargo_home_bin_shadows_path(self) -> None:
        result = self.run_logged(
            [self.bash, GUARD.as_posix(), *SUBCOMMANDS], self.env(path_without_dev_bin())
        )
        self.assertEqual(result.returncode, 1, self.context())
        for sub in SUBCOMMANDS:
            self.assertIn(f"`cargo {sub}` does not run", result.stderr, self.context())

    def test_guard_passes_through_the_wrapper(self) -> None:
        result = self.run_logged([self.bash, GUARD.as_posix(), *SUBCOMMANDS], self.env())
        self.assertEqual(result.returncode, 0, self.context())

    def test_guard_fails_when_clippy_does_not_match_rustc(self) -> None:
        # A `rustc` from another release first on PATH: clippy now disagrees
        # with it even though cargo and PATH agree on which clippy to run.
        shim_dir = Path(self.temp.name) / f"old-rustc-{uuid.uuid4().hex}"
        shim_dir.mkdir()
        shim = shim_dir / "rustc"
        shim.write_text(
            '#!/usr/bin/env bash\necho "rustc 1.10.0 (cfcb716cf 2016-07-03)"\n',
            encoding="utf-8",
            newline="\n",
        )
        shim.chmod(0o755)
        script = PREPEND_ARG2_TO_PATH + 'exec "$1" clippy'
        result = self.run_logged(
            [self.bash, "-c", script, "probe", GUARD.as_posix(), shim_dir.as_posix()],
            self.env(),
        )
        self.assertEqual(result.returncode, 1, self.context())
        self.assertIn("is not the active rustc's clippy", result.stderr, self.context())


if __name__ == "__main__":
    unittest.main()
