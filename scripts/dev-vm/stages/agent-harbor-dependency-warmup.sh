#!/usr/bin/env bash
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Provider-neutral Agent Harbor Layer-3 dependency warmup. Every provider must
# supply the ah-vm-recipe bounded dependency context; a full Git checkout is
# forbidden at this cache boundary. The resulting Nix, Yarn, and Cargo caches
# live in the guest-local image.

set -euo pipefail

USER_HOME="${HOME:-}"
if [[ -z "$USER_HOME" ]]; then
  USER_HOME="$(cd ~ && pwd)"
fi

export PATH="/usr/local/bin:$USER_HOME/.nix-profile/bin:$USER_HOME/.local/bin:/nix/var/nix/profiles/default/bin:/run/wrappers/bin:/run/current-system/sw/bin:/bin:/usr/bin:$PATH"
export NIX_CONFIG="${NIX_CONFIG:-experimental-features = nix-command flakes}"

SOURCE_ROOT="${AH_PROJECT_SOURCE_ROOT:-${AH_HOST_SHARE_ROOT:-/mnt/workspaces}}"
PROJECT_ROOT="${AH_PROJECT_BUILD_ROOT:-${AH_PROJECT_ROOT:-$USER_HOME/agent-harbor}}"
BASE_FLAVOR="${AH_BASE_FLAVOR:-${AH_FLAVOR:-nixos}}"
COMMON="$SOURCE_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"
if [[ ! -r "$COMMON" && -r "$PROJECT_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh" ]]; then
  COMMON="$PROJECT_ROOT/scripts/dev-vm/stages/agent-harbor-project-common.sh"
fi
if [[ ! -r "$COMMON" ]]; then
  echo "FAIL: shared project bootstrap component missing from dependency context" >&2
  exit 2
fi
# shellcheck source=scripts/dev-vm/stages/agent-harbor-project-common.sh
source "$COMMON"

# Reject a mount of the original worktree even if it happens to carry a
# manifest: allowing it would make a provider-specific full-source warmup
# silently bypass the Layer-3 cache boundary.
if ah_project_path_is_git_checkout "$SOURCE_ROOT"; then
  echo "FAIL: dependency warmup refuses a Git checkout; provider must mount the bounded dependency context" >&2
  exit 2
fi
source_manifest="$SOURCE_ROOT/.ah-layer3-dependency-context.json"
project_manifest="$PROJECT_ROOT/.ah-layer3-dependency-context.json"
if [[ ! -r "$source_manifest" || ! -r "$project_manifest" ]]; then
  echo "FAIL: bounded dependency context manifest is missing from source or project destination" >&2
  exit 2
fi
if ! command -v python3 >/dev/null 2>&1; then
  echo "FAIL: python3 is required to verify the bounded dependency context" >&2
  exit 2
fi
manifest_comparison_status=0
python3 - "$source_manifest" "$project_manifest" <<'PY' || manifest_comparison_status=$?
import pathlib
import sys

source_path = pathlib.Path(sys.argv[1])
project_path = pathlib.Path(sys.argv[2])
byte_mismatch_status = 10
try:
    with source_path.open("rb") as source, project_path.open("rb") as project:
        while True:
            source_chunk = source.read(1024 * 1024)
            project_chunk = project.read(1024 * 1024)
            if source_chunk != project_chunk:
                raise SystemExit(byte_mismatch_status)
            if not source_chunk:
                break
except OSError as error:
    print(f"unable to compare bounded dependency context manifests: {error}", file=sys.stderr)
    raise SystemExit(2)
PY
case "$manifest_comparison_status" in
0) ;;
10)
  echo "FAIL: bounded dependency context manifest verification failed: copied manifest does not match its mounted source" >&2
  exit 2
  ;;
*)
  echo "FAIL: bounded dependency context manifest verification failed: manifest comparison could not be completed" >&2
  exit 2
  ;;
esac
for dependency_root in "$SOURCE_ROOT" "$PROJECT_ROOT"; do
  if ! python3 - "$dependency_root" "$dependency_root/.ah-layer3-dependency-context.json" <<'PY'; then
import hashlib
import json
import os
import pathlib
import stat
import sys

root = pathlib.Path(sys.argv[1]).resolve()
manifest_path = pathlib.Path(sys.argv[2]).resolve()
try:
    manifest_path.relative_to(root)
except ValueError as error:
    raise SystemExit(f"manifest escapes dependency root: {manifest_path}") from error

try:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
except (OSError, json.JSONDecodeError) as error:
    raise SystemExit(f"invalid dependency context manifest: {error}") from error

if manifest.get("schema") != "ah-layer3-dependency-context/v1":
    raise SystemExit("unexpected dependency context manifest schema")
if manifest.get("producer") != "ah-vm-recipe":
    raise SystemExit("dependency context manifest lacks the ah-vm-recipe producer marker")
entries = manifest.get("entries")
if not isinstance(entries, list) or not entries:
    raise SystemExit("dependency context manifest has no declared entries")

seen = set()
for entry in entries:
    if not isinstance(entry, dict):
        raise SystemExit("dependency context manifest contains a non-object entry")
    relative = entry.get("path")
    kind = entry.get("kind")
    git_mode = entry.get("git_mode")
    digest = entry.get("digest")
    if not isinstance(relative, str) or not relative or "\\" in relative:
        raise SystemExit("dependency context manifest contains an unsafe path")
    parts = relative.split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise SystemExit(f"dependency context manifest contains an unsafe path: {relative!r}")
    if relative in seen:
        raise SystemExit(f"dependency context manifest repeats an entry: {relative!r}")
    seen.add(relative)
    if (kind, git_mode) not in (("file", "100644"), ("file", "100755"), ("symlink", "120000")):
        raise SystemExit(f"dependency context manifest has invalid type metadata for {relative!r}")
    if not isinstance(digest, str) or len(digest) != 64 or any(c not in "0123456789abcdef" for c in digest):
        raise SystemExit(f"dependency context manifest has an invalid digest for {relative!r}")

    path = root.joinpath(*parts)
    try:
        path.relative_to(root)
        metadata = path.lstat()
    except OSError as error:
        raise SystemExit(f"declared dependency entry is unavailable: {relative!r}: {error}") from error
    if kind == "file":
        if not stat.S_ISREG(metadata.st_mode):
            raise SystemExit(f"declared dependency entry is not a regular file: {relative!r}")
        executable = bool(metadata.st_mode & 0o111)
        if executable != (git_mode == "100755"):
            raise SystemExit(f"declared dependency mode does not match: {relative!r}")
        actual = hashlib.sha256(b"file\0" + path.read_bytes()).hexdigest()
    else:
        if not stat.S_ISLNK(metadata.st_mode):
            raise SystemExit(f"declared dependency entry is not a symlink: {relative!r}")
        target = os.readlink(path)
        if pathlib.PurePosixPath(target).is_absolute():
            raise SystemExit(f"declared dependency symlink is unsafe: {relative!r}")
        try:
            (path.parent / target).resolve(strict=False).relative_to(root)
        except ValueError as error:
            raise SystemExit(f"declared dependency symlink escapes the context: {relative!r}") from error
        actual = hashlib.sha256(b"symlink\0" + os.fsencode(target)).hexdigest()
    if actual != digest:
        raise SystemExit(f"declared dependency digest does not match: {relative!r}")

allowed = seen | {".ah-layer3-dependency-context.json"}
actual_paths = set()
for parent, directories, files in os.walk(root, followlinks=False):
    parent_path = pathlib.Path(parent)
    for name in directories + files:
        path = parent_path / name
        if path.is_dir() and not path.is_symlink():
            continue
        actual_paths.add(path.relative_to(root).as_posix())
unexpected = actual_paths - allowed
if unexpected:
    raise SystemExit(f"bounded dependency context contains undeclared entries: {sorted(unexpected)!r}")
PY
    echo "FAIL: bounded dependency context manifest verification failed" >&2
    exit 2
  fi
done
cd "$PROJECT_ROOT"

NIX_REQUIRED=1
if [[ "$BASE_FLAVOR" == "ubuntu" ]]; then
  NIX_REQUIRED=0
fi

if [[ "$NIX_REQUIRED" == "1" ]]; then
  if ! command -v nix >/dev/null 2>&1; then
    echo "FAIL: '$BASE_FLAVOR' dependency warmup requires nix on PATH" >&2
    exit 3
  fi
  ah_project_source_nix_profiles "$USER_HOME" || true
  if [[ -x "$USER_HOME/.local/bin/setup-nix-substituters" ]]; then
    "$USER_HOME/.local/bin/setup-nix-substituters"
  fi
  ah_project_warm_nix_develop "$PROJECT_ROOT"
  ah_project_install_cached_devshell "$PROJECT_ROOT"
  ah_project_verify_cached_devshell_agent_clis
fi

if [[ -f package.json && -f yarn.lock ]]; then
  ah_project_yarn_install "$PROJECT_ROOT" "$NIX_REQUIRED"
fi

# `cargo fetch` still requires each package to expose a syntactically valid
# target. The dependency context intentionally excludes Rust source, so create
# temporary zero-byte target placeholders from the TOML manifests, fetch the
# locked graph, then remove only the files this script created.
if [[ -f Cargo.toml && -f Cargo.lock ]]; then
  if ! command -v python3 >/dev/null 2>&1; then
    echo "FAIL: python3 is required to prepare the bounded Cargo fetch context" >&2
    exit 4
  fi
  placeholder_manifest="$(mktemp)"
  cleanup_cargo_placeholders() {
    local original_status=$?
    local placeholder=""
    local placeholder_path=""
    if [[ -n "${placeholder_manifest:-}" && -f "$placeholder_manifest" ]]; then
      while IFS= read -r -d '' placeholder; do
        placeholder_path="$PROJECT_ROOT/$placeholder"
        # Remove only an empty regular file that this invocation recorded.
        # A symlink, directory, or subsequently populated file may belong to a
        # concurrent/retried operation and must survive cleanup.
        if [[ -f "$placeholder_path" && ! -L "$placeholder_path" && ! -s "$placeholder_path" ]]; then
          rm -f -- "$placeholder_path"
        fi
      done <"$placeholder_manifest"
      rm -f -- "$placeholder_manifest"
    fi
    return "$original_status"
  }
  trap cleanup_cargo_placeholders EXIT
  python3 - "$PROJECT_ROOT" "$placeholder_manifest" <<'PY'
import os
import pathlib
import sys
import tomllib

root = pathlib.Path(sys.argv[1]).resolve()
record = pathlib.Path(sys.argv[2])
created = []

for manifest in sorted(root.rglob("Cargo.toml")):
    data = tomllib.loads(manifest.read_text(encoding="utf-8"))
    if "package" not in data:
        continue
    package_root = manifest.parent
    targets = []
    lib = data.get("lib")
    if isinstance(lib, dict):
        targets.append(lib.get("path", "src/lib.rs"))
    elif data.get("package", {}).get("autolib", True):
        targets.append("src/lib.rs")
    for table in ("bin", "example", "test", "bench"):
        for target in data.get(table, []):
            if isinstance(target, dict) and "path" in target:
                targets.append(target["path"])
    build = data.get("package", {}).get("build")
    if isinstance(build, str):
        targets.append(build)
    elif data.get("package", {}).get("links"):
        targets.append("build.rs")
    for relative in targets:
        path = (package_root / relative).resolve()
        try:
            path.relative_to(root)
        except ValueError as error:
            raise SystemExit(f"Cargo target path escapes dependency context: {path}") from error
        if path.exists():
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.touch()
        created.append(path)

with record.open("wb") as output:
    for path in created:
        output.write(os.fsencode(path.relative_to(root)))
        output.write(b"\0")
PY
  if [[ "$NIX_REQUIRED" == "1" ]]; then
    ah_project_run_devshell_command cargo fetch --locked
  elif command -v cargo >/dev/null 2>&1; then
    cargo fetch --locked
  else
    echo "FAIL: cargo is unavailable for Ubuntu dependency warmup" >&2
    exit 5
  fi
  cleanup_cargo_placeholders
  trap - EXIT
  placeholder_manifest=""
fi

printf 'ah-layer3-dependencies/v1\n' >"$PROJECT_ROOT/.ah-layer3-dependencies-primed"
echo "==> Agent Harbor dependency warmup complete" >&2
