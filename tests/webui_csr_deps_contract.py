#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Fail-closed source oracle for the cross-platform WebUI CSR dependency cache."""

from __future__ import annotations

from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent
SOURCE = ROOT / "nix/webui-csr.nix"
# Hard-coded on purpose: this oracle exists to notice an UNANNOUNCED change
# to the pin, so it cannot read the pin it is checking. The cost is that a
# deliberate repin has to move BOTH -- `nix/webui-csr.nix` and this line --
# in the same commit. 2026-10-30: `4179bbe584` moved only the Nix side, and
# `lint` kept failing in `Verify executable Nix flake outputs` on this file
# rather than on the one that had been repinned.
EXPECTED_FINGERPRINT = "ebf18a48f1ddec45f1184dc957a4b8186debb800a48604afc4b0d3264d4283c0"
EXPECTED_CACHE_HASH = "sha256-JEYOUV4LMbZcKC5mtNx6qiB+YlQlqmI/IHymJkG2F4c="


class ContractError(RuntimeError):
    pass


def require_once(source: str, fragment: str) -> None:
    count = source.count(fragment)
    if count != 1:
        raise ContractError(f"expected exactly one {fragment!r}, found {count}")


def section(source: str, start: str, end: str) -> str:
    require_once(source, start)
    require_once(source, end)
    return source[source.index(start) : source.index(end)]


def phase_commands(source: str) -> list[str]:
    """Return executable Nix buildPhase lines, excluding blank/comment lines."""

    if "    dontInstall = true;" in source:
        phase = section(source, "    buildPhase = ''", "    dontInstall = true;")
    else:
        phase = section(source, "    buildPhase = ''", "    installPhase = ''")
    body = phase.split("    buildPhase = ''", 1)[1].split("    '';", 1)[0]
    return [
        line.strip()
        for line in body.splitlines()
        if line.strip() and not line.lstrip().startswith("#")
    ]


def validate(source: str) -> None:
    # The evaluated fingerprint must cover every manifest that the deps-only
    # staging source copies, including the locked platform workspace and the
    # architecture override. Its exact pin is reviewed alongside the FOD hash.
    for fragment in (
        'workspaceMembers = rootPackageJson.workspaces.packages;',
        'localMembers = builtins.filter (m: m != "platform") workspaceMembers;',
        'dependencyManifestFingerprint = builtins.hashString "sha256" (',
        'builtins.toJSON (',
        r'"package.json\n${builtins.readFile ../package.json}"',
        r'"yarn.lock\n${builtins.readFile ../yarn.lock}"',
        r'".yarnrc.yml\n${builtins.readFile ../.yarnrc.yml}"',
        r'"platform/package.json\n${builtins.readFile "${inputs.platform}/package.json"}"',
        r'"deps-architectures.yml\n${dependencyArchitecturesRc}"',
        r'"${m}/package.json\n${builtins.readFile (../. + "/${m}/package.json")}"',
        f'expectedDependencyManifestFingerprint = "{EXPECTED_FINGERPRINT}";',
        'outputHashMode = "recursive";',
        'outputHashAlgo = "sha256";',
        f'outputHash = "{EXPECTED_CACHE_HASH}";',
    ):
        require_once(source, fragment)

    architectures = section(
        source,
        "dependencyArchitecturesRc = ''",
        "  # A fixed-output derivation's store path",
    )
    for fragment in (
        "supportedArchitectures:",
        "os: [linux, darwin]",
        "cpu: [x64, arm64]",
        "libc: [glibc, musl]",
    ):
        require_once(architectures, fragment)

    deps_source = section(source, "  webuiDepsSrc =", "  # ---- Full build source")
    assertion_prefix = deps_source.split(
        'pkgs.runCommandLocal "ah-webui-deps-src"', 1
    )[0]
    expected_assertion_prefix = (
        "  webuiDepsSrc =\n"
        "    assert lib.assertMsg (dependencyManifestFingerprint == expectedDependencyManifestFingerprint)\n"
        '      "WebUI dependency inputs changed: expected fingerprint ${expectedDependencyManifestFingerprint}, got ${dependencyManifestFingerprint}; run `just repin-webui-deps` to repin the fingerprint and fixed-output cache together";\n'
        "    "
    )
    if assertion_prefix != expected_assertion_prefix:
        raise ContractError(
            "fingerprint assertion must compare the exact pins without a bypass"
        )
    for fragment in (
        "assert lib.assertMsg",
        "(dependencyManifestFingerprint == expectedDependencyManifestFingerprint)",
        'pkgs.runCommandLocal "ah-webui-deps-src"',
        'cp ${../package.json} "$out/package.json"',
        'cp ${../yarn.lock} "$out/yarn.lock"',
        'cp ${../.yarnrc.yml} "$out/.yarnrc.yml"',
        'chmod u+w "$out/.yarnrc.yml"',
        "printf '\\n%s\\n' ${lib.escapeShellArg dependencyArchitecturesRc} >> \"$out/.yarnrc.yml\"",
        "${copyMemberManifests}",
        'cp ${inputs.platform}/package.json "$out/platform/package.json"',
        'cp -a ${../.yarn} "$out/.yarn"',
    ):
        require_once(deps_source, fragment)
    ordered = (
        "assert lib.assertMsg",
        "(dependencyManifestFingerprint == expectedDependencyManifestFingerprint)",
        'pkgs.runCommandLocal "ah-webui-deps-src"',
        'cp ${../.yarnrc.yml} "$out/.yarnrc.yml"',
        'chmod u+w "$out/.yarnrc.yml"',
        "printf '\\n%s\\n' ${lib.escapeShellArg dependencyArchitecturesRc}",
        "${copyMemberManifests}",
    )
    if [deps_source.index(fragment) for fragment in ordered] != sorted(
        deps_source.index(fragment) for fragment in ordered
    ):
        raise ContractError("dependency fingerprint, cache staging, or Yarn override reordered")

    build_source = section(source, "  webuiBuildSrc =", "  # ---- Offline yarn cache")
    # The l10n Vite plugin reads webui/l10n at config load, so the hermetic
    # build source must carry it (fleet-review-2, review-l10n-ah-webui-part4d).
    require_once(build_source, 'cp -a ${../webui/l10n} "$out/webui/l10n"')
    if "dependencyArchitecturesRc" in build_source:
        raise ContractError(
            "the ordinary CSR build source must not override host architectures"
        )

    cache = section(source, "  webui-csr-deps =", "  # ---- The CSR bundle")
    for fragment in (
        "src = webuiDepsSrc;",
        "export YARN_ENABLE_GLOBAL_CACHE=false",
        'export YARN_CACHE_FOLDER="$out"',
        "yarn install --immutable --mode=skip-build",
        "dontInstall = true;",
        "dontFixup = true;",
    ):
        require_once(cache, fragment)
    if "outputHash = lib.fakeHash;" in cache or "export YARN_ENABLE_NETWORK=false" in cache:
        raise ContractError(
            "cache fetch cannot use fake hash or disable required network fetch"
        )
    expected_cache_commands = [
        "runHook preBuild",
        'export HOME="$(mktemp -d)"',
        "export YARN_ENABLE_TELEMETRY=0",
        "export YARN_ENABLE_GLOBAL_CACHE=false",
        'export YARN_CACHE_FOLDER="$out"',
        "yarn install --immutable --mode=skip-build",
        "runHook postBuild",
    ]
    if phase_commands(cache) != expected_cache_commands:
        raise ContractError(
            "cache buildPhase must execute exact immutable skip-build Yarn commands without masking"
        )

    csr = section(source, "  webui-csr =", "in\n{\n  inherit webui-csr-deps")
    for fragment in (
        "cp -r ${webui-csr-deps} ./.yarn-cache",
        "export YARN_ENABLE_NETWORK=false",
        "yarn install --immutable --mode=skip-build",
        "( cd webui/app && bash scripts/build-csr.sh )",
    ):
        require_once(csr, fragment)
    if not (
        csr.index("export YARN_ENABLE_NETWORK=false")
        < csr.index("yarn install --immutable --mode=skip-build")
        < csr.index("( cd webui/app && bash scripts/build-csr.sh )")
    ):
        raise ContractError("CSR Yarn install must remain immutable and offline before bundling")
    if "YARN_ENABLE_NETWORK=true" in source or "|| true" in cache or "|| true" in csr:
        raise ContractError("dependency fetch or offline build has a bypass")
    expected_csr_commands = [
        "runHook preBuild",
        'export HOME="$(mktemp -d)"',
        "export YARN_ENABLE_TELEMETRY=0",
        "export YARN_ENABLE_GLOBAL_CACHE=false",
        "cp -r ${webui-csr-deps} ./.yarn-cache",
        "chmod -R u+w ./.yarn-cache",
        'export YARN_CACHE_FOLDER="$PWD/.yarn-cache"',
        "export YARN_ENABLE_NETWORK=false",
        "yarn install --immutable --mode=skip-build",
        "( cd webui/app && bash scripts/build-csr.sh )",
        "runHook postBuild",
    ]
    if phase_commands(csr) != expected_csr_commands:
        raise ContractError(
            "CSR buildPhase must execute exact offline immutable Yarn commands without masking"
        )


def mutate_section(
    source: str, start: str, end: str, needle: str, replacement: str
) -> str:
    original = section(source, start, end)
    if needle not in original:
        raise ContractError(f"mutation fixture disappeared from {start}: {needle!r}")
    return source.replace(original, original.replace(needle, replacement, 1), 1)


def hostile_mutations(source: str) -> int:
    mutants = (
        (f'expectedDependencyManifestFingerprint = "{EXPECTED_FINGERPRINT}";',
         'expectedDependencyManifestFingerprint = "0";'),
        (f'outputHash = "{EXPECTED_CACHE_HASH}";', 'outputHash = lib.fakeHash;'),
        (f'outputHash = "{EXPECTED_CACHE_HASH}";',
         'outputHash = "sha256-TNCGv65J95BnAy5eylymxT2cIXvUGkME4kEz6gExF1E=";'),
        ('dependencyManifestFingerprint = builtins.hashString "sha256" (',
         'dependencyManifestFingerprint = expectedDependencyManifestFingerprint;'),
        ('(dependencyManifestFingerprint == expectedDependencyManifestFingerprint)', 'true'),
        ('os: [linux, darwin]', 'os: [linux]'),
        ('cpu: [x64, arm64]', 'cpu: [x64]'),
        ('libc: [glibc, musl]', 'libc: [glibc]'),
        ("printf '\\n%s\\n' ${lib.escapeShellArg dependencyArchitecturesRc} >> \"$out/.yarnrc.yml\"",
         ': # native package matrix removed'),
        ('chmod u+w "$out/.yarnrc.yml"', ': # copied RC remains read-only'),
        ('yarn install --immutable --mode=skip-build', 'yarn install --mode=skip-build'),
        ('yarn install --immutable --mode=skip-build', 'yarn install --immutable'),
        ('export YARN_ENABLE_NETWORK=false', 'export YARN_ENABLE_NETWORK=true'),
        ('cp -r ${webui-csr-deps} ./.yarn-cache', ': # skip cache'),
        ('src = webuiDepsSrc;', 'src = webuiBuildSrc;'),
        ('cp -a ${../.yarn} "$out/.yarn"', ': # skip vendored yarn'),
        ('cp -a ${../webui/l10n} "$out/webui/l10n"', ': # skip the localization tree'),
    )
    rejected = 0
    for needle, replacement in mutants:
        if needle not in source:
            raise ContractError(f"mutation fixture disappeared: {needle!r}")
        mutant = source.replace(needle, replacement, 1)
        try:
            validate(mutant)
        except ContractError:
            rejected += 1
        else:
            raise ContractError(f"accepted hostile mutation: {needle!r}")

    cache_scope = ("  webui-csr-deps =", "  # ---- The CSR bundle")
    csr_scope = ("  webui-csr =", "in\n{\n  inherit webui-csr-deps")
    deps_scope = ("  webuiDepsSrc =", "  # ---- Full build source")
    yarn_command = "yarn install --immutable --mode=skip-build"
    assertion_condition = (
        "(dependencyManifestFingerprint == expectedDependencyManifestFingerprint)"
    )
    targeted = (
        (*cache_scope, yarn_command, yarn_command + " || echo recovered", "cache buildPhase"),
        (*cache_scope, yarn_command, yarn_command + " || exit 0", "cache buildPhase"),
        (*csr_scope, yarn_command, yarn_command + " || echo recovered", "CSR buildPhase"),
        (*csr_scope, yarn_command, yarn_command + " || exit 0", "CSR buildPhase"),
        (
            *deps_scope,
            assertion_condition,
            f"({assertion_condition} || true)",
            "fingerprint assertion",
        ),
        (*cache_scope, yarn_command, yarn_command + " || :", "cache buildPhase"),
        (*csr_scope, yarn_command, yarn_command + " || :", "CSR buildPhase"),
        (
            *cache_scope,
            yarn_command,
            "set +e\n      " + yarn_command,
            "cache buildPhase",
        ),
        (
            *csr_scope,
            yarn_command,
            "set +e\n      " + yarn_command,
            "CSR buildPhase",
        ),
    )
    for start, end, needle, replacement, reason in targeted:
        mutant = mutate_section(source, start, end, needle, replacement)
        try:
            validate(mutant)
        except ContractError as error:
            if reason not in str(error):
                raise ContractError(f"hostile mutation rejected for the wrong reason: {error}") from error
            rejected += 1
        else:
            raise ContractError(f"accepted targeted hostile mutation: {replacement!r}")
    return rejected


def main() -> None:
    source = SOURCE.read_text(encoding="utf-8")
    validate(source)
    rejected = hostile_mutations(source)
    print(f"WebUI CSR dependency source contract passed; {rejected} hostile mutations rejected")


if __name__ == "__main__":
    main()
