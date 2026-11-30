#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The hosted-local smoke check controls its server's log level; the serve script does not.

`scripts/hosted-local-smoke.sh` is the gate the Justfile designates for
reporting a green on the real-hosted surface, and one of the three checks whose
conjunction is its verdict asserts a `tracing::info!` event
(`third_party_posture`). A check that asserts a log line must CONTROL the log
level of the process it launches.

It did not. `ah_logging::init_with_writer` builds its filter with
`EnvFilter::try_from_default_env()`, so a `RUST_LOG` in the caller's
environment outranks the binary's own `info` default
(`--log-level` defaults to `info` in crates/ah-rest-server/src/main.rs). On
2026-11-30 an agent session carrying `RUST_LOG=error` ran the gate and got
2/3 with a real PostgreSQL answering and a real server on its bind address.
Measured against one binary with nothing else varied: `RUST_LOG` unset -> 25
INFO lines, `=error` -> none, `=info` -> 25. So the stack was healthy and the
gate's own inheritance was the whole fault.

The fix belongs on the SMOKE side, not the serve side. Pinning the level in
`scripts/hosted-local-serve.sh` would be inert for exactly the case that
caused the failure -- a `${RUST_LOG:-info}` default never fires when the
caller already set `RUST_LOG` -- and it would also take away the override an
operator running `just start-rest-server-hosted-local` in the foreground
expects to have. Property 5 below pins that decision so the inert edit is not
reintroduced.

Nothing here mocks or stubs: it reads the two shipped scripts. Run with
`--mutations` (the default) it additionally proves itself by mutation, so a
single invocation carries the evidence that the contract can fail.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import shutil
import sys
import tempfile

DEFAULT_ROOT = Path(__file__).resolve().parent.parent

SMOKE = "scripts/hosted-local-smoke.sh"
SERVE = "scripts/hosted-local-serve.sh"

# Levels at which a `tracing::info!` event is recorded. A default outside this
# set discards the very line check 3 asserts.
LEVELS_ADMITTING_INFO = ("trace", "debug", "info")

# The launch, as one logical line: `env RUST_LOG=<the forced value>` governing
# the `bash scripts/hosted-local-serve.sh` that follows, across the backslash
# continuation the script uses for readability.
LAUNCH_RE = re.compile(
    r"env\s+RUST_LOG=\"\$(?:\{)?AH_HOSTED_LOCAL_SMOKE_RUST_LOG(?:\})?\""
    r"(?:\s|\\\n)+bash\s+scripts/hosted-local-serve\.sh",
)

# The forced value's own default.
# Greedy to the line's end so a NESTED default (`${RUST_LOG:-info}`) is
# captured and reported as what it is, rather than falling through to "no
# default of the expected form" and misdescribing it.
DEFAULT_RE = re.compile(
    r"^AH_HOSTED_LOCAL_SMOKE_RUST_LOG=\"\$\{AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-(.*)\}\"\s*$",
    re.MULTILINE,
)


def check(root: Path) -> list[str]:
    """Return a human-readable failure for each violated property."""
    failures: list[str] = []
    smoke_path, serve_path = root / SMOKE, root / SERVE
    for path in (smoke_path, serve_path):
        if not path.is_file():
            return [f"{path.relative_to(root)} is missing"]
    smoke, serve = smoke_path.read_text(), serve_path.read_text()

    # 1. The launch forces the level rather than inheriting it.
    if not LAUNCH_RE.search(smoke):
        failures.append(
            f"{SMOKE}: the serve-script launch does not force RUST_LOG from "
            "AH_HOSTED_LOCAL_SMOKE_RUST_LOG. Check 3 asserts a tracing::info! "
            "event, so a launch that inherits the caller's RUST_LOG fails "
            "whenever the caller is quieter than info, with a healthy stack."
        )

    # 2 and 3. Its default is independent of the caller, and admits an info event.
    match = DEFAULT_RE.search(smoke)
    if match is None:
        failures.append(
            f"{SMOKE}: no AH_HOSTED_LOCAL_SMOKE_RUST_LOG default of the form "
            '`AH_HOSTED_LOCAL_SMOKE_RUST_LOG="${AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-<level>}"`'
        )
    else:
        default = match.group(1)
        if "RUST_LOG" in default or "$" in default:
            failures.append(
                f"{SMOKE}: AH_HOSTED_LOCAL_SMOKE_RUST_LOG defaults to {default!r}, "
                "which derives from the environment. The point of the variable is "
                "to be immune to the caller's RUST_LOG; a default that reads it "
                "reintroduces the failure."
            )
        elif default.split(",")[0].strip().lower() not in LEVELS_ADMITTING_INFO:
            failures.append(
                f"{SMOKE}: AH_HOSTED_LOCAL_SMOKE_RUST_LOG defaults to {default!r}, "
                "at which a tracing::info! event is discarded, so check 3 cannot "
                f"pass. Use one of {', '.join(LEVELS_ADMITTING_INFO)}."
            )

    # 4. The assertion the level exists to satisfy is still made. A green that
    #    no longer names the third-party refusal is the failure this gate was
    #    built to prevent, and relaxing the assertion is the tempting way to
    #    make a red gate green.
    #    Tested as the operative MATCHER rather than as a substring of the
    #    file: both strings also occur in this script's comments and in its
    #    PASS message, so `"..." in smoke` stays true when the comparison
    #    itself has been replaced by a constant. The mutation arm below caught
    #    exactly that in this contract's first draft.
    def matched_by_a_grep(needle: str) -> bool:
        return any(
            needle in line and "grep" in line
            for line in (raw.strip() for raw in smoke.splitlines())
            if not line.startswith("#")
        )

    if not matched_by_a_grep("third_party_posture"):
        failures.append(
            f"{SMOKE}: no live matcher for the third_party_posture line "
            "(the name occurs only in comments or in prose)"
        )
    if not matched_by_a_grep("third_party_clients_enabled=false"):
        failures.append(
            f"{SMOKE}: nothing matches third_party_clients_enabled=false any more. "
            "The posture line exists so a green names the refusal it was measured "
            "under; a bare line match would pass for an armed and a disarmed "
            "interlock alike."
        )

    # 5. The serve script leaves the level to its caller.
    for line in serve.splitlines():
        stripped = line.strip()
        if stripped.startswith("#"):
            continue
        if re.search(r"\bRUST_LOG=", stripped):
            failures.append(
                f"{SERVE}: sets RUST_LOG ({stripped!r}). The level belongs to the "
                "caller here: `just start-rest-server-hosted-local` is the "
                "documented foreground way to run this server and an operator's "
                "own RUST_LOG must keep working. A `${RUST_LOG:-info}` default is "
                "also inert for the case that motivated this contract, since it "
                "never fires when the caller already set RUST_LOG."
            )
    return failures


# name -> (file, old, new). Each `old` must occur exactly once in that file.
# Every entry is a change that reads as harmless and puts the gate back where
# it was, or quietly removes what the gate establishes.
MUTATIONS: dict[str, tuple[str, str, str]] = {
    "launch-inherits-again": (
        SMOKE,
        'env RUST_LOG="$AH_HOSTED_LOCAL_SMOKE_RUST_LOG" \\\n  bash scripts/hosted-local-serve.sh',
        "bash scripts/hosted-local-serve.sh",
    ),
    "default-reads-the-caller": (
        SMOKE,
        'AH_HOSTED_LOCAL_SMOKE_RUST_LOG="${AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-info}"',
        'AH_HOSTED_LOCAL_SMOKE_RUST_LOG="${AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-${RUST_LOG:-info}}"',
    ),
    "default-too-quiet-for-info": (
        SMOKE,
        'AH_HOSTED_LOCAL_SMOKE_RUST_LOG="${AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-info}"',
        'AH_HOSTED_LOCAL_SMOKE_RUST_LOG="${AH_HOSTED_LOCAL_SMOKE_RUST_LOG:-warn}"',
    ),
    "assertion-relaxed-to-a-bare-match": (
        SMOKE,
        "elif ! printf '%s' \"$posture_line\" | grep -q 'third_party_clients_enabled=false'; then",
        "elif false; then",
    ),
    "serve-script-pins-the-level": (
        SERVE,
        'exec "$server_bin" \\',
        'export RUST_LOG="${RUST_LOG:-info}"\nexec "$server_bin" \\',
    ),
}

# Everything `check` reads, so the scratch tree is a faithful copy.
FIXTURE_FILES = (SMOKE, SERVE)


def run_mutations(root: Path, only: str | None) -> int:
    names = [only] if only else list(MUTATIONS)
    if only and only not in MUTATIONS:
        print(f"unknown mutation {only!r}; known: {', '.join(MUTATIONS)}", file=sys.stderr)
        return 2
    failures = 0
    with tempfile.TemporaryDirectory(prefix="hosted-local-smoke-log-level-") as tmp:
        scratch = Path(tmp)
        for rel in FIXTURE_FILES:
            dest = scratch / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(root / rel, dest)

        # The unchanged copy must pass first, or a later rejection is
        # attributable to the copy rather than to the mutation.
        baseline = check(scratch)
        if baseline:
            print("MUTATION HARNESS ABORT: the unchanged copy does not pass, so no", file=sys.stderr)
            print("rejection below would be attributable to its mutation:", file=sys.stderr)
            for failure in baseline:
                print(f"  - {failure}", file=sys.stderr)
            return 2

        for name in names:
            rel, old, new = MUTATIONS[name]
            path = scratch / rel
            original = path.read_text()
            count = original.count(old)
            if count != 1:
                print(f"  [BROKEN] {name}: its anchor occurs {count} times in {rel}, not once")
                failures += 1
                continue
            path.write_text(original.replace(old, new))
            found = check(scratch)
            path.write_text(original)
            if found:
                print(f"  [rejected] {name}: {found[0].splitlines()[0]}")
            else:
                print(f"  [NOT REJECTED] {name}: the contract passes on this mutation")
                failures += 1
    return 1 if failures else 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT)
    parser.add_argument(
        "--no-mutations",
        action="store_true",
        help="check the tree only, skipping the contract's own proof",
    )
    parser.add_argument("--only", help="run a single mutation by name")
    args = parser.parse_args()

    root = args.root.resolve()
    failures = check(root)
    for failure in failures:
        print(f"FAIL {failure}")
    if not failures:
        print(f"ok: {SMOKE} forces its server's log level; {SERVE} leaves it to the caller")

    status = 1 if failures else 0
    if not args.no_mutations:
        print("proving the contract by mutation:")
        status = run_mutations(root, args.only) or status
    return status


if __name__ == "__main__":
    sys.exit(main())
