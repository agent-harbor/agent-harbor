#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

from __future__ import annotations

import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path


REPO_ROOT = Path(__file__).resolve().parents[2]
HELPER_PATH = REPO_ROOT / "scripts" / "mitmproxy_local_capture.py"
spec = importlib.util.spec_from_file_location("mitmproxy_local_capture", HELPER_PATH)
mitmproxy_local_capture = importlib.util.module_from_spec(spec)
assert spec.loader is not None
sys.modules[spec.name] = mitmproxy_local_capture
spec.loader.exec_module(mitmproxy_local_capture)


def command_available(name: str) -> bool:
    return shutil.which(name) is not None


def macos_redirector_active() -> bool:
    if sys.platform != "darwin":
        return False
    try:
        result = subprocess.run(
            ["systemextensionsctl", "list"],
            check=False,
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return (
        "org.mitmproxy.macos-redirector.network-extension" in result.stdout
        and "[activated enabled]" in result.stdout
    )


def endpoint_reachable(host: str, port: int = 443) -> bool:
    try:
        subprocess.run(
            [
                sys.executable,
                "-c",
                (
                    "import socket,sys;"
                    "s=socket.create_connection((sys.argv[1], int(sys.argv[2])), timeout=5);"
                    "s.close()"
                ),
                host,
                str(port),
            ],
            check=True,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
        )
        return True
    except (OSError, subprocess.CalledProcessError, subprocess.TimeoutExpired):
        return False


def write_node_client(tmp: Path) -> Path:
    script = tmp / "node_https_agent.js"
    script.write_text(
        """
const https = require('https');
const fs = require('fs');
const url = process.argv[2];
const ca = process.env.NODE_EXTRA_CA_CERTS;
if (!ca || !fs.existsSync(ca)) {
  console.error('missing NODE_EXTRA_CA_CERTS file');
  process.exit(20);
}
if (!process.env.NO_PROXY || !process.env.NO_PROXY.includes('127.0.0.1')) {
  console.error('missing local NO_PROXY bypass');
  process.exit(21);
}
https.get(url, (res) => {
  let body = '';
  res.setEncoding('utf8');
  res.on('data', (chunk) => { body += chunk; });
  res.on('end', () => {
    console.log(`status=${res.statusCode}`);
    console.log(body);
    process.exit(res.statusCode === 200 ? 0 : 22);
  });
}).on('error', (err) => {
  console.error(err.stack || String(err));
  process.exit(23);
});
""".strip()
    )
    return script


class MitmproxyLocalCaptureTests(unittest.TestCase):
    def setUp(self) -> None:
        logs_dir = REPO_ROOT / "tests" / "logs" / "mitmproxy_local_capture"
        logs_dir.mkdir(parents=True, exist_ok=True)
        self.log_path = logs_dir / f"{self.id().rsplit('.', 1)[-1]}-{uuid.uuid4()}.log"
        self.log_path.write_text(f"test={self.id()}\n")

    def append_log(self, text: str) -> None:
        with self.log_path.open("a") as log:
            log.write(text)
            if not text.endswith("\n"):
                log.write("\n")

    def failure_hint(self) -> str:
        size = self.log_path.stat().st_size if self.log_path.exists() else 0
        return f"log={self.log_path} size={size}"

    def test_child_env_injects_node_ca_and_local_bypass(self) -> None:
        env = mitmproxy_local_capture.build_child_env(
            Path("/tmp/ah-test-ca.pem"),
            {"NO_PROXY": "example.com"},
        )
        self.append_log(f"env={env}\n")

        self.assertEqual(env["NODE_EXTRA_CA_CERTS"], "/tmp/ah-test-ca.pem")
        self.assertEqual(
            env["NO_PROXY"],
            "localhost,127.0.0.1,::1,example.com",
        )
        self.assertEqual(env["no_proxy"], env["NO_PROXY"])

    def test_node_style_client_trusts_process_scoped_mitmproxy_ca(self) -> None:
        if sys.platform != "darwin":
            self.skipTest(
                "mitmproxy local mode is gated here to macOS; Linux requires elevated eBPF setup"
            )
        if not command_available("mitmdump"):
            self.skipTest("mitmdump is not installed")
        if not command_available("node"):
            self.skipTest("node is not installed")
        if not macos_redirector_active():
            self.skipTest("Mitmproxy Redirector network extension is not activated/enabled")
        target_host = "self-signed.badssl.com"
        if not endpoint_reachable(target_host):
            self.skipTest(f"{target_host}:443 is not reachable")

        with tempfile.TemporaryDirectory(prefix="ah-mitm-local-") as tmp_str:
            tmp = Path(tmp_str)
            node_client = write_node_client(tmp)

            url = f"https://{target_host}/"
            config = mitmproxy_local_capture.LocalCaptureConfig(
                confdir=tmp / "confdir",
                outdir=tmp / "capture",
                child_timeout_s=30,
                ssl_insecure=True,
            )
            result = mitmproxy_local_capture.run_with_mitmproxy_local_capture(
                ["node", str(node_client), url],
                config,
                env={
                    key: value
                    for key, value in os.environ.items()
                    if key.upper()
                    not in {
                        "HTTP_PROXY",
                        "HTTPS_PROXY",
                        "ALL_PROXY",
                        "NODE_USE_ENV_PROXY",
                    }
                },
            )

            stdout = result.stdout.decode(errors="replace")
            stderr = result.stderr.decode(errors="replace")
            self.append_log(
                f"returncode={result.returncode}\n"
                f"stdout={stdout}\n"
                f"stderr={stderr}\n"
                f"confdir={result.confdir}\n"
                f"outdir={result.outdir}\n"
                f"ca_path={result.ca_path}\n"
                f"flow_path={result.flow_path}\n"
            )
            self.assertEqual(
                result.returncode,
                0,
                f"stdout={stdout}\nstderr={stderr}\n{self.failure_hint()}",
            )
            self.assertIn("status=200", stdout)
            self.assertTrue(result.ca_path.exists(), result.ca_path)
            self.assertTrue(result.flow_path.exists(), result.flow_path)
            self.assertGreater(result.flow_path.stat().st_size, 0)

            captured = []
            for request_json in result.outdir.glob("*/request.json"):
                meta = json.loads(request_json.read_text())
                captured.append((meta.get("host"), meta.get("path")))
            self.append_log(f"captured={captured}\n")

            self.assertTrue(
                any(path == "/" for _host, path in captured),
                f"decoded mitmproxy requests did not include target path: {captured}; "
                f"{self.failure_hint()}",
            )

    def test_opt_in_claude_code_smoke_capture(self) -> None:
        if os.environ.get("AH_RUN_CLAUDE_MITMPROXY_LOCAL") != "1":
            self.skipTest("set AH_RUN_CLAUDE_MITMPROXY_LOCAL=1 to run real Claude Code capture")
        if sys.platform != "darwin":
            self.skipTest(
                "mitmproxy local mode is gated here to macOS; Linux requires elevated eBPF setup"
            )
        if not command_available("mitmdump"):
            self.skipTest("mitmdump is not installed")
        if not command_available("claude"):
            self.skipTest("claude is not installed")
        if not macos_redirector_active():
            self.skipTest("Mitmproxy Redirector network extension is not activated/enabled")

        with tempfile.TemporaryDirectory(prefix="ah-claude-mitm-local-") as tmp_str:
            tmp = Path(tmp_str)
            config = mitmproxy_local_capture.LocalCaptureConfig(
                confdir=tmp / "confdir",
                outdir=tmp / "capture",
                child_timeout_s=180,
                ssl_insecure=False,
            )
            result = mitmproxy_local_capture.run_with_mitmproxy_local_capture(
                ["claude", "--max-budget-usd", "0.02", "-p", "hi"],
                config,
            )
            self.append_log(
                f"returncode={result.returncode}\n"
                f"stdout={result.stdout.decode(errors='replace')}\n"
                f"stderr={result.stderr.decode(errors='replace')}\n"
                f"confdir={result.confdir}\n"
                f"outdir={result.outdir}\n"
                f"ca_path={result.ca_path}\n"
                f"flow_path={result.flow_path}\n"
            )

            captured = []
            for request_json in result.outdir.glob("*/request.json"):
                meta = json.loads(request_json.read_text())
                captured.append((meta.get("host"), meta.get("path")))
            self.append_log(f"captured={captured}\n")

            self.assertTrue(
                any((path or "").startswith("/v1/messages") for _host, path in captured),
                "Claude Code did not produce a captured /v1/messages request; "
                f"returncode={result.returncode}, captured={captured}, "
                f"stdout={result.stdout.decode(errors='replace')}, "
                f"stderr={result.stderr.decode(errors='replace')}, "
                f"{self.failure_hint()}",
            )


if __name__ == "__main__":
    unittest.main()
