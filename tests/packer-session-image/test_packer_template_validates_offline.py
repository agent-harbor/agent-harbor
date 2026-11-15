#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""NSP10 test_packer_template_validates_offline.

`packer validate` passes on the AWS session base image template
(infra/packer/aws-session-base.pkr.hcl), and the tags the template applies to
the AMI and its snapshots include `ah-name`, `ah-channel`, `ah-version` and
the architecture (`ah-arch`), with the values the AWS launcher selects by
(crates/ah-cloud-vm/src/aws_images.rs).

Everything runs offline: Packer and its Amazon plugin come from
tests/packer-session-image/tools.nix (built from pinned sources, so no
`packer init` download), and every Packer invocation runs in a fresh network
namespace (`unshare -rn`) that has no network interface but loopback, so a
step that needed the network would fail rather than quietly use it.

How the tags are checked: `packer console` evaluates the template's
`local.ah_image_tags` map for both architectures, and the `amazon-ebs`
source block is checked to apply exactly that map as `tags` and
`snapshot_tags`. Negative control: a copy of the template with one tag line
removed fails the tag assertion, and a copy whose source applies another map
fails it too.

No mocks: the real Packer binary and the real Amazon plugin evaluate the real
template. Usage: tests/packer-session-image/run.sh (which builds the tools and
passes their store path as the first argument).
"""

import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
TEMPLATE_REL = Path("infra/packer/aws-session-base.pkr.hcl")
REQUIRED_TAGS = ("ah-name", "ah-arch", "ah-channel", "ah-version")
VERSION = "2026.11.15"


class TagAssertionError(AssertionError):
    pass


def packer_env(tools: Path, home: Path) -> dict:
    env = {
        "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
        # No home-directory plugins, config or version checkpoint.
        "HOME": str(home),
        "PACKER_CONFIG_DIR": str(home),
        "PACKER_PLUGIN_PATH": str(tools / "plugins"),
        "CHECKPOINT_DISABLE": "1",
        "PACKER_NO_COLOR": "1",
    }
    return env


def run_offline(args, cwd: Path, env: dict, stdin: str | None = None):
    """Run `args` in a new user and network namespace: no network at all."""
    return subprocess.run(
        ["unshare", "--user", "--map-root-user", "--net", "--", *args],
        cwd=cwd,
        env=env,
        input=stdin,
        capture_output=True,
        text=True,
        timeout=300,
    )


def source_block(text: str) -> str:
    """The body of the `source "amazon-ebs" ...` block."""
    match = re.search(r'^source\s+"amazon-ebs"\s+"[^"]+"\s*\{', text, re.M)
    if not match:
        raise TagAssertionError("the template has no amazon-ebs source")
    depth, i = 0, match.end() - 1
    for i in range(match.end() - 1, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return text[match.end() : i]
    raise TagAssertionError("the amazon-ebs source block is not closed")


def console_map(packer: Path, template: Path, env: dict, arch: str, log) -> dict:
    """`local.ah_image_tags`, as `packer console` evaluates it."""
    out = run_offline(
        [str(packer), "console", "-var", f"ah_version={VERSION}", "-var", f"arch={arch}",
         "-var", "channel=stable", template.name],
        cwd=template.parent,
        env=env,
        stdin="local.ah_image_tags\n",
    )
    log(f"packer console (arch={arch}) exit={out.returncode}\n{out.stdout}\n{out.stderr}")
    if out.returncode != 0:
        raise AssertionError(f"packer console failed: {out.stderr}")
    pairs = dict(re.findall(r'^\s*"([^"]+)"\s*=\s*"([^"]*)"\s*$', out.stdout, re.M))
    if not pairs:
        raise AssertionError(f"packer console printed no map: {out.stdout!r}")
    return pairs


def assert_tags(packer: Path, template: Path, env: dict, log) -> None:
    """The tag assertion: raises TagAssertionError when a tag is missing."""
    body = source_block(template.read_text())
    for attribute in ("tags", "snapshot_tags"):
        if not re.search(rf"^\s*{attribute}\s*=\s*local\.ah_image_tags\s*$", body, re.M):
            raise TagAssertionError(
                f"the amazon-ebs source does not apply local.ah_image_tags as {attribute}"
            )
    for arch in ("x86_64", "aarch64"):
        tags = console_map(packer, template, env, arch, log)
        missing = [t for t in REQUIRED_TAGS if t not in tags]
        if missing:
            raise TagAssertionError(f"arch={arch}: tags {missing} missing from {tags}")
        expected = {
            "ah-name": f"agent-harbor-base-{arch}",
            "ah-arch": arch,
            "ah-channel": "stable",
            "ah-version": VERSION,
        }
        for key, value in expected.items():
            if tags[key] != value:
                raise TagAssertionError(f"arch={arch}: {key} is {tags[key]!r}, not {value!r}")


def copy_tree_with(template_edit, scratch: Path) -> Path:
    """A copy of the template's directory tree with the template edited."""
    for rel in ("infra/packer", "packaging/sc27-base-images/ubuntu"):
        shutil.copytree(REPO / rel, scratch / rel)
    template = scratch / TEMPLATE_REL
    template.write_text(template_edit(template.read_text()))
    return template


def main() -> int:
    tools = Path(sys.argv[1])
    packer = tools / "bin" / "packer"
    log_dir = Path(tempfile.mkdtemp(prefix="nsp10-packer-"))
    log_path = log_dir / "test_packer_template_validates_offline.log"
    log_file = open(log_path, "w")

    def log(text: str) -> None:
        log_file.write(text + "\n")
        log_file.flush()

    try:
        env = packer_env(tools, log_dir)
        template = REPO / TEMPLATE_REL

        # The network namespace really has no network.
        probe = run_offline(["python3", "-I", "-c",
                             "import socket;socket.create_connection(('1.1.1.1',443),3)"],
                            cwd=log_dir, env=env)
        log(f"network probe exit={probe.returncode} {probe.stderr.strip()[-200:]}")
        assert probe.returncode != 0, "the offline namespace reached the network"

        # 1. packer validate, offline.
        validate = run_offline(
            [str(packer), "validate", "-var", f"ah_version={VERSION}", template.name],
            cwd=template.parent,
            env=env,
        )
        log(f"packer validate exit={validate.returncode}\n{validate.stdout}\n{validate.stderr}")
        assert validate.returncode == 0, f"packer validate failed: {validate.stdout}{validate.stderr}"
        assert "The configuration is valid." in validate.stdout, validate.stdout

        # The template's own validation is live: a malformed version is refused.
        bad = run_offline(
            [str(packer), "validate", "-var", "ah_version=latest", template.name],
            cwd=template.parent,
            env=env,
        )
        log(f"packer validate (ah_version=latest) exit={bad.returncode}\n{bad.stdout}{bad.stderr}")
        assert bad.returncode != 0, "a malformed ah_version must not validate"

        # 2. The tags.
        assert_tags(packer, template, env, log)

        # Negative controls: the assertion fails on a template missing a tag,
        # and on one whose source applies a different map.
        controls = {
            "ah-version removed": lambda t: re.sub(r'^\s*"ah-version"\s*=.*\n', "", t, count=1, flags=re.M),
            "ah-arch removed": lambda t: re.sub(r'^\s*"ah-arch"\s*=.*\n', "", t, count=1, flags=re.M),
            "source applies other tags": lambda t: t.replace(
                "  tags          = local.ah_image_tags", '  tags          = { "Name" = "x" }', 1),
        }
        for name, edit in controls.items():
            with tempfile.TemporaryDirectory(prefix="nsp10-packer-control-") as scratch:
                edited = copy_tree_with(edit, Path(scratch))
                assert edited.read_text() != template.read_text(), f"{name}: the edit changed nothing"
                try:
                    assert_tags(packer, edited, env, log)
                except TagAssertionError as err:
                    log(f"negative control `{name}`: tag assertion failed as expected: {err}")
                else:
                    raise AssertionError(f"negative control `{name}`: the tag assertion passed")
        print("test_packer_template_validates_offline: PASS")
        return 0
    except AssertionError as err:
        size = log_path.stat().st_size if log_path.exists() else 0
        print(f"test_packer_template_validates_offline: FAIL: {err}\nlog: {log_path} ({size} bytes)",
              file=sys.stderr)
        return 1
    finally:
        log_file.close()


if __name__ == "__main__":
    sys.exit(main())
