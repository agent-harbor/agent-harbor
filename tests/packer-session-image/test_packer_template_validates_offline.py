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
fails it too. The `extra_tags` variable is checked to reach both the
image's and the build's tag maps, and to be refused when it names an
`ah-*` tag.

The agent pins: the template's `opencode_version` and its two archive
checksums, as `packer console` evaluates them, must equal the entry for that
version in the repository's agent pins (nix/agent-versions.nix,
`opencode-sources`, read with `nix-instantiate`), whose archives the dev
shell downloads, so the image cannot carry a checksum nobody verified
against the real release (specs/Cloud-VM-Base-Images.md §3.0, "Agent
CLIs"). Negative control: a copy of the template with one checksum changed
fails the pin assertion.

The provisioner environment: Packer hands a shell provisioner's
`environment_vars` to its script only through the `{{ .Vars }}` placeholder
of `execute_command` (or the `use_env_var_file` option); a custom
`execute_command` without it runs the script with none of them set
(https://developer.hashicorp.com/packer/docs/provisioners/shell#execute_command,
and `provisioner/shell/provisioner.go` of Packer, which renders `Vars` into
the command and has no other channel). `packer validate` does not catch it,
so every shell provisioner of every template under infra/packer/ that sets
`environment_vars` is checked, from the template text, to keep the
placeholder. Negative control: a copy without it fails the check.

No mocks: the real Packer binary and the real Amazon plugin evaluate the real
template. Usage: tests/packer-session-image/run.sh (which builds the tools and
passes their store path as the first argument).
"""

import json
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


class PinAssertionError(AssertionError):
    pass


# Template variable -> the platform key of nix/agent-versions.nix's
# opencode-sources entry whose sha256 it must equal.
OPENCODE_SHA_VARS = {
    "opencode_sha256_x86_64": "linux-x64",
    "opencode_sha256_aarch64": "linux-arm64",
}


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


def console_value(packer: Path, template: Path, env: dict, expr: str, log) -> str:
    """One string expression of the template, as `packer console` prints it."""
    out = run_offline(
        [str(packer), "console", "-var", f"ah_version={VERSION}", template.name],
        cwd=template.parent,
        env=env,
        stdin=expr + "\n",
    )
    log(f"packer console {expr} exit={out.returncode}\n{out.stdout}\n{out.stderr}")
    if out.returncode != 0:
        raise AssertionError(f"packer console failed on {expr}: {out.stderr}")
    return out.stdout.strip().strip('"')


def repository_opencode_pins(version: str, log) -> dict:
    """nix/agent-versions.nix's opencode-sources entry for `version`."""
    expr = (
        f"let p = import {REPO / 'nix/agent-versions.nix'}; "
        f'in p.opencode-sources."{version}" or null'
    )
    out = subprocess.run(
        ["nix-instantiate", "--eval", "--strict", "--json", "-E", expr],
        capture_output=True,
        text=True,
        timeout=120,
    )
    log(f"nix-instantiate opencode-sources.{version} exit={out.returncode}\n{out.stdout}{out.stderr}")
    if out.returncode != 0:
        raise AssertionError(f"reading nix/agent-versions.nix failed: {out.stderr}")
    return json.loads(out.stdout) or {}


def assert_agent_pins(packer: Path, template: Path, env: dict, log) -> None:
    """The pin assertion: raises PinAssertionError on a pin the repository
    does not hold."""
    version = console_value(packer, template, env, "var.opencode_version", log)
    sources = repository_opencode_pins(version, log)
    if not sources:
        raise PinAssertionError(
            f"opencode_version {version} has no entry in nix/agent-versions.nix opencode-sources"
        )
    for var, platform in OPENCODE_SHA_VARS.items():
        pinned = console_value(packer, template, env, f"var.{var}", log)
        expected = sources.get(platform, {}).get("sha256")
        if pinned != expected:
            raise PinAssertionError(
                f"{var} is {pinned!r}; nix/agent-versions.nix pins {platform} of "
                f"opencode {version} as {expected!r}"
            )


class EnvAssertionError(AssertionError):
    pass


def hcl_blocks(text: str, header: str):
    """The bodies of the top-level-or-nested blocks opening with `header`
    (e.g. `provisioner "shell" {`), matched brace by brace outside
    double-quoted strings, so `${...}` and `{{ .Path }}` inside strings do
    not count."""
    start = 0
    while (at := text.find(header, start)) >= 0:
        i = at + len(header)
        depth, in_string = 1, False
        while depth:
            c = text[i]
            if in_string:
                if c == "\\":
                    i += 1
                elif c == '"':
                    in_string = False
            elif c == '"':
                in_string = True
            elif c == "#":
                i = text.index("\n", i)
            elif c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
            i += 1
        yield text[at:i]
        start = i


def assert_provisioner_env_reaches_scripts(text: str, where: str) -> int:
    """Raises EnvAssertionError on a shell provisioner whose environment_vars
    its execute_command drops; returns how many provisioners were checked."""
    checked = 0
    for block in hcl_blocks(text, 'provisioner "shell" {'):
        if "environment_vars" not in block:
            continue
        checked += 1
        command = re.search(r'^\s*execute_command\s*=\s*"(.*)"\s*$', block, re.M)
        if command is None or re.search(r"^\s*use_env_var_file\s*=\s*true", block, re.M):
            continue  # Packer's default command, or the env-file route.
        if not re.search(r"\{\{\s*\.Vars\s*\}\}", command.group(1)):
            raise EnvAssertionError(
                f"{where}: execute_command {command.group(1)!r} drops the provisioner's "
                f"environment_vars (no {{{{ .Vars }}}}):\n{block}"
            )
    return checked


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
        # 2b. extra_tags reach the image's and the build's tag maps, and can
        # replace no Name or ah-* tag.
        for local_map in ("local.ah_image_tags", "local.build_tags"):
            out = run_offline(
                [str(packer), "console", "-var", f"ah_version={VERSION}",
                 "-var", 'extra_tags={"ah:run"="nsp11-test"}', template.name],
                cwd=template.parent, env=env, stdin=local_map + "\n",
            )
            log(f"packer console {local_map} with extra_tags exit={out.returncode}\n{out.stdout}{out.stderr}")
            assert out.returncode == 0, out.stderr
            assert '"ah:run" = "nsp11-test"' in out.stdout, f"{local_map} lacks the extra tag: {out.stdout}"
        bad = run_offline(
            [str(packer), "validate", "-var", f"ah_version={VERSION}",
             "-var", 'extra_tags={"ah-channel"="stable"}', template.name],
            cwd=template.parent, env=env,
        )
        log(f"packer validate (extra_tags overriding ah-channel) exit={bad.returncode}\n{bad.stdout}{bad.stderr}")
        assert bad.returncode != 0, "extra_tags must not override an ah-* tag"

        # 3. The agent pins equal the repository's audited pins.
        assert_agent_pins(packer, template, env, log)
        with tempfile.TemporaryDirectory(prefix="nsp10-packer-control-") as scratch:
            edited = copy_tree_with(
                lambda t: re.sub(r'(variable "opencode_sha256_x86_64" \{\n(?:.*\n)*?\s*default\s*=\s*")[0-9a-f]',
                                 r"\g<1>f", t, count=1),
                Path(scratch),
            )
            assert edited.read_text() != template.read_text(), "pin control: the edit changed nothing"
            try:
                assert_agent_pins(packer, edited, env, log)
            except PinAssertionError as err:
                log(f"negative control `checksum changed`: pin assertion failed as expected: {err}")
            else:
                raise AssertionError("negative control `checksum changed`: the pin assertion passed")

        # 4. Every shell provisioner's environment_vars reach its script.
        for path in sorted((REPO / "infra/packer").glob("*.pkr.hcl")):
            n = assert_provisioner_env_reaches_scripts(path.read_text(), str(path.relative_to(REPO)))
            log(f"environment_vars check: {path.name}: {n} provisioner(s) with environment_vars")
            if path == template:
                assert n >= 3, f"{path.name}: expected install-ah, install-agents and cleanup, found {n}"
        dropped = template.read_text().replace("{{ .Vars }} sudo -E bash", "sudo -E bash")
        assert dropped != template.read_text(), "env control: the edit changed nothing"
        try:
            assert_provisioner_env_reaches_scripts(dropped, "control")
        except EnvAssertionError as err:
            log(f"negative control `{{{{ .Vars }}}} dropped`: env check failed as expected: {err}")
        else:
            raise AssertionError("negative control `{{ .Vars }} dropped`: the env check passed")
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
