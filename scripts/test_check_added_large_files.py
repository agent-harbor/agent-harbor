#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Regression tests for the large-file guard's generated-OpenAPI exemption.

`public-repo/api/openapi.json` is over the 1 MiB limit and changes with every
API change. The guard accepts it structurally -- by its exact path, and only
while its bytes equal what the generator prints now -- so a regeneration needs
no edit to the hook. Every other file over the limit stays refused.

The hook is loaded from its file and pointed at a throwaway repository root, so
no test depends on the real size of the real schema. The generator is injected;
`GeneratorCommandTests` covers the real subprocess wrapper with a stand-in.
"""

from __future__ import annotations

import importlib.util
import io
import os
import stat
import subprocess
import sys
import tempfile
import textwrap
import unittest
from contextlib import redirect_stdout
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
MODULE_PATH = ROOT / "scripts" / "hooks" / "check-added-large-files.py"
SPEC = importlib.util.spec_from_file_location("check_added_large_files", MODULE_PATH)
assert SPEC is not None and SPEC.loader is not None
hook = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(hook)

LIMIT = 1024
OPENAPI = "public-repo/api/openapi.json"


class HookFixture(unittest.TestCase):
    def setUp(self) -> None:
        self._directory = tempfile.TemporaryDirectory()
        self.addCleanup(self._directory.cleanup)
        self.root = Path(self._directory.name).resolve()
        self._saved = (hook.REPOSITORY_ROOT, os.environ.get("LIMIT"))
        hook.REPOSITORY_ROOT = self.root
        os.environ["LIMIT"] = str(LIMIT)
        self.addCleanup(self._restore)
        self.generator_calls = 0

    def _restore(self) -> None:
        hook.REPOSITORY_ROOT = self._saved[0]
        if self._saved[1] is None:
            os.environ.pop("LIMIT", None)
        else:
            os.environ["LIMIT"] = self._saved[1]

    def write(self, relative: str, content: bytes) -> str:
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)
        return str(path)

    def generator(self, output: bytes | None):
        """A generator that prints `output`, or fails when it is None."""

        def generate() -> bytes:
            self.generator_calls += 1
            if output is None:
                raise hook.GeneratorError("generator unavailable")
            return output

        return generate

    def run_hook(self, paths: list[str], output: bytes | None = b"") -> tuple[int, str]:
        captured = io.StringIO()
        with redirect_stdout(captured):
            status = hook.main(paths, generate_openapi=self.generator(output))
        return status, captured.getvalue()


class GeneratedOpenApiTests(HookFixture):
    def test_the_schema_equal_to_the_generated_output_is_accepted(self) -> None:
        schema = b'{"openapi":"3.1.0"}\n' + b" " * (LIMIT * 2)
        path = self.write(OPENAPI, schema)
        status, output = self.run_hook([path], output=schema)
        self.assertEqual((status, output), (0, ""))

    def test_a_regeneration_of_any_size_needs_no_edit_to_the_hook(self) -> None:
        for size in (LIMIT * 2, LIMIT * 5 + 17, LIMIT * 40):
            with self.subTest(size=size):
                schema = b"x" * size
                path = self.write(OPENAPI, schema)
                self.assertEqual(self.run_hook([path], output=schema), (0, ""))

    def test_a_schema_that_differs_from_the_generated_output_is_refused(self) -> None:
        generated = b"x" * (LIMIT * 2)
        path = self.write(OPENAPI, generated[:-1] + b"y")
        status, output = self.run_hook([path], output=generated)
        self.assertEqual(status, 1)
        self.assertIn("File too large", output)
        self.assertIn("dump_openapi", output)

    def test_a_schema_is_refused_when_the_generator_cannot_run(self) -> None:
        path = self.write(OPENAPI, b"x" * (LIMIT * 2))
        status, output = self.run_hook([path], output=None)
        self.assertEqual(status, 1)
        self.assertIn("File too large", output)
        self.assertIn("generator unavailable", output)

    def test_the_generator_does_not_run_for_files_under_the_limit(self) -> None:
        small = self.write(OPENAPI, b"{}")
        other = self.write("src/lib.rs", b"fn main() {}\n")
        self.assertEqual(self.run_hook([small, other]), (0, ""))
        self.assertEqual(self.generator_calls, 0)

    def test_the_generator_runs_once_however_many_files_ask_for_it(self) -> None:
        schema = b"x" * (LIMIT * 2)
        path = self.write(OPENAPI, schema)
        self.assertEqual(self.run_hook([path, path], output=schema), (0, ""))
        self.assertEqual(self.generator_calls, 1)


class LandedSchemaTests(HookFixture):
    """A schema that is the one a landed branch holds is not regenerated
    (hub-perf-roster, 2026-11-26: a push that only merged agents compiled the
    contract crate in a fresh clone, leaving a ~1.6 GB target behind)."""

    def setUp(self) -> None:
        super().setUp()
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update(GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@example.invalid",
                   GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@example.invalid")
        self.git_env = env
        self.git("init", "-q")
        self.landed = b"landed" * LIMIT
        self.write(OPENAPI, self.landed)
        self.git("add", OPENAPI)
        self.git("commit", "-q", "--no-verify", "-m", "landed schema")
        self.git("update-ref", "refs/remotes/origin/agents", "HEAD")

    def git(self, *args: str) -> None:
        subprocess.run(["git", "-c", "commit.gpgsign=false", *args], cwd=self.root, env=self.git_env,
                       check=True, capture_output=True)

    def run_hook_in_repo(self, path: str, output: bytes | None) -> tuple[int, str]:
        saved = os.environ.copy()
        os.environ.clear()
        os.environ.update(self.git_env)
        os.environ["LIMIT"] = str(LIMIT)
        try:
            return self.run_hook([path], output=output)
        finally:
            os.environ.clear()
            os.environ.update(saved)

    def test_the_schema_agents_holds_is_accepted_without_the_generator(self) -> None:
        path = str(self.root / OPENAPI)
        self.assertEqual(self.run_hook_in_repo(path, output=None), (0, ""))
        self.assertEqual(self.generator_calls, 0)

    def test_a_schema_agents_does_not_hold_is_still_checked_by_the_generator(self) -> None:
        path = self.write(OPENAPI, self.landed + b"\n")
        status, output = self.run_hook_in_repo(path, output=self.landed)
        self.assertEqual(status, 1, output)
        self.assertEqual(self.generator_calls, 1)
        self.assertIn("differs from the generator", output)

    def test_without_the_ref_the_generator_decides(self) -> None:
        self.git("update-ref", "-d", "refs/remotes/origin/agents")
        path = str(self.root / OPENAPI)
        self.assertEqual(self.run_hook_in_repo(path, output=self.landed), (0, ""))
        self.assertEqual(self.generator_calls, 1)


class OtherLargeFilesStayRefusedTests(HookFixture):
    def test_the_same_bytes_at_another_path_are_refused(self) -> None:
        schema = b"x" * (LIMIT * 2)
        for relative in ("public-repo/api/openapi.yaml", "api/openapi.json", "docs/openapi.json"):
            with self.subTest(path=relative):
                path = self.write(relative, schema)
                status, output = self.run_hook([path], output=schema)
                self.assertEqual(status, 1)
                self.assertIn(f"File too large: {path}", output)
        self.assertEqual(self.generator_calls, 0)

    def test_an_ordinary_large_file_is_refused(self) -> None:
        path = self.write("crates/a/src/big.rs", b"x" * (LIMIT + 1))
        self.assertEqual(self.run_hook([path])[0], 1)

    def test_a_file_exactly_at_the_limit_is_accepted(self) -> None:
        path = self.write("crates/a/src/edge.rs", b"x" * LIMIT)
        self.assertEqual(self.run_hook([path]), (0, ""))

    def test_a_symlink_to_a_file_outside_the_repository_is_refused(self) -> None:
        schema = b"x" * (LIMIT * 2)
        with tempfile.TemporaryDirectory() as outside:
            target = Path(outside) / "openapi.json"
            target.write_bytes(schema)
            link = self.root / OPENAPI
            link.parent.mkdir(parents=True)
            link.symlink_to(target)
            status, output = self.run_hook([str(link)], output=schema)
        self.assertEqual(status, 1)
        self.assertIn("File too large", output)

    def test_a_symlink_from_another_path_to_the_schema_is_refused(self) -> None:
        schema = b"x" * (LIMIT * 2)
        real = self.write(OPENAPI, schema)
        link = self.root / "docs" / "copy.json"
        link.parent.mkdir(parents=True)
        link.symlink_to(real)
        status, _ = self.run_hook([str(link)], output=schema)
        self.assertEqual(status, 1)

    def test_a_dotdot_spelling_of_another_path_is_not_the_schema(self) -> None:
        schema = b"x" * (LIMIT * 2)
        self.write("docs/openapi.json", schema)
        (self.root / "public-repo" / "api").mkdir(parents=True)
        spelled = str(self.root / "public-repo" / "api" / ".." / ".." / "docs" / "openapi.json")
        self.assertEqual(self.run_hook([spelled], output=schema)[0], 1)


class PathSpellingTests(HookFixture):
    """The exemption is for the schema's own file, however the hook is invoked."""

    def test_a_directory_symlink_that_leads_to_the_schema_is_refused(self) -> None:
        schema = b"x" * (LIMIT * 2)
        self.write(OPENAPI, schema)
        (self.root / "docs").symlink_to(self.root / "public-repo" / "api")
        status, _ = self.run_hook([str(self.root / "docs" / "openapi.json")], output=schema)
        self.assertEqual(status, 1)

    def test_the_schemas_directory_replaced_by_a_symlink_is_refused(self) -> None:
        schema = b"x" * (LIMIT * 2)
        self.write("elsewhere/openapi.json", schema)
        (self.root / "public-repo").mkdir()
        (self.root / "public-repo" / "api").symlink_to(self.root / "elsewhere")
        status, _ = self.run_hook([str(self.root / OPENAPI)], output=schema)
        self.assertEqual(status, 1)

    def test_a_relative_path_from_the_repository_root_is_accepted(self) -> None:
        schema = b"x" * (LIMIT * 2)
        self.write(OPENAPI, schema)
        before = os.getcwd()
        os.chdir(self.root)
        self.addCleanup(os.chdir, before)
        self.assertEqual(self.run_hook([OPENAPI], output=schema), (0, ""))

    def test_a_relative_path_from_another_directory_is_not_the_schema(self) -> None:
        schema = b"x" * (LIMIT * 2)
        self.write(OPENAPI, schema)
        self.write("docs/openapi.json", schema)
        before = os.getcwd()
        os.chdir(self.root / "docs")
        self.addCleanup(os.chdir, before)
        self.assertEqual(self.run_hook(["openapi.json"], output=schema)[0], 1)


class ByteExactComparisonTests(HookFixture):
    def test_a_trailing_newline_or_space_difference_is_refused(self) -> None:
        generated = b"x" * (LIMIT * 2)
        for variant in (generated + b"\n", generated + b" ", generated.replace(b"x", b"\r\n", 1)):
            with self.subTest(variant=variant[-3:]):
                path = self.write(OPENAPI, variant)
                self.assertEqual(self.run_hook([path], output=generated)[0], 1)


class DiskGuardTests(HookFixture):
    def test_the_generator_is_not_started_below_the_free_space_floor(self) -> None:
        saved = os.environ.get("AH_HOOK_MIN_FREE_DISK_GB")
        os.environ["AH_HOOK_MIN_FREE_DISK_GB"] = "99999999"
        self.addCleanup(
            lambda: os.environ.pop("AH_HOOK_MIN_FREE_DISK_GB", None)
            if saved is None
            else os.environ.__setitem__("AH_HOOK_MIN_FREE_DISK_GB", saved)
        )
        with self.assertRaises(hook.GeneratorError) as raised:
            hook.generate_openapi()
        self.assertIn("disk", str(raised.exception).lower())


class PinnedYarnReleaseTests(HookFixture):
    YARN = ".yarn/releases/yarn-4.13.0.cjs"

    def test_a_tampered_yarn_release_is_refused(self) -> None:
        path = self.write(self.YARN, b"x" * (LIMIT * 2))
        self.assertEqual(self.run_hook([path])[0], 1)

    def test_the_reviewed_yarn_bytes_are_accepted(self) -> None:
        content = b"reviewed release"
        path = self.write(self.YARN, content)
        import hashlib

        saved = dict(hook.REVIEWED_LARGE_FILES)
        self.addCleanup(lambda: (hook.REVIEWED_LARGE_FILES.clear(), hook.REVIEWED_LARGE_FILES.update(saved)))
        hook.REVIEWED_LARGE_FILES[self.YARN] = (len(content), hashlib.sha256(content).hexdigest())
        os.environ["LIMIT"] = "4"
        self.assertEqual(self.run_hook([path]), (0, ""))

    def test_the_schema_has_no_stale_pin_left_to_update(self) -> None:
        self.assertNotIn(OPENAPI, hook.REVIEWED_LARGE_FILES)


class GeneratorCommandTests(HookFixture):
    def stand_in(self, body: str) -> Path:
        script = self.root / "fake-cargo"
        script.write_text("#!/usr/bin/env bash\n" + textwrap.dedent(body))
        script.chmod(script.stat().st_mode | stat.S_IEXEC)
        return script

    def test_the_generator_is_cargo_run_of_the_dump_openapi_example(self) -> None:
        argv = hook.generator_argv("cargo")
        self.assertEqual(argv[0], "cargo")
        for expected in ("run", "--locked", "ah-rest-api-contract", "dump_openapi"):
            self.assertIn(expected, argv)

    def test_the_subprocess_wrapper_returns_the_bytes_printed(self) -> None:
        script = self.stand_in('printf "%s" "$*"\n')
        out = hook.run_generator([str(script), "a", "b"], cwd=self.root, timeout=30)
        self.assertEqual(out, b"a b")

    def test_a_failing_generator_is_an_error_naming_its_status(self) -> None:
        script = self.stand_in("echo broken >&2\nexit 3\n")
        with self.assertRaises(hook.GeneratorError) as raised:
            hook.run_generator([str(script)], cwd=self.root, timeout=30)
        self.assertIn("3", str(raised.exception))
        self.assertIn("broken", str(raised.exception))

    def test_a_missing_generator_is_an_error(self) -> None:
        with self.assertRaises(hook.GeneratorError):
            hook.run_generator([str(self.root / "absent")], cwd=self.root, timeout=30)

    def test_a_generator_past_its_timeout_is_an_error(self) -> None:
        script = self.stand_in("sleep 30\n")
        with self.assertRaises(hook.GeneratorError) as raised:
            hook.run_generator([str(script)], cwd=self.root, timeout=1)
        self.assertIn("timed out", str(raised.exception))


if __name__ == "__main__":
    sys.exit(unittest.main())
