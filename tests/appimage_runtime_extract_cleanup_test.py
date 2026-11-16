#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Extract-and-run cleanup test: the AppImage runtime must remove its extraction.

specs/Agent-Harbor-GUI.md § "Our own AppImage runtime (design D)", Tests,
"Extract-and-run cleanup test", and facts A16 and D8. Started with
``--appimage-extract-and-run`` or ``APPIMAGE_EXTRACT_AND_RUN=1``, the
type2-runtime extracts the image into ``$TMPDIR/appimage_extracted_<md5>``,
runs ``AppRun`` from there, waits for it and, unless ``NO_CLEANUP`` is set,
removes that directory before it exits with the program's status.

Upstream's ``rm_recursive()`` (src/runtime/runtime.c) never removed it when
the runtime is linked with musl, as it always is: it called
``nftw(path, cb, 0, ...)``, and musl's ``nftw`` returns 0 at once for an
``fd_limit`` of 0 (src/misc/nftw.c, 1.2.5), so nothing was walked and the
cleanup reported success. Its callback also returned 0 ("continue") when a
removal failed, so a partial removal was reported as success too
(issues/2026-11-16-the-type2-runtime-never-removes-its-extract-and-run-directory.org).

Each case builds a minimal image from the runtime under test and the
toolset's mksquashfs, runs it in extract-and-run mode with ``TMPDIR`` set to a
private directory, and checks what is left there:

``argument``
    ``<image> --appimage-extract-and-run``; AppRun exits 0. Status 0, the
    extraction is gone.
``variable``
    ``APPIMAGE_EXTRACT_AND_RUN=1 <image>``; the same.
``exit-status``
    AppRun exits 3. Status 3 (the program's own), the extraction is gone.
``tree``
    A payload of nested directories 48 levels deep with a file at each level,
    a hard link, symbolic links to a file, to a directory and to nothing, and
    symbolic links to a directory and a file outside the extraction; AppRun
    also writes files and directories of its own into ``$APPDIR``. The
    extraction is gone and the link targets outside it are untouched.
``no-cleanup``
    ``NO_CLEANUP=1``: the extraction stays. This is a discriminator: it holds
    with and without the fix.
``removal-fails``
    AppRun leaves a directory in ``$APPDIR`` that the user cannot write
    (mode 0500, with a file in it), so the cleanup cannot finish. The runtime
    must say so ("Failed to clean up cache directory") and exit 127
    (``EXIT_EXECERROR``) although AppRun exited 0, instead of reporting
    success. The test restores write permission and removes the leftover.

With ``--runtime`` every case must pass. With ``--control-runtime`` (the same
derivation built from the upstream commit without the fix) at least one of
the cleanup cases must find the extraction left behind; a control in which
none does makes the run inconclusive (exit status 2), not passing. Exit
status 1 means the runtime under test failed a case or the test could not
run.

Why a stand-in AppRun instead of the real application: the cleanup is
entirely the runtime's own code, run after its child has exited, and its
outcome depends only on the tree under ``$APPDIR``. The stand-in is a shell
script that records ``$APPDIR`` and the environment the runtime gave it,
optionally changes the extracted tree the way an application can, and exits
with a chosen status. Electron would add 700 MiB per extraction and nothing
the cleanup can see. The real image is exercised by the Incus run
(tests/linux_appimage_runtime_incus.py, the extract-mode steps).

Process custody: each image runs in its own session (``start_new_session``);
on a timeout the test kills that session's process group, which it created,
and nothing else. Nothing is found or killed by name or pattern.

Each run writes its full log and a ``summary.json`` under
``.result/test-logs/appimage-runtime-extract-cleanup-*`` (or ``--log-dir``);
on failure it prints their paths only.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Callable

# The runtime's EXIT_EXECERROR (src/runtime/runtime.c): its own failures.
EXIT_EXECERROR = 127
CLEANUP_FAILED_MESSAGE = "Failed to clean up cache directory"
RUN_TIMEOUT_S = 120.0
TREE_DEPTH = 48

APP_RUN = """#!/bin/sh
# Stand-in for the application (see the test's docstring).
set -e
printf '%s\\n' "$APPDIR" > "$AH_CLEANUP_RECORD/appdir"
printf '%s\\n' "${APPIMAGE_EXTRACT_AND_RUN-}" > "$AH_CLEANUP_RECORD/extract-and-run-variable"
case "${AH_CLEANUP_APP_WRITES-}" in
  tree)
    # What an application may leave in its own directory: a cache tree.
    mkdir -p "$APPDIR/cache/a/b/c"
    printf 'x\\n' > "$APPDIR/cache/a/b/c/file"
    ln -s ../../a "$APPDIR/cache/a/b/up"
    printf 'y\\n' > "$APPDIR/written-by-app"
    ;;
  unwritable)
    # A directory the user cannot remove entries from.
    mkdir "$APPDIR/locked"
    printf 'z\\n' > "$APPDIR/locked/file"
    chmod 0500 "$APPDIR/locked"
    ;;
esac
exit "${AH_CLEANUP_EXIT:-0}"
"""


class TestError(Exception):
    """A failure of the test's own machinery, not of the runtime."""


@dataclass
class Case:
    name: str
    description: str
    # Fills the AppDir beyond AppRun (receives the AppDir and the run's
    # outside directory, for link targets that must survive).
    populate: Callable[[Path, Path], None] | None = None
    argument: bool = True
    variable: bool = False
    no_cleanup: bool = False
    app_exit: int = 0
    app_writes: str = ""
    expect_status: int = 0
    expect_removed: bool = True
    expect_cleanup_failure: bool = False
    # A cleanup case: one the unfixed runtime is expected to fail (the
    # control must fail at least one of them).
    cleanup_case: bool = True


@dataclass
class CaseResult:
    name: str
    passed: bool = False
    status: int | None = None
    extraction_left: bool | None = None
    problems: list[str] = field(default_factory=list)


def populate_tree(appdir: Path, outside: Path) -> None:
    """Nested directories, a hard link and every kind of symbolic link."""
    level = appdir / "deep"
    for index in range(TREE_DEPTH):
        level = level / f"d{index:02d}"
        level.mkdir(parents=True)
        (level / "file").write_text(f"{index}\n")
    (appdir / "usr" / "lib").mkdir(parents=True)
    (appdir / "usr" / "lib" / "libdemo.so.1").write_bytes(b"\x7fELF" + b"\0" * 64)
    os.link(appdir / "usr" / "lib" / "libdemo.so.1", appdir / "usr" / "lib" / "hardlink")
    (appdir / "usr" / "lib" / "libdemo.so").symlink_to("libdemo.so.1")
    (appdir / "usr" / "share").symlink_to("lib")
    (appdir / "dangling").symlink_to("does-not-exist")
    (appdir / "empty-dir").mkdir()
    # Links that leave the extraction. FTW_PHYS must remove the links, never
    # what they point to.
    target_dir = outside / "link-target-dir"
    target_dir.mkdir()
    (target_dir / "keep").write_text("keep\n")
    (outside / "link-target-file").write_text("keep\n")
    (appdir / "outside-dir").symlink_to(target_dir)
    (appdir / "outside-file").symlink_to(outside / "link-target-file")


CASES = (
    Case("argument", "--appimage-extract-and-run, AppRun exits 0"),
    Case("variable", "APPIMAGE_EXTRACT_AND_RUN=1, AppRun exits 0", argument=False, variable=True),
    Case("exit-status", "AppRun exits 3", app_exit=3, expect_status=3),
    Case(
        "tree",
        "nested directories, hard and symbolic links, files AppRun wrote",
        populate=populate_tree,
        app_writes="tree",
    ),
    Case(
        "no-cleanup",
        "NO_CLEANUP=1 keeps the extraction (discriminator)",
        no_cleanup=True,
        expect_removed=False,
        cleanup_case=False,
    ),
    Case(
        "removal-fails",
        "a directory the user cannot write: the failure is reported",
        app_writes="unwritable",
        expect_status=EXIT_EXECERROR,
        expect_removed=False,
        expect_cleanup_failure=True,
    ),
)


def build_image(runtime: Path, mksquashfs: Path, appdir: Path, image: Path) -> None:
    """Runtime bytes followed by a squashfs of ``appdir``."""
    app_run = appdir / "AppRun"
    app_run.write_text(APP_RUN)
    app_run.chmod(0o755)
    squashfs = image.with_suffix(".squashfs")
    subprocess.run(
        [str(mksquashfs), str(appdir), str(squashfs), "-root-owned", "-noappend", "-comp", "gzip", "-quiet"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    with image.open("wb") as out:
        out.write(runtime.read_bytes())
        out.write(squashfs.read_bytes())
    squashfs.unlink()
    image.chmod(0o755)


def md5_of(path: Path) -> str:
    digest = hashlib.md5()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def make_writable_and_remove(path: Path) -> None:
    """Remove a leftover extraction, including directories without write permission."""
    if not path.exists() and not path.is_symlink():
        return
    for root, dirs, _files in os.walk(path, followlinks=False):
        for name in dirs:
            child = Path(root) / name
            if not child.is_symlink():
                child.chmod(child.stat().st_mode | stat.S_IWUSR | stat.S_IXUSR | stat.S_IRUSR)
    shutil.rmtree(path)


def run_image(image: Path, args: list[str], env: dict[str, str], log) -> tuple[int, str]:
    """Run ``image`` in its own session; return its status and its stderr."""
    process = subprocess.Popen(
        [str(image), *args],
        env=env,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        start_new_session=True,
    )
    try:
        stdout, stderr = process.communicate(timeout=RUN_TIMEOUT_S)
    except subprocess.TimeoutExpired:
        # Only the process group this test created for the image.
        os.killpg(process.pid, signal.SIGKILL)
        process.communicate()
        raise TestError(f"{image.name} did not exit within {RUN_TIMEOUT_S:.0f} s")
    log.write(f"$ {image} {' '.join(args)}\n[status {process.returncode}]\n")
    log.write(f"[stdout]\n{stdout}[stderr]\n{stderr}\n")
    log.flush()
    return process.returncode, stderr


def run_case(case: Case, runtime: Path, mksquashfs: Path, work: Path, log) -> CaseResult:
    result = CaseResult(case.name)
    case_dir = work / case.name
    appdir = case_dir / "AppDir"
    tmpdir = case_dir / "tmp"
    record = case_dir / "record"
    outside = case_dir / "outside"
    for directory in (appdir, tmpdir, record, outside):
        directory.mkdir(parents=True)
    if case.populate is not None:
        case.populate(appdir, outside)
    image = case_dir / f"{case.name}.AppImage"
    build_image(runtime, mksquashfs, appdir, image)
    extraction = tmpdir / f"appimage_extracted_{md5_of(image)}"

    env = {
        key: value
        for key, value in os.environ.items()
        if key not in ("APPIMAGE_EXTRACT_AND_RUN", "NO_CLEANUP", "APPIMAGE", "APPDIR")
    }
    env.update(
        {
            "TMPDIR": str(tmpdir),
            "AH_CLEANUP_RECORD": str(record),
            "AH_CLEANUP_EXIT": str(case.app_exit),
            "AH_CLEANUP_APP_WRITES": case.app_writes,
            "APPIMAGE_SILENT_INSTALL": "1",
        }
    )
    if case.variable:
        env["APPIMAGE_EXTRACT_AND_RUN"] = "1"
    if case.no_cleanup:
        env["NO_CLEANUP"] = "1"
    args = ["--appimage-extract-and-run"] if case.argument else []

    log.write(f"\n=== case {case.name}: {case.description}\n")
    try:
        status, stderr = run_image(image, args, env, log)
        result.status = status

        # The stand-in ran from the expected extraction (else the test
        # would check the wrong directory).
        appdir_file = record / "appdir"
        if not appdir_file.exists():
            result.problems.append("AppRun did not run")
        elif appdir_file.read_text().strip() != str(extraction):
            result.problems.append(
                f"AppRun ran from {appdir_file.read_text().strip()}, expected {extraction}"
            )
        if case.argument:
            # The argument form sets no APPIMAGE_EXTRACT_AND_RUN (spec A10).
            variable = (record / "extract-and-run-variable").read_text().strip() if (
                record / "extract-and-run-variable"
            ).exists() else None
            if variable not in ("", None):
                result.problems.append(f"APPIMAGE_EXTRACT_AND_RUN={variable!r} reached AppRun")

        if status != case.expect_status:
            result.problems.append(f"exit status {status}, expected {case.expect_status}")
        left = extraction.exists() or extraction.is_symlink()
        result.extraction_left = left
        if case.expect_removed and left:
            result.problems.append(f"the extraction {extraction} was left behind")
        if not case.expect_removed and not case.expect_cleanup_failure and not left:
            result.problems.append(f"the extraction {extraction} was removed although NO_CLEANUP was set")
        if case.expect_cleanup_failure and CLEANUP_FAILED_MESSAGE not in stderr:
            result.problems.append(f"the runtime did not report {CLEANUP_FAILED_MESSAGE!r}")
        if not case.expect_cleanup_failure and CLEANUP_FAILED_MESSAGE in stderr:
            result.problems.append(f"the runtime reported {CLEANUP_FAILED_MESSAGE!r}")
        others = sorted(p.name for p in tmpdir.iterdir() if p != extraction)
        if others:
            result.problems.append(f"unexpected entries in TMPDIR: {others}")
        if case.populate is populate_tree:
            if not (outside / "link-target-dir" / "keep").is_file() or not (
                outside / "link-target-file"
            ).is_file():
                result.problems.append("a symbolic link's target outside the extraction was removed")
    finally:
        make_writable_and_remove(extraction)
    result.passed = not result.problems
    for problem in result.problems:
        log.write(f"[{case.name}] {problem}\n")
    log.write(f"[{case.name}] {'pass' if result.passed else 'FAIL'}\n")
    log.flush()
    return result


def run_runtime(label: str, runtime: Path, mksquashfs: Path, work: Path, log) -> list[CaseResult]:
    label_dir = work / label
    label_dir.mkdir()
    log.write(f"\n##### {label}: {runtime}\n")
    return [run_case(case, runtime, mksquashfs, label_dir, log) for case in CASES]


def default_log_dir() -> Path:
    root = Path(__file__).resolve().parent.parent / ".result" / "test-logs"
    root.mkdir(parents=True, exist_ok=True)
    return Path(tempfile.mkdtemp(prefix="appimage-runtime-extract-cleanup-", dir=root))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--runtime", type=Path, help="the runtime that must remove its extraction")
    parser.add_argument("--control-runtime", type=Path, help="the unfixed runtime (negative control)")
    parser.add_argument("--mksquashfs", type=Path, required=True)
    parser.add_argument("--log-dir", type=Path)
    args = parser.parse_args(argv)
    if args.runtime is None and args.control_runtime is None:
        parser.error("give --runtime, --control-runtime or both")

    log_dir = args.log_dir or default_log_dir()
    log_dir.mkdir(parents=True, exist_ok=True)
    log_path = log_dir / "test.log"
    summary_path = log_dir / "summary.json"
    summary: dict = {"cases": {case.name: case.description for case in CASES}}
    status = 0
    if os.geteuid() == 0:
        # Root can remove entries of a 0500 directory, so removal-fails
        # would not fail.
        print("appimage runtime extract cleanup test: run it as a regular user", file=sys.stderr)
        return 1
    with log_path.open("w") as log, tempfile.TemporaryDirectory(prefix="ah-extract-cleanup-") as work_str:
        work = Path(work_str)
        try:
            runs = []
            if args.control_runtime is not None:
                runs.append(("control", args.control_runtime))
            if args.runtime is not None:
                runs.append(("runtime", args.runtime))
            for label, runtime in runs:
                results = run_runtime(label, runtime.resolve(), args.mksquashfs, work, log)
                summary[label] = {"path": str(runtime), "results": [vars(r) for r in results]}
                if label == "runtime" and not all(r.passed for r in results):
                    status = max(status, 1)
                if label == "control":
                    by_name = {r.name: r for r in results}
                    reproduced = [
                        case.name for case in CASES if case.cleanup_case and not by_name[case.name].passed
                    ]
                    summary["control"]["reproduced"] = reproduced
                    # The discriminator must hold on the control too, else
                    # the control is not the runtime it claims to be.
                    if not by_name["no-cleanup"].passed or not reproduced:
                        summary["control_inconclusive"] = True
                        status = max(status, 2)
        except (TestError, subprocess.CalledProcessError, OSError) as error:
            print(f"error: {error}", file=log, flush=True)
            summary["error"] = str(error)
            status = 1
        finally:
            # A leftover a failed case could not remove (TemporaryDirectory
            # cannot remove a 0500 directory's entries).
            for path in work.rglob("*"):
                if path.is_dir() and not path.is_symlink():
                    path.chmod(path.stat().st_mode | stat.S_IWUSR | stat.S_IXUSR | stat.S_IRUSR)
    summary["status"] = {0: "pass", 1: "fail", 2: "inconclusive"}[status]
    summary_path.write_text(json.dumps(summary, indent=2) + "\n")

    for label in ("control", "runtime"):
        if label in summary:
            passed = [r["name"] for r in summary[label]["results"] if r["passed"]]
            failed = [r["name"] for r in summary[label]["results"] if not r["passed"]]
            print(f"{label}: passed {', '.join(passed) or '-'}; failed {', '.join(failed) or '-'}")
    if status:
        print(
            f"appimage runtime extract cleanup test {summary['status'].upper()}: see {log_path} "
            f"({log_path.stat().st_size} bytes) and {summary_path}"
        )
    return status


if __name__ == "__main__":
    sys.exit(main())
