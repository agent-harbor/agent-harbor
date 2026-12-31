#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""Contract guard: nothing in the repository enables `cfg(ah_shim_own_strip_macos)`.

macOS own-library stripping is gated behind `cfg(ah_shim_own_strip_macos)`;
default builds keep standard macOS behavior. Only
`cargo:rustc-check-cfg=cfg(ah_shim_own_strip_macos)` declarations in `build.rs` and
`#[cfg(...)]` attributes in Rust source files may name the flag; no Cargo
config, Cargo manifest, `.envrc`, Nix expression, Justfile, packaging file,
script, workflow, GitHub Action, or build script may pass
`--cfg ah_shim_own_strip_macos` or emit `cargo:rustc-cfg=ah_shim_own_strip_macos`.

This test checks the real repository and then runs eleven named self-verifying
mutations against temporary copies, requiring every mutation to fail RED.
"""

from __future__ import annotations

from pathlib import Path
import re
import shutil
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
FLAG = "ah_shim_own_strip_macos"

# Directories scanned recursively for any config/script/CI/packaging reference
# that could enable the cfg flag in default, dev, or release builds.
SCAN_DIRS = (
    ".cargo",
    ".github/actions",
    ".github/workflows",
    "adapters",
    "bin",
    "dev-bin",
    "nix",
    "packaging",
    "scripts",
)

# Top-level config and task files scanned directly.
SCAN_ROOT_FILES = (
    ".envrc",
    "Cargo.toml",
    "Justfile",
)

# Directories skipped during repo-wide walks for `*.nix`, `Cargo.toml`, and
# `build.rs`.
SKIP_WALK_DIRS = frozenset(
    {
        ".git",
        ".jj",
        ".direnv",
        "target",
        "node_modules",
        ".next",
        "dist",
    }
)

# `build.rs` files may declare `cargo:rustc-check-cfg=cfg(ah_shim_own_strip_macos)`,
# never `cargo:rustc-cfg=ah_shim_own_strip_macos`.
BUILD_RS_EMIT_CFG_RE = re.compile(
    r"rustc-cfg\s*=\s*" + re.escape(FLAG) + r"\b"
)

# Non-Rust config / packaging / CI / script files must not set or enable the
# flag at all (neither via `--cfg`, `RUSTFLAGS`, `rustc-cfg`, nor cfg lists).
NON_RUST_FLAG_RE = re.compile(r"\b" + re.escape(FLAG) + r"\b")

# Non-Rust paths explicitly exempted from `NON_RUST_FLAG_RE` (none today).
ALLOWED_NON_RUST_PATHS: set[str] = set()

# `build.rs` files expected to declare `cargo:rustc-check-cfg=cfg(ah_shim_own_strip_macos)`.
EXPECTED_CHECK_CFG_BUILD_RS = (
    "crates/stackable-hooks/build.rs",
    "crates/ah-command-trace-shim/build.rs",
)


def _walk_repo_files(repo_root: Path) -> list[Path]:
    """Walk `repo_root` while pruning build/VCS/dependency directories."""
    found: list[Path] = []
    stack: list[Path] = [repo_root]
    while stack:
        current = stack.pop()
        try:
            entries = sorted(current.iterdir(), key=lambda p: p.name)
        except OSError:
            continue
        for entry in entries:
            if entry.is_symlink():
                continue
            if entry.is_dir():
                if entry.name in SKIP_WALK_DIRS:
                    continue
                stack.append(entry)
            elif entry.is_file():
                found.append(entry)
    return found


def iter_candidate_files(repo_root: Path) -> list[tuple[str, Path]]:
    """Return sorted unique `(rel_posix_path, path)` pairs scanned in `repo_root`."""
    seen: dict[str, Path] = {}

    for name in SCAN_ROOT_FILES:
        path = repo_root / name
        if path.is_file() and not path.is_symlink():
            seen[name] = path

    for rel_dir in SCAN_DIRS:
        base = repo_root / rel_dir
        if not base.is_dir():
            continue
        for path in _walk_repo_files(base):
            rel = path.relative_to(repo_root).as_posix()
            seen[rel] = path

    # Repo-wide scan for every `*.nix`, `Cargo.toml`, and `build.rs` (covering
    # root, `crates/**`, `tests/**`, `nix-shell-tests/**`, `apps/**`, etc.).
    for path in _walk_repo_files(repo_root):
        if path.suffix == ".nix" or path.name in ("Cargo.toml", "build.rs"):
            rel = path.relative_to(repo_root).as_posix()
            seen[rel] = path

    return sorted(seen.items(), key=lambda item: item[0])


def strip_hash_comments(text: str) -> str:
    """Strip full-line `#` comments for simple config/script scanning."""
    lines: list[str] = []
    for line in text.splitlines():
        if line.lstrip().startswith("#"):
            lines.append("")
        else:
            lines.append(line)
    return "\n".join(lines)


def check_repo(repo_root: Path) -> list[str]:
    """Return a list of violations found in `repo_root` (empty means clean)."""
    violations: list[str] = []

    for rel in EXPECTED_CHECK_CFG_BUILD_RS:
        path = repo_root / rel
        if not path.is_file():
            violations.append(f"{rel}: expected build script missing")
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        if f"cargo:rustc-check-cfg=cfg({FLAG})" not in text:
            violations.append(
                f"{rel}: missing `cargo:rustc-check-cfg=cfg({FLAG})` declaration"
            )

    for rel, path in iter_candidate_files(repo_root):
        if rel in ALLOWED_NON_RUST_PATHS:
            continue
        try:
            text = path.read_text(encoding="utf-8", errors="replace")
        except OSError as err:
            violations.append(f"{rel}: could not read file: {err}")
            continue

        if path.name == "build.rs":
            for lineno, line in enumerate(text.splitlines(), start=1):
                code = line.split("//", 1)[0]
                if BUILD_RS_EMIT_CFG_RE.search(code):
                    violations.append(
                        f"{rel}:{lineno}: build script emits `rustc-cfg={FLAG}`"
                    )
                if re.search(r"--cfg\s+" + re.escape(FLAG) + r"\b", code):
                    violations.append(
                        f"{rel}:{lineno}: build script passes `--cfg {FLAG}`"
                    )
        else:
            code = strip_hash_comments(text)
            for lineno, line in enumerate(code.splitlines(), start=1):
                if NON_RUST_FLAG_RE.search(line):
                    violations.append(
                        f"{rel}:{lineno}: references `{FLAG}` in build/CI/script config"
                    )

    return violations


def copy_scanned_tree(src_root: Path, dst_root: Path) -> None:
    """Copy only the scanned surfaces into a temporary tree for mutation tests."""
    for rel, src in iter_candidate_files(src_root):
        dst = dst_root / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(src, dst)


def run_named_mutants(repo_root: Path) -> list[str]:
    """Run all eleven named mutants against temp copies; each MUST fail RED."""

    def mutate_cargo_config(root: Path) -> None:
        cfg = root / ".cargo/config.toml"
        cfg.parent.mkdir(parents=True, exist_ok=True)
        existing = cfg.read_text(encoding="utf-8") if cfg.is_file() else ""
        cfg.write_text(
            existing
            + f'\n[target.aarch64-apple-darwin]\nrustflags = ["--cfg", "{FLAG}"]\n',
            encoding="utf-8",
        )

    def mutate_cargo_toml(root: Path) -> None:
        toml = root / "crates/stackable-hooks/Cargo.toml"
        existing = toml.read_text(encoding="utf-8")
        toml.write_text(
            existing
            + f'\n[package.metadata.build]\nrustflags = ["--cfg", "{FLAG}"]\n',
            encoding="utf-8",
        )

    def mutate_nix(root: Path) -> None:
        nix_file = root / "flake.nix"
        existing = nix_file.read_text(encoding="utf-8")
        nix_file.write_text(
            existing + f'\n# injected\nRUSTFLAGS = "--cfg {FLAG}";\n',
            encoding="utf-8",
        )

    def mutate_workflow(root: Path) -> None:
        wf = root / ".github/workflows/release.yml"
        existing = wf.read_text(encoding="utf-8")
        wf.write_text(
            existing + f'\n      RUSTFLAGS: "--cfg {FLAG}"\n',
            encoding="utf-8",
        )

    def mutate_release_script(root: Path) -> None:
        script = root / "scripts/shim-cfg-mutant-release.sh"
        script.parent.mkdir(parents=True, exist_ok=True)
        script.write_text(
            f'#!/usr/bin/env bash\nexport RUSTFLAGS="--cfg {FLAG}"\n',
            encoding="utf-8",
        )

    def mutate_build_rs(root: Path) -> None:
        build_rs = root / "crates/stackable-hooks/build.rs"
        existing = build_rs.read_text(encoding="utf-8")
        build_rs.write_text(
            existing.replace(
                f'println!("cargo:rustc-check-cfg=cfg({FLAG})");',
                f'println!("cargo:rustc-cfg={FLAG}");\n'
                f'    println!("cargo:rustc-check-cfg=cfg({FLAG})");',
                1,
            ),
            encoding="utf-8",
        )

    def mutate_envrc(root: Path) -> None:
        envrc = root / ".envrc"
        existing = envrc.read_text(encoding="utf-8") if envrc.is_file() else ""
        envrc.write_text(
            existing + f'\nexport RUSTFLAGS="--cfg {FLAG}"\n',
            encoding="utf-8",
        )

    def mutate_github_action(root: Path) -> None:
        action = root / ".github/actions/shim-cfg-mutant/action.yml"
        action.parent.mkdir(parents=True, exist_ok=True)
        action.write_text(
            f'name: mutant\nruns:\n  using: composite\n  steps:\n    - run: RUSTFLAGS="--cfg {FLAG}" cargo build\n',
            encoding="utf-8",
        )

    def mutate_packaging(root: Path) -> None:
        pkg = root / "packaging/macos/shim-cfg-mutant.sh"
        pkg.parent.mkdir(parents=True, exist_ok=True)
        pkg.write_text(
            f'#!/usr/bin/env bash\nexport RUSTFLAGS="--cfg {FLAG}"\n',
            encoding="utf-8",
        )

    def mutate_root_nix(root: Path) -> None:
        nix_file = root / "shim-cfg-mutant.nix"
        nix_file.write_text(
            f'{{ RUSTFLAGS = "--cfg {FLAG}"; }}\n',
            encoding="utf-8",
        )

    def mutate_tests_workspace_member(root: Path) -> None:
        toml = root / "tests/e2e-auto-propagation-shim/Cargo.toml"
        existing = toml.read_text(encoding="utf-8")
        toml.write_text(
            existing
            + f'\n[package.metadata.build]\nrustflags = ["--cfg", "{FLAG}"]\n',
            encoding="utf-8",
        )

    mutants = [
        ("mutant_cargo_config_sets_flag", mutate_cargo_config),
        ("mutant_cargo_toml_profile_or_rustflags_sets_flag", mutate_cargo_toml),
        ("mutant_nix_derivation_sets_flag", mutate_nix),
        ("mutant_workflow_sets_flag", mutate_workflow),
        ("mutant_release_script_sets_flag", mutate_release_script),
        ("mutant_build_rs_emits_rustc_cfg", mutate_build_rs),
        ("mutant_envrc_sets_flag", mutate_envrc),
        ("mutant_github_action_sets_flag", mutate_github_action),
        ("mutant_packaging_sets_flag", mutate_packaging),
        ("mutant_root_nix_sets_flag", mutate_root_nix),
        ("mutant_tests_workspace_member_sets_flag", mutate_tests_workspace_member),
    ]

    results: list[str] = []
    for name, mutate in mutants:
        with tempfile.TemporaryDirectory(prefix=f"shim-cfg-guard-{name}-") as tmp:
            tmp_root = Path(tmp)
            copy_scanned_tree(repo_root, tmp_root)
            mutate(tmp_root)
            violations = check_repo(tmp_root)
            if not violations:
                raise AssertionError(
                    f"MUTANT SURVIVED ({name}): guard failed to reject mutation"
                )
            line = f"MUTANT_RED {name}: rejected ({violations[0]})"
            print(line)
            results.append(line)
    return results


def test_shim_own_strip_macos_cfg_never_set() -> None:
    """Pytest entry point verifying the live repo and all eleven named mutants."""
    violations = check_repo(ROOT)
    assert not violations, "Unexpected cfg violations:\n" + "\n".join(violations)
    results = run_named_mutants(ROOT)
    assert len(results) == 11


class ShimOwnStripMacosCfgGuardTest(unittest.TestCase):
    """Unittest entry point for `python3 -m unittest` discovery."""

    def test_repo_and_mutants(self) -> None:
        test_shim_own_strip_macos_cfg_never_set()


def main() -> int:
    violations = check_repo(ROOT)
    if violations:
        for violation in violations:
            print(f"FAIL: {violation}", file=sys.stderr)
        return 1
    print(f"PASS: nothing in repository sets `{FLAG}`")
    results = run_named_mutants(ROOT)
    print(f"PASS: all {len(results)} named mutants rejected")
    return 0


if __name__ == "__main__":
    sys.exit(main())
