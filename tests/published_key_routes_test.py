#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""The published APT and DNF steps use the key files that the repositories serve.

specs/Packaging.md, "The release key and its keyring package": the roots of
apt. and yum.agent-harbor.com serve the keys of packaging/keys/ as
agent-harbor-archive-keyring.pgp and .asc, and the keyring package owns the
file that a host trusts. Checked:

1. Every key file that a page or a generated page fetches from the two hosts is
   one that scripts/archive_keyring.py writes for them.
2. Every `signed-by=` and `gpgkey=` in those pages names the keyring package's
   path, as the install script does, and that path gets the form its reader
   takes: APT the binary keyring, DNF the armoured one.
3. A code block that adds a repository writes the key first and installs the
   keyring package by name.
4. The installation page names exactly the fingerprints and key ids of
   packaging/keys/, and no other page about the package key repeats one.
5. CI runs this test, in a recipe of its own.

The pages are those of public_pages_stale_routes_test.py, the repository index
pages (made here by scripts/generate-repo-index.sh) and the README files in the
two repository build scripts. Arch and Alpine are not covered:
issues/2026-11-12-the-arch-and-alpine-repositories-are-unsigned-x86-64-only-and-their-documented-key-urls-answer-404.org.
"""

from __future__ import annotations

import re
import subprocess
import sys
import tempfile
import traceback
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from public_pages_stale_routes_test import ROOT, pages  # noqa: E402

INSTALLATION = "apps/docs.agent-harbor.com/app/getting-started/installation/page.mdx"
SOURCES = ("scripts/build-apt-repo.sh", "scripts/build-yum-repo.sh", "scripts/upload-repo-cloudflare.sh")
KEY_FILE = re.compile(r"https://(?:apt|yum)\.agent-harbor\.com/([\w./-]*(?:key|\.asc|\.pgp|\.gpg)[\w./-]*)")
BLOCK = re.compile(r"```\w*\n(.*?)```|<pre>(.*?)</pre>", re.DOTALL)
WRITES = re.compile(r"(?:curl -fsSL \S*?([\w.-]+) -o|install -m 0644 (\S+)) (/\S+)")
INSTALLS = re.compile(r"(?:apt|apt-get|dnf|yum) install (.*\bagent-harbor\b.*)")
TRUSTED = re.compile(r"(?:signed-by=|gpgkey=file://)([^\]\s\"']+)")
REMOTE_KEY = re.compile(r"gpgkey=https?://\S+")
FINGERPRINT = re.compile(r"\b(?:[0-9A-F]{4} ?){9}[0-9A-F]{4}\b")
# Signatures of the metadata, not keys.
SIGNATURES = {"repodata/repomd.xml.asc"}


def served() -> set[str]:
    with tempfile.TemporaryDirectory() as tmp:
        subprocess.run([sys.executable, "-I", ROOT / "scripts/archive_keyring.py", "build", ROOT / "packaging/keys", tmp],
                       check=True, stdout=subprocess.DEVNULL, timeout=60)
        return {path.name for path in Path(tmp).iterdir()}


def package_paths() -> set[str]:
    common = (ROOT / "install/lib/common.sh").read_text(encoding="utf-8")
    return set(re.findall(r'^(?:APT|RPM)_KEYRING_PATH="([^"]+)"', common, re.MULTILINE))


def fingerprints() -> set[str]:
    return {path.stem for path in (ROOT / "packaging/keys").glob("*.asc")}


def published() -> dict[str, str]:
    texts = {path.relative_to(ROOT).as_posix(): path.read_text(encoding="utf-8", errors="replace") for path in pages(ROOT)}
    texts |= {name: (ROOT / name).read_text(encoding="utf-8") for name in SOURCES}
    with tempfile.TemporaryDirectory() as tmp:
        for kind in ("apt", "yum"):
            Path(tmp, kind).mkdir()
        subprocess.run([ROOT / "scripts/generate-repo-index.sh", "--apt-repo", f"{tmp}/apt", "--yum-repo", f"{tmp}/yum",
                        "--apk-repo", f"{tmp}/none", "--arch-repo", f"{tmp}/none", "--version", "1.2.3"],
                       check=True, stdout=subprocess.DEVNULL, timeout=60)
        for kind in ("apt", "yum"):
            texts[f"{kind}.agent-harbor.com/index.html"] = Path(tmp, kind, "index.html").read_text(encoding="utf-8")
    return texts


def code_blocks(text: str) -> list[str]:
    return [fenced or pre for fenced, pre in BLOCK.findall(text)]


def problems(texts: dict[str, str], files: set[str], paths: set[str]) -> list[str]:
    found = []
    for name, text in texts.items():
        for key in KEY_FILE.findall(text):
            if key not in files | SIGNATURES:
                found.append(f"{name}: fetches {key}, which the repositories do not serve")
        for path in TRUSTED.findall(text):
            if "agent-harbor" in path and path not in paths:
                found.append(f"{name}: trusts {path}, which the keyring package does not own")
        found += [f"{name}: {line} takes the key from the repository on every use" for line in REMOTE_KEY.findall(text)
                  if "agent-harbor" in line]
        if name.endswith("index.html"):
            found += [f"{name}: links {href}, which the repository does not serve"
                      for href in re.findall(r'href="/([^"]+)"', text) if href not in files]
        for first, second, path in WRITES.findall(text):
            if path in paths and not (first or second).endswith(".asc" if "rpm-gpg" in path else ".pgp"):
                found.append(f"{name}: writes {first or second} to {path}, the wrong form")
        for block in code_blocks(text):
            trusted = {path for path in TRUSTED.findall(block) if path in paths}
            if "https://yum.agent-harbor.com/agent-harbor.repo -o" in block:
                trusted |= {path for path in paths if "rpm-gpg" in path}
            written = {path for _, _, path in WRITES.findall(block)}
            found += [f"{name}: a code block trusts {path} but does not write it" for path in sorted(trusted - written)]
            if trusted:
                found += [f"{name}: a code block installs {line.strip()!r} without the keyring package"
                          for line in INSTALLS.findall(block) if "agent-harbor-archive-keyring" not in line]
    return found


def the_pages_use_the_served_keys() -> None:
    files, paths = served(), package_paths()
    assert files == {"agent-harbor-archive-keyring.asc", "agent-harbor-archive-keyring.pgp"}, files
    assert len(paths) == 2, paths
    texts = published()
    for name in (INSTALLATION, "docs/Linux-Repository-Setup.md", "docs/Release-Checklist.md", "apt.agent-harbor.com/index.html",
                 "yum.agent-harbor.com/index.html", *SOURCES[:2]):
        assert any(TRUSTED.search(block) or "agent-harbor.repo -o" in block for block in code_blocks(texts[name])), \
            f"{name} has no code block that adds a repository: the check reads nothing there"
    found = problems(texts, files, paths)
    assert not found, "\n  ".join(["", *found])


def the_installation_page_names_the_trusted_keys() -> None:
    texts, keys = published(), fingerprints()
    assert keys, "packaging/keys/ is empty"
    named = {match.replace(" ", "") for match in FINGERPRINT.findall(texts[INSTALLATION])}
    assert named == keys, f"the page names {named}, packaging/keys/ holds {keys}"
    ids = set(re.findall(r"^\| Key ID\s*\| `([0-9A-F]{16})`", texts[INSTALLATION], re.MULTILINE))
    assert ids == {key[-16:] for key in keys}, ids
    repeated = [f"{name}: {match}" for name, text in texts.items() if name != INSTALLATION and re.search(r"gpg --|archive-keyring", text)
                for match in FINGERPRINT.findall(text)]
    assert not repeated, repeated


def ci_runs_this_test() -> None:
    justfile = (ROOT / "Justfile").read_text(encoding="utf-8")
    assert re.search(r"^test-published-key-routes:\n    @python3 -I \S+/tests/published_key_routes_test\.py\"$", justfile, re.MULTILINE)
    lint = re.search(r"^  lint:\n(.*?)(?=^  [\w-]+:\n)", (ROOT / ".github/workflows/ci.yml").read_text(encoding="utf-8"), re.M | re.S)
    assert lint and "run: just test-published-key-routes\n" in lint.group(1), "ci.yml's lint job does not run it"


def the_check_catches_each_fault() -> None:
    files, paths = served(), package_paths()
    apt = "/usr/share/keyrings/agent-harbor-archive-keyring.pgp"
    rpm = "/etc/pki/rpm-gpg/RPM-GPG-KEY-agent-harbor"
    good = (f"sudo curl -fsSL https://apt.agent-harbor.com/agent-harbor-archive-keyring.pgp -o {apt}\n"
            f'echo "deb [signed-by={apt}] https://apt.agent-harbor.com stable main"\n'
            "sudo apt install agent-harbor-archive-keyring agent-harbor\n")
    repo = "sudo curl -fsSL https://yum.agent-harbor.com/agent-harbor.repo -o /etc/yum.repos.d/agent-harbor.repo\n"
    rpm_good = f"sudo curl -fsSL https://yum.agent-harbor.com/agent-harbor-archive-keyring.asc -o {rpm}\n{repo}"

    def page(*blocks: str) -> dict[str, str]:
        return {"page": "\n".join(f"```bash\n{block}```" for block in blocks)}

    assert not problems(page(good, rpm_good), files, paths)
    without_key = good.split("\n", 1)[1]
    faults = {
        "a file that is not served": [good.replace("agent-harbor-archive-keyring.pgp -o", "gpg-key.asc -o")],
        "another path": [good.replace(f"signed-by={apt}", "signed-by=/etc/apt/keyrings/agent-harbor.gpg")],
        "no key step": [without_key],
        "a key step in another block only": [without_key, good],
        "the armoured form for APT": [good.replace("keyring.pgp -o", "keyring.asc -o")],
        "the binary form for DNF": [rpm_good.replace("keyring.asc -o", "keyring.pgp -o")],
        "no keyring package": [good.replace("install agent-harbor-archive-keyring ", "install ")],
        "a key from the network on every use": ["gpgkey=https://yum.agent-harbor.com/agent-harbor-archive-keyring.asc\n"],
        "the .repo file without its key": [repo],
    }
    for fault, blocks in faults.items():
        assert problems(page(*blocks), files, paths), f"not caught: {fault}"
    assert problems({"index.html": '<a href="/gpg-key.asc">'}, files, paths)


def main() -> int:
    failed = 0
    for case in (the_pages_use_the_served_keys, the_installation_page_names_the_trusted_keys, ci_runs_this_test,
                 the_check_catches_each_fault):
        try:
            case()
        except Exception:
            failed += 1
            traceback.print_exc()
            print(f"FAIL {case.__name__}")
        else:
            print(f"ok   {case.__name__}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
