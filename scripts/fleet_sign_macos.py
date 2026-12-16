#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The steps of the fleet-pin signing workflow (.github/workflows/fleet-pin-sign-macos.yml).

specs/Packaging.md PKG-AREQ9 (operator decisions of 2026-11-22, fleet store
approved 2026-11-23) and PKG-AREQ8 items 1, 9 and 12 say what the workflow
does: for one pinned revision of this repository it signs the standalone
`ah` and then `Agent Harbor.app` with the Developer ID, notarizes both,
staples the app, checks the result and publishes two zips and a SHA256SUMS
file to the fleet store under `macos/<revision>/`.

The workflow file holds the order and the secrets; this module holds every
step that makes a decision or edits a file, so that each one can be tested on
a Linux host (tests/macos_fleet_signing_contract_test.py). The subcommands
that run Apple tools (`rcodesign`, `codesign`, `spctl`, `xcrun`, `ditto`) do
so only on macOS, through `run`, and keep their decisions in plain functions.

Subcommands, in the order the workflow runs them:

  check-revision      refuse anything but a full 40-hex commit SHA (item 2)
  check-on-branch     refuse a revision that is not in `agents`' history (item 2)
  store-plan          decide from the fleet store listing whether to sign (item 7)
  check-identity      the imported certificate carries PROD_MACOS_SIGNING_IDENTITY (item 3)
  profile-expiry      warn from 30 days before a profile expires, refuse an expired one
                      (PKG-AREQ8 item 12)
  stage-ah            copy `ah-release` out of the store into ah-<rev12>-arm64/ (item 5)
  sign-ah             sign every Mach-O of that directory inside out (item 5)
  prepare-app         copy the app out of the store, stage the AI agents, embed the
                      profiles, write the same-build record, check the components
                      (items 4 and 5, PKG-AREQ8 items 1 and 9)
  sign-app            sign the app with its entitlements (§ Nix-Built macOS App, "Signing")
  zip                 `ditto -c -k --keepParent` (item 6)
  notarize            submit a zip to Apple's notary service and require "Accepted"
  verify              the checks of item 6 before upload
  sha256sums          write SHA256SUMS, or check zips against it
  summary             the job summary with the three values the pin records (item 8)
"""

from __future__ import annotations

import argparse
import base64
import datetime as dt
import hashlib
import importlib.util
import json
import math
import os
import plistlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass
from pathlib import Path
from typing import Callable, Iterable, Sequence

SCRIPTS = Path(__file__).resolve().parent

# PKG-AREQ9 item 8: the root-owned directory a fleet Mac installs the signed
# standalone `ah` of <revision> into. The same-build record of the app names
# the executable there, so it must not depend on the user.
FLEET_CLI_ROOT = "/Library/Application Support/Agent Harbor/fleet-cli"
# PKG-AREQ9 item 5: the signed app's sandbox tools, the default of the
# relocated `ah` wrapper's AH_SANDBOX_TOOLS_DIR.
APP_INSTALL_PATH = "/Applications/Agent Harbor.app"
APP_SANDBOX_TOOLS = f"{APP_INSTALL_PATH}/Contents/Resources/sandbox-tools"
APP_NAME = "Agent Harbor.app"
PRODUCT_NAME = "Agent Harbor"
IDENTIFIER_PREFIX = "com.agentharbor."
ARCH = "arm64"

REVISION_RE = re.compile(r"[0-9a-f]{40}")
# Item 2 (operator decision D1 (b), 2026-11-24): only a commit of this
# branch's history is signed, whether the run was dispatched or tagged.
SIGNABLE_BRANCH = "agents"
# Item 7: the fleet store's bucket and key layout.
STORE_BUCKET = "agent-harbor-fleet"
STORE_ENDPOINT = "https://s3.metacraft-labs.com/"
# Garage answers SigV4 only for the region it advertises
# (metacraft-labs/infra services/s3-artifact-store, `region = "garage"`).
STORE_REGION = "garage"
SUMS_NAME = "SHA256SUMS"

# PKG-AREQ8 item 12 (A8): warn from this many days before a profile expires.
PROFILE_WARNING_DAYS = 30

# The bundle components PKG-AREQ8 items 1 and 9 require, relative to the app.
EXTENSION_REL = "Contents/Extensions/AgentHarborFSKitExtension.appex"
LOGIN_ITEM_REL = "Contents/Library/LoginItems/Agent Harbor Background Process.app"
CLI_REL = "Contents/Resources/cli"
AI_AGENTS = ("codex", "codex-code-mode-host", "codex-acp", "claude-code-acp")
# claude-code-acp is a launcher; the adapter's JS and the pinned Claude Code it
# runs are staged beside it (K1 (a), specs/Packaging.md "Bundled AI agents").
CLAUDE_CODE_ACP_RUNTIME = f"{CLI_REL}/claude-code-acp-runtime"
CLAUDE_CODE_REL = f"{CLAUDE_CODE_ACP_RUNTIME}/claude"
REQUIRED_COMPONENTS: tuple[tuple[str, str], ...] = (
    (EXTENSION_REL, "the FSKit extension"),
    (f"{EXTENSION_REL}/Contents/embedded.provisionprofile", "the FSKit extension's provisioning profile"),
    ("Contents/embedded.provisionprofile", "the host app's provisioning profile"),
    (LOGIN_ITEM_REL, "the Background Process login item"),
    (f"{CLI_REL}/ah", "the bundled ah"),
    (f"{CLI_REL}/ah-fs-snapshots-daemon", "the privileged daemon"),
    ("Contents/Resources/daemons/com.agentharbor.daemon.plist", "the privileged daemon's LaunchDaemon plist"),
    (f"{CLI_REL}/same-build-cli", "the same-build CLI record"),
    *((f"{CLI_REL}/{agent}", f"the bundled AI agent {agent}") for agent in AI_AGENTS),
    (f"{CLAUDE_CODE_ACP_RUNTIME}/launch.mjs", "claude-code-acp's bootstrap"),
    (f"{CLAUDE_CODE_ACP_RUNTIME}/package/dist/index.js", "claude-code-acp's adapter"),
    (CLAUDE_CODE_REL, "the Claude Code claude-code-acp runs"),
)

# Entitlements, relative to the pinned source tree (item 2: the entitlements
# files come from `revision`). The same files release.yml's "Sign App Bundle"
# applies; the helper apps get the inherit set, as § Nix-Built macOS App
# "Signing" step 3 says.
MAIN_ENTITLEMENTS = "electron-app/build-resources/entitlements.mac.plist"
INHERIT_ENTITLEMENTS = "electron-app/build-resources/entitlements.mac.inherit.plist"
LOGIN_ITEM_ENTITLEMENTS = "crates/ah-background/macos/entitlements.plist"
EXTENSION_ENTITLEMENTS = (
    "adapters/macos/xcode/AgentHarborFSKitExtension/AgentHarborFSKitExtension/"
    "AgentHarborFSKitExtension.entitlements"
)
# The bundled Claude Code is re-signed here, so it gets the entitlements
# Anthropic signs it with, as release.yml's "Sign App Bundle" gives it.
CLAUDE_CODE_ENTITLEMENTS = "electron-app/build-resources/entitlements.mac.claude-code.plist"
HELPER_SUFFIXES = ("", " (GPU)", " (Plugin)", " (Renderer)")

MACHO_MAGICS = {
    bytes.fromhex(m) for m in ("cffaedfe", "cefaedfe", "feedfacf", "feedface", "cafebabe", "bebafeca")
}


class FleetSignError(Exception):
    """A refusal: the message is printed as a GitHub `::error::` line."""


Runner = Callable[[Sequence[str]], subprocess.CompletedProcess]


def run(argv: Sequence[str], *, check: bool = True, capture: bool = False) -> subprocess.CompletedProcess:
    """Run a tool, echoing it; raise FleetSignError when `check` and it fails."""
    print("+ " + " ".join(_quote(a) for a in argv), flush=True)
    result = subprocess.run(list(argv), text=True, capture_output=capture, check=False)
    if check and result.returncode != 0:
        detail = (result.stderr or "").strip() if capture else ""
        raise FleetSignError(f"{argv[0]} exited {result.returncode}" + (f": {detail}" if detail else ""))
    return result


def _quote(arg: str) -> str:
    return arg if re.fullmatch(r"[\w@%+=:,./-]+", arg) else "'" + arg.replace("'", "'\\''") + "'"


def _load_assemble():
    """scripts/assemble-macos-app.py, for the cdhash parser and the record format."""
    spec = importlib.util.spec_from_file_location("assemble_macos_app", SCRIPTS / "assemble-macos-app.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# --- names -------------------------------------------------------------------


def check_revision(revision: str) -> str:
    """Item 2: a full 40-hex commit SHA, lowercase; nothing else names one commit."""
    if not REVISION_RE.fullmatch(revision or ""):
        raise FleetSignError(
            f"revision must be the full 40-hex commit SHA of agent-harbor/agent-harbor, got {revision!r}; "
            "a branch, tag or abbreviated SHA is refused because the fleet store key and the pin name the exact commit"
        )
    return revision


def git_fetch_command(repository: str, branch: str, token: str | None) -> tuple[list[str], dict[str, str]]:
    """The `git fetch` of `branch`'s commits and the environment that authenticates it.

    Only commits are fetched (`--filter=tree:0`, a partial clone filter
    GitHub serves), because ancestry needs nothing else. The token goes into
    an `http.<repository>.extraheader` given through GIT_CONFIG_COUNT /
    GIT_CONFIG_KEY_n / GIT_CONFIG_VALUE_n (git-config(1), "ENVIRONMENT"), so
    it never appears in argv or a URL, and is sent to that repository only;
    it is base64 basic auth as actions/checkout sends it.
    """
    argv = [
        "git", "fetch", "--quiet", "--no-tags", "--filter=tree:0", "origin",
        f"+refs/heads/{branch}:refs/remotes/origin/{branch}",
    ]
    env: dict[str, str] = {}
    if token:
        basic = base64.b64encode(f"x-access-token:{token}".encode()).decode()
        env = {
            "GIT_CONFIG_COUNT": "1",
            "GIT_CONFIG_KEY_0": f"http.{repository}.extraheader",
            "GIT_CONFIG_VALUE_0": f"AUTHORIZATION: basic {basic}",
        }
    return argv, env


def check_on_branch(
    revision: str,
    repository: str,
    branch: str = SIGNABLE_BRANCH,
    token: str | None = None,
    work_root: Path | None = None,
) -> str:
    """Item 2: refuse `revision` unless it is `branch`'s tip or an ancestor of it.

    Fetches `branch` from `repository` into a scratch repository under
    `work_root` (removed afterwards) and asks `git merge-base --is-ancestor`.
    A commit the fetch did not bring is not in the branch's history and is
    refused the same way; lazy fetching is off so that git never asks the
    remote for it. Returns the branch tip the revision was checked against.
    """
    check_revision(revision)
    with tempfile.TemporaryDirectory(prefix="fleet-sign-ancestry-", dir=work_root) as scratch:
        base_env = {**os.environ, "GIT_NO_LAZY_FETCH": "1", "GIT_TERMINAL_PROMPT": "0"}

        def git(argv: Sequence[str], extra: dict[str, str] | None = None) -> subprocess.CompletedProcess:
            return subprocess.run(
                list(argv), cwd=scratch, text=True, capture_output=True, check=False,
                env={**base_env, **(extra or {})},
            )

        for argv in (["git", "init", "--quiet"], ["git", "remote", "add", "origin", repository]):
            result = git(argv)
            if result.returncode != 0:
                raise FleetSignError(f"{' '.join(argv)} failed: {result.stderr.strip()}")
        argv, auth = git_fetch_command(repository, branch, token)
        fetched = git(argv, auth)
        if fetched.returncode != 0:
            raise FleetSignError(f"could not fetch {branch} from {repository}: {fetched.stderr.strip()}")
        ref = f"refs/remotes/origin/{branch}"
        tip = git(["git", "rev-parse", "--verify", f"{ref}^{{commit}}"]).stdout.strip()
        ancestry = git(["git", "merge-base", "--is-ancestor", revision, ref])
        if ancestry.returncode != 0:
            # 1: a known commit that is not an ancestor; 128: a commit the
            # fetch of the branch did not bring. Neither is on the branch.
            raise FleetSignError(
                f"revision {revision} is not on {branch} (its tip is {tip}); only a commit of {branch}'s "
                "history is signed (specs/Packaging.md PKG-AREQ9 item 2), so nothing was signed"
            )
        return tip


@dataclass(frozen=True)
class Names:
    """Item 7: the file names and store keys of one revision."""

    revision: str

    @property
    def rev12(self) -> str:
        return self.revision[:12]

    @property
    def app_zip(self) -> str:
        return f"AgentHarbor-{self.rev12}-{ARCH}.zip"

    @property
    def ah_dir(self) -> str:
        return f"ah-{self.rev12}-{ARCH}"

    @property
    def ah_zip(self) -> str:
        return f"{self.ah_dir}.zip"

    @property
    def prefix(self) -> str:
        return f"macos/{self.revision}/"

    @property
    def files(self) -> tuple[str, str, str]:
        """The three objects, in upload order: the zips first, SHA256SUMS last."""
        return (self.app_zip, self.ah_zip, SUMS_NAME)

    def key(self, name: str) -> str:
        return self.prefix + name

    @property
    def same_build_executable(self) -> str:
        return f"{FLEET_CLI_ROOT}/{self.revision}/bin/.ah-wrapped"


# --- the fleet store ---------------------------------------------------------


@dataclass(frozen=True)
class StorePlan:
    action: str  # "verify" (all three present) or "sign"
    present: tuple[str, ...]
    store: str  # "configured" or "unconfigured"


def store_plan(names: Names, listing: Iterable[str] | None) -> StorePlan:
    """Item 7: sign unless all three objects of the revision are present.

    `listing` is the object names under the revision's prefix (`rclone lsf`
    output), or None when the store's write key is not configured; then the
    run signs and its upload step fails loudly.
    """
    if listing is None:
        return StorePlan("sign", (), "unconfigured")
    present = {line.strip() for line in listing if line.strip()}
    found = tuple(name for name in names.files if name in present)
    action = "verify" if len(found) == len(names.files) else "sign"
    return StorePlan(action, found, "configured")


# --- signing identity and profiles -------------------------------------------

_IDENTITY_LINE = re.compile(r'^\s*\d+\)\s+([0-9A-Fa-f]{40})\s+"(.+)"\s*$')


def identities(find_identity_output: str) -> list[tuple[str, str]]:
    """(SHA-1, name) of each valid identity `security find-identity -v` lists."""
    return [
        (m.group(1).upper(), m.group(2))
        for m in map(_IDENTITY_LINE.match, find_identity_output.splitlines())
        if m
    ]


def check_identity(find_identity_output: str, expected: str) -> str:
    """Item 3: the imported certificate must be PROD_MACOS_SIGNING_IDENTITY.

    The secret may name the identity or give its SHA-1; either must match the
    one identity the temporary keychain holds.
    """
    if not expected.strip():
        raise FleetSignError("PROD_MACOS_SIGNING_IDENTITY is empty; refusing to sign without it")
    found = identities(find_identity_output)
    if len(found) != 1:
        raise FleetSignError(
            f"expected exactly one code-signing identity in the temporary keychain, found {len(found)}"
        )
    sha1, name = found[0]
    if expected.strip() not in (name, sha1, sha1.lower()):
        raise FleetSignError(
            f"the certificate in PROD_MACOS_CERTIFICATE is {name!r}, not the identity "
            "PROD_MACOS_SIGNING_IDENTITY names; refusing to sign"
        )
    return name


@dataclass(frozen=True)
class ProfileStatus:
    label: str
    name: str
    expires: dt.datetime
    days_left: int

    @property
    def expired(self) -> bool:
        return self.days_left < 0


def read_profile(path: Path, runner: Runner | None = None) -> dict:
    """The property list inside a provisioning profile.

    A `.provisionprofile` is a CMS envelope around an XML plist; macOS opens
    it with `security cms -D`. A file that already is a plist (a test fixture,
    or a profile decoded beforehand) is read as it is.
    """
    data = path.read_bytes()
    if data.lstrip().startswith(b"<?xml") or data.startswith(b"bplist"):
        return plistlib.loads(data)
    runner = runner or (lambda argv: run(argv, capture=True))
    result = runner(["/usr/bin/security", "cms", "-D", "-i", str(path)])
    return plistlib.loads(result.stdout.encode() if isinstance(result.stdout, str) else result.stdout)


def profile_status(label: str, profile: dict, now: dt.datetime) -> ProfileStatus:
    expires = profile.get("ExpirationDate")
    if not isinstance(expires, dt.datetime):
        raise FleetSignError(f"the {label} provisioning profile has no ExpirationDate")
    if expires.tzinfo is None:
        expires = expires.replace(tzinfo=dt.timezone.utc)
    # Whole days, rounded down: a profile that expired an hour ago has -1.
    days_left = math.floor((expires - now).total_seconds() / 86400)
    return ProfileStatus(label, str(profile.get("Name", "?")), expires, days_left)


def profile_report(statuses: Sequence[ProfileStatus]) -> tuple[list[str], str, list[str]]:
    """PKG-AREQ8 item 12: (annotations, job-summary section, refusals).

    From PROFILE_WARNING_DAYS before a profile expires, a `::warning::` and a
    summary section name it, its expiry date and the days left, and the run
    still signs. An expired profile is refused.
    """
    annotations: list[str] = []
    refusals: list[str] = []
    rows: list[str] = []
    for status in statuses:
        date = status.expires.strftime("%Y-%m-%d")
        if status.expired:
            refusals.append(
                f"the {status.label} provisioning profile {status.name!r} expired on {date}; "
                "renew it in the Apple Developer account and update its secret"
            )
            rows.append(f"| {status.label} | {status.name} | {date} | expired |")
        elif status.days_left <= PROFILE_WARNING_DAYS:
            annotations.append(
                f"::warning title=Provisioning profile expires soon::the {status.label} provisioning profile "
                f"{status.name!r} expires on {date}, in {status.days_left} days; renew it before then"
            )
            rows.append(f"| {status.label} | {status.name} | {date} | {status.days_left} |")
    summary = ""
    if rows:
        summary = "\n".join(
            [
                "## Provisioning profiles expiring",
                "",
                "| Profile | Name | Expires | Days left |",
                "| --- | --- | --- | --- |",
                *rows,
                "",
            ]
        )
    return annotations, summary, refusals


# --- the emergency lane's device gate ----------------------------------------

# A provisioning UDID: 40 hex digits (Intel Macs), or the 8-hex, dash,
# 16-hex form of Apple silicon (`system_profiler SPHardwareDataType`,
# "Provisioning UDID").
_UDID = re.compile(r"\A(?:[0-9A-Fa-f]{40}|[0-9A-Fa-f]{8}-[0-9A-Fa-f]{16})\Z")


def check_udid(udid: str) -> str:
    if not _UDID.match(udid):
        raise FleetSignError(
            f"{udid!r} is not a provisioning UDID (40 hex digits, or 8 hex digits, a dash and 16 hex digits)"
        )
    return udid


def check_profile_device(profile: dict, udid: str, last_ci_signed: str) -> str:
    """PKG-AREQ8 items 3 and 8: the emergency lane signs for a Mac only when
    its development profile lists the Mac's provisioning UDID.

    A development-signed build that claims the FSKit entitlements launches
    only on a device the profile lists, so a bundle for any other Mac would
    not start; the lane refuses, names the UDID to register (the runbook of
    BPP-M4 (d)) and points at the last CI-signed app instead. Returns the
    profile's name.
    """
    check_udid(udid)
    name = str(profile.get("Name", "?"))
    if profile.get("ProvisionsAllDevices"):
        raise FleetSignError(
            f"the provisioning profile {name!r} provisions all devices, so it is not a development profile; "
            "the emergency lane signs only with the Apple Development profiles"
        )
    devices = profile.get("ProvisionedDevices") or []
    listed = {str(device).lower() for device in devices}
    if udid.lower() not in listed:
        raise FleetSignError(
            f"the development profile {name!r} does not list this Mac's provisioning UDID {udid} "
            f"({len(listed)} devices listed), so a development-signed build would not launch on it; "
            "register the device and regenerate the development profiles "
            "(docs/contributors/how-to-add-macos-signing-secrets.md), and until then install the last "
            f"CI-signed app: {last_ci_signed}"
        )
    return name


# --- the standalone ah -------------------------------------------------------

_SHEBANG = re.compile(r"^#!\s*(\S+)(.*)$")


def relocate_ah_wrapper(text: str, store_path: str, names: Names, sandbox_tools: str = APP_SANDBOX_TOOLS) -> str:
    """Item 5: rewrite makeWrapper's `bin/ah` for the fleet install path.

    The store wrapper (nixpkgs makeShellWrapper, `wrapProgram --set-default
    AH_SANDBOX_TOOLS_DIR`) is three lines: a /nix/store bash shebang, the
    AH_SANDBOX_TOOLS_DIR default naming the store's sandbox tools, and an exec
    of the store's `bin/.ah-wrapped`. The copy execs the installed
    `bin/.ah-wrapped` (as `just sign-macos-cli` rewrites it), defaults the
    sandbox tools to the signed app's, and runs under /bin/bash, so that it
    names no store path at all. Any other shape is refused rather than guessed.
    """
    lines = text.splitlines()
    if not lines or not (shebang := _SHEBANG.match(lines[0])):
        raise FleetSignError("bin/ah is not a script with a shebang line")
    interpreter, flags = shebang.groups()
    if not (interpreter.startswith("/nix/store/") and interpreter.endswith("/bin/bash")):
        raise FleetSignError(f"bin/ah runs under {interpreter}, not a Nix bash; refusing to rewrite it")
    lines[0] = f"#!/bin/bash{flags}"
    wrapped = f"{store_path}/bin/.ah-wrapped"
    exec_lines = [i for i, line in enumerate(lines) if line.lstrip().startswith("exec ") and f'"{wrapped}"' in line]
    if len(exec_lines) != 1:
        raise FleetSignError(f"bin/ah does not exec \"{wrapped}\" exactly once; refusing to guess")
    lines[exec_lines[0]] = lines[exec_lines[0]].replace(f'"{wrapped}"', f'"{FLEET_CLI_ROOT}/{names.revision}/bin/.ah-wrapped"')
    default_lines = [i for i, line in enumerate(lines) if "AH_SANDBOX_TOOLS_DIR=${AH_SANDBOX_TOOLS_DIR-" in line]
    if len(default_lines) != 1:
        raise FleetSignError("bin/ah does not set the AH_SANDBOX_TOOLS_DIR default exactly once")
    lines[default_lines[0]] = f"export AH_SANDBOX_TOOLS_DIR=${{AH_SANDBOX_TOOLS_DIR-'{sandbox_tools}'}}"
    result = "\n".join(lines) + "\n"
    if "/nix/store" in result:
        leftover = next(line for line in result.splitlines() if "/nix/store" in line)
        raise FleetSignError(f"bin/ah still names the Nix store after the rewrite: {leftover}")
    return result


def is_macho(path: Path) -> bool:
    if not path.is_file() or path.is_symlink():
        return False
    with path.open("rb") as handle:
        return handle.read(4) in MACHO_MAGICS


def identifier_for(name: str) -> str:
    """`com.agentharbor.<name>`, as scripts/sign-macos-cli.sh names them (.ah-wrapped -> ah)."""
    name = name[1:] if name.startswith(".") else name
    name = name[: -len("-wrapped")] if name.endswith("-wrapped") else name
    return IDENTIFIER_PREFIX + name


def ah_signing_order(ah_dir: Path) -> list[tuple[Path, str | None]]:
    """Inside out: every Mach-O outside bin/ (the libraries of lib/) first,
    then the executables of bin/.

    Each executable gets its fixed identifier (item 5, and the designated
    requirement the Keychain records); a library keeps rcodesign's default.
    Every Mach-O of the directory is signed, because verification requires
    APPLE_TEAM_ID on each one.
    """
    bin_dir = ah_dir / "bin"
    order: list[tuple[Path, str | None]] = [(p, None) for p in macho_files(ah_dir) if p.parent != bin_dir]
    order += [(p, identifier_for(p.name)) for p in sorted(bin_dir.iterdir()) if is_macho(p)]
    if not any(p.name == ".ah-wrapped" for p, _ in order):
        raise FleetSignError(f"{ah_dir}/bin/.ah-wrapped is missing or not a Mach-O file")
    return order


def stage_ah(source: Path, out_dir: Path, names: Names) -> Path:
    """Copy `ah-release` out of the store into `<out>/ah-<rev12>-arm64/` and relocate it."""
    store_path = str(source.resolve())
    dest = out_dir / names.ah_dir
    if dest.exists():
        raise FleetSignError(f"{dest} already exists")
    shutil.copytree(store_path, dest, symlinks=False)
    for path in [dest, *dest.rglob("*")]:
        if not path.is_symlink():
            path.chmod(path.stat().st_mode | 0o200)
    wrapper = dest / "bin" / "ah"
    wrapper.write_text(relocate_ah_wrapper(wrapper.read_text(), store_path, names))
    run(["bash", str(SCRIPTS / "bundle-macos-dylib-closure.sh"), str(dest / "bin"), "--lib-subpath", "../lib"])
    return dest


def rcodesign_with_retry(argv: Sequence[str], attempts: int = 4, delay: int = 10) -> None:
    """Retry a signing pass: Apple's timestamp server fails transiently (release.yml's sign_with_retry)."""
    for attempt in range(1, attempts + 1):
        if run(argv, check=False).returncode == 0:
            return
        if attempt == attempts:
            raise FleetSignError(f"signing failed after {attempts} attempts")
        print(f"signing failed (attempt {attempt}); retrying in {delay}s", flush=True)
        time.sleep(delay)
        delay *= 2


def sign_ah(ah_dir: Path, pem: Path) -> None:
    for path, identifier in ah_signing_order(ah_dir):
        argv = ["rcodesign", "sign", "--pem-source", str(pem), "--for-notarization"]
        if identifier:
            argv += ["--binary-identifier", identifier]
        rcodesign_with_retry([*argv, str(path)])


# --- the app -----------------------------------------------------------------


def missing_components(app: Path) -> list[str]:
    """PKG-AREQ8 items 1 and 9: what the fleet bundle must carry, and lacks."""
    return [f"{what} ({rel})" for rel, what in REQUIRED_COMPONENTS if not (app / rel).exists()]


def app_entitlement_args(source_root: Path) -> list[str]:
    """The rcodesign entitlement arguments for the app (§ Nix-Built macOS App, "Signing" step 3)."""

    for rel in (MAIN_ENTITLEMENTS, INHERIT_ENTITLEMENTS, LOGIN_ITEM_ENTITLEMENTS, EXTENSION_ENTITLEMENTS, CLAUDE_CODE_ENTITLEMENTS):
        if not (source_root / rel).is_file():
            raise FleetSignError(f"entitlements file missing at the pinned revision: {rel}")

    def scoped(rel: str, entitlements: str) -> str:
        return f"--entitlements-xml-file={rel}:{source_root / entitlements}"

    args = [f"--entitlements-xml-file={source_root / MAIN_ENTITLEMENTS}"]
    args += [
        scoped(f"Contents/Frameworks/{PRODUCT_NAME} Helper{suffix}.app", INHERIT_ENTITLEMENTS)
        for suffix in HELPER_SUFFIXES
    ]
    args.append(scoped(LOGIN_ITEM_REL, LOGIN_ITEM_ENTITLEMENTS))
    args.append(scoped(EXTENSION_REL, EXTENSION_ENTITLEMENTS))
    args.append(scoped(CLAUDE_CODE_REL, CLAUDE_CODE_ENTITLEMENTS))
    return args


def same_build_record(names: Names, signed_wrapped: Path) -> str:
    """Item 5: the record naming the installed path and the signed file's cdhash."""
    assemble = _load_assemble()
    cdhash = assemble.macho_cdhash(signed_wrapped).hex()
    return assemble.same_build_cli_record_text(names.same_build_executable, cdhash)


def prepare_app(
    source_app: Path,
    out_dir: Path,
    names: Names,
    ai_agents: Path,
    profile_app: Path,
    profile_extension: Path,
    signed_ah_dir: Path,
) -> Path:
    app = out_dir / APP_NAME
    if app.exists():
        raise FleetSignError(f"{app} already exists")
    # Step 1 of "Signing": a writable copy of the store output.
    run(["/usr/bin/ditto", str(source_app), str(app)])
    run(["chmod", "-R", "u+w", str(app)])
    cli = app / CLI_REL
    # PKG-AREQ8 item 9 (A5): the agents the DMG ships, staged as
    # `just build-ai-agents-darwin` stages them.
    run(["bash", str(SCRIPTS / "stage-macos-ai-agents.sh"), str(ai_agents), str(cli)])
    run(["bash", str(SCRIPTS / "fix-macos-nix-refs.sh"), *(str(cli / a) for a in AI_AGENTS), str(app / CLAUDE_CODE_REL)])
    shutil.copyfile(profile_app, app / "Contents/embedded.provisionprofile")
    shutil.copyfile(profile_extension, app / EXTENSION_REL / "Contents/embedded.provisionprofile")
    # Written before sign-app seals the resources (item 5).
    record = cli / "same-build-cli"
    record.unlink(missing_ok=True)
    record.write_text(same_build_record(names, signed_ah_dir / "bin" / ".ah-wrapped"))
    missing = missing_components(app)
    if missing:
        raise FleetSignError("the fleet bundle lacks " + "; ".join(missing))
    return app


def sign_app(app: Path, pem: Path, source_root: Path) -> None:
    rcodesign_with_retry(
        ["rcodesign", "sign", "--pem-source", str(pem), "--for-notarization", *app_entitlement_args(source_root), str(app)]
    )


# --- notarization ------------------------------------------------------------


def notary_outcome(output: str) -> tuple[str, str]:
    """(submission id, status) from `notarytool submit --output-format json`.

    `notarytool submit --wait` can exit zero for a submission Apple marked
    Invalid, so the status is read, not the exit code.
    """
    try:
        data = json.loads(output)
    except json.JSONDecodeError as error:
        raise FleetSignError(f"notarytool printed no JSON: {output.strip()[:200]!r}") from error
    return str(data.get("id", "")), str(data.get("status", ""))


def notarize(zip_path: Path, key: Path, key_id: str, issuer: str) -> None:
    auth = ["--key", str(key), "--key-id", key_id, "--issuer", issuer]
    result = run(
        ["/usr/bin/xcrun", "notarytool", "submit", str(zip_path), *auth, "--wait", "--timeout", "20m", "--output-format", "json"],
        check=False,
        capture=True,
    )
    print(result.stdout)
    submission, status = notary_outcome(result.stdout)
    if status != "Accepted":
        if submission:
            run(["/usr/bin/xcrun", "notarytool", "log", submission, *auth], check=False)
        raise FleetSignError(f"notarization of {zip_path.name} ended {status or 'without a status'} (submission {submission or '?'})")


# --- verification ------------------------------------------------------------


def codesign_field(details: str, field: str) -> str | None:
    """A `Field=value` line of `codesign -dvvv` output."""
    for line in details.splitlines():
        if line.startswith(field + "="):
            return line.split("=", 1)[1].strip()
    return None


def record_cdhash(record_text: str) -> str | None:
    for line in record_text.splitlines():
        if line.startswith("cdhash="):
            return line.split("=", 1)[1].strip()
    return None


def macho_files(root: Path) -> list[Path]:
    return sorted(p for p in root.rglob("*") if is_macho(p))


def verify(app: Path, ah_dir: Path, names: Names, team: str) -> None:
    """Item 6's checks before upload; every failure is collected, then raised."""
    failures: list[str] = []

    def describe(path: Path) -> str:
        return run(["/usr/bin/codesign", "-dvvv", str(path)], check=False, capture=True).stderr

    for argv in (
        ["/usr/bin/codesign", "--verify", "--deep", "--strict", "--verbose=2", str(app)],
        ["/usr/sbin/spctl", "--assess", "--type", "execute", "--verbose=4", str(app)],
        ["/usr/bin/xcrun", "stapler", "validate", str(app)],
    ):
        if run(argv, check=False).returncode != 0:
            failures.append(f"{' '.join(argv[:2])} rejects {app.name}")
    # The release's verifier as well: entitlements, the extension, the CLI
    # payload's hardened runtime, the profiles and one signing identity.
    if run(["bash", str(SCRIPTS / "verify-macos-signing.sh"), str(app)], check=False).returncode != 0:
        failures.append("scripts/verify-macos-signing.sh rejects the app")
    # The bundled claude-code-acp runs from the signed app: the RunAsNode fuse
    # is off, and the adapter runs on the node on PATH (until ah-node, AHE-M3)
    # and runs the bundled Claude Code (specs/Packaging.md PKG-AREQ11).
    if run(["bash", str(SCRIPTS / "check-macos-claude-code-acp.sh"), str(app)], check=False).returncode != 0:
        failures.append("scripts/check-macos-claude-code-acp.sh rejects the app's claude-code-acp")
    with (app / "Contents/Info.plist").open("rb") as handle:
        revision = plistlib.load(handle).get("AgentHarborSourceRevision")
    if revision != names.revision:
        failures.append(f"AgentHarborSourceRevision is {revision!r}, not {names.revision}")
    for path in [*macho_files(app), *macho_files(ah_dir)]:
        found = codesign_field(describe(path), "TeamIdentifier")
        if found != team:
            failures.append(f"{path} is signed by team {found!r}, not APPLE_TEAM_ID")
    wrapped = ah_dir / "bin" / ".ah-wrapped"
    signed = (codesign_field(describe(wrapped), "CDHash") or "").lower()
    recorded = record_cdhash((app / CLI_REL / "same-build-cli").read_text())
    if not signed or signed != recorded:
        failures.append(f"the same-build record's cdhash {recorded!r} is not the signed bin/.ah-wrapped's {signed!r}")
    missing = missing_components(app)
    if missing:
        failures.append("the bundle lacks " + "; ".join(missing))
    if failures:
        raise FleetSignError("verification failed:\n  " + "\n  ".join(failures))


# --- checksums and summary ---------------------------------------------------


def sha256_of(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sums_text(directory: Path, files: Sequence[str]) -> str:
    """`shasum -a 256` output for `files` in `directory`."""
    return "".join(f"{sha256_of(directory / name)}  {name}\n" for name in files)


def parse_sums(text: str) -> dict[str, str]:
    sums: dict[str, str] = {}
    for line in text.splitlines():
        match = re.fullmatch(r"([0-9a-f]{64}) [ *](.+)", line.strip())
        if not match:
            raise FleetSignError(f"not a SHA256SUMS line: {line!r}")
        sums[match.group(2)] = match.group(1)
    return sums


def check_sums(directory: Path, names: Names) -> dict[str, str]:
    """The zips in `directory` against its SHA256SUMS; returns the hashes."""
    sums = parse_sums((directory / SUMS_NAME).read_text())
    for name in (names.app_zip, names.ah_zip):
        if name not in sums:
            raise FleetSignError(f"SHA256SUMS lists no {name}")
        actual = sha256_of(directory / name)
        if actual != sums[name]:
            raise FleetSignError(f"{name} has SHA-256 {actual}, SHA256SUMS says {sums[name]}")
    return sums


def summary(names: Names, sums: dict[str, str], signed: bool, store: str) -> str:
    """Item 8: the three values the pin records, and what the run did."""
    lines = [f"## Fleet signing of `{names.revision}`", ""]
    if signed:
        lines += [
            "**Signed anew.** Signing does not reproduce bytes (secure timestamps, notarization tickets), so these "
            "hashes differ from any earlier signing of this revision: the hashes changed, and the pin must be "
            "re-recorded with the values below.",
            "",
        ]
    else:
        lines += ["All three objects were already in the fleet store; nothing was signed. They were re-verified.", ""]
    if store != "configured":
        lines += [
            "**Not published:** the fleet store's write key (FLEET_S3_ACCESS_KEY_ID, FLEET_S3_SECRET_ACCESS_KEY) "
            "is not configured, so nothing was uploaded to the fleet store.",
            "",
        ]
    lines += [
        "Pin record (PKG-AREQ9 item 8):",
        "",
        "```toml",
        f'revision = "{names.revision}"',
        f'app_zip_sha256 = "{sums[names.app_zip]}"',
        f'ah_zip_sha256 = "{sums[names.ah_zip]}"',
        "```",
        "",
        f"Store: `s3://{STORE_BUCKET}/{names.prefix}` at {STORE_ENDPOINT}",
        "",
    ]
    return "\n".join(lines)


# --- CLI ---------------------------------------------------------------------


def _github_output(pairs: dict[str, str]) -> None:
    path = os.environ.get("GITHUB_OUTPUT")
    text = "".join(f"{k}={v}\n" for k, v in pairs.items())
    if path:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(text)
    print(text, end="")


def _append(path: str | None, text: str) -> None:
    if path and text:
        with open(path, "a", encoding="utf-8") as handle:
            handle.write(text)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = parser.add_subparsers(dest="command", required=True)

    p = sub.add_parser("check-revision")
    p.add_argument("revision")

    p = sub.add_parser("check-on-branch")
    p.add_argument("--revision", required=True)
    p.add_argument("--repository", required=True, help="clone URL of this repository")
    p.add_argument("--branch", default=SIGNABLE_BRANCH)
    p.add_argument("--token-env", default="FLEET_GIT_TOKEN", help="variable holding a read token; unset or empty: none")
    p.add_argument("--work-root", type=Path, default=os.environ.get("RUNNER_TEMP") or None)

    p = sub.add_parser("store-plan")
    p.add_argument("--revision", required=True)
    p.add_argument("--listing", help="file with the object names under macos/<revision>/; omit when the store is not configured")

    p = sub.add_parser("check-identity")
    p.add_argument("--find-identity-output", required=True, type=Path)
    p.add_argument("--expected-env", default="PROD_MACOS_SIGNING_IDENTITY")

    p = sub.add_parser("profile-expiry")
    p.add_argument("--profile", action="append", required=True, metavar="LABEL=PATH")
    p.add_argument("--now", help="ISO 8601 time to evaluate at (tests); default: now")
    p.add_argument("--summary", default=os.environ.get("GITHUB_STEP_SUMMARY"))

    p = sub.add_parser("dev-profile-device-gate")
    p.add_argument("--profile", required=True, type=Path, help="the development provisioning profile")
    p.add_argument("--udid", required=True, help="the target Mac's provisioning UDID")
    p.add_argument("--last-ci-signed", required=True, help="the last CI-signed app, named in a refusal")

    p = sub.add_parser("stage-ah")
    p.add_argument("--revision", required=True)
    p.add_argument("--source", required=True, type=Path)
    p.add_argument("--out", required=True, type=Path)

    p = sub.add_parser("sign-ah")
    p.add_argument("--dir", required=True, type=Path)
    p.add_argument("--pem", required=True, type=Path)

    p = sub.add_parser("prepare-app")
    p.add_argument("--revision", required=True)
    p.add_argument("--source", required=True, type=Path, help="the store's Agent Harbor.app")
    p.add_argument("--out", required=True, type=Path)
    p.add_argument("--ai-agents", required=True, type=Path)
    p.add_argument("--profile-app", required=True, type=Path)
    p.add_argument("--profile-extension", required=True, type=Path)
    p.add_argument("--ah-dir", required=True, type=Path)

    p = sub.add_parser("sign-app")
    p.add_argument("--app", required=True, type=Path)
    p.add_argument("--pem", required=True, type=Path)
    p.add_argument("--source-root", required=True, type=Path)

    p = sub.add_parser("zip")
    p.add_argument("source", type=Path)
    p.add_argument("zip", type=Path)

    p = sub.add_parser("notarize")
    p.add_argument("zip", type=Path)
    p.add_argument("--key", required=True, type=Path)
    p.add_argument("--key-id-env", default="NOTARY_API_KEY_ID")
    p.add_argument("--issuer-env", default="NOTARY_API_ISSUER_ID")

    p = sub.add_parser("verify")
    p.add_argument("--revision", required=True)
    p.add_argument("--app", required=True, type=Path)
    p.add_argument("--ah-dir", required=True, type=Path)
    p.add_argument("--team-env", default="APPLE_TEAM_ID")

    p = sub.add_parser("sha256sums")
    p.add_argument("--revision", required=True)
    p.add_argument("--dir", required=True, type=Path)
    p.add_argument("--check", action="store_true", help="check the zips against an existing SHA256SUMS")

    p = sub.add_parser("summary")
    p.add_argument("--revision", required=True)
    p.add_argument("--dir", required=True, type=Path)
    p.add_argument("--signed", choices=("true", "false"), required=True)
    p.add_argument("--store", choices=("configured", "unconfigured"), required=True)
    p.add_argument("--output", default=os.environ.get("GITHUB_STEP_SUMMARY"))

    args = parser.parse_args(argv)
    try:
        return _dispatch(args)
    except FleetSignError as error:
        for line in str(error).splitlines() or [""]:
            print(f"::error::{line}", file=sys.stderr)
        return 1


def _env(name: str) -> str:
    value = os.environ.get(name, "")
    if not value:
        raise FleetSignError(f"{name} is not set")
    return value


def _dispatch(args: argparse.Namespace) -> int:
    command = args.command
    if command == "check-revision":
        check_revision(args.revision)
        return 0
    if command == "check-on-branch":
        tip = check_on_branch(args.revision, args.repository, args.branch, os.environ.get(args.token_env) or None, args.work_root)
        print(f"{args.revision} is on {args.branch} (tip {tip})")
        return 0
    if command == "dev-profile-device-gate":
        # The UDID first: a malformed one is refused before any file is read.
        check_udid(args.udid)
        name = check_profile_device(read_profile(args.profile), args.udid, args.last_ci_signed)
        print(f"{args.udid} is listed in the development profile {name!r}")
        return 0
    if command in {"check-identity", "profile-expiry", "zip", "notarize"}:
        names = None
    else:
        names = Names(check_revision(args.revision)) if hasattr(args, "revision") else None

    if command == "store-plan":
        listing = None if args.listing is None else Path(args.listing).read_text().splitlines()
        plan = store_plan(names, listing)
        _github_output({"action": plan.action, "store": plan.store, "present": " ".join(plan.present)})
        if plan.store == "unconfigured":
            print(
                "::warning title=Fleet store not configured::FLEET_S3_ACCESS_KEY_ID / FLEET_S3_SECRET_ACCESS_KEY are "
                "not set; the run signs, and its upload step will fail (BPP-M4 (h) mints the key)"
            )
        return 0
    if command == "check-identity":
        name = check_identity(args.find_identity_output.read_text(), _env(args.expected_env))
        print(f"Signing identity: {name}")
        return 0
    if command == "profile-expiry":
        now = dt.datetime.fromisoformat(args.now) if args.now else dt.datetime.now(dt.timezone.utc)
        if now.tzinfo is None:
            now = now.replace(tzinfo=dt.timezone.utc)
        statuses = []
        for item in args.profile:
            label, _, path = item.partition("=")
            if not path:
                raise FleetSignError(f"--profile takes LABEL=PATH, got {item!r}")
            if not Path(path).is_file() or Path(path).stat().st_size == 0:
                raise FleetSignError(f"the {label} provisioning profile is missing ({path}); a fleet app needs it")
            statuses.append(profile_status(label, read_profile(Path(path)), now))
        annotations, section, refusals = profile_report(statuses)
        for line in annotations:
            print(line)
        _append(args.summary, section)
        if refusals:
            raise FleetSignError("\n".join(refusals))
        return 0
    if command == "stage-ah":
        print(stage_ah(args.source, args.out, names))
        return 0
    if command == "sign-ah":
        sign_ah(args.dir, args.pem)
        return 0
    if command == "prepare-app":
        prepare_app(args.source, args.out, names, args.ai_agents, args.profile_app, args.profile_extension, args.ah_dir)
        return 0
    if command == "sign-app":
        sign_app(args.app, args.pem, args.source_root)
        return 0
    if command == "zip":
        args.zip.unlink(missing_ok=True)
        run(["/usr/bin/ditto", "-c", "-k", "--keepParent", str(args.source), str(args.zip)])
        return 0
    if command == "notarize":
        notarize(args.zip, args.key, _env(args.key_id_env), _env(args.issuer_env))
        return 0
    if command == "verify":
        verify(args.app, args.ah_dir, names, _env(args.team_env))
        return 0
    if command == "sha256sums":
        if args.check:
            sums = check_sums(args.dir, names)
        else:
            (args.dir / SUMS_NAME).write_text(sums_text(args.dir, names.files[:2]))
            sums = parse_sums((args.dir / SUMS_NAME).read_text())
        for name, digest in sums.items():
            print(f"{digest}  {name}")
        return 0
    if command == "summary":
        sums = check_sums(args.dir, names)
        text = summary(names, sums, args.signed == "true", args.store)
        print(text)
        _append(args.output, text)
        return 0
    raise FleetSignError(f"unknown command {command}")


if __name__ == "__main__":
    sys.exit(main())
