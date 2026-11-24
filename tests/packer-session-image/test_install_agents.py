#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""test_install_agents_installs_only_the_pinned_checksummed_agent.

infra/packer/scripts/install-agents.sh, the step of the AWS session base
image template (infra/packer/aws-session-base.pkr.hcl) that bakes the agent
CLIs into the image (specs/Cloud-VM-Base-Images.md §3.0, "Agent CLIs"), is
run for real against a local release served from a `file://` URL, into a
temporary root (`AH_AGENT_DESTDIR`), and must:

  (a) install the pinned OpenCode as <root>/usr/local/bin/opencode, mode
      0755, after its SHA-256 matched and its `--version` printed the pin,
      choosing the asset of the machine's architecture (x86_64 and aarch64),
      and without leaving state in the invoking user's home;
  (b) fail, installing nothing, when the archive's SHA-256 differs from the
      pin;
  (c) fail, installing nothing, when the pin for the architecture has no
      checksum, or the checksum is malformed;
  (d) fail, installing nothing, when the binary's `--version` is not the
      pinned version;
  (e) fail when the version is not a release version, and keep an already
      installed binary untouched when a new install fails;
  (f) fail, installing nothing, when the download fails, and refuse a
      file:// release URL unless the test opts in
      (`AH_AGENT_TEST_ALLOW_FILE_URL=1`): the image build fetches over HTTPS
      only.

allowed_mocks: the release archives are stubs. Each holds an `opencode`
shell script that answers `--version` with a chosen version, instead of the
real OpenCode binary, because the real release (a) is a ~185 MB
dynamically linked executable for a generic Linux loader that does not run
on NixOS hosts (the CI and fleet hosts of this repository), and (b) is not
what is under test: the script's download, checksum, version and install
logic is, and it treats the archive as opaque bytes. Everything else is
real: the real script, bash, curl (reading the `file://` URL), tar,
sha256sum and install, on the real filesystem. That the pinned SHA-256
values are the real release's is checked by test_packer_template_validates_offline.py
against nix/agent-versions.nix, whose pins the dev shell downloads.

Usage: python3 -I tests/packer-session-image/test_install_agents.py [SCRIPT]
(SCRIPT defaults to the repository's install-agents.sh; a mutated copy can
be passed to show the test red).
"""

import hashlib
import io
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
DEFAULT_SCRIPT = REPO / "infra/packer/scripts/install-agents.sh"
PIN = "1.18.31"
ASSETS = {
    "x86_64": "opencode-linux-x64-baseline.tar.gz",
    "aarch64": "opencode-linux-arm64.tar.gz",
}


def stub_archive(version: str, flavour: str) -> bytes:
    """A release archive holding one `opencode` stub that reports `version`.

    The stub touches a marker in $HOME when asked for its version, so the
    test can see which home the script ran it with.
    """
    stub = (
        "#!/bin/sh\n"
        f"# stub opencode ({flavour})\n"
        'if [ "$1" = "--version" ]; then\n'
        '  : >"$HOME/.stub-opencode-version-ran"\n'
        f"  echo {version}\n"
        "  exit 0\n"
        "fi\n"
        "exit 2\n"
    ).encode()
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tar:
        info = tarfile.TarInfo("opencode")
        info.size = len(stub)
        info.mode = 0o755
        tar.addfile(info, io.BytesIO(stub))
    return buf.getvalue()


def publish(release_root: Path, version: str, asset: str, data: bytes) -> str:
    path = release_root / f"v{version}" / asset
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return hashlib.sha256(data).hexdigest()


class Case:
    def __init__(self, script: Path, scratch: Path, name: str):
        self.script = script
        self.root = scratch / name / "root"
        self.home = scratch / name / "home"
        self.root.mkdir(parents=True)
        self.home.mkdir(parents=True)
        self.installed = self.root / "usr/local/bin/opencode"

    def run(
        self,
        release_url: str,
        machine: str,
        version: str,
        sha_x86: str,
        sha_arm: str,
        allow_file_url: bool = True,
    ):
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(self.home),
            "AH_AGENT_DESTDIR": str(self.root),
            "AH_AGENT_MACHINE": machine,
            "AH_OPENCODE_VERSION": version,
            "AH_OPENCODE_SHA256_X86_64": sha_x86,
            "AH_OPENCODE_SHA256_AARCH64": sha_arm,
            "AH_OPENCODE_RELEASE_URL": release_url,
        }
        if allow_file_url:
            env["AH_AGENT_TEST_ALLOW_FILE_URL"] = "1"
        return subprocess.run(
            ["bash", str(self.script)],
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
        )

    def bin_dir_entries(self):
        d = self.installed.parent
        return sorted(p.name for p in d.iterdir()) if d.exists() else []


def expect_failure(out, case: Case, needle: str, what: str, failures: list):
    if out.returncode == 0:
        failures.append(f"{what}: exit 0, expected a failure\n{out.stdout}{out.stderr}")
        return
    if case.installed.exists():
        failures.append(f"{what}: {case.installed} was installed despite the failure")
    if case.bin_dir_entries():
        failures.append(f"{what}: the bin directory holds {case.bin_dir_entries()}")
    if needle not in out.stderr:
        failures.append(f"{what}: stderr does not mention {needle!r}:\n{out.stderr}")


def main() -> int:
    script = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else DEFAULT_SCRIPT
    if not script.is_file():
        print(f"FAIL: {script} does not exist", file=sys.stderr)
        return 1
    scratch = Path(tempfile.mkdtemp(prefix="install-agents-test-"))
    failures: list[str] = []
    try:
        release = scratch / "release"
        url = f"file://{release}"
        good = {arch: stub_archive(PIN, arch) for arch in ASSETS}
        sha = {arch: publish(release, PIN, ASSETS[arch], good[arch]) for arch in ASSETS}

        # (a) The pin installs, for each architecture.
        for arch in ASSETS:
            case = Case(script, scratch, f"a-{arch}")
            out = case.run(url, arch, PIN, sha["x86_64"], sha["aarch64"])
            what = f"(a) correct pin, {arch}"
            if out.returncode != 0:
                failures.append(f"{what}: exit {out.returncode}\n{out.stdout}{out.stderr}")
                continue
            if not case.installed.is_file():
                failures.append(f"{what}: {case.installed} missing")
                continue
            mode = stat.S_IMODE(case.installed.stat().st_mode)
            if mode != 0o755:
                failures.append(f"{what}: mode {oct(mode)}, expected 0o755")
            with tarfile.open(fileobj=io.BytesIO(good[arch])) as tar:
                expected = tar.extractfile("opencode").read()
            if case.installed.read_bytes() != expected:
                failures.append(f"{what}: installed bytes are not the {arch} asset's")
            if case.bin_dir_entries() != ["opencode"]:
                failures.append(f"{what}: bin directory holds {case.bin_dir_entries()}")
            if (case.home / ".stub-opencode-version-ran").exists():
                failures.append(f"{what}: the version check wrote into the caller's HOME")
            if PIN not in out.stdout:
                failures.append(f"{what}: stdout does not report {PIN}:\n{out.stdout}")

        # (b) A checksum that does not match the archive.
        case = Case(script, scratch, "b-wrong-sha")
        out = case.run(url, "x86_64", PIN, "0" * 64, sha["aarch64"])
        expect_failure(out, case, "SHA-256 mismatch", "(b) wrong checksum", failures)

        # (b2) The archive changed under a correct pin (a tampered release).
        tampered = scratch / "tampered"
        publish(tampered, PIN, ASSETS["x86_64"], stub_archive(PIN, "tampered"))
        case = Case(script, scratch, "b-tampered")
        out = case.run(f"file://{tampered}", "x86_64", PIN, sha["x86_64"], sha["aarch64"])
        expect_failure(out, case, "SHA-256 mismatch", "(b2) tampered archive", failures)

        # (c) No checksum for the machine's architecture, or a malformed one.
        case = Case(script, scratch, "c-missing-sha")
        out = case.run(url, "x86_64", PIN, "", sha["aarch64"])
        expect_failure(out, case, "no SHA-256", "(c) missing checksum", failures)
        case = Case(script, scratch, "c-missing-sha-arm")
        out = case.run(url, "aarch64", PIN, sha["x86_64"], "")
        expect_failure(out, case, "no SHA-256", "(c) missing aarch64 checksum", failures)
        case = Case(script, scratch, "c-malformed-sha")
        out = case.run(url, "x86_64", PIN, sha["x86_64"][:-1], sha["aarch64"])
        expect_failure(out, case, "not a SHA-256", "(c) malformed checksum", failures)

        # (d) The archive matches its checksum but holds another version.
        other = scratch / "other-version"
        other_sha = publish(other, PIN, ASSETS["x86_64"], stub_archive("1.18.30", "old"))
        case = Case(script, scratch, "d-version")
        out = case.run(f"file://{other}", "x86_64", PIN, other_sha, sha["aarch64"])
        expect_failure(out, case, "reports version", "(d) version mismatch", failures)

        # (e) A non-release version, and an unsupported architecture.
        case = Case(script, scratch, "e-latest")
        out = case.run(url, "x86_64", "latest", sha["x86_64"], sha["aarch64"])
        expect_failure(out, case, "not a release version", "(e) version 'latest'", failures)
        case = Case(script, scratch, "e-arch")
        out = case.run(url, "riscv64", PIN, sha["x86_64"], sha["aarch64"])
        expect_failure(out, case, "unsupported architecture", "(e) riscv64", failures)

        # (e2) A failed install leaves a previously installed binary as it was.
        case = Case(script, scratch, "e-keep")
        case.installed.parent.mkdir(parents=True)
        case.installed.write_bytes(b"#!/bin/sh\necho previous\n")
        out = case.run(url, "x86_64", PIN, "0" * 64, sha["aarch64"])
        if out.returncode == 0:
            failures.append("(e2) wrong checksum over an existing install: exit 0")
        if case.installed.read_bytes() != b"#!/bin/sh\necho previous\n":
            failures.append("(e2) the existing binary was changed by a failed install")
        if case.bin_dir_entries() != ["opencode"]:
            failures.append(f"(e2) bin directory holds {case.bin_dir_entries()}")

        # (f) A download that fails (no such asset), and a file:// URL the
        # caller did not opt into.
        case = Case(script, scratch, "f-missing-asset")
        out = case.run(f"file://{scratch / 'no-release'}", "x86_64", PIN, sha["x86_64"], sha["aarch64"])
        expect_failure(out, case, "failed; nothing installed", "(f) missing asset", failures)
        case = Case(script, scratch, "f-file-url-refused")
        out = case.run(url, "x86_64", PIN, sha["x86_64"], sha["aarch64"], allow_file_url=False)
        expect_failure(out, case, "failed; nothing installed", "(f) file:// without opting in", failures)
        if "Protocol" not in out.stderr and "protocol" not in out.stderr:
            failures.append(f"(f) file:// without opting in: curl did not refuse the protocol:\n{out.stderr}")
    finally:
        shutil.rmtree(scratch, ignore_errors=True)

    if failures:
        print("test_install_agents: FAIL", file=sys.stderr)
        for failure in failures:
            print(f"  - {failure}", file=sys.stderr)
        return 1
    print("test_install_agents: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
