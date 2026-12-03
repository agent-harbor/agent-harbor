# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""keys/inference_node_key.py: where the voice clients find the inference
node's key and the header they send with it (IN-AREQ9).

    python3 -m unittest discover -s PoC/voice-mode/keys/tests

Standard library unittest, like test_gemini_key_setup.py: the module is
standard library only and needs no dev shell, venv or model.

No doubles. Every test runs the real module against the real filesystem: the
set directory, the key file, their modes and symbolic links live in a
temporary directory that HOME, XDG_CONFIG_HOME or
AGENT_HARBOR_VOICE_CREDENTIALS_DIR point at, so no test reads the operator's
own dev-credentials. No network is used: the module only parses URLs.
"""

import contextlib
import io
import os
import shutil
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))

import inference_node_key as ink  # noqa: E402 - ../, on sys.path above

FAKE_KEY = "fake-inference-node-key-0123456789"
URL = "http://gpu-server-002.home.arpa:8771/v1"


def headers(url):
    """The header as a client started now would get it: the keys are read at start-up (reload())."""
    ink.reload()
    return ink.auth_headers(url)


class InferenceNodeKeyTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ink-test-"))
        self.addCleanup(self._cleanup)
        self.home = self.tmp / "home"
        self.home.mkdir()
        env = {k: v for k, v in os.environ.items() if k not in ("XDG_CONFIG_HOME", ink.DIR_VARIABLE)}
        env["HOME"] = str(self.home)
        patcher = mock.patch.dict(os.environ, env, clear=True)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.default_dir = self.home / ".config" / "metacraft" / "dev-credentials" / "agent-harbor-voice"

    def _cleanup(self):
        for root, dirs, _files in os.walk(self.tmp):
            for d in dirs:
                os.chmod(os.path.join(root, d), 0o700)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def write_key(self, directory: Path, content: str, host: str = "gpu-server-002",
                  dir_mode: int = 0o700, file_mode: int = 0o600) -> Path:
        directory.mkdir(parents=True, exist_ok=True)
        os.chmod(directory, dir_mode)
        path = directory / f"inference-node-{host}-key"
        path.write_text(content)
        os.chmod(path, file_mode)
        return path

    # -- the location rule ------------------------------------------------

    def test_default_location(self):
        self.assertEqual(ink.key_file("gpu-server-002.home.arpa"),
                         self.default_dir / "inference-node-gpu-server-002-key")

    def test_xdg_config_home(self):
        os.environ["XDG_CONFIG_HOME"] = str(self.tmp / "xdg")
        self.assertEqual(ink.key_file("gpu-server-002"),
                         self.tmp / "xdg" / "metacraft" / "dev-credentials" / "agent-harbor-voice"
                         / "inference-node-gpu-server-002-key")

    def test_env_override(self):
        override = self.tmp / "unlocked"
        os.environ["XDG_CONFIG_HOME"] = str(self.tmp / "xdg")  # the override wins over it
        os.environ[ink.DIR_VARIABLE] = str(override)
        self.assertEqual(ink.key_file("gpu-server-002"), override / "inference-node-gpu-server-002-key")
        self.write_key(override, FAKE_KEY + "\n")
        self.assertEqual(headers(URL), {"Authorization": f"Bearer {FAKE_KEY}"})

    def test_empty_override_is_ignored(self):
        os.environ[ink.DIR_VARIABLE] = ""
        self.assertEqual(ink.credentials_dir(), self.default_dir)

    def test_domain_stripping(self):
        for host in ("gpu-server-002", "gpu-server-002.home.arpa", "GPU-Server-002.Home.Arpa.",
                     "gpu-server-002.example.com"):
            with self.subTest(host=host):
                self.assertEqual(ink.key_file(host).name, "inference-node-gpu-server-002-key")
        self.write_key(self.default_dir, FAKE_KEY)
        for url in ("ws://gpu-server-002.home.arpa:8770/v1/realtime", "http://gpu-server-002:8772/v1",
                    "https://gpu-server-002.home.arpa/health"):
            with self.subTest(url=url):
                self.assertEqual(headers(url), {"Authorization": f"Bearer {FAKE_KEY}"})

    def test_ip_literal_kept_whole(self):
        self.assertEqual(ink.key_file("10.0.0.5").name, "inference-node-10.0.0.5-key")

    # -- auth_headers -----------------------------------------------------

    def test_present_key(self):
        self.write_key(self.default_dir, f"  {FAKE_KEY}\r\n\n")
        self.assertEqual(headers(URL), {"Authorization": f"Bearer {FAKE_KEY}"})

    def test_present_key_through_link(self):
        # A deployed key is a link to agenix's decrypted 0600 copy; the target's mode counts.
        target_dir = self.tmp / "agenix"
        target = self.write_key(target_dir, FAKE_KEY, host="target")
        self.default_dir.mkdir(parents=True, mode=0o700)
        os.chmod(self.default_dir, 0o700)
        (self.default_dir / "inference-node-gpu-server-002-key").symlink_to(target)
        self.assertEqual(headers(URL), {"Authorization": f"Bearer {FAKE_KEY}"})

    def test_absent_file(self):
        self.assertEqual(headers(URL), {})
        self.default_dir.mkdir(parents=True, mode=0o700)
        self.assertEqual(headers(URL), {})

    def test_other_host_key_not_used(self):
        self.write_key(self.default_dir, FAKE_KEY, host="gpu-server-001")
        self.assertEqual(headers(URL), {})

    def test_dangling_link_is_absent(self):
        self.default_dir.mkdir(parents=True, mode=0o700)
        (self.default_dir / "inference-node-gpu-server-002-key").symlink_to(self.tmp / "missing")
        self.assertEqual(headers(URL), {})

    def test_empty_file(self):
        self.write_key(self.default_dir, "")
        self.assertEqual(headers(URL), {})
        self.write_key(self.default_dir, " \n\t\n")
        self.assertEqual(headers(URL), {})

    def test_loopback(self):
        self.write_key(self.default_dir, FAKE_KEY, host="localhost")
        self.write_key(self.default_dir, FAKE_KEY, host="127.0.0.1")
        self.write_key(self.default_dir, FAKE_KEY, host="::1")
        for url in ("http://127.0.0.1:8771/v1", "ws://localhost:8770/v1/realtime", "http://[::1]:8772/v1",
                    "http://127.0.0.2:8771", "ws://LOCALHOST:8770"):
            with self.subTest(url=url):
                self.assertEqual(headers(url), {})

    def test_no_host(self):
        self.assertEqual(headers("not a url"), {})
        self.assertEqual(headers(""), {})

    def test_group_readable_file_refused(self):
        path = self.write_key(self.default_dir, FAKE_KEY, file_mode=0o640)
        with self.assertRaises(ink.InferenceNodeKeyError) as cm:
            headers(URL)
        message = str(cm.exception)
        self.assertIn(str(path), message)
        self.assertIn(stat.filemode(0o100640), message)
        self.assertNotIn(FAKE_KEY, message)

    def test_open_directory_refused(self):
        self.write_key(self.default_dir, FAKE_KEY, dir_mode=0o755)
        with self.assertRaises(ink.InferenceNodeKeyError) as cm:
            headers(URL)
        self.assertIn(str(self.default_dir), str(cm.exception))
        self.assertIn("drwxr-xr-x", str(cm.exception))
        self.assertNotIn(FAKE_KEY, str(cm.exception))

    def test_key_never_printed(self):
        self.write_key(self.default_dir, FAKE_KEY)
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), \
                self.assertNoLogs(level="DEBUG"):
            headers(URL)
        self.assertEqual((out.getvalue(), err.getvalue()), ("", ""))

    def test_key_is_read_once_at_start_up(self):
        # Read at start-up: deleting the file afterwards changes nothing, and
        # writing a new key is not seen until reload(), so auth_headers()
        # reads no file inside a timed span.
        key_path = self.write_key(self.default_dir, FAKE_KEY)
        ink.reload()
        key_path.unlink()
        self.assertEqual(ink.auth_headers(URL), {"Authorization": f"Bearer {FAKE_KEY}"})
        self.write_key(self.default_dir, "another-key-0000")
        self.assertEqual(ink.auth_headers(URL), {"Authorization": f"Bearer {FAKE_KEY}"})
        ink.reload()
        self.assertEqual(ink.auth_headers(URL), {"Authorization": "Bearer another-key-0000"})

    def test_unreadable_file_refused_with_path_only(self):
        key_path = self.write_key(self.default_dir, FAKE_KEY)
        key_path.chmod(0o000)
        try:
            ink.reload()
            if os.access(key_path, os.R_OK):
                self.skipTest("running as a user who can read mode-0 files")
            with self.assertRaises(ink.InferenceNodeKeyError) as cm:
                ink.auth_headers(URL)
            self.assertIn(str(key_path), str(cm.exception))
            self.assertNotIn(FAKE_KEY, str(cm.exception))
        finally:
            key_path.chmod(0o600)


if __name__ == "__main__":
    unittest.main()
