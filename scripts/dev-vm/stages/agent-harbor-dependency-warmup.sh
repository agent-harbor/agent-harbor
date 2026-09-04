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
    local cleanup_status=0
    if [[ -n "${placeholder_manifest:-}" && -f "$placeholder_manifest" ]]; then
      python3 - "$PROJECT_ROOT" "$placeholder_manifest" <<'PY' || cleanup_status=$?
import errno
import json
import os
import pathlib
import secrets
import stat
import sys

root = pathlib.Path(sys.argv[1]).resolve(strict=True)
record = pathlib.Path(sys.argv[2])
directory_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW


def safe_parts(raw):
    if (
        not isinstance(raw, list)
        or not raw
        or any(
            not isinstance(part, str)
            or not part
            or part in (".", "..")
            or "/" in part
            or "\\" in part
            or "\0" in part
            for part in raw
        )
    ):
        raise ValueError(f"unsafe placeholder cleanup path: {raw!r}")
    return tuple(raw)


def open_parent(root_fd, parts):
    current = os.dup(root_fd)
    try:
        for part in parts[:-1]:
            child = os.open(part, directory_flags, dir_fd=current)
            os.close(current)
            current = child
        return current
    except OSError:
        os.close(current)
        raise


def file_metadata_matches(metadata, expected, *, ignore_ctime=False):
    return (
        stat.S_ISREG(metadata.st_mode)
        and metadata.st_dev == expected["device"]
        and metadata.st_ino == expected["inode"]
        and metadata.st_mode == expected["mode"]
        and metadata.st_uid == expected["uid"]
        and metadata.st_gid == expected["gid"]
        and metadata.st_nlink == expected["links"]
        and metadata.st_size == expected["size"]
        and metadata.st_mtime_ns == expected["mtime_ns"]
        and (ignore_ctime or metadata.st_ctime_ns == expected["ctime_ns"])
    )


def create_quarantine(parent_fd):
    for _ in range(64):
        name = f".ah-cargo-placeholder-cleanup-{os.getpid()}-{secrets.token_hex(16)}"
        try:
            os.mkdir(name, mode=0o700, dir_fd=parent_fd)
        except FileExistsError:
            continue
        return name, os.open(name, directory_flags, dir_fd=parent_fd)
    raise RuntimeError("unable to allocate a unique Cargo placeholder quarantine")


def restore_quarantined_file(parent_fd, quarantine_fd, leaf, display_path):
    try:
        # Hard-linking is the portable dir-fd operation with no-replace
        # semantics for a regular file. It cannot overwrite a new concurrent
        # entry at the original name.
        os.link(
            "entry",
            leaf,
            src_dir_fd=quarantine_fd,
            dst_dir_fd=parent_fd,
            follow_symlinks=False,
        )
    except FileExistsError as error:
        raise RuntimeError(
            f"concurrent Cargo target replacement preserved in quarantine for {display_path!r}"
        ) from error
    os.unlink("entry", dir_fd=quarantine_fd)


def remove_unchanged_file(parent_fd, parts, expected):
    leaf = parts[-1]
    display_path = "/".join(parts)
    try:
        metadata = os.stat(leaf, dir_fd=parent_fd, follow_symlinks=False)
    except FileNotFoundError:
        return
    if not file_metadata_matches(metadata, expected):
        return

    quarantine_name, quarantine_fd = create_quarantine(parent_fd)
    try:
        try:
            # Moving first closes the lstat/unlink race: a replacement created
            # at the public name after this point is never touched.
            os.rename(
                leaf,
                "entry",
                src_dir_fd=parent_fd,
                dst_dir_fd=quarantine_fd,
            )
        except FileNotFoundError:
            return
        moved = os.stat("entry", dir_fd=quarantine_fd, follow_symlinks=False)
        # rename(2) updates ctime on some supported filesystems. Every other
        # ownership field must still match the pre-rename fingerprint.
        if file_metadata_matches(moved, expected, ignore_ctime=True):
            os.unlink("entry", dir_fd=quarantine_fd)
        else:
            restore_quarantined_file(
                parent_fd, quarantine_fd, leaf, display_path
            )
    finally:
        os.close(quarantine_fd)
        try:
            os.rmdir(quarantine_name, dir_fd=parent_fd)
        except OSError as error:
            if error.errno not in (errno.ENOENT, errno.ENOTEMPTY, errno.EEXIST):
                raise


entries = []
with record.open("r", encoding="utf-8") as input_file:
    for line_number, line in enumerate(input_file, 1):
        try:
            entry = json.loads(line)
            kind = entry["kind"]
            parts = safe_parts(entry["parts"])
            if kind not in ("file", "directory"):
                raise ValueError(f"unsupported kind {kind!r}")
            expected = {
                field: entry[field]
                for field in (
                    "device",
                    "inode",
                    "mode",
                    "uid",
                    "gid",
                    "links",
                    "size",
                    "mtime_ns",
                    "ctime_ns",
                )
            }
            if any(
                isinstance(value, bool) or not isinstance(value, int) or value < 0
                for value in expected.values()
            ):
                raise ValueError("filesystem metadata must contain non-negative integers")
        except (KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
            raise SystemExit(
                f"invalid Cargo placeholder cleanup record at line {line_number}: {error}"
            ) from error
        entries.append((kind, parts, expected))

root_fd = os.open(root, directory_flags)
try:
    # Creation records directories before their contents. Reverse traversal
    # removes files first and then only directories that remain empty.
    for kind, parts, expected in reversed(entries):
        try:
            parent_fd = open_parent(root_fd, parts)
        except OSError as error:
            if error.errno in (errno.ENOENT, errno.ENOTDIR, errno.ELOOP):
                continue
            raise
        try:
            if kind == "file":
                remove_unchanged_file(parent_fd, parts, expected)
                continue
            try:
                metadata = os.stat(parts[-1], dir_fd=parent_fd, follow_symlinks=False)
            except FileNotFoundError:
                continue
            if (
                metadata.st_dev == expected["device"]
                and metadata.st_ino == expected["inode"]
                and stat.S_ISDIR(metadata.st_mode)
            ):
                try:
                    os.rmdir(parts[-1], dir_fd=parent_fd)
                except OSError as error:
                    if error.errno not in (errno.ENOENT, errno.ENOTEMPTY, errno.EEXIST):
                        raise
        finally:
            os.close(parent_fd)
finally:
    os.close(root_fd)
PY
      rm -f -- "$placeholder_manifest"
    fi
    if [[ "$original_status" -ne 0 ]]; then
      return "$original_status"
    fi
    return "$cleanup_status"
  }
  trap cleanup_cargo_placeholders EXIT
  python3 - "$PROJECT_ROOT" "$placeholder_manifest" <<'PY'
import errno
import json
import os
import pathlib
import stat
import sys
import tomllib

root = pathlib.Path(sys.argv[1]).resolve(strict=True)
record = pathlib.Path(sys.argv[2])
directory_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW
file_flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW


def fail(message):
    raise SystemExit(f"unsafe Cargo placeholder declaration: {message}")


def safe_target_parts(package_parts, raw, description):
    if not isinstance(raw, str) or not raw:
        fail(f"{description} must be a non-empty string")
    if "\\" in raw or "\0" in raw or pathlib.PurePosixPath(raw).is_absolute():
        fail(f"{description} is not a safe relative path: {raw!r}")
    resolved = list(package_parts)
    for part in raw.split("/"):
        if not part:
            fail(f"{description} is not a safe relative path: {raw!r}")
        if part == ".":
            continue
        if part == "..":
            if not resolved:
                fail(f"{description} escapes the bounded dependency context: {raw!r}")
            resolved.pop()
            continue
        resolved.append(part)
    if not resolved:
        fail(f"{description} does not name a target file: {raw!r}")
    return tuple(resolved)


def safe_target_name(raw, description):
    if (
        not isinstance(raw, str)
        or not raw
        or raw in (".", "..")
        or "/" in raw
        or "\\" in raw
        or "\0" in raw
        or any(ord(character) < 32 or ord(character) == 127 for character in raw)
    ):
        fail(f"{description} has an unsafe target name: {raw!r}")
    return raw


def package_auto_setting(package, key):
    value = package.get(key, True)
    if not isinstance(value, bool):
        fail(f"package.{key} must be a boolean")
    return value


def record_created(output, kind, parts, metadata):
    output.write(
        json.dumps(
            {
                "kind": kind,
                "parts": list(parts),
                "device": metadata.st_dev,
                "inode": metadata.st_ino,
                "mode": metadata.st_mode,
                "uid": metadata.st_uid,
                "gid": metadata.st_gid,
                "links": metadata.st_nlink,
                "size": metadata.st_size,
                "mtime_ns": metadata.st_mtime_ns,
                "ctime_ns": metadata.st_ctime_ns,
            },
            separators=(",", ":"),
        )
        + "\n"
    )
    # The EXIT trap must see every completed creation if a later target is
    # malformed or Cargo itself fails.
    output.flush()


def open_directory(root_fd, parts, create, output):
    current = os.dup(root_fd)
    walked = []
    try:
        for part in parts:
            walked.append(part)
            created = False
            try:
                child = os.open(part, directory_flags, dir_fd=current)
            except FileNotFoundError:
                if not create:
                    os.close(current)
                    return None
                try:
                    os.mkdir(part, mode=0o755, dir_fd=current)
                    created = True
                except FileExistsError:
                    pass
                child = os.open(part, directory_flags, dir_fd=current)
            os.close(current)
            current = child
            if created:
                record_created(output, "directory", tuple(walked), os.fstat(current))
        return current
    except OSError as error:
        os.close(current)
        fail(f"target parent contains a symlink or non-directory entry: {'/'.join(walked)!r}: {error}")


def entry_exists(root_fd, parts, output):
    parent = open_directory(root_fd, parts[:-1], False, output)
    if parent is None:
        return False
    try:
        try:
            os.stat(parts[-1], dir_fd=parent, follow_symlinks=False)
            return True
        except FileNotFoundError:
            return False
    finally:
        os.close(parent)


def create_placeholder(root_fd, parts, output):
    parent = open_directory(root_fd, parts[:-1], True, output)
    try:
        try:
            descriptor = os.open(parts[-1], file_flags, 0o644, dir_fd=parent)
        except FileExistsError:
            return
        try:
            metadata = os.fstat(descriptor)
            if not stat.S_ISREG(metadata.st_mode):
                fail(f"new placeholder is not a regular file: {'/'.join(parts)!r}")
            record_created(output, "file", parts, metadata)
        finally:
            os.close(descriptor)
    finally:
        os.close(parent)


def add_explicit_targets(target_groups, data, table, package_name, package_parts):
    configured = data.get(table, [])
    if not isinstance(configured, list):
        fail(f"[[{table}]] declarations must form an array")
    directory = {"bin": "src/bin", "example": "examples", "test": "tests", "bench": "benches"}[table]
    for index, target in enumerate(configured):
        description = f"[[{table}]] entry {index + 1}"
        if not isinstance(target, dict):
            fail(f"{description} must be a table")
        if "path" in target:
            target_groups.append(
                (safe_target_parts(package_parts, target["path"], f"{description}.path"),)
            )
            # Cargo requires a name even when a custom path is present. Check
            # it here so malformed manifests fail before any filesystem write.
            safe_target_name(target.get("name"), f"{description}.name")
            continue
        name = safe_target_name(target.get("name"), f"{description}.name")
        candidates = []
        if table == "bin" and name == package_name:
            candidates.append(tuple(package_parts) + ("src", "main.rs"))
        candidates.extend(
            (
                tuple(package_parts) + tuple(directory.split("/")) + (f"{name}.rs",),
                tuple(package_parts) + tuple(directory.split("/")) + (name, "main.rs"),
            )
        )
        target_groups.append(tuple(candidates))


root_fd = os.open(root, directory_flags)
try:
    with record.open("a", encoding="utf-8") as output:
        for manifest in sorted(root.rglob("Cargo.toml")):
            if manifest.is_symlink():
                fail(f"Cargo manifest must not be a symlink: {manifest.relative_to(root)}")
            data = tomllib.loads(manifest.read_text(encoding="utf-8"))
            package = data.get("package")
            if package is None:
                continue
            if not isinstance(package, dict):
                fail(f"[package] must be a table in {manifest.relative_to(root)}")
            package_name = safe_target_name(
                package.get("name"), f"package.name in {manifest.relative_to(root)}"
            )
            package_parts = manifest.parent.relative_to(root).parts
            target_groups = []

            lib = data.get("lib")
            if lib is not None:
                if not isinstance(lib, dict):
                    fail(f"[lib] must be a table in {manifest.relative_to(root)}")
                target_groups.append(
                    (
                        safe_target_parts(
                            package_parts,
                            lib.get("path", "src/lib.rs"),
                            f"[lib].path in {manifest.relative_to(root)}",
                        ),
                    )
                )
            elif package_auto_setting(package, "autolib"):
                target_groups.append((tuple(package_parts) + ("src", "lib.rs"),))

            if package_auto_setting(package, "autobins"):
                target_groups.append((tuple(package_parts) + ("src", "main.rs"),))

            for table in ("bin", "example", "test", "bench"):
                # Validate all Cargo automatic-target switches even though
                # source-light contexts have no filenames from which to infer
                # additional named targets.
                package_auto_setting(
                    package,
                    {"bin": "autobins", "example": "autoexamples", "test": "autotests", "bench": "autobenches"}[table],
                )
                add_explicit_targets(target_groups, data, table, package_name, package_parts)

            build = package.get("build")
            if isinstance(build, str):
                target_groups.append(
                    (
                        safe_target_parts(
                            package_parts,
                            build,
                            f"package.build in {manifest.relative_to(root)}",
                        ),
                    )
                )
            elif build is True or (build is None and package.get("links") is not None):
                target_groups.append((tuple(package_parts) + ("build.rs",),))
            elif build not in (None, False):
                fail(f"package.build must be a boolean or path string in {manifest.relative_to(root)}")

            for candidates in target_groups:
                if any(entry_exists(root_fd, candidate, output) for candidate in candidates):
                    continue
                create_placeholder(root_fd, candidates[0], output)
finally:
    os.close(root_fd)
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
case "$0" in
*/*) stage_action_dir=${0%/*} ;;
*) stage_action_dir=. ;;
esac
STAGE_STATE="$stage_action_dir/check.sh"
if [[ -x "$STAGE_STATE" ]]; then
  "$STAGE_STATE" record "$0"
fi
echo "==> Agent Harbor dependency warmup complete" >&2
