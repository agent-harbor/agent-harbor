#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Run the unified hook entry against isolated, real filesystem fixtures.

Each case retains its complete subprocess output in its own unique log. No
global Git configuration, repository artifact or user file is modified.
"""

from __future__ import annotations

import contextlib
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import traceback
from pathlib import Path
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    # Keep stdlib precedence while sharing the existing fixture-safety policy.
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

HOOK = Path("scripts/hooks/check-added-large-files.py")
YARN = Path(".yarn/releases/yarn-4.13.0.cjs")
LIMIT = 1048576
CONFIGURATIONS = (ROOT / ".pre-commit-config.yaml",)


def hook_commands() -> list[list[str]]:
    """Read the actual registered commands; reject disconnected test fixtures."""
    commands = []
    for config in CONFIGURATIONS:
        source = config.read_text(encoding="utf-8")
        sections = re.findall(
            r"(?ms)^      - id: check-added-large-files\n(.*?)(?=^      - id:|\Z)",
            source,
        )
        assert len(sections) == 1, f"missing/duplicate size hook in {config}"
        section = sections[0]
        entries = re.findall(r"(?m)^        entry: (.+)$", section)
        assert len(entries) == 1, f"missing/duplicate hook entry in {config}"
        command = shlex.split(entries[0])
        assert command == ["python3", HOOK.as_posix()], command
        assert "        language: system\n" in section, config
        assert "pass_filenames: false" not in section, config
        # Existing vendor/lockfile exclusions remain, but must not hide Yarn
        # from the content check. No new file selector may silently disconnect it.
        assert re.search(r"(?m)^        files:", section) is None, config
        for exclusion in re.findall(r"(?m)^        exclude: (.+)$", section):
            assert re.search(exclusion.strip("'\""), YARN.as_posix()) is None, config
        commands.append([sys.executable, command[1]])
    workflow = (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8")
    justfile = (ROOT / "Justfile").read_text(encoding="utf-8")
    assert not (ROOT / "scripts/windows-devenv/pre-commit-config.yaml").exists()
    assert re.findall(r'(?m)^PRECOMMIT_CONFIG := (.+)$', justfile) == ['""']
    assert 'set windows-shell := ["repro", "exec", "--", "bash", "-euo", "pipefail", "-c"]' in justfile
    assert "        run: just test-large-file-hook\n" in workflow
    assert (
        'test-large-file-hook:\n    @python3 "{{root-dir}}/tests/large_file_hook_tests.py"'
        in justfile
    )
    return commands


def fixture(parent: Path) -> Path:
    root = parent / "checkout with spaces (fixture)"
    (root / HOOK).parent.mkdir(parents=True)
    (root / YARN).parent.mkdir(parents=True)
    shutil.copyfile(ROOT / HOOK, root / HOOK)
    shutil.copyfile(ROOT / YARN, root / YARN)
    return root


def run_hook(root: Path, paths: list[str], rejected: list[str] | None = None) -> None:
    rejected = rejected or []
    for command in hook_commands():
        env = {**scrubbed_git_env(), "LIMIT": str(LIMIT)}
        result = subprocess.run(
            [*command, *paths],
            cwd=root,
            env=env,
            capture_output=True,
            text=True,
            timeout=20,
            check=False,
        )
        print(f"command={command!r}; paths={paths!r}; exit={result.returncode}")
        print(result.stdout, end="")
        print(result.stderr, end="")
        assert result.returncode == (1 if rejected else 0), result
        assert not result.stderr, result.stderr
        expected = "".join(
            f"File too large: {path} ({(root / path).stat().st_size} bytes)\n"
            for path in rejected
        )
        assert result.stdout == expected, (result.stdout, expected)


def test_large_file_hook_approved_artifact(parent: Path) -> None:
    root = fixture(parent)
    assert (root / YARN).stat().st_size > LIMIT
    run_hook(root, [YARN.as_posix()])
    run_hook(root, [str(root / YARN)])


def test_large_file_hook_changed_artifact(parent: Path) -> None:
    root = fixture(parent)
    data = bytearray((root / YARN).read_bytes())
    data[-1] ^= 1
    (root / YARN).write_bytes(data)
    run_hook(root, [YARN.as_posix()], [YARN.as_posix()])
    # A size mismatch must not inherit the reviewed filename's exemption.
    (root / YARN).write_bytes(data + b"unreviewed")
    run_hook(root, [YARN.as_posix()], [YARN.as_posix()])


def test_large_file_hook_same_bytes_wrong_path(parent: Path) -> None:
    root = fixture(parent)
    for relative in (
        ".yarn/releases/yarn-4.13.1.cjs",
        "other/yarn-4.13.0.cjs",
        ".yarn/releases/yarn-4.13.0.cjs.extra",
    ):
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(root / YARN, target)
        run_hook(root, [relative], [relative])
    outside = parent / YARN
    outside.parent.mkdir(parents=True)
    shutil.copyfile(root / YARN, outside)
    run_hook(root, [str(outside)], [str(outside)])


def test_large_file_hook_ordinary_files_and_boundaries(parent: Path) -> None:
    root = fixture(parent)
    paths = ["small.dat", "exact limit (fixture).dat", "large file 'quoted'.dat"]
    for name, size in zip(paths, (10, LIMIT, LIMIT + 1), strict=True):
        (root / name).write_bytes(b"x" * size)
    run_hook(root, paths, [paths[-1]])
    run_hook(root, paths[:2])


def test_large_file_hook_mixed_arguments_do_not_hide_failure(parent: Path) -> None:
    root = fixture(parent)
    for name in ("first-large.dat", "second-large.dat"):
        (root / name).write_bytes(b"x" * (LIMIT + 1))
    run_hook(
        root,
        [YARN.as_posix(), "first-large.dat", "deleted.dat", "second-large.dat"],
        ["first-large.dat", "second-large.dat"],
    )


def test_large_file_hook_root_lockfile_exclusion(parent: Path) -> None:
    """Exercise real hook selection, including exact-path exclusion boundaries."""
    root = fixture(parent)
    ordinary_paths = ("yarn.lock", "nested/yarn.lock", "yarn.lock.backup")
    for relative in ordinary_paths:
        path = root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(b"x" * (LIMIT + 1))
    # Real prek selection must reach the content-bound Yarn check, not just
    # the helper invocation tested above. Preserve its approved size while
    # changing one byte, so a filename-only exemption is also rejected.
    yarn_bytes = bytearray((root / YARN).read_bytes())
    yarn_bytes[-1] ^= 1
    (root / YARN).write_bytes(yarn_bytes)
    paths = (*ordinary_paths, YARN.as_posix())

    # Never poison subprocesses with pointers to the developer's actual Git
    # state. A separate disposable repository makes a missing scrub observable
    # through a successful Git command selecting the wrong repository.
    clean_environment = scrubbed_git_env()
    decoy = parent / "unrelated disposable checkout"
    decoy.mkdir()

    def run(command: list[str], *, poison: bool = True) -> subprocess.CompletedProcess[str]:
        environment = dict(clean_environment)
        if poison:
            environment.update({
                "GIT_DIR": str(decoy / ".git"),
                "GIT_WORK_TREE": str(decoy),
                "GIT_INDEX_FILE": str(decoy / ".git/index"),
            })
        with patch.dict(os.environ, environment, clear=True):
            child_environment = {**scrubbed_git_env(), "LIMIT": str(LIMIT)}
        result = subprocess.run(
            command,
            cwd=root,
            env=child_environment,
            capture_output=True,
            text=True,
            timeout=30,
            check=False,
        )
        print(f"command={command!r}; exit={result.returncode}")
        print(result.stdout, end="")
        print(result.stderr, end="")
        return result

    # Use the complete, unmodified registered configurations. Calling only the
    # Python helper would miss an accidental over-broad hook exclusion.
    assert run(["git", "init", "--quiet", str(decoy)], poison=False).returncode == 0
    decoy_config = (decoy / ".git/config").read_bytes()
    assert run(["git", "init", "--quiet"]).returncode == 0
    selected = run(["git", "rev-parse", "--show-toplevel"])
    assert selected.returncode == 0, selected
    assert Path(selected.stdout.strip()).resolve() == root.resolve(), selected
    assert run(["git", "add", "--", *paths]).returncode == 0
    for config in CONFIGURATIONS:
        relative_config = config.relative_to(ROOT)
        target = root / relative_config
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(config, target)
        for relative in paths:
            result = run(
                [
                    "prek",
                    "run",
                    "--config",
                    relative_config.as_posix(),
                    "check-added-large-files",
                    "--files",
                    relative,
                ]
            )
            exempt = relative == "yarn.lock"
            assert result.returncode == (0 if exempt else 1), result
            output = result.stdout + result.stderr
            diagnostic = f"File too large: {relative} ({(root / relative).stat().st_size} bytes)"
            if exempt:
                assert "Skipped" in output, output
                assert "File too large:" not in output, output
            else:
                assert diagnostic in output, output
    assert (root / ".git/index").is_file(), "fixture index was not created"
    assert not (decoy / ".git/index").exists(), "fixture wrote to the wrong index"
    assert (decoy / ".git/config").read_bytes() == decoy_config


def main() -> int:
    log_dir = Path(os.environ.get("AH_TEST_LOG_DIR") or ROOT / ".result/test-logs")
    log_dir.mkdir(parents=True, exist_ok=True)
    failures = 0
    cases = (
        test_large_file_hook_approved_artifact,
        test_large_file_hook_changed_artifact,
        test_large_file_hook_same_bytes_wrong_path,
        test_large_file_hook_ordinary_files_and_boundaries,
        test_large_file_hook_mixed_arguments_do_not_hide_failure,
        test_large_file_hook_root_lockfile_exclusion,
    )
    for case in cases:
        fd, filename = tempfile.mkstemp(
            prefix=f"{case.__name__}-", suffix=".log", dir=log_dir
        )
        failed = False
        with os.fdopen(fd, "w", encoding="utf-8") as log:
            with contextlib.redirect_stdout(log), contextlib.redirect_stderr(log):
                try:
                    with tempfile.TemporaryDirectory(
                        prefix="large-file-hook-"
                    ) as directory:
                        case(Path(directory))
                    print("PASS")
                except Exception:
                    traceback.print_exc()
                    failed = True
        if failed:
            failures += 1
            print(
                f"FAIL {case.__name__}: {filename} "
                f"({Path(filename).stat().st_size} bytes)",
                file=sys.stderr,
            )
    if failures:
        return 1
    print(f"ok: {len(cases)} real large-file hook cases passed for the unified entry")
    return 0


if __name__ == "__main__":
    sys.exit(main())
