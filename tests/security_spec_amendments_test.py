#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The security amendments of 2026-12-10 keep their wording.

Three design-level security findings of 2026-12-10 amended planned specs. Each
amendment is Proposed and waits for the owner's approval; this check holds the
wording each one put in place, so that a later edit cannot quietly restore the
defect the finding named.

(a) Hub trust: ``specs/Hub-Trust.md`` endorsed "the executor's enrollment
    public key", which the untrusted hub generates at enrollment, and nothing
    bound that key to the boot the attestation report covers. The amendment
    ("Key binding") makes the endorsed key one the executor generated inside
    the attested boot, binds it in the report data with the verifier's nonce
    and the hub, and adds a ``key_binding`` field that every checker requires.
    ``specs/Fleet-Balance/Compute-Remedies.md`` and the K3 step of
    ``specs/Executor-Enrollment.md`` follow it.

No mocks: the checks read the real tree. ``case_checks_catch_the_old_wording``
runs the same checkers on the wording each amendment replaced, to show that each
one fails on it. ``case_controls_find_their_anchors`` is the vacuity guard: the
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
import re
import sys
import traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

HUB_TRUST = "specs/Hub-Trust.md"
COMPUTE_REMEDIES = "specs/Fleet-Balance/Compute-Remedies.md"
EXECUTOR_ENROLLMENT = "specs/Executor-Enrollment.md"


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


# -- guards -------------------------------------------------------------------


def case_controls_find_their_anchors(root: Path) -> None:
    """Vacuity guard: each file still holds a heading or line that predates the
    amendments, so a checker that finds nothing has read the right file."""
    anchors = {
        HUB_TRUST: ("### HTRUST-AREQ2: For an untrusted hub, the local daemon verifies TEE attestations and authorizes the hub",
                    "## Verification by the daemon"),
        COMPUTE_REMEDIES: ("### Attestation",),
        EXECUTOR_ENROLLMENT: ("3. **K3**: the executor generates its key and sends a CSR, so the server",),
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
