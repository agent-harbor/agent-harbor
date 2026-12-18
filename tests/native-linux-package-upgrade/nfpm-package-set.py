#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Expand a packaging/nfpm config for the native-package upgrade harnesses.

The harnesses in this directory install Agent Harbor's real nFPM packages at
version N and upgrade (or roll back) to N+1 with the real package manager.
Since BPP-M2p (specs/Packaging.md § Package Hierarchy, PKG-AREQ10) the
package that carries `ah` and its activation is `agent-harbor`, which depends
on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own version; the
retired CLI-only package the harnesses used to install is gone. So every
harness builds that set of three from one staging directory.

Usage:

    nfpm-package-set.py expand <package> <version> <arch> <staging-dir> <output>

writes packaging/nfpm/<package>.yaml to <output> with every `${NAME}`
expanded, and:

- fills the staging directory's `bin/` and `lib/` with a stand-in for every
  payload file the configs read and the harness did not stage (the harness
  stages the real `ah`, `ah-fs-snapshots-daemon`, `agentharborfs-fuse` and
  `llm-api-proxy` that the maintainer scripts and the guest drivers run, and
  the AI-tools harnesses their own versioned AI-tools payloads, which are
  never overwritten);
- points ELECTRON_DIR and AHLIB_DIR at stand-in trees: a stub Electron app,
  which nothing in the guest starts;
- drops every dependency on a distribution package except `tmux` and
  `fuse3`, the dependency on the format's keyring package
  (agent-harbor-archive-keyring, agent-harbor-keyring or agent-harbor-keys:
  the harnesses install the three packages that carry payloads; the keyring
  packages are covered by tests/nfpm_package_relations_test.py and the
  install-script tests), and every `recommends:`/`suggests:` list. Kept: the relations
  between Agent Harbor's own packages, the apk's negated dependencies
  (`!name`, its conflicts), and the two packages the prepared base images
  carry (prepare-*-package-base.sh). The Incus guests install from an offline
  prerequisite repository, and what these harnesses test is the activation
  across an upgrade, not the distribution's resolution of the Electron
  libraries or the desktop stack (tests/nfpm_package_relations_test.py and
  the release's repository installs cover those).

Mock justification: the stand-in payloads and the stub Electron app are never
executed by the harnesses; the packages, the package managers and the
maintainer scripts are the real ones. The variables, and the repository
directories they name, come from tests/lib/nfpm_packages.py's `stage()`, so a
variable a config gains is staged here as it is for the nFPM tests.
"""

from __future__ import annotations

import re
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "lib"))
from nfpm_packages import ROOT, expand, stage  # noqa: E402

# Dependencies on distribution packages that the harness guests have
# (prepare-*-package-base.sh installs them, including into the Incus bases'
# offline prerequisite repositories).
KEPT_DISTRIBUTION_DEPENDS = ("tmux", "fuse3")
RELATION_BLOCK = re.compile(
    r"^(?P<indent> *)(?P<key>depends|recommends|suggests):\n(?P<items>(?:(?P=indent)  (?:- |#).*\n)+)", re.M)


def kept(item: str) -> bool:
    name = item.split("- ", 1)[1].strip().strip("'\"")
    # The keyring packages (one per format) carry no payload: the harnesses
    # install the three that do.
    if re.split(r"[ =<>(]", name, maxsplit=1)[0] in ("agent-harbor-archive-keyring", "agent-harbor-keyring",
                                                      "agent-harbor-keys"):
        return False
    return name.startswith(("!", "agent-harbor")) or re.split(r"[ =<>(]", name, maxsplit=1)[0] in \
        KEPT_DISTRIBUTION_DEPENDS


def strip_distribution_relations(text: str) -> str:
    """The config without the distribution dependencies the guests do not have."""
    def replace(match: re.Match[str]) -> str:
        if match.group("key") != "depends":
            return ""
        items = [line for line in match.group("items").splitlines(keepends=True)
                 if not line.lstrip().startswith("#") and kept(line)]
        return f"{match.group('indent')}depends:\n{''.join(items)}" if items else ""
    return RELATION_BLOCK.sub(replace, text)


def fill_missing(stand_in: Path, target: Path) -> None:
    """Copy each stand-in file or tree that `target` does not have yet."""
    target.mkdir(parents=True, exist_ok=True)
    for entry in stand_in.iterdir():
        destination = target / entry.name
        if destination.exists() or destination.is_symlink():
            continue
        if entry.is_dir() and not entry.is_symlink():
            shutil.copytree(entry, destination, symlinks=True)
        else:
            shutil.copy2(entry, destination, follow_symlinks=False)


def expand_config(package: str, version: str, arch: str, staging: Path, output: Path) -> None:
    stand_ins = staging / "stand-ins" / f"{package}-{version}"
    if stand_ins.exists():
        shutil.rmtree(stand_ins)
    variables = stage(stand_ins)
    fill_missing(Path(variables["BINDIR"]), staging / "bin")
    fill_missing(Path(variables["LIBDIR"]), staging / "lib")
    variables.update(VERSION=version, ARCH=arch, BINDIR=str(staging / "bin"), LIBDIR=str(staging / "lib"))
    text = (ROOT / f"packaging/nfpm/{package}.yaml").read_text()
    output.write_text(strip_distribution_relations(expand(text, variables)))


def main(argv: list[str]) -> int:
    if len(argv) != 7 or argv[1] != "expand":
        print(__doc__.split("Usage:", 1)[1].split("writes", 1)[0].strip(), file=sys.stderr)
        return 2
    _, _, package, version, arch, staging, output = argv
    expand_config(package, version, arch, Path(staging), Path(output))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
