#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The security amendments of 2026-12-10 keep their wording.

Four design-level security findings of 2026-12-10 amended the specs they
concern. Each amendment is Proposed and waits for the owner's approval; this
check holds the wording each one put in place, so that a later edit cannot
quietly restore the defect the finding named.

(a) Hub trust: ``specs/Hub-Trust.md`` endorsed "the executor's enrollment
    public key", which the untrusted hub generates at enrollment, and nothing
    bound that key to the boot the attestation report covers. The amendment
    ("Key binding") makes the endorsed key one the executor generated inside
    the attested boot, binds it in the report data with the verifier's nonce
    and the hub, and adds a ``key_binding`` field that every checker requires.
    ``specs/Fleet-Balance/Compute-Remedies.md`` and the K3 step of
    ``specs/Executor-Enrollment.md`` follow it.

(b) Kiosk DevTools: ``specs/Restricted-Sessions-and-Credential-Isolation.md``
    locked the restricted browser with
    ``DeveloperToolsAvailability=DisallowedForForceInstalledExtensions``, which
    is value 0, Chrome's default, and leaves DevTools on for every web page.
    The amendment ("Kiosk lock policy") names value 2,
    ``DeveloperToolsDisallowed``, as a mandatory JSON integer with no
    allowlist, and milestone M2 gains ``test_kiosk_policy_disallows_devtools``.
    No code writes a Chrome policy yet, so the check also scans every file the
    checkout tracks (``platform/`` aside, which is another repository, and the
    issue records under ``issues/``, which quote the wording they report): a
    policy that gives ``DeveloperToolsAvailability`` any value but the integer
    2, or fills ``DeveloperToolsAvailabilityAllowlist``, fails here the day it
    is written.

(c) Elevation: BP-6 of ``specs/Privileged-Session-Prerequisites.md`` forbids
    the filesystem snapshot daemon to expose ``RunElevated`` or
    ``RegisterDecisionToken``, while ``specs/Sandboxing/Sudo-Broker.md`` built
    its preferred backend on exactly those requests, and the daemon serves
    them, the per-worktree test daemon (root, built from the worktree) too.
    The reconciliation ("Reconciliation with the privileged-session
    prerequisites" in the sudo-broker spec) states what the code does, three
    options, and recommends Option A: BP-6 holds on every daemon build, and
    the broker elevates only through ``sudo -n``. Its privilege-separation
    table, threat rows and acceptance criteria are held here, with the notes
    in BP-6, acceptance invariant 11 and
    ``specs/Sandboxing/Privileged-Daemon.md`` that point at it.

(d) Kiosk remote debugging: the kiosk lock of (b) set no policy that keeps
    the restricted browser from opening a DevTools-protocol (CDP) endpoint,
    and no rule against the switches that open one, so a client on such an
    endpoint read every cookie without DevTools ever opening. The amendment
    ("No remote debugging") adds ``RemoteDebuggingAllowed=false`` beside
    ``DeveloperToolsAvailability=2``, in a managed policy directory no other
    browser reads, which a probe launch proves in force; has the kiosk launcher
    refuse every ``remote-debugging-*`` switch (``--remote-debugging-port``,
    ``--remote-debugging-address``, ``--remote-debugging-socket-name`` and
    ``--remote-debugging-pipe`` among them) in either spelling, with any
    prefix Chromium's parser takes and in any letter case; keeps every CDP
    endpoint out of the agent domain's reach; and gives milestone M2
    ``test_kiosk_policy_disallows_remote_debugging`` and
    ``test_kiosk_launcher_refuses_remote_debugging_switches``. The tree scan of
    (b) also fails on a file that gives ``RemoteDebuggingAllowed`` any value
    but the boolean false, in the shapes it reads: a prose, JSON, YAML, Nix or
    Python assignment, a ``reg add`` command and a ``.reg`` line. It does not
    read a property list, ``defaults write``, PowerShell or a value on the
    next line. Both scans are strict: a negative fixture in M2's tests that
    spells a wrong value in a shape they read fails them, so such a fixture
    builds the value instead of spelling it.

No mocks: the checks read the real tree. ``case_checks_catch_the_old_wording``
runs the same checkers on the wording each amendment replaced, to show that each
one fails on it; ``case_remote_debugging_checks_catch_a_revert`` does that for
(d). ``case_controls_find_their_anchors`` is the vacuity guard: the
checkers read the files that hold the amended sections, so a moved or renamed
file is an error here and not a silent pass.

Run it with ``just test-security-spec-amendments``. ``--root <dir>`` reads
another checkout, which is how the run against the tree before the amendments
shows the checks red there.

If the owner rejects or changes an amendment, change this check in the same
commit as the spec: it holds the agreed wording, whatever that becomes.
"""

from __future__ import annotations

import argparse
import functools
import os
import re
import subprocess
import sys
import traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

HUB_TRUST = "specs/Hub-Trust.md"
COMPUTE_REMEDIES = "specs/Fleet-Balance/Compute-Remedies.md"
EXECUTOR_ENROLLMENT = "specs/Executor-Enrollment.md"
RESTRICTED_SESSIONS = "specs/Restricted-Sessions-and-Credential-Isolation.md"
RESTRICTED_MILESTONES = "milestones/Restricted-Sessions-and-Credential-Isolation.milestones.org"
PRIVILEGED_PREREQUISITES = "specs/Privileged-Session-Prerequisites.md"
SUDO_BROKER = "specs/Sandboxing/Sudo-Broker.md"
PRIVILEGED_DAEMON = "specs/Sandboxing/Privileged-Daemon.md"
THIS_FILE = "tests/security_spec_amendments_test.py"


def read(root: Path, rel: str) -> str:
    path = root / rel
    assert path.is_file(), f"{rel} is missing under {root}"
    return path.read_text(encoding="utf-8")


def flat(text: str) -> str:
    """The text with every run of whitespace, line breaks included, made one
    space, and Markdown block-quote markers dropped, so a phrase matches however
    the paragraph is wrapped."""
    text = re.sub(r"^\s*>\s?", "", text, flags=re.MULTILINE)
    return re.sub(r"\s+", " ", text)


def section(text: str, heading: str) -> str:
    """The body under the Markdown heading ``heading`` (matched exactly, any
    level), up to the next heading of the same or a higher level."""
    match = re.search(rf"^(#+) {re.escape(heading)}\s*$", text, re.MULTILINE)
    assert match, f"no heading {heading!r}"
    level = len(match.group(1))
    rest = text[match.end():]
    end = re.search(rf"^#{{1,{level}}} ", rest, re.MULTILINE)
    return rest[: end.start()] if end else rest


def flat_section(found: list[str], rel: str, text: str, heading: str) -> str:
    """``flat(section(text, heading))``, or "" with a violation recorded in
    ``found`` when the heading is gone, so the other checks still run."""
    if not re.search(rf"^#+ {re.escape(heading)}\s*$", text, re.MULTILINE):
        found.append(f"{rel}: no heading {heading!r}")
        return ""
    return flat(section(text, heading))


# -- (a) the endorsed key is bound to the attested boot -----------------------


def hub_trust_violations(hub_trust: str, compute_remedies: str, enrollment: str) -> list[str]:
    """What the Hub-Trust amendment requires of the three specs it touches."""
    found = []
    block = re.search(r"```text\nExecutorEndorsement\n(.*?)```", hub_trust, re.DOTALL)
    fields = block.group(1) if block else ""
    if not block:
        found.append(f"{HUB_TRUST}: no ExecutorEndorsement block")
    if not re.search(r"^\s+executor_key\s+SHA-256 of the executor's attested key", fields, re.MULTILINE):
        found.append(f"{HUB_TRUST}: executor_key does not name the executor's attested key")
    if re.search(r"enrollment public key", fields):
        found.append(f"{HUB_TRUST}: executor_key still names the enrollment public key the hub generates")
    if not re.search(r"^\s+key_binding\s+tee-report-data \| tpm-certify \| none\b", fields, re.MULTILINE):
        found.append(f"{HUB_TRUST}: the endorsement has no key_binding field")

    has_binding = re.search(r"^## Key binding\s*$", hub_trust, re.MULTILINE)
    if not has_binding:
        found.append(f"{HUB_TRUST}: no 'Key binding' section")
    binding = flat(section(hub_trust, "Key binding")) if has_binding else ""
    required = {
        "the key is generated inside the attested environment":
            r"generates the attested key at boot, inside the TEE",
        "a key from the hub is never endorsed":
            r"A key that existed outside the attested environment is never endorsed, even when a valid report names it",
        "the hub-generated SVID key is excluded by name":
            r"a key the hub generated \(the hub generates the executor's SVID key at enrollment",
        "the measurement covers the key generator (TDX RTMRs too)":
            r"`MRTD` and `RTMR\[0\]` to `RTMR\[2\]`",
        "a firmware-only measurement is refused":
            r"A measurement of the firmware alone, such as TDX `MRTD` without the RTMRs, does not cover the key generator, and the verifier refuses it",
        "the report data binds nonce, hub and key":
            r'SHA-512\( "agent-harbor/hub-trust/executor-key/v1" ‖ nonce ‖ hub ‖ SPKI\(attested key\) \)',
        "a TPM-held key is TPM-generated and certified":
            r"`fixedTPM`, `fixedParent` and `sensitiveDataOrigin` set.*`TPM2_Certify`",
        "the verifier proves possession over the nonce":
            r"The executor's signature over the nonce verifies with the presented public key",
        "checkers refuse an endorsement without a binding":
            r"refuses an endorsement without `key_binding`, or with `key_binding = none` where `allow-non-tee-managed` is not set",
    }
    for what, pattern in required.items():
        if not re.search(pattern, binding):
            found.append(f"{HUB_TRUST} Key binding: missing: {what}")
    for threat in range(1, 7):
        if f"| HTRUST-T{threat} " not in hub_trust:
            found.append(f"{HUB_TRUST}: threat row HTRUST-T{threat} is missing")
    for criterion in range(1, 7):
        if f"**HTRUST-AC{criterion}.**" not in hub_trust:
            found.append(f"{HUB_TRUST}: acceptance criterion HTRUST-AC{criterion} is missing")
    verification = flat(section(hub_trust, "Verification by the daemon"))
    if "[binding check](#the-endorsements-binding-check)" not in verification:
        found.append(f"{HUB_TRUST}: the daemon's verification steps do not run the binding check")

    remedies = flat(section(compute_remedies, "Attestation"))
    if "bind the verifier's nonce and the executor's enrollment key" in remedies:
        found.append(f"{COMPUTE_REMEDIES}: attestation still binds the enrollment key")
    if not re.search(r"the executor's attested key: a key the executor generated inside the attested boot, never the enrollment key the hub generates", remedies):
        found.append(f"{COMPUTE_REMEDIES}: attestation does not require the attested key")
    k3 = re.search(r"\*\*K3\*\*:(.*?)(?=\n\d+\. \*\*K)", enrollment, re.DOTALL)
    if not k3 or "(Hub-Trust.md#key-binding)" not in k3.group(1):
        found.append(f"{EXECUTOR_ENROLLMENT}: the K3 step does not point at Hub-Trust key binding")
    return found


def case_hub_trust_binds_the_endorsed_key_to_the_attested_boot(root: Path) -> None:
    found = hub_trust_violations(
        read(root, HUB_TRUST), read(root, COMPUTE_REMEDIES), read(root, EXECUTOR_ENROLLMENT)
    )
    assert not found, "\n  " + "\n  ".join(found)


# -- (b) the kiosk lock disallows DevTools -------------------------------------

# An assignment of the policy in any of the shapes a policy is written in:
# `Name=2` (prose), `"Name": 2` (JSON), `Name: 2` (YAML), `"Name" = 2;` (Nix),
# `/v Name /t REG_DWORD /d 2` (a Windows `reg add`). The value is what follows,
# quoted or not, so the string "2" is caught as a string.
DEVTOOLS_ASSIGNMENT = re.compile(
    r"""DeveloperToolsAvailability["']?[ \t]*[:=][ \t]*(?P<value>"[^"\n]*"|'[^'\n]*'|[^\s,;)}\]`|]+)"""
    r"""|DeveloperToolsAvailability["']?\s+/t\s+REG_DWORD\s+/d\s+(?P<reg>\S+)""")
# A non-empty allowlist, in the JSON/YAML/Nix list shapes.
DEVTOOLS_ALLOWLIST = re.compile(r"""DeveloperToolsAvailabilityAllowlist["']?\s*[:=]\s*\[\s*[^\]\s]""")


def devtools_policy_violations(rel: str, text: str) -> list[str]:
    """Each place in one file that sets DeveloperToolsAvailability to anything
    but the integer 2, or fills its allowlist."""
    found = []
    for match in DEVTOOLS_ASSIGNMENT.finditer(text):
        value = match.group("value") or match.group("reg")
        if value not in ("2", "0x2", "0x00000002"):
            line = text.count("\n", 0, match.start()) + 1
            found.append(f"{rel}:{line}: DeveloperToolsAvailability is set to {value}; only the integer 2 "
                         "(DeveloperToolsDisallowed) disables DevTools")
    for match in DEVTOOLS_ALLOWLIST.finditer(text):
        line = text.count("\n", 0, match.start()) + 1
        found.append(f"{rel}:{line}: DeveloperToolsAvailabilityAllowlist has an entry; a URL on it gets DevTools back")
    return found


def tracked_files(root: Path) -> list[str]:
    """The files of the checkout at ``root``: tracked ones and untracked ones
    git does not ignore, so a policy file not yet added is read too."""
    try:
        out = subprocess.run(
            ["git", "-C", str(root), "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
            check=True, capture_output=True).stdout
        return [name for name in out.decode("utf-8", "surrogateescape").split("\0") if name]
    except (OSError, subprocess.CalledProcessError):
        names = []
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [d for d in dirnames if d not in (".git", "target", "node_modules", ".yarn")]
            names += [os.path.relpath(os.path.join(dirpath, f), root) for f in filenames]
        return names


# The Chrome policies whose value anywhere in the tree this check holds: (b)'s
# and (d)'s.
SCANNED_POLICIES = (b"DeveloperToolsAvailability", b"RemoteDebuggingAllowed")
# What the tree scan skips, beside this file. ``platform/`` is another
# repository. An issue record under ``issues/`` quotes the defective wording it
# reports, and its Org markup (``=DeveloperToolsAvailability= or``) reads like
# an assignment to the scan; neither configures a browser.
SCAN_EXEMPT_PREFIXES = ("platform/", "issues/")


def is_scanned(rel: str) -> bool:
    return rel != THIS_FILE and not rel.startswith(SCAN_EXEMPT_PREFIXES)


@functools.lru_cache(maxsize=None)
def policy_texts(root: Path) -> tuple[tuple[str, str], ...]:
    """Each file of the checkout at ``root`` that ``is_scanned`` and names one
    of ``SCANNED_POLICIES``, with its text. Cached, so the two scans read the
    tree once."""
    found = []
    files = tracked_files(root)
    assert len(files) > 1000, f"only {len(files)} files listed under {root}; the scan would prove nothing"
    for rel in files:
        if not is_scanned(rel):
            continue
        try:
            data = (root / rel).read_bytes()
        except OSError:  # a deleted-but-tracked file, a dangling symlink
            continue
        if any(name in data for name in SCANNED_POLICIES):
            found.append((rel, data.decode("utf-8", "replace")))
    return tuple(found)


def tree_devtools_violations(root: Path) -> list[str]:
    found = []
    for rel, text in policy_texts(root):
        if "DeveloperToolsAvailability" in text:
            found += devtools_policy_violations(rel, text)
    return found


def kiosk_violations(spec: str, milestones: str) -> list[str]:
    """What the kiosk amendment requires of the spec and of milestone M2."""
    found = devtools_policy_violations(RESTRICTED_SESSIONS, spec)
    found += devtools_policy_violations(RESTRICTED_MILESTONES, milestones)
    kiosk = flat(section(spec, 'Restricted ("kiosk") session'))
    if "DevTools disabled by the mandatory Chrome policy `DeveloperToolsAvailability=2` (`DeveloperToolsDisallowed`" not in kiosk:
        found.append(f"{RESTRICTED_SESSIONS}: the kiosk lock does not name DeveloperToolsAvailability=2")
    has_policy = re.search(r"^#### Kiosk lock policy\s*$", spec, re.MULTILINE)
    if not has_policy:
        found.append(f"{RESTRICTED_SESSIONS}: no 'Kiosk lock policy' section")
    policy = flat(section(spec, "Kiosk lock policy")) if has_policy else ""
    required = {
        "the value table": r"\| `0` \| `DeveloperToolsDisallowedForForceInstalledExtensions` \| The default\..*"
                           r"\| `1` \| `DeveloperToolsAllowed` \|.*\| `2` \| `DeveloperToolsDisallowed` \|",
        "only 2 locks": r"Only `2` locks the kiosk",
        "a mandatory JSON integer": r"\*\*The value is the JSON integer `2`\*\*, written as a mandatory policy",
        "a string is ignored": r"A string such as `\"2\"` or an enum name is not an integer",
        "the allowlist is unset": r"\*\*`DeveloperToolsAvailabilityAllowlist` is unset\.\*\*",
        "view-source stays blocked": r"\*\*`view-source:\*` stays in `URLBlocklist`\.\*\*",
        "no driving over DevTools-protocol inspection": r"\*\*Nothing drives the kiosk by inspecting its pages over the DevTools protocol\.\*\*",
        "a wrong policy keeps the instance from starting": r"The browser domain refuses to start a restricted instance whose managed policy file does not hold these values",
    }
    for what, pattern in required.items():
        if not re.search(pattern, policy):
            found.append(f"{RESTRICTED_SESSIONS} Kiosk lock policy: missing: {what}")
    for threat in range(1, 7):
        if f"| KIOSK-T{threat} " not in spec:
            found.append(f"{RESTRICTED_SESSIONS}: threat row KIOSK-T{threat} is missing")
    for criterion in range(1, 4):
        if f"**KIOSK-AC{criterion}.**" not in spec:
            found.append(f"{RESTRICTED_SESSIONS}: acceptance criterion KIOSK-AC{criterion} is missing")
    if "5. **Driving the kiosk without DevTools-protocol inspection**" not in spec:
        found.append(f"{RESTRICTED_SESSIONS}: open question 5 (driving the kiosk) is missing")

    m2 = re.search(r"^\*\* M2: Kiosk lockdown of the restricted browser\n(.*?)(?=^\*\* )", milestones,
                   re.MULTILINE | re.DOTALL)
    if not m2:
        return found + [f"{RESTRICTED_MILESTONES}: no M2 kiosk milestone"]
    # `[ xX]`: the deliverable keeps its wording once M2 checks it off.
    if not re.search(r"- \[[ xX]\] DevTools disabled by the mandatory policy `DeveloperToolsAvailability=2`",
                     m2.group(1)):
        found.append(f"{RESTRICTED_MILESTONES}: M2 does not name DeveloperToolsAvailability=2")
    if "- test_name: test_kiosk_policy_disallows_devtools" not in m2.group(1):
        found.append(f"{RESTRICTED_MILESTONES}: M2 has no test_kiosk_policy_disallows_devtools")
    return found


def case_kiosk_lock_disallows_devtools(root: Path) -> None:
    found = kiosk_violations(read(root, RESTRICTED_SESSIONS), read(root, RESTRICTED_MILESTONES))
    assert not found, "\n  " + "\n  ".join(found)


def case_no_file_gives_devtools_another_value(root: Path) -> None:
    found = tree_devtools_violations(root)
    assert not found, "\n  " + "\n  ".join(found)


# -- (c) elevation stays off the snapshot daemon -------------------------------

RECONCILIATION = "Reconciliation with the privileged-session prerequisites"
RECONCILIATION_LINK = "Sudo-Broker.md#reconciliation-with-the-privileged-session-prerequisites"
ELEVATION_RECORD = ("issues/2026-12-10-privileged-session-prerequisites-forbids-runelevated-"
                    "on-the-snapshot-daemon-while-the-sudo-broker-is-built-on-it.org")


def missing_phrases(rel: str, where: str, text: str, required: dict[str, str]) -> list[str]:
    """One violation per phrase of ``required`` (what -> exact phrase) that the
    flattened ``text`` lacks."""
    return [f"{rel} {where}: missing: {what}" for what, phrase in required.items() if phrase not in text]


def elevation_violations(prerequisites: str, sudo_broker: str, daemon: str) -> list[str]:
    """What the reconciliation requires of the three specs it touches."""
    found = []
    bp6 = flat_section(found, PRIVILEGED_PREREQUISITES, prerequisites,
                       "BP-6: Bootstrap privileged, then drop immediately")
    if ("MUST NOT expose `RunElevated`, `RegisterDecisionToken`, or another generic "
            "command-execution request") not in bp6:
        found.append(f"{PRIVILEGED_PREREQUISITES}: BP-6 no longer forbids RunElevated on the snapshot daemon")
    found += missing_phrases(PRIVILEGED_PREREQUISITES, "BP-6", bp6, {
        "the note names the record": ELEVATION_RECORD,
        "the note links the reconciliation": f"(Sandboxing/{RECONCILIATION_LINK})",
        "the recommendation keeps the prohibition":
            "recommends keeping this prohibition and withdrawing that backend",
        "every build, the per-worktree test daemon included":
            "The prohibition covers every build of the daemon, the per-worktree test daemon below included",
        "no mode or flag re-enables the requests":
            "No mode, socket or test flag re-enables the requests on any build.",
    })
    invariants = flat_section(found, PRIVILEGED_PREREQUISITES, prerequisites, "8. Acceptance invariants")
    found += missing_phrases(PRIVILEGED_PREREQUISITES, "acceptance invariants", invariants, {
        "invariant 11": "11. No build of `ah-fs-snapshots-daemon`, the per-worktree test daemon included, "
                        "serves `RunElevated`, `RegisterDecisionToken` or another generic command-execution "
                        "request, and an agent's approved elevation never reaches the snapshot daemon",
    })

    reconciliation = flat_section(found, SUDO_BROKER, sudo_broker, RECONCILIATION)
    found += missing_phrases(SUDO_BROKER, "Reconciliation", reconciliation, {
        "Proposed, awaiting the owner": "☐ Proposed, 2026-12-10, awaiting the owner's approval",
        "the record": ELEVATION_RECORD,
        "the test-daemon gating record": "the record on gating the per-worktree test daemon",
        "the conflict links BP-6":
            "(../Privileged-Session-Prerequisites.md#bp-6-bootstrap-privileged-then-drop-immediately)",
        "fact: backend 1 cannot reach root": "**Backend 1 cannot reach root.**",
        "fact: a command outside the peer's sandbox":
            "**Any peer of the socket can run a command outside its sandbox.**",
        "fact: the daemon's supplementary groups": "never resets its supplementary groups",
        "fact: a token works for whoever presents it": "**A token works for whoever presents it.**",
        "fact: an unresolved user becomes uid 0": "**A run-as user that does not resolve becomes uid 0.**",
        "fact: the test daemon serves both requests":
            "**The per-worktree test daemon serves both requests.**",
        "Option A": "**Option A (recommended): keep BP-6 and withdraw backend 1.**",
        "Option A: every build refuses before anything happens":
            "every build, the per-worktree test daemon included, answers them with an `Error` before it "
            "stores a token or spawns anything. No mode, socket or test flag changes that.",
        "Option A: the broker elevates through sudo -n only": "The broker elevates only through backend 2",
        "Option B": "**Option B: a dedicated elevation executor.** A separate root component, not the snapshot daemon",
        "Option B: tokens bind the environment and the peer":
            "tokens that bind argv, environment, working directory, target identity and the registering "
            "peer, that only that peer redeems, and that expire",
        "Option C": "**Option C (not recommended): amend BP-6 and keep both requests on the snapshot daemon.**",
        "the recommendation": "**Recommendation: Option A.**",
        "privilege separation: the snapshot daemon on every build":
            "| Filesystem snapshot daemon, every build (the per-worktree test daemon included) | root |",
        "privilege separation: the daemon refuses both requests": "it refuses both requests |",
        "privilege separation: the broker uses sudo -n":
            "| Sudo broker | the session's user, inside `ah agent start` |",
    })
    for threat in range(1, 7):
        if f"| ELEV-T{threat} " not in sudo_broker:
            found.append(f"{SUDO_BROKER}: threat row ELEV-T{threat} is missing")
    for criterion in range(1, 5):
        if f"**ELEV-AC{criterion}.**" not in sudo_broker:
            found.append(f"{SUDO_BROKER}: acceptance criterion ELEV-AC{criterion} is missing")
    status = flat_section(found, SUDO_BROKER, sudo_broker, "Implementation Status")
    found += missing_phrases(SUDO_BROKER, "Implementation Status", status, {
        "the status line": "Reconciliation with the privileged-session prerequisites: `☐ Proposed, 2026-12-10`",
    })
    posix = flat_section(found, SUDO_BROKER, sudo_broker, "POSIX (Linux / macOS)")
    found += missing_phrases(SUDO_BROKER, "POSIX backends", posix, {
        "the backend-1 note": "recommends withdrawing backend 1, which leaves backend 2 as the only POSIX backend",
    })
    execution = flat_section(found, SUDO_BROKER, sudo_broker, "Privileged execution & the terminal illusion")
    found += missing_phrases(SUDO_BROKER, "Privileged execution", execution, {
        "the withdrawal note": "withdraws `RunElevated` and `RegisterDecisionToken` from the snapshot daemon",
    })

    identities = flat_section(found, PRIVILEGED_DAEMON, daemon, "Requested identities are authorised against the peer")
    found += missing_phrases(PRIVILEGED_DAEMON, "Requested identities", identities, {
        "BP-6 covers every build": "forbids this daemon to serve `RunElevated` and `RegisterDecisionToken`, "
                                   "on every build, the per-worktree test daemon included",
        "the note links the reconciliation": f"({RECONCILIATION_LINK})",
    })
    return found


def case_elevation_stays_off_the_snapshot_daemon(root: Path) -> None:
    found = elevation_violations(
        read(root, PRIVILEGED_PREREQUISITES), read(root, SUDO_BROKER), read(root, PRIVILEGED_DAEMON)
    )
    assert not found, "\n  " + "\n  ".join(found)


# -- (d) the kiosk lock bans remote debugging ---------------------------------

NO_REMOTE_DEBUGGING = "No remote debugging"
# The switches the kiosk paragraph and M2 name as refused. The launcher refuses
# every switch whose name begins `remote-debugging-`; these are the ones that
# open a debugging endpoint or say where it listens, as `refuse_debugging_port`
# in crates/ah-approval-surface/src/browser.rs lists them, and the pipe.
REMOTE_DEBUGGING_SWITCHES = (
    "--remote-debugging-port", "--remote-debugging-address", "--remote-debugging-socket-name",
    "--remote-debugging-pipe")
# An assignment of the policy, in the shapes DEVTOOLS_ASSIGNMENT reads. A `.reg`
# line (`"RemoteDebuggingAllowed"=dword:00000000`) is the first shape with a
# `dword:` value.
REMOTE_DEBUGGING_ASSIGNMENT = re.compile(
    r"""RemoteDebuggingAllowed["']?[ \t]*[:=][ \t]*(?P<value>"[^"\n]*"|'[^'\n]*'|[^\s,;)}\]`|]+)"""
    r"""|RemoteDebuggingAllowed["']?\s+/t\s+REG_DWORD\s+/d\s+(?P<reg>\S+)""")
KIOSK_PARAGRAPH = re.compile(
    r"^The restricted browser is additionally \*\*kiosk-locked\*\*.*?(?=\n[ \t]*\n|\Z)", re.MULTILINE | re.DOTALL)


def remote_debugging_policy_violations(rel: str, text: str) -> list[str]:
    """Each place in one file that sets RemoteDebuggingAllowed to anything but
    the boolean false: ``false`` (prose, JSON, YAML, Nix), Python's ``False``
    outside a JSON file (in one it is a parse error, and Chrome ignores the
    file), or a DWORD of 0 (``reg add``, a ``.reg`` line)."""
    found = []
    for match in REMOTE_DEBUGGING_ASSIGNMENT.finditer(text):
        value, reg = match.group("value"), match.group("reg")
        if value == "false" or (value == "False" and not rel.endswith(".json")):
            continue
        if reg in ("0", "0x0", "0x00000000") or value == "dword:00000000":
            continue
        line = text.count("\n", 0, match.start()) + 1
        found.append(f"{rel}:{line}: RemoteDebuggingAllowed is set to {value or reg}; only the boolean false "
                     "keeps remote debugging from starting")
    return found


# What the section "No remote debugging" holds (what -> exact phrase, matched
# in the flattened section).
NO_REMOTE_DEBUGGING_PHRASES = {
    "Proposed, awaiting the owner": "☐ Proposed, 2026-12-10, awaiting the owner's approval",
    "the policy is the boolean false in the mandatory file":
        "**`RemoteDebuggingAllowed` is the JSON boolean `false`**, in the same mandatory, root-owned "
        "managed policy file as `DeveloperToolsAvailability`.",
    "the policy turns off the port and the pipe":
        "names `--remote-debugging-port` and `--remote-debugging-pipe` as what it turns off",
    "a string or an integer is not a boolean":
        "The string `\"false\"` and the integer `0` are not booleans",
    "no other browser reads the directory, which holds one file":
        "**The kiosk's managed policy directory is read by no other browser, and holds the generated file "
        "alone.**",
    "the directory is the branding's, for every browser of it":
        "Every browser of that branding on the host reads the same directory",
    "no full-access browser of the branding runs beside the kiosk":
        "So the kiosk's browser runs where no full-access browser of its branding runs",
    "a second file in the directory keeps the instance from starting":
        "the browser domain refuses to start a restricted instance while the directory holds any file but "
        "the one it generated",
    "a probe launch proves the policy": "**A probe launch proves the policy is in force.**",
    "the probe requires the log line, no port file and no port":
        "It serves no restricted instance unless the browser logs that remote debugging is disallowed and, "
        "once its start page has loaded, has written no `DevToolsActivePort` and listens on no TCP port.",
    "the probe fails closed": "A build that words the log line differently fails closed",
    "the launcher refuses every remote-debugging-* switch":
        "**The kiosk launcher refuses every switch whose name begins `remote-debugging-`.**",
    "the refused switches, the pipe among them":
        "That covers `--remote-debugging-port` and `--remote-debugging-pipe`, which open an endpoint, "
        "`--remote-debugging-address`, which says where the port listens, and "
        "`--remote-debugging-socket-name`",
    "either spelling, anywhere on the command line":
        "It refuses them in either spelling (`--switch=value` and `--switch value`), wherever the switch "
        "stands on the command line",
    "the final argument list, the start URL included":
        "The launcher checks the final argument list, the start URL included",
    "the parser's prefixes, in any letter case, on every host":
        "strips one `--`, `-` or `/` prefix, takes the name before the first `=`, and compares it in any "
        "letter case, on every host",
    "a refused switch stops the launch": "A refused switch stops the launch before the browser starts.",
    "no inherited descriptor above 2":
        "The launcher starts the browser with no inherited file descriptor above 2.",
    "the rule is refuse_debugging_port's":
        "**The kiosk launcher shares the rule of `refuse_debugging_port`** in "
        "`crates/ah-approval-surface/src/browser.rs`",
    "the single-dash spelling is refused too": "**The rule also refuses the single-dash spelling.**",
    "the policy and the refusal stand alone": "The policy and the refusal do not depend on each other",
    "no CDP endpoint is reachable from the agent domain":
        "**No CDP endpoint is reachable from the agent domain.**",
    "the endpoint check runs before the RPC serves the instance, and after":
        "Once the browser's start page has loaded, before the restricted RPC serves the instance, and at "
        "intervals while it runs, the browser domain stops the instance if a browser process listens on a "
        "TCP port, or if the browser writes `DevToolsActivePort`",
    "the RPC omits raw CDP": "the restricted RPC, which omits raw CDP",
    "the pipe's descriptors stay in the browser domain":
        "**The pipe's file descriptors stay in the browser domain.**",
    "reopening the pipe takes an amendment":
        "means giving up `RemoteDebuggingAllowed=false`, which takes an amendment of this section",
    "a reopened pipe never reaches the agent":
        "stay in the browser domain and never reach the agent: the broker creates them for that one launch, "
        "no process of the agent domain inherits, receives or relays them",
    "a policy without it keeps the instance from starting":
        "The browser domain refuses to start a restricted instance whose managed policy file does not "
        "hold `RemoteDebuggingAllowed=false`",
}
# Elsewhere in the spec (what -> exact phrase, matched in the flattened spec).
REMOTE_DEBUGGING_SPEC_PHRASES = {
    "value 2 does not keep the protocol from starting (Kiosk lock policy)":
        "It does not keep the protocol from starting, and the browser target still answers; "
        "`RemoteDebuggingAllowed=false` keeps it from starting",
    "reopening the pipe gives up the policy (open question 5)":
        "reopening it means giving up the policy, which takes an amendment, and then its descriptors stay "
        "in the browser domain",
    "where the policy lives (open question 6)": "6. **Where the kiosk's browser policy lives**",
}
# The answer each threat row holds.
REMOTE_DEBUGGING_ANSWERS = {
    8: "The policy turns the pipe off and the launcher refuses the switch; reopening it takes an amendment, "
       "and its descriptors stay in the browser domain",
    9: "`RemoteDebuggingAllowed=false` is what keeps the endpoint from starting",
    10: "in the pinned directory the launched browser reads, which the probe launch proves",
    11: "No full-access browser of the kiosk's branding runs where the kiosk's browser runs, and the "
        "directory holds the generated file alone",
}
# What each acceptance criterion holds.
REMOTE_DEBUGGING_CRITERIA = {
    4: ("The kiosk paragraph names `RemoteDebuggingAllowed=false`", "in the shapes the check reads"),
    5: ("M2's `test_kiosk_policy_disallows_remote_debugging`",
        "as the only file in the pinned managed directory of the launched browser's branding",
        "a second file in the directory that sets `true`"),
    6: ("M2's `test_kiosk_launcher_refuses_remote_debugging_switches`",
        "`--remote-debugging-socket-name` and `--remote-debugging-pipe`, each in both spellings",
        "with a single leading dash, with a `/` prefix, in upper case, with surrounding whitespace and as "
        "the start URL, are refused",
        "inherits no file descriptor above 2"),
    7: ("M2's `e2e_kiosk_no_clickpath_reveals_cookie` covers a CDP attempt",
        "logs that remote debugging is disallowed and opens no port",
        "answers no `Browser.getVersion` within 5 seconds",
        "The negative control: without the policy file the same launch writes `DevToolsActivePort`"),
}
# What M2's remote-debugging deliverable holds, beside the switches.
REMOTE_DEBUGGING_DELIVERABLE = (
    "which no full-access browser reads and which holds that file alone",
    "with a probe launch that proves the policy in force",
    "a kiosk launcher that refuses every `remote-debugging-*` switch",
    "in either spelling (`--switch=value`, `--switch value`), with a single leading dash or `/`, in any "
    "letter case",
    "anywhere in the final argument list, the start URL included",
    "no CDP endpoint reachable from the agent domain",
)
# What each of M2's verification entries holds.
REMOTE_DEBUGGING_TESTS = {
    "test_kiosk_policy_disallows_remote_debugging": (
        "KIOSK-AC5", "a second file in the directory that sets `true` fails it"),
    "test_kiosk_launcher_refuses_remote_debugging_switches": (
        "KIOSK-AC6", "`--remote-debugging-pipe`",
        "with a single leading dash, with a `/` prefix, in upper case, with surrounding whitespace and as the "
        "start URL, are refused before any browser starts"),
    "e2e_kiosk_no_clickpath_reveals_cookie": (
        "and neither does a CDP attempt", "KIOSK-AC7",
        "negative_control: without the policy file the same `--remote-debugging-port=0` launch writes "
        "`DevToolsActivePort`"),
}


def remote_debugging_violations(spec: str, milestones: str) -> list[str]:
    """What the remote-debugging amendment requires of the spec and of M2."""
    found = remote_debugging_policy_violations(RESTRICTED_SESSIONS, spec)
    found += remote_debugging_policy_violations(RESTRICTED_MILESTONES, milestones)
    match = KIOSK_PARAGRAPH.search(spec)
    if not match:
        found.append(f"{RESTRICTED_SESSIONS}: no kiosk-lock paragraph")
    paragraph = flat(match.group(0)) if match else ""
    if "by the mandatory policy `RemoteDebuggingAllowed=false`" not in paragraph:
        found.append(f"{RESTRICTED_SESSIONS}: the kiosk paragraph does not set RemoteDebuggingAllowed=false")
    if "a launcher that refuses every `remote-debugging-*` switch" not in paragraph:
        found.append(f"{RESTRICTED_SESSIONS}: the kiosk paragraph has no launcher that refuses every "
                     "remote-debugging-* switch")
    for switch in REMOTE_DEBUGGING_SWITCHES:
        if f"`{switch}`" not in paragraph:
            found.append(f"{RESTRICTED_SESSIONS}: the kiosk paragraph does not refuse {switch}")

    policy = flat_section(found, RESTRICTED_SESSIONS, spec, NO_REMOTE_DEBUGGING)
    found += missing_phrases(RESTRICTED_SESSIONS, NO_REMOTE_DEBUGGING, policy, NO_REMOTE_DEBUGGING_PHRASES)
    found += missing_phrases(RESTRICTED_SESSIONS, "(the spec)", flat(spec), REMOTE_DEBUGGING_SPEC_PHRASES)
    if not re.search(r"^\| KIOSK-T7 +\| The agent opens a CDP endpoint instead of DevTools", spec, re.MULTILINE):
        found.append(f"{RESTRICTED_SESSIONS}: threat row KIOSK-T7 (a CDP endpoint instead of DevTools) is missing")
    for threat, answer in REMOTE_DEBUGGING_ANSWERS.items():
        row = re.search(rf"^\| KIOSK-T{threat} +\|.*$", spec, re.MULTILINE)
        if not row:
            found.append(f"{RESTRICTED_SESSIONS}: threat row KIOSK-T{threat} is missing")
        elif answer not in row.group(0):
            found.append(f"{RESTRICTED_SESSIONS}: threat row KIOSK-T{threat} lost its answer: {answer}")
    for criterion, phrases in REMOTE_DEBUGGING_CRITERIA.items():
        body = re.search(rf"\*\*KIOSK-AC{criterion}\.\*\* (.*?)(?= - \*\*KIOSK-AC|\Z)", policy)
        if not body:
            found.append(f"{RESTRICTED_SESSIONS}: acceptance criterion KIOSK-AC{criterion} is missing")
            continue
        found += [f"{RESTRICTED_SESSIONS}: KIOSK-AC{criterion} lost: {phrase}"
                  for phrase in phrases if phrase not in body.group(1)]

    m2 = re.search(r"^\*\* M2: Kiosk lockdown of the restricted browser\n(.*?)(?=^\*\* )", milestones,
                   re.MULTILINE | re.DOTALL)
    if not m2:
        return found + [f"{RESTRICTED_MILESTONES}: no M2 kiosk milestone"]
    # `[ xX]`: the deliverable keeps its wording once M2 checks it off.
    deliverable = re.search(r"^ +- \[[ xX]\] Remote debugging disabled by the mandatory policy "
                            r"`RemoteDebuggingAllowed=false`.*$", m2.group(1), re.MULTILINE)
    if not deliverable:
        found.append(f"{RESTRICTED_MILESTONES}: M2 does not name RemoteDebuggingAllowed=false")
    for switch in REMOTE_DEBUGGING_SWITCHES:
        if not deliverable or f"`{switch}`" not in deliverable.group(0):
            found.append(f"{RESTRICTED_MILESTONES}: M2's launcher deliverable does not refuse {switch}")
    if deliverable:
        found += [f"{RESTRICTED_MILESTONES}: M2's remote-debugging deliverable lost: {phrase}"
                  for phrase in REMOTE_DEBUGGING_DELIVERABLE if phrase not in deliverable.group(0)]
    for test, phrases in REMOTE_DEBUGGING_TESTS.items():
        entry = re.search(rf"- test_name: {re.escape(test)}\n(.*?)(?=- test_name: |\Z)", m2.group(1), re.DOTALL)
        if not entry:
            found.append(f"{RESTRICTED_MILESTONES}: M2 has no {test}")
            continue
        found += [f"{RESTRICTED_MILESTONES}: M2's {test} lost: {phrase}"
                  for phrase in phrases if phrase not in entry.group(1)]
    return found


def tree_remote_debugging_violations(root: Path) -> list[str]:
    found = []
    for rel, text in policy_texts(root):
        if "RemoteDebuggingAllowed" in text:
            found += remote_debugging_policy_violations(rel, text)
    return found


def case_kiosk_lock_bans_remote_debugging(root: Path) -> None:
    found = remote_debugging_violations(read(root, RESTRICTED_SESSIONS), read(root, RESTRICTED_MILESTONES))
    assert not found, "\n  " + "\n  ".join(found)


def case_no_file_allows_remote_debugging(root: Path) -> None:
    found = tree_remote_debugging_violations(root)
    assert not found, "\n  " + "\n  ".join(found)


# The kiosk paragraph as (b) left it, before (d) amended it.
KIOSK_PARAGRAPH_BEFORE_D = """\
The restricted browser is additionally **kiosk-locked** so that _no sequence of
clicks/keystrokes_ can reach a secret: DevTools disabled by the mandatory
Chrome policy `DeveloperToolsAvailability=2` (`DeveloperToolsDisallowed`, see
[Kiosk lock policy](#kiosk-lock-policy)), URL
blocklist for `javascript:`/`view-source:`/`chrome://`/`file:`, no extensions, no
address-bar scripting, downloads routed to the broker path. This closes the
"vision agent opens DevTools and reads `document.cookie`" hole."""

# Policy files as M2 might generate them, each with one defect the tree scan
# must find (file, text, what the violation says), and correct ones it must
# pass (file, text).
REMOTE_DEBUGGING_POLICIES = (
    ("policy.json", '{"DeveloperToolsAvailability": 2, "RemoteDebuggingAllowed": true}', "set to true"),
    ("policy.json", '{"RemoteDebuggingAllowed": "false"}', 'set to "false"'),
    ("policy.json", '{"RemoteDebuggingAllowed": 0}', "set to 0"),
    ("policy.json", '{"RemoteDebuggingAllowed": False}', "set to False"),
    ("policy.yaml", "RemoteDebuggingAllowed: True", "set to True"),
    ("policy.cmd", 'reg add HKLM\\Software\\Policies\\Chromium /v RemoteDebuggingAllowed /t REG_DWORD /d 1',
     "set to 1"),
    ("policy.reg", '"RemoteDebuggingAllowed"=dword:00000001', "set to dword:00000001"),
    ("policy.nix", 'programs.chromium.extraOpts = { "RemoteDebuggingAllowed" = true; };', "set to true"),
)
GOOD_REMOTE_DEBUGGING_POLICIES = (
    ("policy.json", '{"DeveloperToolsAvailability": 2, "RemoteDebuggingAllowed": false}'),
    ("policy.yaml", "RemoteDebuggingAllowed: false"),
    ("policy.py", 'POLICY = {"DeveloperToolsAvailability": 2, "RemoteDebuggingAllowed": False}'),
    ("policy.cmd", 'reg add HKLM\\Software\\Policies\\Chromium /v RemoteDebuggingAllowed /t REG_DWORD /d 0'),
    ("policy.reg", '"RemoteDebuggingAllowed"=dword:00000000'),
    ("policy.nix", 'programs.chromium.extraOpts = { "RemoteDebuggingAllowed" = false; };'),
    ("notes.md", "The lock sets `RemoteDebuggingAllowed=false`; `RemoteDebuggingAllowed` controls whether it starts."),
)
# One-line reverts of the amended tree (what -> file, text, its revert), each of
# which the checker must refuse.
REMOTE_DEBUGGING_MUTATIONS = {
    "the policy allows remote debugging": (RESTRICTED_SESSIONS,
        "by the mandatory policy `RemoteDebuggingAllowed=false`", "by the mandatory policy `RemoteDebuggingAllowed=true`"),
    "the kiosk paragraph refuses named switches only": (RESTRICTED_SESSIONS,
        "every `remote-debugging-*` switch, `--remote-debugging-port`,", "the `--remote-debugging-port`,"),
    "a string or an integer taken for a boolean": (RESTRICTED_SESSIONS,
        "  `\"false\"` and the integer `0` are not booleans: Chrome marked either one",
        "  `\"false\"` and the integer `0` work as well: Chrome marked either one"),
    "the directory shared with other browsers": (RESTRICTED_SESSIONS,
        "- **The kiosk's managed policy directory is read by no other browser, and",
        "- **The kiosk's managed policy directory is shared with other browsers, and"),
    "a second policy file accepted": (RESTRICTED_SESSIONS,
        "  back to `true`: the browser domain refuses to start a restricted instance",
        "  back to `true`: the browser domain may start a restricted instance"),
    "the probe launch dropped": (RESTRICTED_SESSIONS,
        "- **A probe launch proves the policy is in force.**", "- **A probe launch is optional.**"),
    "the probe fails open": (RESTRICTED_SESSIONS,
        "  build that words the log line differently fails closed: nothing is served",
        "  build that words the log line differently fails open: everything is served"),
    "one spelling only": (RESTRICTED_SESSIONS,
        "  listen on. It refuses them in either spelling (`--switch=value` and",
        "  listen on. It refuses them in one spelling (`--switch=value` and"),
    "the start URL left unchecked": (RESTRICTED_SESSIONS,
        "  launcher checks the final argument list, the start URL included, as",
        "  launcher checks the switches it adds itself, as"),
    "a case-sensitive compare": (RESTRICTED_SESSIONS,
        "  prefix, takes the name before the first `=`, and compares it in any letter",
        "  prefix, takes the name before the first `=`, and compares it in lower"),
    "inherited descriptors kept": (RESTRICTED_SESSIONS,
        "  browser with no inherited file descriptor above 2.", "  browser with the descriptors it inherits."),
    "the single-dash spelling let through": (RESTRICTED_SESSIONS,
        "**The rule also refuses the single-dash spelling.**", "**The rule matches the two-dash names.**"),
    "an endpoint reachable from the agent domain": (RESTRICTED_SESSIONS,
        "**No CDP endpoint is reachable from the agent domain.**",
        "**A CDP endpoint is reachable from the agent domain only through the broker.**"),
    "the endpoint checked after the RPC serves the instance": (RESTRICTED_SESSIONS,
        "  browser's start page has loaded, before the restricted RPC serves the",
        "  browser's start page has loaded, after the restricted RPC serves the"),
    "the RPC relays CDP": (RESTRICTED_SESSIONS,
        "  domain only through the restricted RPC, which omits raw CDP (M1's",
        "  domain only through the restricted RPC, which relays raw CDP (M1's"),
    "the pipe reopened without an amendment": (RESTRICTED_SESSIONS,
        "  `RemoteDebuggingAllowed=false`, which takes an amendment of this section. If",
        "  `RemoteDebuggingAllowed=false`, which the broker may do. If"),
    "the pipe's descriptors handed to the agent": (RESTRICTED_SESSIONS,
        "  creates them for that one launch, no process of the agent domain inherits,",
        "  creates them for that one launch, and a process of the agent domain inherits,"),
    "the CDP threat row dropped": (RESTRICTED_SESSIONS, "| KIOSK-T7 ", "| KIOSK-T70 "),
    "value 2 taken for the whole lock": (RESTRICTED_SESSIONS,
        "`RemoteDebuggingAllowed=false` is what keeps the endpoint from starting",
        "value `2` keeps the endpoint from starting"),
    "the shared-directory threat row dropped": (RESTRICTED_SESSIONS, "| KIOSK-T11 ", "| KIOSK-T111 "),
    "the launcher test lets the slash through": (RESTRICTED_SESSIONS,
        "  dash, with a `/` prefix, in upper case, with surrounding whitespace and as",
        "  dash, in upper case, with surrounding whitespace and as"),
    "the e2e criterion without its negative control": (RESTRICTED_SESSIONS,
        "The negative control: without", "Without"),
    "value 2 said to stop the protocol": (RESTRICTED_SESSIONS,
        "  browser target still answers; `RemoteDebuggingAllowed=false` keeps it from",
        "  browser target still answers; nothing else keeps it from"),
    "the pipe reopened at will (open question 5)": (RESTRICTED_SESSIONS,
        "   no answer either: reopening it means giving up the policy, which takes an",
        "   no answer either unless the owner reopens it, which takes an"),
    "open question 6 dropped": (RESTRICTED_SESSIONS,
        "6. **Where the kiosk's browser policy lives**", "6. **Later**"),
    "the launcher test dropped from M2": (RESTRICTED_MILESTONES,
        "- test_name: test_kiosk_launcher_refuses_remote_debugging_switches",
        "- test_name: test_kiosk_launcher_checks_its_switches"),
    "M2 lets the single dash through": (RESTRICTED_MILESTONES,
        "with a single leading dash or `/`, in any letter case, ", "in any letter case, "),
    "M2's launcher test without the prefixes": (RESTRICTED_MILESTONES,
        "with a single leading dash, with a `/` prefix, in upper case, with surrounding whitespace and as the "
        "start URL, are refused before any browser starts", "are refused before any browser starts"),
    "M2's policy test accepts a second file": (RESTRICTED_MILESTONES,
        " or a second file in the directory that sets `true` fails it", " fails it"),
    "the e2e no longer tries CDP": (RESTRICTED_MILESTONES, "and neither does a CDP attempt", "and that is all"),
    "M2's e2e without its negative control": (RESTRICTED_MILESTONES,
        "      negative_control: without the policy file the same `--remote-debugging-port=0` launch",
        "      negative_control: none, the same `--remote-debugging-port=0` launch"),
}


def case_remote_debugging_checks_catch_a_revert(root: Path) -> None:
    """Falsification for (d): the checker fails on the kiosk paragraph as (b)
    left it, on the wording before both amendments, on one-line reverts of the
    amended tree, and on policy files with a wrong value, while it passes the
    amended tree itself and the correct policy files (the control)."""
    del root  # fixture text and this checkout only
    spec, milestones = read(ROOT, RESTRICTED_SESSIONS), read(ROOT, RESTRICTED_MILESTONES)
    control = remote_debugging_violations(spec, milestones)
    assert not control, f"control: the amended tree is refused: {control}"

    match = KIOSK_PARAGRAPH.search(spec)
    assert match, f"no kiosk paragraph in {RESTRICTED_SESSIONS}"
    reverted = spec.replace(match.group(0), KIOSK_PARAGRAPH_BEFORE_D, 1)
    found = remote_debugging_violations(reverted, milestones)
    assert any("kiosk paragraph does not set RemoteDebuggingAllowed=false" in v for v in found), found
    assert all(any(f"kiosk paragraph does not refuse {s}" in v for v in found) for s in REMOTE_DEBUGGING_SWITCHES), found

    old = remote_debugging_violations(OLD_RESTRICTED_SESSIONS, OLD_RESTRICTED_MILESTONES)
    assert any(f"no heading {NO_REMOTE_DEBUGGING!r}" in v for v in old), old
    assert any("threat row KIOSK-T7" in v for v in old), old
    assert any("M2 has no test_kiosk_policy_disallows_remote_debugging" in v for v in old), old
    assert any("M2 has no test_kiosk_launcher_refuses_remote_debugging_switches" in v for v in old), old
    assert any("e2e_kiosk_no_clickpath_reveals_cookie lost: and neither does a CDP attempt" in v for v in old), old

    texts = {RESTRICTED_SESSIONS: spec, RESTRICTED_MILESTONES: milestones}
    for what, (rel, good, bad) in REMOTE_DEBUGGING_MUTATIONS.items():
        assert texts[rel].count(good) == 1, f"mutation {what!r}: {good!r} is not once in {rel}"
        mutated = dict(texts, **{rel: texts[rel].replace(good, bad, 1)})
        assert remote_debugging_violations(mutated[RESTRICTED_SESSIONS], mutated[RESTRICTED_MILESTONES]), \
            f"mutation {what!r} was not caught"

    for rel, policy, expected in REMOTE_DEBUGGING_POLICIES:
        found = remote_debugging_policy_violations(rel, policy)
        assert any(expected in v for v in found), f"{rel}: {policy!r} was not caught: {found}"
    for rel, policy in GOOD_REMOTE_DEBUGGING_POLICIES:
        assert not remote_debugging_policy_violations(rel, policy), f"{rel}: {policy!r} was refused"

    # The tree scan skips the issue records and the other repository, and
    # nothing else: a path that only starts or ends like them is scanned.
    for rel in ("issues/2026-12-10-a-finding.org", "platform/policy.json", THIS_FILE):
        assert not is_scanned(rel), f"{rel} is scanned"
    for rel in ("issues.json", "issues-policy.json", "docs/issues/policy.json", "nix/policy.nix",
                RESTRICTED_SESSIONS, RESTRICTED_MILESTONES):
        assert is_scanned(rel), f"{rel} is not scanned"


# -- guards -------------------------------------------------------------------


def case_controls_find_their_anchors(root: Path) -> None:
    """Vacuity guard: each file still holds a heading or line that predates the
    amendments, so a checker that finds nothing has read the right file."""
    anchors = {
        HUB_TRUST: ("### HTRUST-AREQ2: For an untrusted hub, the local daemon verifies TEE attestations and authorizes the hub",
                    "## Verification by the daemon"),
        COMPUTE_REMEDIES: ("### Attestation",),
        EXECUTOR_ENROLLMENT: ("3. **K3**: the executor generates its key and sends a CSR, so the server",),
        RESTRICTED_SESSIONS: ('### Restricted ("kiosk") session', "## Open questions",
                              "The restricted browser is additionally **kiosk-locked** so that _no sequence of"),
        RESTRICTED_MILESTONES: ("** M2: Kiosk lockdown of the restricted browser",),
        PRIVILEGED_PREREQUISITES: ("### BP-6: Bootstrap privileged, then drop immediately",
                                   "## 8. Acceptance invariants"),
        SUDO_BROKER: ("### POSIX (Linux / macOS)", "## Privileged execution & the terminal illusion",
                      "## Security considerations"),
        PRIVILEGED_DAEMON: ("### Requested identities are authorised against the peer",),
    }
    missing = [f"{rel}: {anchor!r}" for rel, wanted in anchors.items()
               for anchor in wanted if anchor not in read(root, rel)]
    assert not missing, "anchors missing (a checker would read the wrong text):\n  " + "\n  ".join(missing)


# The wording each amendment replaced, as it stood on origin/agents e7c671020.
OLD_HUB_TRUST = """\
## Executor endorsement

```text
ExecutorEndorsement
  version        1
  hub            the hub's identity (its TLS public key fingerprint and URL)
  executor_id    the executor's id at that hub
  executor_key   SHA-256 of the executor's enrollment public key
  tee            { vendor: amd-sev-snp | intel-tdx, measurement, image: <name>@<digest>, tcb }
  report_digest  SHA-256 of the attestation report that was verified
```

## Verification by the daemon

2. The daemon sends its own nonce to the executor (relayed by the hub, which
   cannot alter what the CPU signs) and receives a report whose report data
   binds the nonce and `executor_key`.
"""

OLD_COMPUTE_REMEDIES = """\
### Attestation

The report must bind the verifier's nonce and the executor's enrollment key, and
its launch measurement must be in the list of managed-executor image
measurements signed by the Agent Harbor release key.
"""

OLD_EXECUTOR_ENROLLMENT = """\
3. **K3**: the executor generates its key and sends a CSR, so the server
   never holds or ships a private key; hardware-backed keys (TPM, cloud KMS)
   where the host has them; key rotation.
4. **K4**: the Windows guest runtime.
"""


OLD_RESTRICTED_SESSIONS = """\
### Restricted ("kiosk") session

The restricted browser is additionally **kiosk-locked** so that _no sequence of
clicks/keystrokes_ can reach a secret: DevTools disabled
(`DeveloperToolsAvailability=DisallowedForForceInstalledExtensions`/off), URL
blocklist for `javascript:`/`view-source:`/`chrome://`/`file:`, no extensions, no
address-bar scripting, downloads routed to the broker path.

## Security domains
"""

OLD_RESTRICTED_MILESTONES = """\
** M2: Kiosk lockdown of the restricted browser
*** Deliverables
    - [ ] DevTools disabled; URL blocklist for `javascript:` / `view-source:` / `chrome://` / `file:`; no extensions
*** Verification
    - test_name: e2e_kiosk_no_clickpath_reveals_cookie
      status: pending

** M3: Egress broker + origin allowlist
"""

OLD_PRIVILEGED_PREREQUISITES = """\
### BP-6: Bootstrap privileged, then drop immediately

The privileged-prerequisite executor is a separate component whose explicit
duty is replaying approved prerequisite operations. It is not
`ah-fs-snapshots-daemon`. The filesystem daemon's public protocol remains
limited to filesystem and sandbox duties and MUST NOT expose `RunElevated`,
`RegisterDecisionToken`, or another generic command-execution request.

For Agent Harbor's own checkouts the filesystem snapshot daemon is a
**per-worktree** prerequisite, not a per-host one.

## 8. Acceptance invariants

10. Advertised unattended reboot recovery has a real integration proof for its
    privileged and unprivileged preparation paths.

## References
"""

OLD_SUDO_BROKER = """\
## Implementation Status

- Status: Implemented (`✓`)
- Privileged execution integration: `✓` ([`crates/ah-fs-snapshots-daemon`](../../crates/ah-fs-snapshots-daemon))

### POSIX (Linux / macOS)

1. **Privileged daemon available** (preferred): the approved command is sent to
   [`ah-fs-snapshots-daemon`](Privileged-Daemon.md) — which already runs as
   `root` — via a new `RunElevated` request (see below).

## Privileged execution & the terminal illusion

When no privileged daemon is present, the per-session broker runs the command
itself under `sudo -n`.

## Security considerations

- **Fail-closed**: any broker/daemon/transport error denies the invocation.

## Platform matrix
"""

OLD_PRIVILEGED_DAEMON = """\
### Requested identities are authorised against the peer

`RunElevated` also carries `run_as_uid`/`run_as_gid`. It is authorised by its
single-use decision token, which must bind exactly that identity.

## Wire protocol
"""

# Policy files as M2 might generate them, each with one defect the tree scan
# must find, and the correct one it must pass.
GENERATED_POLICIES = {
    '{"DeveloperToolsAvailability": 0}': "set to 0",
    '{"DeveloperToolsAvailability": 1}': "set to 1",
    '{"DeveloperToolsAvailability": "2"}': 'set to "2"',
    "DeveloperToolsAvailability: DisallowedForForceInstalledExtensions": "set to DisallowedForForceInstalledExtensions",
    '{"DeveloperToolsAvailability": 2, "DeveloperToolsAvailabilityAllowlist": ["https://bank.example/*"]}':
        "Allowlist has an entry",
    'reg add HKLM\\Software\\Policies\\Google\\Chrome /v DeveloperToolsAvailability /t REG_DWORD /d 0': "set to 0",
    'programs.chromium.extraOpts = { "DeveloperToolsAvailability" = 0; };': "set to 0",
}
GOOD_POLICIES = (
    '{"DeveloperToolsAvailability": 2, "URLBlocklist": ["view-source:*"]}',
    'programs.chromium.extraOpts = { "DeveloperToolsAvailability" = 2; };',
    "The lock sets `DeveloperToolsAvailability=2`, with `DeveloperToolsAvailabilityAllowlist` unset.",
)


def case_checks_catch_the_old_wording(root: Path) -> None:
    """Falsification: every checker fails on the wording its amendment replaced,
    and on a single-line revert of the amendment's key sentence."""
    del root  # fixture text only
    old = hub_trust_violations(OLD_HUB_TRUST, OLD_COMPUTE_REMEDIES, OLD_EXECUTOR_ENROLLMENT)
    assert any("enrollment public key" in v for v in old), old
    assert any("Compute-Remedies" in v and "enrollment key" in v for v in old), old
    assert any("K3 step" in v for v in old), old

    # One-line mutations of the amended tree: each must be caught on its own.
    hub_trust = read(ROOT, HUB_TRUST)
    mutations = {
        "executor_key back to the enrollment key": (
            "executor_key   SHA-256 of the executor's attested key",
            "executor_key   SHA-256 of the executor's enrollment public key"),
        "report data without the hub": (
            '"agent-harbor/hub-trust/executor-key/v1" ‖ nonce ‖ hub ‖ SPKI(attested key)',
            '"agent-harbor/hub-trust/executor-key/v1" ‖ nonce ‖ SPKI(attested key)'),
        "TDX checked by MRTD alone": ("`MRTD` and `RTMR[0]` to `RTMR[2]`", "`MRTD`"),
    }
    for what, (good, bad) in mutations.items():
        assert good in hub_trust, f"mutation {what!r}: {good!r} is not in {HUB_TRUST}"
        mutated = hub_trust.replace(good, bad, 1)
        assert hub_trust_violations(
            mutated, read(ROOT, COMPUTE_REMEDIES), read(ROOT, EXECUTOR_ENROLLMENT)
        ), f"mutation {what!r} was not caught"

    old = kiosk_violations(OLD_RESTRICTED_SESSIONS, OLD_RESTRICTED_MILESTONES)
    assert any("set to DisallowedForForceInstalledExtensions" in v for v in old), old
    assert any("does not name DeveloperToolsAvailability=2" in v for v in old), old
    assert any("test_kiosk_policy_disallows_devtools" in v for v in old), old
    for policy, expected in GENERATED_POLICIES.items():
        found = devtools_policy_violations("policy.json", policy)
        assert any(expected in v for v in found), f"{policy!r} was not caught: {found}"
    for policy in GOOD_POLICIES:
        assert not devtools_policy_violations("policy.json", policy), f"{policy!r} was refused"
    spec = read(ROOT, RESTRICTED_SESSIONS)
    for good, bad in (("`DeveloperToolsAvailability=2` (`DeveloperToolsDisallowed`",
                       "`DeveloperToolsAvailability=0` (`DeveloperToolsDisallowed`"),
                      ("**`DeveloperToolsAvailabilityAllowlist` is unset.**",
                       "**`DeveloperToolsAvailabilityAllowlist` may list the bank.**")):
        assert good in spec, f"{good!r} is not in {RESTRICTED_SESSIONS}"
        assert kiosk_violations(spec.replace(good, bad, 1), read(ROOT, RESTRICTED_MILESTONES)), \
            f"mutation {bad!r} was not caught"

    old = elevation_violations(OLD_PRIVILEGED_PREREQUISITES, OLD_SUDO_BROKER, OLD_PRIVILEGED_DAEMON)
    assert any(f"no heading {RECONCILIATION!r}" in v for v in old), old
    assert any("invariant 11" in v for v in old), old
    assert any("BP-6: missing: the note links the reconciliation" in v for v in old), old
    assert any(PRIVILEGED_DAEMON in v for v in old), old
    assert not any("BP-6 no longer forbids" in v for v in old), "the old BP-6 prohibition was refused"
    texts = {
        PRIVILEGED_PREREQUISITES: read(ROOT, PRIVILEGED_PREREQUISITES),
        SUDO_BROKER: read(ROOT, SUDO_BROKER),
        PRIVILEGED_DAEMON: read(ROOT, PRIVILEGED_DAEMON),
    }
    mutations = {
        "BP-6 relaxed": (PRIVILEGED_PREREQUISITES, "MUST NOT expose `RunElevated`,", "MAY expose `RunElevated`,"),
        "the test daemon dropped from the prohibition": (
            PRIVILEGED_PREREQUISITES, "test daemon below included", "test daemon below excluded"),
        "the recommendation turned to Option C": (
            SUDO_BROKER, "**Recommendation: Option A.**", "**Recommendation: Option C.**"),
        "the test daemon gated by dev mode instead": (
            SUDO_BROKER, "answers them with an `Error` before it", "answers them with an `Error` unless dev mode is on, before it"),
        "a threat row dropped": (SUDO_BROKER, "| ELEV-T3 ", "| ELEV-T9 "),
    }
    for what, (rel, good, bad) in mutations.items():
        assert texts[rel].count(good) == 1, f"mutation {what!r}: {good!r} is not once in {rel}"
        mutated = dict(texts, **{rel: texts[rel].replace(good, bad, 1)})
        assert elevation_violations(
            mutated[PRIVILEGED_PREREQUISITES], mutated[SUDO_BROKER], mutated[PRIVILEGED_DAEMON]
        ), f"mutation {what!r} was not caught"


def case_ci_runs_this_check(root: Path) -> None:
    justfile = read(root, "Justfile")
    assert re.search(r"^test-security-spec-amendments(?: [^:\n]*)?:\n\s+@python3 -I .*tests/security_spec_amendments_test\.py",
                     justfile, re.MULTILINE), "Justfile has no test-security-spec-amendments recipe"
    ci = read(root, ".github/workflows/ci.yml")
    lint = re.search(r"^  lint:\n(.*?)(?=^  [A-Za-z0-9_-]+:\n)", ci, re.MULTILINE | re.DOTALL)
    assert lint, "ci.yml has no lint job"
    assert "run: just test-security-spec-amendments" in lint.group(1), \
        "ci.yml's lint job does not run just test-security-spec-amendments"


CASES = (
    case_controls_find_their_anchors,
    case_checks_catch_the_old_wording,
    case_hub_trust_binds_the_endorsed_key_to_the_attested_boot,
    case_kiosk_lock_disallows_devtools,
    case_no_file_gives_devtools_another_value,
    case_elevation_stays_off_the_snapshot_daemon,
    case_remote_debugging_checks_catch_a_revert,
    case_kiosk_lock_bans_remote_debugging,
    case_no_file_allows_remote_debugging,
    case_ci_runs_this_check,
)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=ROOT,
                        help="checkout to read (default: the one holding this file)")
    root = parser.parse_args(argv).root.resolve()
    failed = 0
    for case in CASES:
        try:
            case(root)
        except AssertionError as err:
            failed += 1
            print(f"FAIL {case.__name__}: {err}")
        except Exception:  # noqa: BLE001 - report any crash as a failure of that case
            failed += 1
            print(f"FAIL {case.__name__}: crashed")
            traceback.print_exc()
        else:
            print(f"ok   {case.__name__}")
    print(f"{len(CASES) - failed} of {len(CASES)} cases passed ({root})")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
