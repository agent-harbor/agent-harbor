#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Pin ah-cli's compile-time launchd plist to one filtered Nix fileset file."""

from __future__ import annotations

from pathlib import Path
import re
import subprocess

import yaml


ROOT = Path(__file__).resolve().parents[1]
PACKAGES = ROOT / "nix" / "packages.nix"
INSTALL = ROOT / "crates" / "ah-cli" / "src" / "server" / "install.rs"
PLIST_REL = "packaging/macos/com.agent-harbor.server.plist"
PLIST = ROOT / PLIST_REL
INCLUDE_REL = "../../../../" + PLIST_REL
FILESET_ENTRY = "../" + PLIST_REL
CI = ROOT / ".github" / "workflows" / "ci.yml"
JUST = ROOT / "Justfile"
RUNNER = ROOT / "tests" / "macos-server-plist-fileset-contract-test"
TARGET = "test-macos-server-plist-fileset-contract"
STEP = "Verify macOS server plist fileset"

# This is the complete, independently reviewed shell program for the filtered
# Rust source builder. A required-command subsequence is insufficient: an
# extra `if false`, `exit`, `trap`, or post-copy removal can make an otherwise
# intact WebUI/source overlay unreachable or ephemeral. Keep each executable
# line visible here so intentional source-builder changes require review.
EXPECTED_ACTIVE_BUILDER = (
    'cp -a ${rustWorkspaceFilesetSource} "$out"',
    'chmod -R u+w "$out"',
    'mkdir -p "$out/platform/crates"',
    'for crate in ah-platform-api ah-auth ah-vault-sync ah-billing ah-platform-access-point ah-admin-api; do',
    'if [ -d "${inputs.platform}/crates/$crate" ]; then',
    'cp -a "${inputs.platform}/crates/$crate" "$out/platform/crates/$crate"',
    'else',
    'echo "note: platform crate \'$crate\' absent from inputs.platform; skipping overlay" >&2',
    'fi',
    'done',
    'if ! grep -Fq \'"platform/crates/ah-platform-access-point"\' "$out/Cargo.toml"; then',
    'substituteInPlace "$out/Cargo.toml" \\',
    '--replace-fail \'  "crates/ah-rest-server",\' \\',
    '\'  "crates/ah-rest-server",',
    '"platform/crates/ah-platform-access-point",\'',
    'fi',
    'if [ -d "$out/platform/crates/ah-admin-api" ] \\',
    '&& ! grep -Fq \'"platform/crates/ah-admin-api"\' "$out/Cargo.toml"; then',
    'substituteInPlace "$out/Cargo.toml" \\',
    '--replace-fail \'  "crates/ah-rest-server",\' \\',
    '\'  "crates/ah-rest-server",',
    '"platform/crates/ah-admin-api",\'',
    'fi',
    'mkdir -p "$out/webui/app/dist/client"',
    'cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
    'chmod -R u+w "$out/webui/app/dist/client"',
)


class ContractError(AssertionError):
    """A release source or required CI boundary has drifted."""


def require(ok: bool, detail: str) -> None:
    if not ok:
        raise ContractError(detail)


def nix_parses(expr: str) -> "subprocess.CompletedProcess[str]":
    """Check a candidate `packages.nix` for Nix syntax without using argv.

    Passing the expression as a command-line argument hands the whole text
    to `execve` as a single argument, and Linux caps one argument at
    MAX_ARG_STRLEN (32 pages, 131072 bytes) while macOS has no per-argument
    cap. `nix/packages.nix` grew past that ceiling on 2026-10-28 (54db4b6edc,
    127329 -> 135222 bytes), so every hostile mutation raised
    `OSError: [Errno 7] Argument list too long` on the Linux lint runner
    while this contract kept passing on a developer's Mac. Reading the same
    expression from stdin has no size limit, rejects the same syntax errors
    with the same exit status, and resolves relative paths against the same
    `cwd`.
    """
    return subprocess.run(
        ["nix-instantiate", "--parse", "-"],
        cwd=ROOT,
        input=expr,
        capture_output=True,
        text=True,
        check=False,
    )


def mask_nix_noncode(source: str) -> str:
    """Keep source offsets but ignore comment/string decoys in Nix bindings."""
    out = list(source)
    pos = 0
    while pos < len(source):
        if source.startswith("/*", pos):
            end = source.find("*/", pos + 2)
            require(end >= 0, "unterminated Nix block comment")
            stop = end + 2
        elif source[pos] == "#":
            end = source.find("\n", pos)
            stop = len(source) if end < 0 else end
        elif source.startswith("''", pos):
            # In this package file every indented Nix string closes on a
            # standalone line at its opening indentation. An outer string
            # may interpolate another indented string (the dependency loop),
            # so the next quote pair is not necessarily the outer terminator.
            line_start = source.rfind("\n", 0, pos) + 1
            indent = len(source[line_start:]) - len(source[line_start:].lstrip(" "))
            closing = re.search(
                r"(?m)^ {" + str(indent) + r"}''(?=[ \t]*(?:[;)}+]|$))",
                source[pos + 2 :],
            )
            require(closing is not None, "unterminated Nix multiline string")
            stop = pos + 2 + closing.end()
        elif source[pos] == '"':
            stop = pos + 1
            closed = False
            while stop < len(source):
                if source[stop] == "\\":
                    stop += 2
                elif source[stop] == '"':
                    stop += 1
                    closed = True
                    break
                else:
                    stop += 1
            require(closed, "unterminated Nix string")
        else:
            pos += 1
            continue
        for index in range(pos, stop):
            if source[index] != "\n":
                out[index] = " "
        pos = stop
    return "".join(out)


def strip_rust_comments(source: str) -> str:
    """Preserve include_str's argument while excluding code-looking comments."""
    out = list(source)
    pos = 0
    in_string = False
    while pos < len(source):
        if in_string:
            if source[pos] == "\\":
                pos += 2
            elif source[pos] == '"':
                in_string = False
                pos += 1
            else:
                pos += 1
            continue
        if source[pos] == '"':
            in_string = True
            pos += 1
            continue
        if source.startswith("//", pos):
            end = source.find("\n", pos)
            stop = len(source) if end < 0 else end
        elif source.startswith("/*", pos):
            end = source.find("*/", pos + 2)
            require(end >= 0, "unterminated Rust block comment")
            stop = end + 2
        else:
            pos += 1
            continue
        for index in range(pos, stop):
            if source[index] != "\n":
                out[index] = " "
        pos = stop
    require(not in_string, "unterminated Rust string")
    return "".join(out)


ENTRY = re.compile(r"(?<!\S)\.\./[\w./-]+(?=\s|$)")


def root_files(nix_code: str) -> list[str]:
    starts = list(re.finditer(r"\brootFiles\s*=", nix_code))
    require(len(starts) == 1, "expected one effective rootFiles binding")
    opener = re.match(r"\s*\[", nix_code[starts[0].end() :])
    require(opener is not None, "rootFiles must be an explicit path list")
    body_start = starts[0].end() + opener.end()
    body_end = nix_code.find("]", body_start)
    require(body_end >= 0, "rootFiles list is unterminated")
    body = nix_code[body_start:body_end]
    paths = ENTRY.findall(body)
    require(not ENTRY.sub("", body).strip(), "rootFiles contains non-path expressions")
    require(len(paths) == len(set(paths)), "duplicate effective rootFiles path")
    return paths


def one_effective_binding(nix_code: str, name: str) -> int:
    """Locate the only Nix-code assignment, never a comment/string oracle."""
    starts = list(re.finditer(rf"\b{re.escape(name)}\s*=", nix_code))
    require(len(starts) == 1, f"expected exactly one effective {name} binding")
    return starts[0].start()


def active_shell_lines(body: str) -> list[str]:
    """Normalize only comments/blank space; preserve every active command."""
    lines: list[str] = []
    for line in body.splitlines():
        quote: str | None = None
        escaped = False
        for index, char in enumerate(line):
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif quote:
                if char == quote:
                    quote = None
            elif char in ("'", '"'):
                quote = char
            elif char == "#" and (index == 0 or line[index - 1].isspace()):
                line = line[:index]
                break
        command = line.strip()
        if command:
            lines.append(command)
    return lines


def check_source(packages: str, install: str) -> None:
    # Inspect the entire module so a second divergent binding *after* the
    # reviewed fileset expression cannot hide behind one expected match.
    nix_code = mask_nix_noncode(packages)
    paths = root_files(nix_code)
    require(paths.count(FILESET_ENTRY) == 1, "missing exact single-file plist fileset entry")
    plist = PLIST.resolve(strict=True)
    for entry in paths:
        candidate = (PACKAGES.parent / entry).resolve()
        require(
            entry == FILESET_ENTRY
            or not (candidate == plist or (candidate.is_dir() and plist.is_relative_to(candidate))),
            f"broad or alternate source inclusion: {entry}",
        )
    for name, pattern, detail in (
        (
            "cargoToml",
            r"\bcargoToml\s*=\s*builtins\.fromTOML\s*\(\s*builtins\.readFile\s+\.\./Cargo\.toml\s*\)\s*;",
            "workspace members must come from root Cargo.toml",
        ),
        (
            "workspaceMemberPaths",
            r"\bworkspaceMemberPaths\s*=\s*map\s+memberToPath\s+cargoToml\.workspace\.members\s*;",
            "workspace members must map every Cargo.toml member",
        ),
        (
            "webuiCsrExists",
            r"\bwebuiCsrExists\s*=\s*builtins\.pathExists\s+\.\./webui/app/dist/client\s*;",
            "WebUI fast path must check the actual CSR client directory",
        ),
        (
            "webuiCsr",
            r"\bwebuiCsr\s*=\s*import\s+\./webui-csr\.nix\s*\{\s*inherit\s+pkgs\s+lib\s+inputs\s*;\s*\}\s*;",
            "WebUI hermetic path must retain the reviewed CSR derivation",
        ),
        (
            "webuiClientDir",
            r"\bwebuiClientDir\s*=\s*if\s+webuiCsrExists\s+then\s+\.\./webui/app/dist/client\s+else\s+webuiCsr\.webui-csr\s*;",
            "WebUI builder must select only tracked or hermetic CSR assets",
        ),
    ):
        one_effective_binding(nix_code, name)
        require(len(re.findall(pattern, nix_code)) == 1, detail)
    member_start = one_effective_binding(nix_code, "memberToPath")
    require(
        re.match(r'memberToPath\s*=\s*member:\s*\.\./\.\s*\+\s*"/\$\{member\}"\s*;', packages[member_start:]),
        "memberToPath must select only each declared workspace member",
    )
    for name, pattern, detail in (
        (
            "rustWorkspaceFiles",
            r"\brustWorkspaceFiles\s*=\s*fs\.unions\s*\(\s*rootFiles\s*\+\+\s*workspaceMemberPaths\s*\)\s*;",
            "fileset must unite only rootFiles and workspace members",
        ),
        (
            "rustWorkspaceFilesetSource",
            r"\brustWorkspaceFilesetSource\s*=\s*fs\.toSource\s*\{\s*root\s*=\s*\.\./\.\s*;\s*fileset\s*=\s*rustWorkspaceFiles\s*;\s*\}\s*;",
            "fs.toSource must select the filtered workspace at repository root",
        ),
    ):
        one_effective_binding(nix_code, name)
        require(len(re.findall(pattern, nix_code)) == 1, detail)

    # The actual Rust builder must still copy that filtered source before
    # applying the separately locked platform and hermetic WebUI overlays.
    # It is two derivations: `rustWorkspaceSourceWithoutWebui` copies the
    # filtered source and overlays the platform crates (`oq` builds from it,
    # since it embeds no WebUI), and `rustWorkspaceSource` copies that and
    # overlays the WebUI. Composed, they must run the reviewed program.
    def builder_lines(name: str, derivation: str) -> list[str]:
        start = one_effective_binding(nix_code, name)
        builder = re.match(
            rf'{name}\s*=\s*pkgs\.runCommandLocal "{derivation}" \{{ \}} \'\'([\s\S]*?)\n      \'\';',
            packages[start:],
        )
        require(builder is not None, "effective Rust builder must use the filtered source command")
        return active_shell_lines(builder.group(1))

    filtered = builder_lines("rustWorkspaceSourceWithoutWebui", "ah-rust-workspace-src-no-webui")
    full = builder_lines("rustWorkspaceSource", "ah-rust-workspace-src")
    require(
        full[:2] == ['cp -a ${rustWorkspaceSourceWithoutWebui} "$out"', 'chmod -R u+w "$out"'],
        "effective Rust builder shell program differs from exact reviewed filtered/platform/WebUI policy",
    )
    lines = filtered + full[2:]
    require(
        lines == list(EXPECTED_ACTIVE_BUILDER),
        "effective Rust builder shell program differs from exact reviewed filtered/platform/WebUI policy",
    )

    rust_code = strip_rust_comments(install)
    embeds = re.findall(
        r'\bconst\s+SERVER_PLIST\s*:\s*&str\s*=\s*include_str!\s*\(\s*"([^"]+)"\s*\)\s*;',
        rust_code,
    )
    require(embeds == [INCLUDE_REL], "SERVER_PLIST must embed the exact tracked launchd unit")
    require(
        (INSTALL.parent / embeds[0]).resolve(strict=True) == plist,
        "include_str target does not resolve to the tracked plist",
    )
    require(PLIST.is_file(), "tracked launchd unit is not a regular file")


class UniqueKeyLoader(yaml.SafeLoader):
    """Reject duplicate YAML keys instead of trusting a last-key-wins parser."""


def unique_mapping(loader: UniqueKeyLoader, node: yaml.MappingNode) -> dict:
    mapping: dict = {}
    for key_node, value_node in node.value:
        key = loader.construct_object(key_node, deep=True)
        require(key not in mapping, f"duplicate effective workflow key: {key}")
        mapping[key] = loader.construct_object(value_node, deep=True)
    return mapping


UniqueKeyLoader.add_constructor(yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, unique_mapping)


# The one condition the required lint job carries (it runs for a pull request only when the pull request's branch is
# in this repository), compared character for character with its `if:`; a missing or any other condition is refused.
SAME_REPOSITORY = (
    "github.event_name != 'pull_request' || github.event.pull_request.head.repo.full_name == github.repository"
)
LINT_CONDITION_REFUSAL = "required lint job must carry exactly the same-repository condition"


def check_wiring(ci: str, just: str, runner: str) -> None:
    workflow = yaml.load(ci, Loader=UniqueKeyLoader)
    lint = workflow["jobs"]["lint"]
    require(
        lint.get("if") == SAME_REPOSITORY,
        f"{LINT_CONDITION_REFUSAL}, found {lint.get('if')!r}",
    )
    require("continue-on-error" not in lint, "required lint job must be unconditional and fail closed")
    steps = lint["steps"]
    names = [step.get("name") for step in steps]
    require(names.count(STEP) == 1, "required lint has exactly one plist source gate")
    gate = steps[names.index(STEP)]
    require(
        gate == {"name": STEP, "run": f"just {TARGET}"},
        "plist gate must run unconditionally without failure masking",
    )
    require(
        names.index("Verify shared CI source and benchmark workflow")
        < names.index(STEP)
        < names.index("Verify executable Nix flake outputs"),
        "plist gate must precede the existing flake-output gate without moving it",
    )
    target = re.findall(
        rf'^\s*{re.escape(TARGET)}:\s*\n\s+@"\{{\{{root-dir\}}\}}/tests/macos-server-plist-fileset-contract-test"',
        just,
        re.MULTILINE,
    )
    require(len(target) == 1, "Justfile must invoke the unique-log contract wrapper")
    require(
        'log_file="$(mktemp "${log_dir}/macos-server-plist-fileset-contract.XXXXXX.log")"' in runner
        and 'python3 "${root}/tests/macos_server_plist_fileset_contract.py" >"$log_file" 2>&1 || fail' in runner,
        "contract wrapper must capture a unique complete failure log",
    )


def reject(label: str, packages: str, install: str, ci: str, just: str, runner: str) -> None:
    try:
        check_source(packages, install)
        check_wiring(ci, just, runner)
    except (ContractError, FileNotFoundError) as error:
        # The lint-condition mutations must be refused by the condition check itself.
        if label.startswith("lint condition ") and LINT_CONDITION_REFUSAL not in str(error):
            raise ContractError(f"hostile mutation refused for another reason: {label}: {error}") from error
        return
    raise ContractError(f"hostile mutation accepted: {label}")


def main() -> None:
    packages = PACKAGES.read_text(encoding="utf-8")
    install = INSTALL.read_text(encoding="utf-8")
    ci = CI.read_text(encoding="utf-8")
    just = JUST.read_text(encoding="utf-8")
    runner = RUNNER.read_text(encoding="utf-8")
    tracked = subprocess.run(
        ["git", "ls-files", "--error-unmatch", "--", PLIST_REL],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=False,
    )
    require(tracked.returncode == 0, "plist must be tracked in the source flake")
    check_source(packages, install)
    check_wiring(ci, just, runner)

    # Benign documentation strings may quote code-looking bindings. They
    # must not count as a second effective binding, whether ordinary or
    # indented Nix strings (including the production nested interpolation).
    benign_decoy = packages.replace(
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);",
        "      filesetDescription = \"rustWorkspaceFiles = fs.unions [ ../. ];\";\n"
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);",
        1,
    )
    check_source(benign_decoy, install)
    benign_indented = packages.replace(
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);",
        "      filesetLongDescription = ''\n"
        "        rustWorkspaceFiles = fs.unions [ ../. ];\n"
        "        rustWorkspaceFilesetSource = fs.toSource { root = ../.; fileset = ../.; };\n"
        "      '';\n"
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);",
        1,
    )
    check_source(benign_indented, install)
    benign_shell_comments = packages.replace(
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
        '        # The CSR overlay stays active.\n'
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/" # complete client tree',
        1,
    )
    check_source(benign_shell_comments, install)

    mutations: list[tuple[str, str, str, str, str, str]] = []
    def source(label: str, changed: str) -> None:
        require(changed != packages, f"hostile Nix source mutation did not change source: {label}")
        mutations.append((label, changed, install, ci, just, runner))

    def syntax_valid_source(label: str, changed: str, expected_error: str | None = None) -> None:
        parsed = nix_parses(changed)
        require(
            parsed.returncode == 0,
            f"hostile source is not Nix-syntax valid: {label}: {parsed.stderr[-400:]}",
        )
        if expected_error is not None:
            try:
                check_source(changed, install)
            except ContractError as error:
                require(
                    str(error) == expected_error,
                    f"hostile source rejected for wrong reason ({label}): {error}",
                )
            else:
                raise ContractError(f"hostile source accepted: {label}")
        source(label, changed)

    source("omit plist", packages.replace(FILESET_ENTRY + "\n", "", 1))
    source("renamed plist", packages.replace(FILESET_ENTRY, FILESET_ENTRY + ".old", 1))
    source("whole packaging", packages.replace(FILESET_ENTRY, "../packaging", 1))
    source("whole macOS packaging", packages.replace(FILESET_ENTRY, "../packaging/macos", 1))
    source("whole source root", packages.replace(FILESET_ENTRY, "../.", 1))
    source("extra broad tree", packages.replace(FILESET_ENTRY, FILESET_ENTRY + "\n        ../packaging", 1))
    source("duplicate plist", packages.replace(FILESET_ENTRY, FILESET_ENTRY + "\n        " + FILESET_ENTRY, 1))
    source("comment decoy", packages.replace(FILESET_ENTRY, "# " + FILESET_ENTRY, 1))
    source("move outside rootFiles", packages.replace(FILESET_ENTRY, "", 1) + "\n# " + FILESET_ENTRY)
    source("duplicate rootFiles binding", packages.replace(
        "      ahMigrateWorkspaceSource =",
        "      rootFiles = [ " + FILESET_ENTRY + " ];\n      ahMigrateWorkspaceSource =",
        1,
    ))
    source("remove union", packages.replace("rootFiles ++ workspaceMemberPaths", "workspaceMemberPaths", 1))
    source("source broader than fileset", packages.replace("fileset = rustWorkspaceFiles;", "fileset = ../.;", 1))
    source("wrong fileset root", packages.replace("root = ../.;", "root = ../packaging;", 1))
    source("source path expression", packages.replace(FILESET_ENTRY, "../packaging/macos + /com.agent-harbor.server.plist", 1))
    source("builder ignores fileset", packages.replace(
        'rustWorkspaceSourceWithoutWebui = pkgs.runCommandLocal "ah-rust-workspace-src-no-webui" { } \'\'\n              cp -a ${rustWorkspaceFilesetSource} "$out"',
        'rustWorkspaceSourceWithoutWebui = pkgs.runCommandLocal "ah-rust-workspace-src-no-webui" { } \'\'\n              cp -a ${../.} "$out"',
        1,
    ))
    source("WebUI builder ignores the filtered source", packages.replace(
        'rustWorkspaceSource = pkgs.runCommandLocal "ah-rust-workspace-src" { } \'\'\n        cp -a ${rustWorkspaceSourceWithoutWebui} "$out"',
        'rustWorkspaceSource = pkgs.runCommandLocal "ah-rust-workspace-src" { } \'\'\n        cp -a ${../.} "$out"',
        1,
    ))
    source("builder drops WebUI overlay", packages.replace('cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"', ': # dropped CSR overlay', 1))
    active_builder = re.search(
        r'      rustWorkspaceSource = pkgs\.runCommandLocal "ah-rust-workspace-src" \{ \} \'\'[\s\S]*?\n      \'\';',
        packages,
    )
    require(active_builder is not None, "could not construct commented-builder hostile mutation")
    commented_builder = (
        packages[: active_builder.start()]
        + "/*\n"
        + active_builder.group()
        + "\n*/"
        + packages[active_builder.end() :]
    )
    # Nix name resolution reports the now-undefined builder when the active
    # assignment is commented out; our oracle must reject the *missing active
    # binding* before any raw substring could be mistaken for an authority.
    try:
        check_source(commented_builder, install)
    except ContractError as error:
        require(
            str(error) == "expected exactly one effective rustWorkspaceSource binding",
            f"commented builder rejected for wrong reason: {error}",
        )
    else:
        raise ContractError("commented effective builder accepted")
    source("block-comment effective Rust builder", commented_builder)
    syntax_valid_source("drop workspace members", packages.replace(
        "workspaceMemberPaths = map memberToPath cargoToml.workspace.members;",
        "workspaceMemberPaths = [ ];",
        1,
    ))
    syntax_valid_source("member mapper broadens to repository root", packages.replace(
        'memberToPath = member: ../. + "/${member}";',
        "memberToPath = member: ../.;",
        1,
    ))
    syntax_valid_source("WebUI CSR selector replaced by assets", packages.replace(
        "webuiClientDir = if webuiCsrExists then ../webui/app/dist/client else webuiCsr.webui-csr;",
        "webuiClientDir = ../assets;",
        1,
    ))
    syntax_valid_source("comment out active WebUI overlay", packages.replace(
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
        '        # cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
        1,
    ))
    syntax_valid_source("comment out active platform loop", packages.replace(
        "              for crate in ah-platform-api ah-auth ah-vault-sync ah-billing ah-platform-access-point ah-admin-api; do",
        "              # for crate in ah-platform-api ah-auth ah-vault-sync ah-billing ah-platform-access-point ah-admin-api; do",
        1,
    ))
    # Scoped to the rustWorkspaceSourceWithoutWebui block, which holds the
    # platform overlay, on purpose. An identical
    # `cp -a "${inputs.platform}/crates/$crate" ...` line exists EARLIER in
    # packages.nix, in the ah-migrate-hosted loop, so a positional
    # `.replace(..., 1)` mutates that one instead -- outside the region these
    # assertions cover, which makes the mutation land and the contract pass,
    # reporting "hostile mutation accepted" rather than catching anything.
    def in_builder(old, new):
        at = packages.index('rustWorkspaceSourceWithoutWebui = pkgs.runCommandLocal')
        return packages[:at] + packages[at:].replace(old, new, 1)

    syntax_valid_source("platform copy changed to no-op comment", in_builder(
        '                  cp -a "${inputs.platform}/crates/$crate" "$out/platform/crates/$crate"',
        '                  : # cp -a "${inputs.platform}/crates/$crate" "$out/platform/crates/$crate"',
    ))
    builder_policy = "effective Rust builder shell program differs from exact reviewed filtered/platform/WebUI policy"
    syntax_valid_source("CSR copy guarded by false branch", packages.replace(
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
        '        if false; then\n'
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"\n'
        '        fi',
        1,
    ), builder_policy)
    syntax_valid_source("exit before filtered source copy", packages.replace(
        'rustWorkspaceSourceWithoutWebui = pkgs.runCommandLocal "ah-rust-workspace-src-no-webui" { } \'\'\n'
        '              cp -a ${rustWorkspaceFilesetSource} "$out"',
        'rustWorkspaceSourceWithoutWebui = pkgs.runCommandLocal "ah-rust-workspace-src-no-webui" { } \'\'\n'
        '              exit 0\n'
        '              cp -a ${rustWorkspaceFilesetSource} "$out"',
        1,
    ), builder_policy)
    syntax_valid_source("erase CSR after copy", packages.replace(
        '        chmod -R u+w "$out/webui/app/dist/client"',
        '        chmod -R u+w "$out/webui/app/dist/client"\n'
        '        rm -rf "$out/webui/app/dist/client"',
        1,
    ), builder_policy)
    syntax_valid_source("trap erases CSR on exit", packages.replace(
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
        '        trap "rm -rf \\"$out/webui/app/dist/client\\"" EXIT\n'
        '        cp -a ${webuiClientDir}/. "$out/webui/app/dist/client/"',
        1,
    ), builder_policy)
    source("divergent second fileset binding", packages.replace(
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);",
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);\n"
        "      rustWorkspaceFiles = fs.unions [ ../. ];",
        1,
    ))
    source("divergent second source binding", packages.replace(
        "        fileset = rustWorkspaceFiles;\n      };",
        "        fileset = rustWorkspaceFiles;\n      };\n"
        "      rustWorkspaceFilesetSource = fs.toSource { root = ../.; fileset = ../.; };",
        1,
    ))
    # A valid Nix string quoting the reviewed oracle may not rescue a real
    # divergent fileset. Parse the changed expression, then require the
    # precise fileset-policy diagnostic rather than an incidental exception.
    quoted_oracle = packages.replace(
        "      rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);",
        "      rustWorkspaceFiles = fs.unions [ ../. ];\n"
        "      filesetOracleDecoy = \"rustWorkspaceFiles = fs.unions (rootFiles ++ workspaceMemberPaths);\";",
        1,
    )
    parsed = nix_parses(quoted_oracle)
    require(parsed.returncode == 0, "quoted-oracle hostile source must be Nix-syntax valid")
    try:
        check_source(quoted_oracle, install)
    except ContractError as error:
        require(
            str(error) == "fileset must unite only rootFiles and workspace members",
            f"quoted-oracle source rejected for wrong reason: {error}",
        )
    else:
        raise ContractError("quoted-oracle hostile source accepted")
    source("Nix string oracle decoy", quoted_oracle)

    for label, changed in (
        ("moved include target", install.replace(INCLUDE_REL, "../../../packaging/macos/com.agent-harbor.server.plist", 1)),
        ("renamed include target", install.replace(INCLUDE_REL, INCLUDE_REL + ".old", 1)),
        ("comment include decoy", install.replace('    include_str!("' + INCLUDE_REL + '");',
            '    // include_str!("' + INCLUDE_REL + '");\n    "not embedded";', 1)),
        ("literal instead of include", install.replace('include_str!("' + INCLUDE_REL + '")', '"not embedded"', 1)),
        ("duplicate embedded const", install + '\nconst SERVER_PLIST: &str = include_str!("' + INCLUDE_REL + '");\n'),
    ):
        mutations.append((label, packages, changed, ci, just, runner))

    for label, changed in (
        ("missing required gate", ci.replace("      - name: " + STEP + "\n        run: just " + TARGET + "\n\n", "", 1)),
        ("skipped gate", ci.replace("      - name: " + STEP, "      - name: " + STEP + "\n        if: false", 1)),
        ("masked gate", ci.replace("        run: just " + TARGET, "        run: just " + TARGET + " || true", 1)),
        ("moved gate after flake", ci.replace("      - name: " + STEP, "      - name: Verify executable Nix flake outputs", 1)),
        ("duplicate gate run", ci.replace("        run: just " + TARGET, "        run: true\n        run: just " + TARGET, 1)),
        ("disabled lint job", ci.replace("  lint:\n", "  lint:\n    if: false\n", 1)),
        ("conditional lint job", ci.replace("  lint:\n", "  lint:\n    if: ${{ github.event_name == 'workflow_dispatch' }}\n", 1)),
        ("masked lint job", ci.replace("  lint:\n", "  lint:\n    continue-on-error: true\n", 1)),
        ("duplicate effective lint if", ci.replace("  lint:\n", "  lint:\n    if: false\n    if: true\n", 1)),
        ("lint condition changed", ci.replace(
            f"  lint:\n    if: {SAME_REPOSITORY}\n",
            "  lint:\n    if: github.event_name != 'pull_request' || github.event.pull_request.head.repo.owner.login"
            " == github.repository_owner\n",
            1,
        )),
        ("lint condition removed", ci.replace(f"  lint:\n    if: {SAME_REPOSITORY}\n", "  lint:\n", 1)),
        ("lint condition extra clause", ci.replace(
            f"  lint:\n    if: {SAME_REPOSITORY}\n",
            f"  lint:\n    if: ({SAME_REPOSITORY}) && (github.run_attempt == '1')\n",
            1,
        )),
    ):
        mutations.append((label, packages, install, changed, just, runner))
    mutations.append(("missing Just target", packages, install, ci, just.replace(TARGET + ":", TARGET + "-old:", 1), runner))
    mutations.append(("masked wrapper", packages, install, ci, just, runner.replace('2>&1 || fail', '2>&1 || true', 1)))

    for mutation in mutations:
        reject(*mutation)
    print(f"accepted tracked exact source and required wiring; rejected {len(mutations)} hostile mutations")


if __name__ == "__main__":
    main()
