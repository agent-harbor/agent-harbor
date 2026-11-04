#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Exercise the repository's Yarn checksum policy against a poisoned local cache."""

import contextlib
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile
import unittest
import zipfile


ROOT = Path(__file__).resolve().parents[1]

# Serializes the committed-lockfile check's `yarn install` in this checkout.
# That install links the checkout's own node_modules, and two of them at once
# race: each finds a workspace symlink missing and creates it, and the second
# fails with `YN0001 ... EEXIST: file already exists, symlink
# '../../apps/agent-harbor.com'`. Two pre-commit runs in one checkout (a commit
# retried while the previous attempt's hooks still run) did exactly that on hms
# on 2026-11-04, and two concurrent runs of this test reproduce it on a fresh
# node_modules. `target/` is git-ignored.
ROOT_INSTALL_LOCK = ROOT / "target" / "yarn-install.lock"


@contextlib.contextmanager
def root_install_lock(path=ROOT_INSTALL_LOCK, blocking=True):
    """Hold the checkout's Yarn install lock; BlockingIOError if not `blocking` and held."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "a+b") as handle:
        if os.name == "nt":
            import msvcrt

            handle.seek(0)
            mode = msvcrt.LK_LOCK if blocking else msvcrt.LK_NBLCK
            try:
                msvcrt.locking(handle.fileno(), mode, 1)
            except OSError as error:
                raise BlockingIOError(str(error)) from error
            try:
                yield
            finally:
                handle.seek(0)
                msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl

            fcntl.flock(handle.fileno(), fcntl.LOCK_EX | (0 if blocking else fcntl.LOCK_NB))
            try:
                yield
            finally:
                fcntl.flock(handle.fileno(), fcntl.LOCK_UN)


class YarnIntegrityTests(unittest.TestCase):
    def test_committed_lockfile_checksums_verify_against_the_cache(self):
        """The committed lockfile must itself verify, not merely be policed.

        `test_modified_package_cache_is_rejected` proves the POLICY is armed.
        It cannot notice that a checksum already in `yarn.lock` is wrong,
        because it writes its own lockfile in an isolated fixture. That is the
        gap that let `@solidjs/start@1.2.0` carry a checksum matching no
        archive for nine months, suppressed by `checksumBehavior: ignore`
        (see bab678af43). `--check-cache` re-hashes every cached archive
        against the lockfile, which is the assertion that would have caught it.
        """
        log_dir = ROOT / "target" / "test-logs"
        log_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            suffix=".log",
            prefix="yarn-committed-lock-",
            dir=log_dir,
            delete=False,
        ) as handle:
            log_path = Path(handle.name)
            # Run the vendored release that `yarnPath` would dispatch to anyway.
            # On Windows a bare `yarn` is a `yarn.cmd` shim that CreateProcess
            # cannot find, and cmd.exe would re-parse its paths (see
            # scripts/hooks/run-eslint.py). A missing Node still fails loudly.
            with root_install_lock():
                proc = subprocess.run(
                    [
                        "node",
                        str(ROOT / ".yarn/releases/yarn-4.13.0.cjs"),
                        "install",
                        "--immutable",
                        "--check-cache",
                    ],
                    cwd=ROOT,
                    capture_output=True,
                    text=True,
                    encoding="utf-8",
                    errors="replace",
                )
            handle.write(proc.stdout)
            handle.write(proc.stderr)
        hint = f"log={log_path} ({log_path.stat().st_size} bytes)"
        self.assertNotIn(
            "YN0018",
            proc.stdout + proc.stderr,
            f"a committed lockfile checksum does not match its archive; {hint}",
        )
        self.assertEqual(
            proc.returncode,
            0,
            f"`yarn install --immutable --check-cache` failed on the committed "
            f"lockfile; {hint}",
        )
        log_path.unlink(missing_ok=True)

    def test_the_root_install_lock_excludes_a_second_holder(self):
        """A second check waits for the first instead of linking beside it."""
        with tempfile.TemporaryDirectory(prefix="yarn-install-lock-") as directory:
            lock = Path(directory) / "yarn-install.lock"
            holder = subprocess.Popen(
                [
                    sys.executable,
                    "-c",
                    "import sys; sys.path.insert(0, sys.argv[1]);"
                    "from test_yarn_integrity import root_install_lock;"
                    "from pathlib import Path\n"
                    "with root_install_lock(Path(sys.argv[2])):\n"
                    "    print('held', flush=True); sys.stdin.readline()",
                    str(Path(__file__).resolve().parent),
                    str(lock),
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            )
            try:
                self.assertEqual(holder.stdout.readline().strip(), "held")
                with self.assertRaises(BlockingIOError):
                    with root_install_lock(lock, blocking=False):
                        pass
                holder.stdin.close()
                self.assertEqual(holder.wait(timeout=60), 0)
                with root_install_lock(lock, blocking=False):
                    pass
            finally:
                if holder.poll() is None:
                    holder.kill()
                    holder.wait()

    def test_modified_package_cache_is_rejected(self):
        # Retain full subprocess output even after the isolated fixture is removed.
        log_dir = ROOT / "target" / "test-logs"
        log_dir.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile(
            mode="w+",
            encoding="utf-8",
            prefix="yarn-integrity-",
            suffix=".log",
            dir=log_dir,
            delete=False,
        ) as log, tempfile.TemporaryDirectory(prefix="yarn-integrity-") as directory:
            try:
                fixture = Path(directory)
                (fixture / "package.json").write_text(
                    json.dumps(
                        {
                            "name": "integrity-fixture",
                            "private": True,
                            "dependencies": {"fixture-package": "file:./fixture.tgz"},
                        }
                    )
                )
                # Use the real repository policy and vendored Yarn, with no registry
                # or global cache access. No untrusted script is executed by this test.
                config = (ROOT / ".yarnrc.yml").read_text(encoding="utf-8")
                yarn_path = (ROOT / ".yarn/releases/yarn-4.13.0.cjs").as_posix()
                config = re.sub(
                    r"(?m)^yarnPath:.*$",
                    f"yarnPath: {json.dumps(yarn_path)}",
                    config,
                )
                (fixture / ".yarnrc.yml").write_text(
                    config
                    + "\nenableGlobalCache: false\nenableNetwork: false\n"
                    + "enableTelemetry: false\ncacheFolder: .yarn/cache\n",
                    encoding="utf-8",
                )
                with tarfile.open(fixture / "fixture.tgz", "w:gz") as archive:
                    data = b'{"name":"fixture-package","version":"1.0.0"}'
                    entry = tarfile.TarInfo("package/package.json")
                    entry.size = len(data)
                    archive.addfile(entry, io.BytesIO(data))

                env = {key: value for key, value in os.environ.items() if not key.startswith("YARN_")}

                def install(*args):
                    result = subprocess.run(
                        ["node", str(ROOT / ".yarn/releases/yarn-4.13.0.cjs"), "install", *args],
                        cwd=fixture,
                        env=env,
                        stdout=subprocess.PIPE,
                        stderr=subprocess.STDOUT,
                        text=True,
                        encoding="utf-8",
                        errors="replace",
                        timeout=60,
                        check=False,
                    )
                    log.write(result.stdout)
                    log.flush()
                    return result

                self.assertEqual(install("--no-immutable").returncode, 0)
                self.assertEqual(install("--immutable").returncode, 0)
                lock = (fixture / "yarn.lock").read_bytes()
                caches = list((fixture / ".yarn/cache").glob("*.zip"))
                self.assertEqual(len(caches), 1)
                # Preserve a valid archive while changing its contents after Yarn
                # records the trusted checksum. This models cache poisoning.
                with zipfile.ZipFile(caches[0], "a") as archive:
                    archive.writestr("node_modules/fixture-package/injected.js", "// tampered\n")
                result = install("--immutable")
                self.assertNotEqual(result.returncode, 0, "Yarn accepted the poisoned cache")
                self.assertIn("YN0018", result.stdout)
                self.assertEqual((fixture / "yarn.lock").read_bytes(), lock)
            except BaseException:
                log.flush()
                print(f"Yarn integrity failure log: {log.name} ({Path(log.name).stat().st_size} bytes)")
                raise


if __name__ == "__main__":
    unittest.main()
