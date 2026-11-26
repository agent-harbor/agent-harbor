# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Shared harness of the reference AWS module's local checks.

* `Tools`: the binaries from tests/tools.nix (Terraform with its providers
  baked in, Python with Moto and principalmapper).
* `moto_server()`: Moto's EC2/STS/IAM emulator on a free loopback port, in
  this process, so the test can read the emulator's state directly.
* `Workspace`: a fresh temporary directory holding a copy of the module (so
  a mutation never touches the checkout) and a root configuration that calls
  it with an AWS provider pointed at the emulator.
* `isolated_env()`: an environment with fake credentials and every route to
  a real AWS account closed (no profile, no config or credentials file, no
  instance metadata), so nothing here can reach or spend on a real account.

Each test writes its full output to a log file in its own directory and
prints only a summary; a failure prints the log's path and size.
"""

from __future__ import annotations

import contextlib
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path
from typing import Any, Iterator, Optional

MODULE = Path(__file__).resolve().parents[1]
REPO = MODULE.parents[2]

# Copied into each workspace: the module's Terraform files and the reaper
# package it zips. Tests, scripts and docs are not part of the module.
MODULE_FILES = ("*.tf",)
MODULE_DIRS = ("reaper/ah_reaper",)

# Distinctive fake credentials, deliberately not in the AKIA/ASIA form of a
# real key id, so the plan scan (which reports anything AKIA-shaped) can never
# be satisfied or confused by them.
FAKE_ACCESS_KEY = "FAKELOCALPLANKEYID00"
FAKE_SECRET_KEY = "fake/secret/key/for/local/tests/only/00000"

# The services the module's resources and data sources call.
ENDPOINT_SERVICES = (
    "ec2", "iam", "sts", "lambda", "events", "cloudwatch", "logs", "sns", "budgets", "rolesanywhere",
)


class Tools:
    def __init__(self, root: Optional[str] = None) -> None:
        root = root or os.environ.get("AWS_MODULE_TEST_TOOLS")
        if not root:
            raise SystemExit("tools path missing: run through tests/run.sh (it builds tests/tools.nix)")
        self.root = Path(root)
        self.terraform = str(self.root / "bin" / "terraform")
        self.python = str(self.root / "bin" / "python")
        for tool in (self.terraform, self.python):
            if not os.access(tool, os.X_OK):
                raise SystemExit(f"{tool} is not executable")


def isolated_env(home: Path, extra: Optional[dict[str, str]] = None) -> dict[str, str]:
    """The environment every Terraform and AWS SDK call here runs in."""
    keep = ("PATH", "LANG", "LC_ALL", "TZ", "NIX_SSL_CERT_FILE", "SSL_CERT_FILE")
    env = {k: os.environ[k] for k in keep if k in os.environ}
    env.update(
        {
            "HOME": str(home),
            "TMPDIR": str(home),
            "AWS_ACCESS_KEY_ID": FAKE_ACCESS_KEY,
            "AWS_SECRET_ACCESS_KEY": FAKE_SECRET_KEY,
            "AWS_DEFAULT_REGION": "us-east-1",
            "AWS_REGION": "us-east-1",
            # No shared config or credentials, no instance metadata.
            "AWS_CONFIG_FILE": os.devnull,
            "AWS_SHARED_CREDENTIALS_FILE": os.devnull,
            "AWS_EC2_METADATA_DISABLED": "true",
            "CHECKPOINT_DISABLE": "1",
            "TF_IN_AUTOMATION": "1",
            "TF_INPUT": "0",
        }
    )
    env.update(extra or {})
    return env


@contextlib.contextmanager
def moto_server() -> Iterator[str]:
    """Run Moto's server on a free loopback port; yield its endpoint URL."""
    import logging

    from moto.server import ThreadedMotoServer

    # werkzeug logs every request to stderr; keep the test output quiet.
    logging.getLogger("werkzeug").setLevel(logging.ERROR)
    server = ThreadedMotoServer(ip_address="127.0.0.1", port=0, verbose=False)
    server.start()
    host, port = server.get_host_and_port()
    try:
        yield f"http://{host}:{port}"
    finally:
        server.stop()


class Log:
    """One test's log file. `write` appends; `path` is printed on failure."""

    def __init__(self, path: Path) -> None:
        self.path = path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("")

    def write(self, text: str) -> None:
        with self.path.open("a") as f:
            f.write(text if text.endswith("\n") else text + "\n")

    def describe(self) -> str:
        return f"{self.path} ({self.path.stat().st_size} bytes)"


class Workspace:
    """A module copy and a root configuration in a fresh temporary directory."""

    def __init__(self, tools: Tools, log: Log, parent: Optional[Path] = None) -> None:
        self.tools = tools
        self.log = log
        self.dir = Path(tempfile.mkdtemp(prefix="aws-module-", dir=parent))
        self.module = self.dir / "module"
        self.root = self.dir / "root"
        self.home = self.dir / "home"
        for d in (self.module, self.root, self.home):
            d.mkdir()
        # Terraform talks to its providers over Unix sockets in TMPDIR, whose
        # paths may not exceed 108 bytes; a long workspace path would break
        # the plugin handshake, so sockets get a short private directory.
        self.sockets = Path(tempfile.mkdtemp(prefix="awsm-", dir="/tmp"))
        for pattern in MODULE_FILES:
            for f in MODULE.glob(pattern):
                shutil.copy2(f, self.module / f.name)
        for sub in MODULE_DIRS:
            shutil.copytree(MODULE / sub, self.module / sub, ignore=shutil.ignore_patterns("__pycache__"))
        self._initialised = False

    def cleanup(self) -> None:
        shutil.rmtree(self.sockets, ignore_errors=True)
        shutil.rmtree(self.dir, ignore_errors=True)

    def edit_module(self, filename: str, old: str, new: str) -> None:
        """Apply a mutation to the module copy; `old` must occur exactly once."""
        path = self.module / filename
        text = path.read_text()
        if text.count(old) != 1:
            raise AssertionError(f"mutation anchor occurs {text.count(old)} times in {filename}: {old!r}")
        path.write_text(text.replace(old, new))

    def add_module_file(self, filename: str, content: str) -> None:
        (self.module / filename).write_text(content)

    def write_root(self, endpoint: str, module_args: dict[str, Any], region: str = "us-east-1") -> None:
        config = {
            "terraform": {"required_providers": {"aws": {"source": "hashicorp/aws"}}},
            "provider": {
                "aws": {
                    "region": region,
                    "skip_credentials_validation": True,
                    "skip_requesting_account_id": True,
                    "skip_metadata_api_check": True,
                    "skip_region_validation": True,
                    "endpoints": [{svc: endpoint for svc in ENDPOINT_SERVICES}],
                }
            },
            "module": {"ah": {"source": "../module", **module_args}},
        }
        (self.root / "main.tf.json").write_text(json.dumps(config, indent=2))

    def terraform(self, *args: str, check: bool = True) -> subprocess.CompletedProcess:
        env = isolated_env(self.home, {"TF_DATA_DIR": str(self.dir / "tfdata"), "TMPDIR": str(self.sockets)})
        proc = subprocess.run(
            # Flags go before positional arguments (Go's flag parsing stops at
            # the first one), so -no-color follows the subcommand.
            [self.tools.terraform, args[0], "-no-color", *args[1:]],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
            timeout=600,
        )
        self.log.write(f"$ terraform {' '.join(args)}  (exit {proc.returncode})\n{proc.stdout}\n{proc.stderr}")
        if check and proc.returncode != 0:
            raise AssertionError(f"terraform {args[0]} failed with exit {proc.returncode}; log: {self.log.describe()}")
        return proc

    def init(self) -> None:
        if not self._initialised:
            self.terraform("init", "-backend=false", "-input=false")
            self._initialised = True

    def validate(self) -> subprocess.CompletedProcess:
        self.init()
        return self.terraform("validate", check=False)

    def plan(self, check: bool = True) -> tuple[subprocess.CompletedProcess, Optional[dict]]:
        """`terraform plan` and, when it succeeds, the plan as JSON."""
        self.init()
        planfile = self.dir / "plan.out"
        proc = self.terraform("plan", "-input=false", "-refresh=true", f"-out={planfile}", check=check)
        if proc.returncode != 0:
            return proc, None
        shown = self.terraform("show", "-json", str(planfile))
        return proc, json.loads(shown.stdout)


def planned_resources(plan: dict) -> list[dict]:
    """Every resource the plan creates, with its address, type and planned
    values (`after`), from `resource_changes` (the plan JSON format:
    https://developer.hashicorp.com/terraform/internals/json-format)."""
    out = []
    for rc in plan.get("resource_changes", []):
        if rc.get("mode") != "managed":
            continue
        change = rc.get("change", {})
        out.append(
            {
                "address": rc["address"],
                "type": rc["type"],
                "name": rc.get("name"),
                "actions": change.get("actions", []),
                "after": change.get("after") or {},
                "after_unknown": change.get("after_unknown") or {},
                "after_sensitive": change.get("after_sensitive") or {},
            }
        )
    return out
