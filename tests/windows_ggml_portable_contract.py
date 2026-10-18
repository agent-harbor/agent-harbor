#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Every Windows `ah.exe` build compiles whisper.cpp's ggml for a portable CPU.

whisper.cpp (statically linked through ah-cli's `voice` feature) compiles ggml
for the build machine's CPU unless told otherwise: its CMake enables
GGML_NATIVE whenever it is not cross-compiling and SOURCE_DATE_EPOCH is unset,
and native mode on MSVC/clang-cl means /arch:AVX2. The resulting `ah.exe` died
with STATUS_ILLEGAL_INSTRUCTION (a BMI2 `shlx`), before printing anything, on
the eph-win-x64-release runner, failing the v0.6.5-v0.6.7 releases. See the
resolved issue, in git history: issues/2026-10-11-windows-ah-exe-dies-with-illegal-instruction-on-cpus-without-bmi2.org.

The contract asks `just` itself what each Windows CLI recipe runs (`just
--dry-run`, so the variable expansion is just's, not a re-implementation) and
requires every ggml switch that would otherwise enable instructions above the
portable baseline to be OFF in that command's environment. A Windows build that
compiles the voice feature without such a recipe entry is a failure too, so a
new recipe cannot quietly bypass the rule.

Each check is proven to bite: `mutation_suite` removes or flips a switch in a
copy of the real Justfile and requires the contract to reject the result.
"""

from __future__ import annotations

from pathlib import Path
import re
import shlex
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
JUSTFILE = ROOT / "Justfile"

# Recipe -> the ggml switches that must be OFF in its environment. On x86_64,
# turning GGML_NATIVE off makes ggml default SSE4.2/AVX/AVX2/BMI2/FMA/F16C to ON
# (the INS_ENB rule in ggml/CMakeLists.txt), so each one above the baseline has
# to be switched off explicitly; on aarch64 the non-native default is the
# generic ARMv8 baseline.
REQUIRED_OFF = {
    "build-cli-windows-x64": [
        "GGML_NATIVE",
        "GGML_AVX",
        "GGML_AVX2",
        "GGML_BMI2",
        "GGML_FMA",
        "GGML_F16C",
    ],
    "build-cli-windows-arm64": ["GGML_NATIVE"],
}

# A cargo build that links whisper.cpp: the voice feature or one that implies it.
VOICE_FEATURE = re.compile(r"--features\s+\S*\b(voice|local-whisper)\b")


class ContractError(Exception):
    pass


def dry_run(justfile: Path, recipe: str) -> str:
    result = subprocess.run(
        ["just", "--justfile", str(justfile), "--working-directory", str(ROOT), "--dry-run", recipe],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise ContractError(f"`just --dry-run {recipe}` failed: {result.stderr.strip()}")
    # just prints the commands it would run on stderr.
    return result.stderr


def env_of(command: str) -> dict[str, str]:
    """The NAME=value assignments an `env ... cargo build` command sets."""
    words = shlex.split(command)
    if not words or words[0] != "env":
        return {}
    assignments: dict[str, str] = {}
    for word in words[1:]:
        if "=" not in word or word.startswith("-"):
            break
        name, value = word.split("=", 1)
        assignments[name] = value
    return assignments


def check(justfile: Path) -> None:
    text = justfile.read_text(encoding="utf-8")

    for recipe, switches in REQUIRED_OFF.items():
        commands = [
            line.strip()
            for line in dry_run(justfile, recipe).splitlines()
            if "cargo build" in line
        ]
        if not commands:
            raise ContractError(f"{recipe}: runs no `cargo build`")
        for command in commands:
            if not VOICE_FEATURE.search(command):
                raise ContractError(
                    f"{recipe}: no longer builds the voice feature; update this contract"
                )
            env = env_of(command)
            for switch in switches:
                if env.get(switch, "").upper() != "OFF":
                    raise ContractError(
                        f"{recipe}: {switch} is {env.get(switch, 'unset')!r}, must be OFF, "
                        f"or ggml compiles for the build machine's CPU"
                    )

    # Every Windows cargo build that links whisper.cpp must be one of the
    # recipes above, so a new one cannot skip the portable switches.
    for match in re.finditer(r"^([a-z0-9-]+)[^\n:]*:[^\n]*\n((?:[ \t]+[^\n]*\n?)*)", text, re.MULTILINE):
        recipe, body = match.group(1), match.group(2)
        if "windows" in body and "cargo build" in body and VOICE_FEATURE.search(body):
            if recipe not in REQUIRED_OFF:
                raise ContractError(
                    f"{recipe}: builds the voice feature for Windows but is not covered "
                    f"by {Path(__file__).name}; add it to REQUIRED_OFF"
                )


def mutation_suite() -> int:
    """Prove each check rejects the regression it exists for."""
    original = JUSTFILE.read_text(encoding="utf-8")
    mutations = {
        "native-left-on": ("GGML_NATIVE=OFF GGML_AVX=OFF", "GGML_AVX=OFF"),
        "avx2-on": ("GGML_AVX2=OFF", "GGML_AVX2=ON"),
        "bmi2-dropped": (" GGML_BMI2=OFF", ""),
        "arm64-native": ('ggml-portable-env-arm64 := "GGML_NATIVE=OFF"', 'ggml-portable-env-arm64 := ""'),
        "x64-env-unused": ("    env {{ggml-portable-env-x64}} CC_x86_64", "    env CC_x86_64"),
        "uncovered-recipe": (
            "build-cli-windows-x64:\n",
            "build-cli-windows-x64-copy:\n"
            "    cargo build --release --target x86_64-pc-windows-msvc --features ah-cli/voice\n\n"
            "build-cli-windows-x64:\n",
        ),
    }
    with tempfile.TemporaryDirectory(prefix="ggml-portable-contract-") as tmp:
        survivors = []
        for name, (old, new) in mutations.items():
            if old not in original:
                raise ContractError(f"mutation {name}: source text missing: {old!r}")
            mutated = Path(tmp) / f"Justfile.{name}"
            mutated.write_text(original.replace(old, new, 1), encoding="utf-8")
            try:
                check(mutated)
            except ContractError:
                continue
            survivors.append(name)
    if survivors:
        raise ContractError(f"mutation(s) accepted: {survivors}")
    return len(mutations)


def main() -> int:
    if shutil.which("just") is None:
        print("just is required (enter the dev shell)", file=sys.stderr)
        return 1
    try:
        check(JUSTFILE)
        rejected = mutation_suite()
    except ContractError as error:
        print(f"windows ggml portable contract failed: {error}", file=sys.stderr)
        return 1
    print(
        "Windows ah.exe builds compile ggml for a portable CPU; "
        f"{rejected} negative mutations rejected"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
