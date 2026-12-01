#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""scripts/phone-dev-loop.sh, the phone PWA's fast development loop.

specs/Phone-PWA.md § The Origin ("Development"); plan
milestones/2026-11-27-Agent-Harbor-Phone.milestones.org, PHN-M6.

What runs for real: the script itself under bash, its argument handling, its
state files and PID handling, its health wait and its teardown.

Mock justification:
- The dev hub binary is a stand-in (a Python HTTP server answering
  ``/api/v1/healthz`` and serving the CSR directory), passed as ``--ah``. The
  real ``ah`` is a heavy build that runs only on high-mem-server, and what this
  test checks is the script's lifecycle around whatever binary it is given:
  that it waits for health, records the PID, reports status and stops exactly
  that process. The real hub serving the real CSR build is covered by the
  phone-pwa Playwright suite (webui/e2e-tests/phone-pwa).
- ssh and adb are exercised only through ``--dry-run``, whose output is the
  exact command lines. Running them needs a phone plugged into another host;
  that path is verified on the real device in PHN-M6.
"""

from __future__ import annotations

import os
import socket
import stat
import subprocess
import tempfile
import textwrap
import unittest
import urllib.request
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "phone-dev-loop.sh"

FAKE_AH = textwrap.dedent(
    """\
    #!/usr/bin/env python3
    # Stand-in for `ah server start` (see the test module's mock justification).
    import http.server, os, sys
    args = sys.argv[1:]
    port = int(args[args.index("--rest-port") + 1])
    root = os.environ["AH_WEBUI_DIR"]
    class H(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *a, **k):
            super().__init__(*a, directory=root, **k)
        def do_GET(self):
            if self.path == "/api/v1/healthz":
                self.send_response(200); self.end_headers(); self.wfile.write(b"ok"); return
            super().do_GET()
        def log_message(self, *a):
            pass
    http.server.ThreadingHTTPServer(("127.0.0.1", port), H).serve_forever()
    """
)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class PhoneDevLoopTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="phone-dev-loop-"))
        self.state = self.tmp / "state"
        self.webui = self.tmp / "client"
        self.webui.mkdir()
        (self.webui / "index.html").write_text("<title>Agent Harbor</title>")
        (self.webui / "manifest.webmanifest").write_text('{"name":"Agent Harbor"}')
        self.fake_ah = self.tmp / "ah"
        self.fake_ah.write_text(FAKE_AH)
        self.fake_ah.chmod(self.fake_ah.stat().st_mode | stat.S_IXUSR)
        self.env = {**os.environ, "PHONE_DEV_LOOP_STATE": str(self.state)}

    def tearDown(self) -> None:
        subprocess.run(["bash", str(SCRIPT), "down"], env=self.env, capture_output=True)

    def run_script(self, *args: str, check: bool = True) -> subprocess.CompletedProcess:
        return subprocess.run(
            ["bash", str(SCRIPT), *args],
            env=self.env,
            capture_output=True,
            text=True,
            timeout=300,
            check=check,
        )

    def test_dry_run_prints_the_exact_tunnel_and_reverse(self) -> None:
        out = self.run_script(
            "up", "--phone-host", "phone-host", "--port", "18443", "--adb-port", "15037",
            "--serial", "ABC123", "--remote-adb", "/opt/pt/adb",
            "--webui-dir", str(self.webui), "--dry-run",
        ).stdout
        self.assertIn(
            "ssh -o ControlPath=none -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -N "
            "-R 127.0.0.1:18443:127.0.0.1:18443 -L 127.0.0.1:15037:127.0.0.1:5037 phone-host",
            out,
        )
        # adb reverse runs on the phone host, with the serial, for the same port.
        # It is one ssh argument, so the dry run prints it shell-quoted.
        self.assertIn(
            "ssh -o ControlPath=none phone-host /opt/pt/adb\\ -s\\ ABC123\\ reverse\\ tcp:18443\\ tcp:18443",
            out,
        )
        self.assertIn("--rest-host 127.0.0.1 --rest-port 18443", out)
        self.assertIn("http://localhost:18443", out)
        # A dry run starts nothing.
        self.assertFalse((self.state / "hub.pid").exists())
        self.assertFalse((self.state / "tunnel.pid").exists())

    def test_up_without_a_phone_host_is_refused(self) -> None:
        result = self.run_script(
            "up", "--ah", str(self.fake_ah), "--webui-dir", str(self.webui),
            "--port", str(free_port()), check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("--phone-host is required", result.stderr)

    def test_missing_csr_build_is_refused(self) -> None:
        result = self.run_script(
            "up", "--hub-only", "--ah", str(self.fake_ah),
            "--webui-dir", str(self.tmp / "nowhere"), "--port", str(free_port()),
            check=False,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no CSR build", result.stderr)

    def test_hub_lifecycle_serves_the_build_and_stops_its_own_process(self) -> None:
        port = free_port()
        self.run_script(
            "up", "--hub-only", "--ah", str(self.fake_ah),
            "--webui-dir", str(self.webui), "--port", str(port),
        )
        pid = int((self.state / "hub.pid").read_text())
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/manifest.webmanifest") as r:
            self.assertEqual(r.read(), b'{"name":"Agent Harbor"}')
        self.assertIn("hub: running", self.run_script("status").stdout)

        # A second `up` reuses the running hub instead of starting another.
        again = self.run_script(
            "up", "--hub-only", "--ah", str(self.fake_ah),
            "--webui-dir", str(self.webui), "--port", str(port),
        ).stdout
        self.assertIn("already running", again)
        self.assertEqual(int((self.state / "hub.pid").read_text()), pid)

        self.run_script("down")
        with self.assertRaises(ProcessLookupError):
            for _ in range(50):
                os.kill(pid, 0)
                subprocess.run(["sleep", "0.1"])
        self.assertIn("hub: stopped", self.run_script("status").stdout)


if __name__ == "__main__":
    unittest.main()
