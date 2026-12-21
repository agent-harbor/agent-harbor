#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse a tree whose Reprobuild is not the organisation's pin.

This repository names no Reprobuild revision of its own. The dev shell takes
`repro` (and the cargo shim beside it, which wraps every cargo the hooks run)
from `metacraft-github-actions`' `pins/reprobuild.json`, read through the
`metacraft-github-actions` flake input (`nix/devshell.nix`). So the
Reprobuild a commit runs is whatever that input is locked to, and a lock left
on an older `metacraft-github-actions` revision silently runs an older
Reprobuild in every hook, while nothing in this tree looks wrong.

Three checks, each a mode:

  (default, offline; the pre-commit hook) the tree is consistent with that
  design. The lock: the `metacraft-github-actions` input is locked to a full
  GitHub revision of metacraft-labs/metacraft-github-actions with a narHash;
  no node is locked to a local path or a `file:` URL; no node's repo, URL or
  path names Reprobuild; and every input named like Reprobuild, at any depth,
  follows nothing. The Nix sources (`flake.nix` and `nix/**/*.nix`, read with
  comments removed): `nix/devshell.nix` takes `repro` from
  `inputs.metacraft-github-actions.pins.reprobuild`, and nothing else names
  Reprobuild, as an identifier (also inside a string interpolation) or in a
  string that is an attribute name or a reference (flake reference, URL,
  path). The one exception is `inputs.reprobuild.follows = "";`.

  This is a reading of the text. A Reprobuild renamed beyond recognition
  passes it, which is why the lander also runs --engine: that one asks Nix
  what the dev shell resolves.

  --against-org-pin (online; CI and the lander) the pin the locked
  `metacraft-github-actions` revision carries equals the organisation's
  current pin: `pins/reprobuild.json` on that repository's `dev` (or
  --org-ref). rev and narHash must both match, and the locked revision must
  be on that branch (an ancestor of its tip), not a copy of the pin on a side
  branch. The repository is read from --mga-repo: a URL (anything with a
  scheme, which must then contain `://`), or else a local clone.

  --engine STORE_PATH (the lander) the Reprobuild the dev shell resolves is
  exactly the lander's gate engine. Give the dev shell's Reprobuild with
  --shell-repro STORE_PATH, or let --eval find it with `nix eval` (evaluation
  only, nothing is built).

Exit 0: agrees. Exit 1: refused, with the reason. Exit 2: could not check.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MGA_INPUT = "metacraft-github-actions"
MGA_OWNER, MGA_REPO = "metacraft-labs", "metacraft-github-actions"
MGA_URL = "https://github.com/metacraft-labs/metacraft-github-actions.git"
PINS_PATH = "pins/reprobuild.json"
DEVSHELL_READ = re.compile(
    r"builtins\.getFlake\s+inputs\.metacraft-github-actions\.pins\.reprobuild\.flakeRef"
)
SHA = re.compile(r"[0-9a-f]{40}")
STORE = re.compile(r"/nix/store/[0-9a-z]{32}-[^/\s]+")
REPRO_NAME = re.compile(r"repro", re.IGNORECASE)
# A Nix identifier that names Reprobuild: `reprobuild`, `reprobuild-old`,
# `repro`, `repro-cargo`; not `reprepro`.
REPRO_IDENT = re.compile(r"(?i:.*reprobuild.*|repro(?:[-_'].*)?)")
IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_'-]*")
# What the sources may say about Reprobuild. Matched against nix_code()'s
# output, where every string literal is \x01<index>\x01.
PIN_READ = re.compile(r"inputs\s*\.\s*metacraft-github-actions\s*\.\s*pins\s*\.\s*reprobuild\s*\.\s*"
                      r"(?:flakeRef|attrs\s*\.\s*repro)(?![A-Za-z0-9_'-])")
FOLLOWS_NOTHING = re.compile(r"inputs\s*\.\s*reprobuild\s*\.\s*follows\s*=\s*\x01(\d+)\x01")
STRING_REF = re.compile(r"\x01(\d+)\x01")
REF_SPLIT = re.compile(r"[\s\"'`;|&()<>=,]+")
URL_LIKE = re.compile(r"[A-Za-z][A-Za-z0-9+.-]*:")
KEEP_ENV = ("PATH", "SSL_CERT_FILE", "SSL_CERT_DIR", "GIT_SSL_CAINFO", "GIT_SSL_CAPATH", "NIX_SSL_CERT_FILE",
            "CURL_CA_BUNDLE", "http_proxy", "HTTP_PROXY", "https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY",
            "no_proxy", "NO_PROXY")
TWO_QUOTES = "'" * 2


class Refused(Exception):
    pass


class CannotCheck(Exception):
    pass


def load_lock(root: Path) -> dict:
    try:
        return json.loads((root / "flake.lock").read_text())
    except (OSError, ValueError) as e:
        raise CannotCheck(f"cannot read flake.lock: {e}")


def resolve(lock: dict, ref, depth: int = 0) -> str | None:
    """A root input reference: a node name, or a follows path from the root."""
    nodes = lock.get("nodes", {})
    if depth > 32:
        raise CannotCheck("flake.lock follows references form a cycle")
    if isinstance(ref, str):
        return ref
    if isinstance(ref, list):
        if not ref:
            return None
        node = lock.get("root", "root")
        for name in ref:
            node = resolve(lock, nodes.get(node, {}).get("inputs", {}).get(name), depth + 1)
            if node is None:
                return None
        return node
    return None


def mga_node(lock: dict) -> dict:
    nodes = lock.get("nodes", {})
    root = nodes.get(lock.get("root", "root"), {})
    name = resolve(lock, root.get("inputs", {}).get(MGA_INPUT))
    if name is None or name not in nodes:
        raise Refused(f"flake.lock has no `{MGA_INPUT}` input: the dev shell would have no Reprobuild pin")
    return nodes[name]


def is_local(spec: dict) -> bool:
    url = str(spec.get("url", ""))
    return spec.get("type") == "path" or url.startswith(("file:", "path:", "/", ".")) or "+file:" in url


def lock_problems(lock: dict) -> list[str]:
    bad = []
    nodes = lock.get("nodes", {})
    if not isinstance(nodes, dict):
        raise CannotCheck("flake.lock has no nodes table")
    for name, node in sorted(nodes.items()):
        for input_name, ref in sorted(node.get("inputs", {}).items()):
            if REPRO_NAME.search(input_name) and ref != []:
                bad.append(f"flake.lock: input `{input_name}` of `{name}` names Reprobuild and is locked or follows "
                           f"something: Reprobuild comes only from the organisation's pin, through `{MGA_INPUT}`, "
                           f"so it must follow nothing")
        for part in ("locked", "original"):
            spec = node.get(part, {})
            if is_local(spec):
                bad.append(f"flake.lock: node `{name}` is locked to a local path ({part}): a commit must not "
                           f"depend on a directory of the machine that made it")
                break
            hits = [key for key in ("repo", "url", "path") if REPRO_NAME.search(str(spec.get(key, "")))]
            if hits:
                bad.append(f"flake.lock: node `{name}` is Reprobuild itself ({part} {hits[0]}): this repository "
                           f"must take Reprobuild only from the organisation's pin, through `{MGA_INPUT}`")
                break
    return bad


def nix_code(src: str, name: str) -> tuple[str, list[str]]:
    """`src` with comments removed and each string literal replaced by
    \\x01<index>\\x01 (its newlines kept, so line numbers hold). The code of a
    `${...}` interpolation stays in place, so it is read like any code.
    Returns (code, string texts)."""
    code: list[str] = []
    strings: list[str] = []
    stack: list[list] = []  # ["dq" | "ind", text so far] or ["interp", open braces]
    i, n = 0, len(src)

    def close_string() -> None:
        text = "".join(stack.pop()[1])
        strings.append(text)
        code.append(f"\x01{len(strings) - 1}\x01" + "\n" * text.count("\n"))

    while i < n:
        top = stack[-1] if stack else None
        c = src[i]
        if top is None or top[0] == "interp":
            if c == "#":
                j = src.find("\n", i)
                i = n if j < 0 else j
                continue
            if src.startswith("/*", i):
                j = src.find("*/", i + 2)
                if j < 0:
                    raise CannotCheck(f"{name}: unterminated comment")
                code.append("\n" * src.count("\n", i, j))
                i = j + 2
                continue
            if c == '"':
                stack.append(["dq", []])
                i += 1
                continue
            if src.startswith(TWO_QUOTES, i):
                stack.append(["ind", []])
                i += 2
                continue
            if top is not None and c == "{":
                top[1] += 1
            elif top is not None and c == "}":
                if top[1] == 0:
                    stack.pop()
                    code.append(" ")
                    i += 1
                    continue
                top[1] -= 1
            code.append(c)
            i += 1
            continue
        kind, buf = top
        if kind == "dq":
            if c == "\\" and i + 1 < n:
                buf.append(src[i + 1])
                i += 2
                continue
            if c == '"':
                close_string()
                i += 1
                continue
        else:
            if src.startswith(TWO_QUOTES + "'", i):  # ''' is a literal ''
                buf.append(TWO_QUOTES)
                i += 3
                continue
            if src.startswith(TWO_QUOTES + "$", i):  # ''$ is a literal $
                buf.append("$")
                i += 3
                continue
            if src.startswith(TWO_QUOTES + "\\", i) and i + 2 < n:  # ''\x escapes x
                buf.append(src[i + 2])
                i += 3
                continue
            if src.startswith(TWO_QUOTES, i):
                close_string()
                i += 2
                continue
        if src.startswith("$${", i):  # a literal ${
            buf.append("${")
            i += 3
            continue
        if src.startswith("${", i):
            stack.append(["interp", 0])
            code.append(" ")
            i += 2
            continue
        buf.append(c)
        i += 1
    if stack:
        raise CannotCheck(f"{name}: unterminated string or interpolation")
    return "".join(code), strings


def is_repro_string(text: str) -> bool:
    """A string that is a Reprobuild attribute name, or that holds a reference
    (flake reference, URL, path, store path) naming Reprobuild. Prose and
    shell code that merely mention the word pass."""
    t = text.strip()
    if IDENT.fullmatch(t) and REPRO_IDENT.fullmatch(t):
        return True
    return any(re.search(r"reprobuild", tok, re.IGNORECASE) and re.search(r"[:/]", tok)
               for tok in REF_SPLIT.split(text))


def line_of(code: str, pos: int) -> int:
    return code.count("\n", 0, pos) + 1


def source_problems(root: Path) -> list[str]:
    bad = []
    files = [root / "flake.nix", *sorted((root / "nix").rglob("*.nix"))]
    shell_code = None
    for path in files:
        rel = path.relative_to(root).as_posix()
        try:
            src = path.read_text()
        except OSError:
            bad.append(f"{rel} cannot be read")
            continue
        code, strings = nix_code(src, rel)
        if rel == "nix/devshell.nix":
            shell_code = code
        for m in FOLLOWS_NOTHING.finditer(code):
            if not strings[int(m.group(1))] == "":
                bad.append(f'{rel}:{line_of(code, m.start())}: `inputs.reprobuild.follows` must be ""')
        blanked = code
        for rx in (FOLLOWS_NOTHING, PIN_READ):
            blanked = rx.sub(lambda m: re.sub(r"[^\n]", " ", m.group(0)), blanked)
        for m in IDENT.finditer(blanked):
            word = m.group(0)
            if REPRO_IDENT.fullmatch(word):
                bad.append(f"{rel}:{line_of(blanked, m.start())}: `{word}` names Reprobuild outside the "
                           f"organisation's pin (`inputs.{MGA_INPUT}.pins.reprobuild`)")
        for m in STRING_REF.finditer(blanked):
            text = strings[int(m.group(1))]
            if is_repro_string(text):
                bad.append(f"{rel}:{line_of(blanked, m.start())}: a string names Reprobuild outside the "
                           f"organisation's pin")
    if shell_code is None:
        bad.append("nix/devshell.nix is missing")
    elif not DEVSHELL_READ.search(shell_code):
        bad.append("nix/devshell.nix no longer takes `repro` from `inputs.metacraft-github-actions.pins.reprobuild` "
                   "(a comment or a string does not count)")
    return bad


def offline_problems(root: Path) -> list[str]:
    lock = load_lock(root)
    bad = []
    try:
        locked = mga_node(lock).get("locked", {})
    except Refused as e:
        return [str(e)]
    if (locked.get("type"), locked.get("owner"), locked.get("repo")) != ("github", MGA_OWNER, MGA_REPO):
        bad.append(f"`{MGA_INPUT}` is not locked to github:{MGA_OWNER}/{MGA_REPO}")
    if not SHA.fullmatch(str(locked.get("rev", ""))):
        bad.append(f"`{MGA_INPUT}` is not locked to a full revision")
    if not str(locked.get("narHash", "")).startswith("sha256-"):
        bad.append(f"`{MGA_INPUT}` is locked without a narHash")
    return bad + lock_problems(lock) + source_problems(root)


def git_env(environ=None) -> dict:
    """No ambient git configuration, but the host's CA bundle and proxy."""
    environ = os.environ if environ is None else environ
    env = {"GIT_CONFIG_GLOBAL": "/dev/null", "GIT_CONFIG_NOSYSTEM": "1", "GIT_TERMINAL_PROMPT": "0",
           "HOME": tempfile.gettempdir()}
    for k in KEEP_ENV:
        if k in environ:
            env[k] = environ[k]
    env.setdefault("PATH", "/usr/bin:/bin")
    return env


def git_run(*args: str, cwd: str | None = None) -> subprocess.CompletedProcess:
    return subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, env=git_env())


def git(*args: str, cwd: str | None = None) -> str:
    p = git_run(*args, cwd=cwd)
    if p.returncode != 0:
        raise CannotCheck(f"git {' '.join(args[:2])} failed: {p.stderr.strip()[:200]}")
    return p.stdout


def is_ancestor(repo: str, rev: str, org: str) -> bool:
    p = git_run("merge-base", "--is-ancestor", rev, org, cwd=repo)
    if p.returncode not in (0, 1):
        raise CannotCheck(f"cannot tell whether {rev[:12]} is on the organisation's branch: {p.stderr.strip()[:200]}")
    return p.returncode == 0


def read_pin(repo: str, rev: str) -> dict:
    try:
        pin = json.loads(git("show", f"{rev}:{PINS_PATH}", cwd=repo))
    except ValueError:
        raise CannotCheck(f"{PINS_PATH} at {rev} is not JSON")
    if not isinstance(pin, dict):
        raise CannotCheck(f"{PINS_PATH} at {rev} is not a JSON object")
    return pin


def against_org_pin(root: Path, mga_repo: str, org_ref: str) -> list[str]:
    locked = mga_node(load_lock(root)).get("locked", {})
    rev = str(locked.get("rev", ""))
    if not SHA.fullmatch(rev):
        return [f"`{MGA_INPUT}` is not locked to a full revision"]
    if URL_LIKE.match(mga_repo) and "://" not in mga_repo:
        raise CannotCheck(f"--mga-repo {mga_repo!r} has a scheme but no '://'; it is not read as a directory")
    tmp = None
    try:
        if not URL_LIKE.match(mga_repo):
            if not Path(mga_repo).is_dir():
                raise CannotCheck(f"--mga-repo {mga_repo!r} is neither a URL nor a directory")
            repo, org = mga_repo, git("rev-parse", "--verify", f"{org_ref}^{{commit}}", cwd=mga_repo).strip()
        else:
            tmp = tempfile.mkdtemp(prefix="reprobuild-pin.")
            repo = tmp
            git("init", "-q", "--bare", cwd=tmp)
            # The whole branch, without blobs, so that ancestry can be decided.
            git("fetch", "-q", "--filter=blob:none", mga_repo, f"refs/heads/{org_ref}:refs/org", cwd=tmp)
            org = git("rev-parse", "refs/org", cwd=tmp).strip()
            if git_run("cat-file", "-e", f"{rev}^{{commit}}", cwd=tmp).returncode != 0:
                git("fetch", "-q", "--filter=blob:none", mga_repo, rev, cwd=tmp)
        locked_pin, org_pin = read_pin(repo, rev), read_pin(repo, org)
        on_branch = is_ancestor(repo, rev, org)
    finally:
        if tmp:
            shutil.rmtree(tmp, ignore_errors=True)
    bad = []
    if not on_branch:
        bad.append(f"the locked `{MGA_INPUT}` ({rev[:12]}) is not on the organisation's `{org_ref}` ({org[:12]}): "
                   f"the pin must come from that branch, not from a copy of it elsewhere")
    for key in ("rev", "narHash"):
        if locked_pin.get(key) != org_pin.get(key):
            bad.append(f"the locked `{MGA_INPUT}` ({rev[:12]}) pins Reprobuild {key} {locked_pin.get(key)}, "
                       f"but the organisation's pin ({org_ref} {org[:12]}) is {org_pin.get(key)}. "
                       f"Update the input: nix flake update {MGA_INPUT}")
    return bad


def shell_repro_by_eval(root: Path, system: str) -> str:
    expr = ("d: map (p: p.outPath or \"\") ((d.nativeBuildInputs or []) ++ (d.buildInputs or []) "
            "++ (d.packages or []))")
    p = subprocess.run(["nix", "eval", "--json", f"{root}#devShells.{system}.default", "--apply", expr],
                       capture_output=True, text=True)
    if p.returncode != 0:
        raise CannotCheck("nix eval of the dev shell failed: " + p.stderr.strip()[-300:])
    paths = sorted({x for x in json.loads(p.stdout) if re.search(r"-reprobuild-[0-9]", x)})
    if len(paths) != 1:
        raise Refused(f"the dev shell resolves {len(paths)} Reprobuild store paths, not one: {paths}")
    return paths[0]


def engine_problems(engine: str, shell_repro: str) -> list[str]:
    for what, p in (("--engine", engine), ("the dev shell's Reprobuild", shell_repro)):
        if not STORE.fullmatch(p):
            raise CannotCheck(f"{what} is not a store path: {p}")
    if engine != shell_repro:
        return [f"the dev shell resolves Reprobuild {shell_repro}, not the gate engine {engine}"]
    return []


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--root", default=str(ROOT))
    ap.add_argument("--against-org-pin", action="store_true")
    ap.add_argument("--mga-repo", default=MGA_URL)
    ap.add_argument("--org-ref", default="dev")
    ap.add_argument("--engine")
    ap.add_argument("--shell-repro")
    ap.add_argument("--eval", action="store_true")
    ap.add_argument("--system", default="x86_64-linux")
    a = ap.parse_args(argv)
    root = Path(a.root)
    try:
        bad = offline_problems(root)
        if a.against_org_pin:
            bad += against_org_pin(root, a.mga_repo, a.org_ref)
        if a.engine:
            shell = a.shell_repro or (shell_repro_by_eval(root, a.system) if a.eval else None)
            if not shell:
                raise CannotCheck("--engine needs --shell-repro or --eval")
            bad += engine_problems(a.engine, shell)
    except Refused as e:
        bad = [str(e)]
    except CannotCheck as e:
        print(f"check-reprobuild-pin: cannot check: {e}", file=sys.stderr)
        return 2
    except Exception as e:  # fail closed: an unexpected error is never a pass
        print(f"check-reprobuild-pin: cannot check: {type(e).__name__}: {e}", file=sys.stderr)
        return 2
    for b in bad:
        print(f"check-reprobuild-pin: {b}", file=sys.stderr)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
