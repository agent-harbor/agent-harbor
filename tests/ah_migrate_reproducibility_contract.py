#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Strict source and workflow contract for the ah-migrate Nix rebuild gate."""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
from typing import Callable

import yaml


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "test-ah-migrate-reproducibility.sh"
WORKFLOW = ROOT / ".github" / "workflows" / "nix-ci.yml"
JUSTFILE = ROOT / "Justfile"
FLAKE_LOCK = ROOT / "flake.lock"
FLAKE_NIX = ROOT / "flake.nix"
PACKAGES_NIX = ROOT / "nix" / "packages.nix"
LEGACY_BRIDGE_NIX = ROOT / "nix" / "legacy-signed-context-bridge.nix"
OT8_MILESTONE = ROOT / "milestones" / "Org-Team.milestones.org"
PLATFORM = ROOT / "platform"

INSTALLABLE = ".#packages.x86_64-linux.ah-migrate"
PLATFORM_REV = "14112e585887fcb08c76d128ace1bcee12a15de2"
PLATFORM_NAR = "sha256-oGbMI1vOJBLNeGAaMdGwxfJJsc/7OoQEj5Qedd0tQrQ="
PLATFORM_LAST_MODIFIED = 1794149598
LEGACY_PLATFORM_REV = "3536c2efdbb97a6530ec2e6a2b127303c17a6bd3"
LEGACY_PLATFORM_NAR = "sha256-cMs5n0svhlkUqsGtDAm3tE7HjgKtTetQ7bjVQ7UQK6s="
LEGACY_PLATFORM_LAST_MODIFIED = 1784621798
SQLX_REV = "9227e4d9665a4975121b578a5ed4cb981a1e2c04"
SQLX_SOURCE = (
    "git+https://github.com/agent-harbor/sqlx?"
    f"branch=v0.8.0-numidle-fix-3645#{SQLX_REV}"
)
SQLX_FOD = "sha256-DmsUTGfKKF4rSQEJwfGQriKRT+0Lh8vlS6w/hGBJlcM="


class ContractError(AssertionError):
    """Raised when the gate no longer proves the required contract."""


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ContractError(message)


def require_count(text: str, fragment: str, count: int, context: str) -> None:
    actual = text.count(fragment)
    require(
        actual == count,
        f"{context}: expected {count} occurrence(s) of {fragment!r}, got {actual}",
    )


def require_order(text: str, fragments: tuple[str, ...], context: str) -> None:
    position = -1
    for fragment in fragments:
        next_position = text.find(fragment, position + 1)
        require(next_position >= 0, f"{context}: missing {fragment!r}")
        require(next_position > position, f"{context}: reordered {fragment!r}")
        position = next_position


def assignment_command(text: str, variable: str) -> str:
    start_marker = f'{variable}="' + "$("
    start = text.find(start_marker)
    require(start >= 0, f"script: missing {variable} command assignment")
    end = text.find('\n  )"', start)
    require(end >= 0, f"script: unterminated {variable} command assignment")
    return text[start:end + len('\n  )"')]


def validate_script(text: str) -> None:
    require_count(
        text,
        'local installable=".#packages.x86_64-linux.ah-migrate"',
        1,
        "script",
    )
    require_count(
        text,
        'log_path="$(mktemp "${log_dir}/run.XXXXXX.log")"',
        1,
        "script unique log",
    )
    require_count(
        text,
        'current_system="$(command nix eval --impure --raw --expr builtins.currentSystem)"',
        1,
        "script system check",
    )
    require_count(
        text,
        'if [[ "$current_system" != "x86_64-linux" ]]; then',
        1,
        "script system check",
    )

    # The private input is accepted only when its complete Git identity is
    # locked and the authenticated checkout is that exact, clean tree.
    require_order(
        text,
        (
            '.type == "github"',
            '.owner == "agent-harbor"',
            '.repo == "platform"',
            '(.rev | type == "string" and length == 40)',
            '(.narHash | type == "string" and startswith("sha256-"))',
            'git -C "$repo_root" rev-parse HEAD:platform',
            '"$platform_gitlink" != "$platform_head"',
            'git -C "$platform_dir" rev-parse HEAD',
            '!= "$platform_head"',
            'git -C "$platform_dir" status --porcelain --untracked-files=normal',
            '"git+file:${platform_dir}?rev=${platform_head}&shallow=1"',
            "flake metadata --json . \"${platform_override[@]}\"",
            ".locks.nodes.platform.locked.shallow",
            '!= "true"',
            ".locks.nodes.platform.locked.narHash",
            '!= "$platform_override_nar_hash"',
        ),
        "script platform identity",
    )

    initial = assignment_command(text, "initial_path")
    require_count(
        initial,
        "build --accept-flake-config --no-link --print-out-paths",
        1,
        "initial build",
    )
    require_count(
        initial, '"$installable" "${platform_override[@]}"', 1, "initial build"
    )
    require(
        "--rebuild" not in initial,
        "initial build must establish the baseline without --rebuild",
    )

    rebuilt = assignment_command(text, "rebuilt_path")
    require_count(
        rebuilt,
        "build --accept-flake-config --no-link --print-out-paths --rebuild --keep-failed",
        1,
        "independent rebuild",
    )
    require_count(
        rebuilt,
        '"$installable" "${platform_override[@]}"',
        1,
        "independent rebuild",
    )
    require_order(
        rebuilt,
        (
            "build --accept-flake-config --no-link --print-out-paths",
            "--rebuild",
            "--keep-failed",
            '"$installable"',
            '"${platform_override[@]}"',
        ),
        "independent rebuild",
    )

    # Keep path-info and `nix hash path` independent. Both initial and rebuilt
    # records must be complete, and every identity dimension must compare.
    require_count(
        text,
        'independently_hashed_nar="$(command nix hash path --sri "$initial_path")"',
        1,
        "initial NAR",
    )
    require_count(
        text,
        'independently_hashed_nar="$(command nix hash path --sri "$rebuilt_path")"',
        1,
        "rebuilt NAR",
    )
    require_count(
        text,
        'if [[ "$independently_hashed_nar" != "$initial_nar_hash" ]]; then',
        1,
        "initial NAR",
    )
    require_count(
        text,
        'if [[ "$independently_hashed_nar" != "$rebuilt_nar_hash" ]]; then',
        1,
        "rebuilt NAR",
    )
    require_count(
        text,
        'if [[ "$rebuilt_path" != "$initial_path" ]]; then',
        1,
        "path equality",
    )
    require_count(
        text,
        'if [[ "$rebuilt_nar_hash" != "$initial_nar_hash" || '
        '"$rebuilt_nar_size" != "$initial_nar_size" ]]; then',
        1,
        "NAR identity equality",
    )
    require_count(text, '"$initial_path" != /nix/store/*', 1, "initial path validation")
    require_count(text, "and length == 1", 1, "path-info record cardinality")
    require_count(text, "and (.[$path].narSize > 0)", 1, "path-info NAR size")
    require_order(
        text,
        (
            'initial_path="$(',
            'initial_metadata="$(read_metadata "$initial_path")"',
            'nix hash path --sri "$initial_path"',
            'rebuilt_path="$(',
            'if [[ "$rebuilt_path" != "$initial_path" ]]; then',
            'rebuilt_metadata="$(read_metadata "$rebuilt_path")"',
            'nix hash path --sri "$rebuilt_path"',
            '"$rebuilt_nar_hash" != "$initial_nar_hash"',
            '"$rebuilt_nar_size" != "$initial_nar_size"',
        ),
        "script proof sequence",
    )


def load_workflow(text: str) -> dict:
    try:
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
    except yaml.YAMLError as error:
        raise ContractError(f"workflow: invalid YAML: {error}") from error
    require(isinstance(workflow, dict), "workflow: root must be a mapping")
    return workflow


def named_step(steps: list[dict], name: str) -> tuple[int, dict]:
    matches = [
        (index, step)
        for index, step in enumerate(steps)
        if isinstance(step, dict) and step.get("name") == name
    ]
    require(len(matches) == 1, f"workflow: expected exactly one {name!r} step")
    return matches[0]


def validate_workflow(text: str) -> None:
    workflow = load_workflow(text)
    triggers = workflow.get("on")
    require(isinstance(triggers, dict), "workflow: on must be a mapping")
    pull_request = triggers.get("pull_request")
    require(isinstance(pull_request, dict), "workflow: pull_request must be a mapping")
    branches = pull_request.get("branches")
    # `dev` is the mainline; no CI runs on `agents`
    # (tests/agents_branch_ci_contract.py).
    require(
        branches == ["dev"],
        "workflow: Nix pull-request gate must target exactly the dev mainline",
    )
    # Build devshell / Build package are required checks on `dev`, which merges
    # through a merge queue: the workflow must report on merge_group commits.
    merge_group = triggers.get("merge_group")
    require(
        merge_group == {"types": ["checks_requested"]},
        "workflow: Nix gate must run on merge_group checks_requested",
    )

    jobs = workflow.get("jobs")
    require(isinstance(jobs, dict), "workflow: jobs must be a mapping")
    job = jobs.get("build-package")
    require(isinstance(job, dict), "workflow: build-package job is required")
    steps = job.get("steps")
    require(isinstance(steps, list), "workflow: build-package steps must be a list")

    gate_index, gate = named_step(steps, "Verify ah-migrate reproducibility")
    require(
        gate.get("if") == "matrix.system == 'x86_64-linux'",
        "workflow: reproducibility gate must run only on x86_64-linux",
    )
    require(
        gate.get("run") == "just test-ah-migrate-reproducibility",
        "workflow: reproducibility step must run the complete Just gate",
    )
    require(
        gate.get("env") == {"AH_PLATFORM_DIR": "${{ github.workspace }}/platform"},
        "workflow: gate must bind the authenticated platform checkout",
    )

    upload_index, upload = named_step(steps, "Upload ah-migrate reproducibility log")
    require(
        upload_index == gate_index + 1,
        "workflow: log upload must immediately follow the gate",
    )
    require(
        upload.get("if") == "always() && matrix.system == 'x86_64-linux'",
        "workflow: the x86_64-linux log must upload even when the gate fails",
    )
    require(
        upload.get("uses") == "actions/upload-artifact@v4",
        "workflow: log upload action changed unexpectedly",
    )
    upload_with = upload.get("with")
    require(isinstance(upload_with, dict), "workflow: upload step needs inputs")
    require(
        upload_with.get("name") == "ah-migrate-reproducibility-${{ matrix.system }}",
        "workflow: artifact identity must include the system",
    )
    require(
        upload_with.get("path") == "test-logs/ah-migrate-reproducibility/*.log",
        "workflow: upload must retain every unique gate log",
    )
    require(
        upload_with.get("if-no-files-found") == "error",
        "workflow: missing gate logs must fail",
    )

    all_gate_invocations = sum(
        1
        for candidate_job in jobs.values()
        if isinstance(candidate_job, dict)
        for step in candidate_job.get("steps", [])
        if isinstance(step, dict)
        and step.get("run") == "just test-ah-migrate-reproducibility"
    )
    require(
        all_gate_invocations == 1,
        "workflow: expected one authoritative gate invocation",
    )


def validate_justfile(text: str) -> None:
    require_order(
        text,
        (
            "test-ah-migrate-reproducibility:",
            'bash "{{root-dir}}/tests/ah-migrate-reproducibility-contract-test"',
            'bash "{{root-dir}}/scripts/test-ah-migrate-reproducibility.sh"',
        ),
        "Just gate wiring",
    )
    require_count(text, "test-ah-migrate-reproducibility:", 1, "Just gate wiring")
    require_count(
        text,
        'test-ah-migrate-reproducibility-contract:\n'
        '    @bash "{{root-dir}}/tests/ah-migrate-reproducibility-contract-test"\n',
        1,
        "standalone Just contract wiring",
    )


def git_output(*args: str) -> str:
    return subprocess.run(
        ["git", *args],
        cwd=ROOT,
        check=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ).stdout.strip()


def validate_shallow_checkout() -> None:
    """Exercise Nix against the same depth-one Git shape used by Actions."""

    with tempfile.TemporaryDirectory(prefix="ah-platform-shallow-contract-") as temp:
        fixture = Path(temp) / "platform"
        subprocess.run(
            [
                "git",
                "-c",
                "advice.detachedHead=false",
                "clone",
                "--quiet",
                "--depth",
                "1",
                "--no-local",
                f"file://{PLATFORM}",
                str(fixture),
            ],
            cwd=ROOT,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        require(
            git_output("-C", str(fixture), "rev-parse", "--is-shallow-repository")
            == "true",
            "shallow fixture: clone is not genuinely shallow",
        )
        require(
            git_output("-C", str(fixture), "rev-parse", "HEAD") == PLATFORM_REV,
            "shallow fixture: clone does not contain the reviewed platform revision",
        )
        require(
            git_output(
                "-C",
                str(fixture),
                "status",
                "--porcelain",
                "--untracked-files=normal",
            )
            == "",
            "shallow fixture: clone is dirty",
        )

        credential_free_env = os.environ.copy()
        for name in (
            "AWS_ACCESS_KEY_ID",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_SESSION_TOKEN",
            "AWS_PROFILE",
            "ATTIC_TOKEN",
            "CACHIX_AUTH_TOKEN",
            "GITHUB_TOKEN",
            "GH_TOKEN",
        ):
            credential_free_env.pop(name, None)

        base_command = [
            "nix",
            "--extra-experimental-features",
            "nix-command flakes",
            "flake",
            "metadata",
            "--json",
            ".",
            "--override-input",
            "platform",
        ]
        undeclared = subprocess.run(
            [
                *base_command,
                f"git+file:{fixture}?rev={PLATFORM_REV}",
            ],
            cwd=ROOT,
            check=False,
            env=credential_free_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        # An undeclared shallow repository must be refused; that refusal is why
        # the gate declares `&shallow=1`. Nix <= 2.31 refuses it by policy
        # ("... shallow repositories are only allowed when `shallow = true;`").
        # Nix 2.35 (what setup-nix installs on the Ubuntu ephemeral runners)
        # dropped that policy from libfetchers/git.cc, but the undeclared input
        # still fails, now because a shallow clone cannot provide `revCount`
        # ("... is a shallow Git repository, so 'revCount' is not available").
        # Either wording is the same refusal; anything else, including success,
        # fails this contract.
        nix_version = subprocess.run(
            ["nix", "--version"],
            cwd=ROOT,
            check=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        ).stdout
        refusal_reasons = (
            "shallow repositories are only allowed",
            "so 'revCount' is not available",
        )
        require(
            undeclared.returncode != 0
            and "is a shallow Git repository" in undeclared.stderr
            and any(reason in undeclared.stderr for reason in refusal_reasons),
            "shallow fixture: undeclared input did not fail for shallow-repository policy "
            f"(nix: {nix_version.strip()!r}, exit {undeclared.returncode})",
        )

        declared = subprocess.run(
            [
                *base_command,
                f"git+file:{fixture}?rev={PLATFORM_REV}&shallow=1",
            ],
            cwd=ROOT,
            check=True,
            env=credential_free_env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        metadata = json.loads(declared.stdout)
        locked = metadata["locks"]["nodes"]["platform"]["locked"]
        require(
            locked.get("shallow") is True,
            "shallow fixture: normalized Nix input is not marked shallow",
        )
        require(
            locked.get("rev") == PLATFORM_REV,
            "shallow fixture: normalized Nix revision changed",
        )
        require(
            locked.get("narHash") == PLATFORM_NAR,
            "shallow fixture: normalized NAR differs from the reviewed input",
        )


def validate_release_source_identity(
    lock_text: str,
    flake_nix: str,
    legacy_bridge_nix: str,
    ot8_milestone: str,
    *,
    gitlink_rev: str,
    checkout_rev: str,
    checkout_status: str,
) -> None:
    """Bind the current release input to Git, review, and immutable Nix metadata."""

    try:
        lock = json.loads(lock_text)
    except (json.JSONDecodeError, TypeError) as error:
        raise ContractError(f"source identity: invalid flake.lock: {error}") from error

    platform_lock = lock["nodes"]["platform"]["locked"]
    require(
        platform_lock
        == {
            "lastModified": PLATFORM_LAST_MODIFIED,
            "narHash": PLATFORM_NAR,
            "owner": "agent-harbor",
            "repo": "platform",
            "rev": PLATFORM_REV,
            "type": "github",
        },
        "source identity: platform flake lock is not the reviewed immutable input",
    )
    require(
        lock["nodes"]["platform"]["original"]
        == {
            "owner": "agent-harbor",
            "ref": "dev",
            "repo": "platform",
            "type": "github",
        },
        "source identity: platform flake input origin changed unexpectedly",
    )
    require(
        gitlink_rev == PLATFORM_REV,
        "source identity: superproject platform gitlink is not the reviewed OT8 revision",
    )
    require(
        checkout_rev == gitlink_rev,
        "source identity: platform checkout does not match the superproject gitlink",
    )
    require(
        checkout_status == "",
        "source identity: platform checkout is dirty",
    )
    require_count(
        ot8_milestone,
        f"reviewed platform commit ={PLATFORM_REV}=.",
        1,
        "source identity: OT8 reviewed platform identity",
    )
    require_count(
        ot8_milestone,
        f"reviewed platform lock NAR ={PLATFORM_NAR}= with lastModified ={PLATFORM_LAST_MODIFIED}=.",
        1,
        "source identity: OT8 reviewed immutable platform metadata",
    )

    # AHPR-M01's already accepted bridge is a separate rollback artifact. A
    # current-release pin bump must never retarget its historical platform.
    legacy_platform_lock = lock["nodes"]["ahpr-legacy-platform"]
    require(
        legacy_platform_lock["locked"]
        == {
            "lastModified": LEGACY_PLATFORM_LAST_MODIFIED,
            "narHash": LEGACY_PLATFORM_NAR,
            "owner": "agent-harbor",
            "repo": "platform",
            "rev": LEGACY_PLATFORM_REV,
            "type": "github",
        },
        "source identity: exact-legacy platform lock moved",
    )
    require(
        legacy_platform_lock["original"]
        == {
            "owner": "agent-harbor",
            "repo": "platform",
            "rev": LEGACY_PLATFORM_REV,
            "type": "github",
        },
        "source identity: exact-legacy platform input origin moved",
    )
    require_count(
        flake_nix,
        f'url = "github:agent-harbor/platform/{LEGACY_PLATFORM_REV}";',
        1,
        "source identity: exact-legacy platform flake source",
    )
    require_count(
        legacy_bridge_nix,
        f'platformRef = "{LEGACY_PLATFORM_REV}";',
        1,
        "source identity: exact-legacy bridge platform ref",
    )


def validate_source_identity() -> None:
    validate_release_source_identity(
        FLAKE_LOCK.read_text(encoding="utf-8"),
        FLAKE_NIX.read_text(encoding="utf-8"),
        LEGACY_BRIDGE_NIX.read_text(encoding="utf-8"),
        OT8_MILESTONE.read_text(encoding="utf-8"),
        gitlink_rev=git_output("rev-parse", "HEAD:platform"),
        checkout_rev=git_output("-C", str(PLATFORM), "rev-parse", "HEAD"),
        checkout_status=git_output(
            "-C",
            str(PLATFORM),
            "status",
            "--porcelain",
            "--untracked-files=normal",
        ),
    )

    product_lock = (ROOT / "Cargo.lock").read_text(encoding="utf-8")
    platform_cargo_lock = (PLATFORM / "Cargo.lock").read_text(encoding="utf-8")
    require_count(
        product_lock, f'source = "{SQLX_SOURCE}"', 1, "product Cargo.lock"
    )
    require_count(
        platform_cargo_lock,
        f'source = "{SQLX_SOURCE}"',
        1,
        "platform Cargo.lock",
    )
    # The hash lives in `gitDeps`, beside the revision it was computed for,
    # and `gitDepHashes` projects it out after checking that revision against
    # Cargo.lock (nix/packages.nix). Reading the pair together is the point: a
    # fixed-output derivation is named by its hash, so a stale hash left behind
    # by a lock bump builds the previous source wherever that path is already
    # in a store or a binary cache, and reports nothing.
    sqlx_entry = re.search(
        r'"sqlx-core-0\.8\.0" = \{\s*rev = "(?P<rev>[0-9a-f]{40})";'
        r'\s*hash = "(?P<hash>[^"]+)";\s*\};',
        PACKAGES_NIX.read_text(encoding="utf-8"),
    )
    require(
        sqlx_entry is not None,
        "Nix SQLx git dependency must declare a revision beside its output hash",
    )
    require(
        sqlx_entry.group("rev") == SQLX_REV,
        "Nix SQLx git dependency revision does not match the locked revision",
    )
    require(
        sqlx_entry.group("hash") == SQLX_FOD,
        "Nix SQLx fixed-output hash changed",
    )


def replace_once(text: str, old: str, new: str) -> str:
    require(text.count(old) == 1, f"mutation fixture expected one occurrence of {old!r}")
    return text.replace(old, new, 1)


def expect_rejected(
    name: str, validator: Callable[[str], None], hostile: str
) -> None:
    try:
        validator(hostile)
    except ContractError:
        return
    raise ContractError(f"mutation {name!r} was incorrectly accepted")


def validate_platform_gitlink_only_advance_regression() -> None:
    """Reject the actual 2daa2e4b1 drift: new Git checkout, old complete lock.

    Keep this previous immutable identity explicit. Deriving the expected
    identity from the lock under test would make an equally stale lock and
    oracle agree, defeating the release-source review boundary.
    """

    previous_lock = json.loads(FLAKE_LOCK.read_text(encoding="utf-8"))
    previous_lock["nodes"]["platform"]["locked"] = {
        "lastModified": 1789531230,
        "narHash": "sha256-9BQtmnG1PZOUPq+VQ0yZdIoiWEZUHwqppHUsHE+O1LM=",
        "owner": "agent-harbor",
        "repo": "platform",
        "rev": "2c915bc5e06dfcdbd0bd65eca83fc806d89ba7b8",
        "type": "github",
    }
    try:
        validate_release_source_identity(
            json.dumps(previous_lock),
            FLAKE_NIX.read_text(encoding="utf-8"),
            LEGACY_BRIDGE_NIX.read_text(encoding="utf-8"),
            OT8_MILESTONE.read_text(encoding="utf-8"),
            gitlink_rev=PLATFORM_REV,
            checkout_rev=PLATFORM_REV,
            checkout_status="",
        )
    except ContractError as error:
        require(
            str(error)
            == "source identity: platform flake lock is not the reviewed immutable input",
            f"gitlink-only advance failed for an incidental reason: {error}",
        )
    else:
        raise ContractError("gitlink-only platform advance accepted the previous lock")


def validate_source_identity_mutations() -> int:
    lock_text = FLAKE_LOCK.read_text(encoding="utf-8")
    flake_nix = FLAKE_NIX.read_text(encoding="utf-8")
    legacy_bridge_nix = LEGACY_BRIDGE_NIX.read_text(encoding="utf-8")
    ot8_milestone = OT8_MILESTONE.read_text(encoding="utf-8")

    def validate(
        hostile_lock: str = lock_text,
        hostile_flake_nix: str = flake_nix,
        hostile_bridge_nix: str = legacy_bridge_nix,
        hostile_milestone: str = ot8_milestone,
        *,
        gitlink_rev: str = PLATFORM_REV,
        checkout_rev: str = PLATFORM_REV,
    ) -> None:
        validate_release_source_identity(
            hostile_lock,
            hostile_flake_nix,
            hostile_bridge_nix,
            hostile_milestone,
            gitlink_rev=gitlink_rev,
            checkout_rev=checkout_rev,
            checkout_status="",
        )

    stale_rev = "a3d408e487fafab6c25f17fa5dd0fe309d277408"
    previous_rev = "78b084a7a85c651dc0c85d5496bab895e844c7c1"
    previous_lock = json.loads(lock_text)
    previous_lock["nodes"]["platform"]["locked"] = {
        "lastModified": 1789412384,
        "narHash": "sha256-IxpHrfDxXQMGXyY3HjilfTwqEJQvWaqiH9xtv5/A6R8=",
        "owner": "agent-harbor",
        "repo": "platform",
        "rev": previous_rev,
        "type": "github",
    }
    # This is the concrete CI-vs-deployment drift that existed on the new
    # superproject base, not merely a synthetic hash corruption.
    try:
        validate(json.dumps(previous_lock), checkout_rev=previous_rev)
    except ContractError:
        pass
    else:
        raise ContractError(
            "mutation 'previous-lock-and-checkout' was incorrectly accepted"
        )

    stale_lock = json.loads(lock_text)
    stale_lock["nodes"]["platform"]["locked"] = {
        "lastModified": 1789081955,
        "narHash": "sha256-Qc2jiw2YuUUrNJ862pkYC/WWWQH26eNbn+wOxF9SDO8=",
        "owner": "agent-harbor",
        "repo": "platform",
        "rev": stale_rev,
        "type": "github",
    }
    # Even a manually moved checkout that agrees with a stale lock cannot hide
    # disagreement with the committed gitlink and reviewed OT8 release source.
    try:
        validate(json.dumps(stale_lock), checkout_rev=stale_rev)
    except ContractError:
        pass
    else:
        raise ContractError(
            "mutation 'stale-lock-and-checkout' was incorrectly accepted"
        )

    mutations: tuple[tuple[str, Callable[[], None]], ...] = (
        (
            "moved-superproject-gitlink",
            lambda: validate(gitlink_rev=stale_rev, checkout_rev=stale_rev),
        ),
        (
            "stale-local-checkout",
            lambda: validate(checkout_rev=stale_rev),
        ),
        (
            "wrong-current-platform-nar",
            lambda: validate(
                replace_once(lock_text, PLATFORM_NAR, LEGACY_PLATFORM_NAR)
            ),
        ),
        (
            "wrong-current-platform-last-modified",
            lambda: validate(
                replace_once(
                    lock_text,
                    f'"lastModified": {PLATFORM_LAST_MODIFIED}',
                    f'"lastModified": {LEGACY_PLATFORM_LAST_MODIFIED}',
                )
            ),
        ),
        (
            "moved-ot8-reviewed-platform",
            lambda: validate(
                hostile_milestone=replace_once(
                    ot8_milestone,
                    f"reviewed platform commit ={PLATFORM_REV}=.",
                    f"reviewed platform commit ={stale_rev}=.",
                )
            ),
        ),
        (
            "moved-ot8-reviewed-platform-nar",
            lambda: validate(
                hostile_milestone=replace_once(
                    ot8_milestone,
                    f"reviewed platform lock NAR ={PLATFORM_NAR}= with lastModified ={PLATFORM_LAST_MODIFIED}=.",
                    f"reviewed platform lock NAR ={LEGACY_PLATFORM_NAR}= with lastModified ={PLATFORM_LAST_MODIFIED}=.",
                )
            ),
        ),
        (
            "moved-ot8-reviewed-platform-last-modified",
            lambda: validate(
                hostile_milestone=replace_once(
                    ot8_milestone,
                    f"reviewed platform lock NAR ={PLATFORM_NAR}= with lastModified ={PLATFORM_LAST_MODIFIED}=.",
                    f"reviewed platform lock NAR ={PLATFORM_NAR}= with lastModified ={LEGACY_PLATFORM_LAST_MODIFIED}=.",
                )
            ),
        ),
        (
            "moved-legacy-platform-lock",
            lambda: validate(
                replace_once(
                    lock_text,
                    f'"narHash": "{LEGACY_PLATFORM_NAR}"',
                    f'"narHash": "{PLATFORM_NAR}"',
                )
            ),
        ),
        (
            "moved-legacy-platform-flake-source",
            lambda: validate(
                hostile_flake_nix=replace_once(
                    flake_nix, LEGACY_PLATFORM_REV, PLATFORM_REV
                )
            ),
        ),
        (
            "moved-legacy-bridge-platform-ref",
            lambda: validate(
                hostile_bridge_nix=replace_once(
                    legacy_bridge_nix, LEGACY_PLATFORM_REV, PLATFORM_REV
                )
            ),
        ),
    )
    for name, mutation in mutations:
        try:
            mutation()
        except ContractError:
            continue
        raise ContractError(f"mutation {name!r} was incorrectly accepted")

    return 2 + len(mutations)


def validate_mutations(script: str, workflow: str, justfile: str) -> int:
    script_mutations = {
        "remove-rebuild": replace_once(
            script,
            "--print-out-paths --rebuild --keep-failed",
            "--print-out-paths --keep-failed",
        ),
        "bypass-rebuild": replace_once(
            script,
            "--print-out-paths --rebuild --keep-failed",
            '--print-out-paths ${AH_REBUILD_FLAG:-} --keep-failed',
        ),
        "reorder-rebuild": replace_once(
            script,
            "--print-out-paths --rebuild --keep-failed",
            "--print-out-paths --keep-failed --rebuild",
        ),
        "replace-installable": replace_once(
            script,
            f'local installable="{INSTALLABLE}"',
            'local installable=".#ah-migrate"',
        ),
        "weaken-platform-rev-shape": replace_once(
            script, "length == 40", "length > 0"
        ),
        "weaken-platform-head": replace_once(
            script,
            'if [[ "$(git -C "$platform_dir" rev-parse HEAD)" != "$platform_head" ]]; then',
            'if [[ "$(git -C "$platform_dir" rev-parse HEAD)" != "${platform_head:-}" ]]; then',
        ),
        "weaken-platform-gitlink": replace_once(
            script,
            '"$platform_gitlink" != "$platform_head"',
            '"${platform_gitlink:-}" != "$platform_head"',
        ),
        "read-gitlink-from-checkout": replace_once(
            script,
            'git -C "$repo_root" rev-parse HEAD:platform',
            'git -C "$platform_dir" rev-parse HEAD',
        ),
        "weaken-platform-clean": replace_once(
            script,
            "status --porcelain --untracked-files=normal",
            "status --porcelain --untracked-files=no",
        ),
        "remove-shallow-declaration": replace_once(
            script,
            "&shallow=1",
            "",
        ),
        "bypass-shallow-declaration": replace_once(
            script,
            "&shallow=1",
            "&shallow=${AH_PLATFORM_SHALLOW:-1}",
        ),
        "wrong-shallow-value": replace_once(
            script,
            "&shallow=1",
            "&shallow=0",
        ),
        "reorder-shallow-declaration": replace_once(
            script,
            '"git+file:${platform_dir}?rev=${platform_head}&shallow=1"',
            '"git+file:${platform_dir}?shallow=1&rev=${platform_head}"',
        ),
        "weaken-platform-nar": replace_once(
            script,
            '!= "$platform_override_nar_hash"',
            '!= "${platform_override_nar_hash:-}"',
        ),
        "weaken-initial-store-path": replace_once(
            script, ' || "$initial_path" != /nix/store/*', ""
        ),
        "remove-path-equality": replace_once(
            script,
            'if [[ "$rebuilt_path" != "$initial_path" ]]; then',
            'if [[ -z "$rebuilt_path" ]]; then',
        ),
        "remove-initial-independent-hash": replace_once(
            script,
            'independently_hashed_nar="$(command nix hash path --sri "$initial_path")"',
            'independently_hashed_nar="$initial_nar_hash"',
        ),
        "remove-rebuilt-independent-hash": replace_once(
            script,
            'independently_hashed_nar="$(command nix hash path --sri "$rebuilt_path")"',
            'independently_hashed_nar="$rebuilt_nar_hash"',
        ),
        "weaken-initial-nar-equality": replace_once(
            script,
            'if [[ "$independently_hashed_nar" != "$initial_nar_hash" ]]; then',
            'if [[ -z "$independently_hashed_nar" ]]; then',
        ),
        "weaken-rebuilt-nar-equality": replace_once(
            script,
            'if [[ "$independently_hashed_nar" != "$rebuilt_nar_hash" ]]; then',
            'if [[ -z "$independently_hashed_nar" ]]; then',
        ),
        "remove-nar-hash-equality": replace_once(
            script,
            '"$rebuilt_nar_hash" != "$initial_nar_hash" || ',
            "",
        ),
        "remove-nar-size-equality": replace_once(
            script,
            ' || "$rebuilt_nar_size" != "$initial_nar_size"',
            "",
        ),
        "replace-unique-log": replace_once(script, "run.XXXXXX.log", "run.log"),
    }
    for name, hostile in script_mutations.items():
        expect_rejected(name, validate_script, hostile)

    workflow_mutations = {
        "retarget-away-from-dev": replace_once(
            workflow,
            "pull_request:\n    branches: [dev]",
            "pull_request:\n    branches: [main]",
        ),
        "run-gate-on-darwin": replace_once(
            workflow,
            "if: matrix.system == 'x86_64-linux'",
            "if: matrix.system == 'aarch64-darwin'",
        ),
        "bypass-just-gate": replace_once(
            workflow,
            "run: just test-ah-migrate-reproducibility",
            "run: bash scripts/test-ah-migrate-reproducibility.sh",
        ),
        "upload-only-on-success": replace_once(
            workflow,
            "if: always() && matrix.system == 'x86_64-linux'",
            "if: success() && matrix.system == 'x86_64-linux'",
        ),
        "omit-failed-log-error": replace_once(
            workflow, "if-no-files-found: error", "if-no-files-found: ignore"
        ),
        "upload-one-fixed-log": replace_once(
            workflow,
            "path: test-logs/ah-migrate-reproducibility/*.log",
            "path: test-logs/ah-migrate-reproducibility/run.log",
        ),
    }
    for name, hostile in workflow_mutations.items():
        expect_rejected(name, validate_workflow, hostile)

    expect_rejected(
        "bypass-contract-suite",
        validate_justfile,
        replace_once(
            justfile,
            '    bash "{{root-dir}}/tests/ah-migrate-reproducibility-contract-test"\n',
            "",
        ),
    )
    expect_rejected(
        "bypass-standalone-contract-suite",
        validate_justfile,
        replace_once(
            justfile,
            '    @bash "{{root-dir}}/tests/ah-migrate-reproducibility-contract-test"\n',
            "    true\n",
        ),
    )
    return len(script_mutations) + len(workflow_mutations) + 2


def main() -> None:
    script = SCRIPT.read_text(encoding="utf-8")
    workflow = WORKFLOW.read_text(encoding="utf-8")
    justfile = JUSTFILE.read_text(encoding="utf-8")
    validate_script(script)
    validate_workflow(workflow)
    validate_justfile(justfile)
    validate_source_identity()
    validate_platform_gitlink_only_advance_regression()
    validate_shallow_checkout()
    mutation_count = validate_source_identity_mutations()
    mutation_count += validate_mutations(script, workflow, justfile)
    print(
        f"validated production sources and gitlink-only advance regression; "
        f"rejected {mutation_count} hostile mutations"
    )


if __name__ == "__main__":
    main()
