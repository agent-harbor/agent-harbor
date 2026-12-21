#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

"""The repair side of `scripts/hooks/check-reprobuild-pin.py`.

Each case is a way the dev shell could run a Reprobuild other than the
organisation's pin while the tree looks fine, or the control that a correct
tree passes. Fixtures are throwaway directories and a throwaway
`metacraft-github-actions` repository; nothing touches the network or the
real repository. `MutantTest` disables each check in a copy of the hook and
requires some case to fail, so no check can quietly become a no-op.
"""

from __future__ import annotations

import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.append(str(ROOT))

from scripts.hook_test_env import scrubbed_git_env  # noqa: E402

MODULE_PATH = ROOT / "scripts" / "hooks" / "check-reprobuild-pin.py"

OLD_REV, NEW_REV = "988974bf740dde6612312a72fcc62b3e6a97b764", "59bfc5b74efd5fcc373a90f371a210c67c36664f"
OLD_NAR, NEW_NAR = "sha256-" + "A" * 43 + "=", "sha256-" + "B" * 43 + "="
ENGINE = "/nix/store/" + "s" * 32 + "-reprobuild-0.2.38"
OTHER = "/nix/store/" + "r" * 32 + "-reprobuild-0.2.38"
PIN_EXPR = (
    "    (builtins.getFlake inputs.metacraft-github-actions.pins.reprobuild.flakeRef)\n"
    "    .packages.x86_64-linux.${inputs.metacraft-github-actions.pins.reprobuild.attrs.repro}\n"
)
# The real file's shapes that must stay legal: comments about Reprobuild, a
# shell string that names it, and `repro` run from a shell string.
DEVSHELL = (
    "{ inputs, pkgs, ... }: {\n"
    "  # `repro` - Reprobuild, at the organisation's pin (a comment; ignored)\n"
    "  packages = [\n" + PIN_EXPR +
    "    pkgs.reprepro /* an APT tool, not Reprobuild */\n"
    "  ];\n"
    "  shellHook = ''\n"
    "    grep -q 'reprobuild hook dispatcher' \"$hook\" # ''${x}\n"
    "    if bin=\"$(command -v repro)\"; then :; fi\n"
    "  '';\n"
    "}\n"
)
FLAKE = (
    "{\n  inputs.nixos-modules = {\n    url = \"github:metacraft-labs/devops-modules/dev\";\n"
    "    inputs.reprobuild.follows = \"\";\n  };\n  outputs = _: { };\n}\n"
)


def shell_with(extra_before: str = "", pin: str = PIN_EXPR) -> str:
    """A dev shell whose package list carries `extra_before` ahead of `pin`."""
    return "{ inputs, inputs', pkgs, ... }: {\n  packages = [\n" + extra_before + pin + "  ];\n}\n"


def load(src: str | None = None):
    spec = importlib.util.spec_from_file_location("check_reprobuild_pin", MODULE_PATH)
    mod = importlib.util.module_from_spec(spec)
    if src is None:
        spec.loader.exec_module(mod)
    else:
        mod.__file__ = str(MODULE_PATH)
        exec(compile(src, str(MODULE_PATH), "exec"), mod.__dict__)
    return mod


def git(cwd: str, *args: str) -> str:
    env = scrubbed_git_env()
    env.update(GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1")
    return subprocess.run(["git", *args], cwd=cwd, env=env, check=True, capture_output=True, text=True).stdout


def mga_repo(tmp: str) -> tuple[str, str, str]:
    """A metacraft-github-actions repository: an old commit pinning OLD_REV,
    and `dev` pinning NEW_REV. Returns (path, old commit, dev commit)."""
    repo = os.path.join(tmp, "mga")
    os.makedirs(os.path.join(repo, "pins"))
    git(repo, "init", "-q", "-b", "dev")
    git(repo, "config", "user.email", "t@example.invalid")
    git(repo, "config", "user.name", "t")
    shas = []
    for rev, nar in ((OLD_REV, OLD_NAR), (NEW_REV, NEW_NAR)):
        Path(repo, "pins", "reprobuild.json").write_text(json.dumps({"schema": 1, "rev": rev, "narHash": nar}) + "\n")
        git(repo, "add", "-A")
        git(repo, "-c", "commit.gpgsign=false", "commit", "-q", "-m", rev[:8])
        shas.append(git(repo, "rev-parse", "HEAD").strip())
    return repo, shas[0], shas[1]


def tree(tmp: str, mga_rev: str, *, reprobuild_node=False, nm_reprobuild=None, devshell=DEVSHELL,
         owner="metacraft-labs", nar="sha256-" + "C" * 43 + "=", follows=False, flake=FLAKE,
         extra_nodes=None, extra_nix=None, mga_locked=None) -> str:
    root = os.path.join(tmp, "tree")
    os.makedirs(os.path.join(root, "nix"), exist_ok=True)
    nodes = {
        "metacraft-github-actions": {"locked": {"type": "github", "owner": owner, "repo": "metacraft-github-actions",
                                                "rev": mga_rev, "narHash": nar}},
        "nixos-modules": {"inputs": {"metacraft-github-actions": "metacraft-github-actions" if follows
                                     else ["metacraft-github-actions"],
                                     **({} if nm_reprobuild is None else {"reprobuild": nm_reprobuild})},
                          "locked": {"type": "github", "owner": "metacraft-labs", "repo": "devops-modules",
                                     "rev": "1" * 40, "narHash": nar}},
        "root": {"inputs": {"metacraft-github-actions": ["nixos-modules", "metacraft-github-actions"] if follows
                            else "metacraft-github-actions", "nixos-modules": "nixos-modules"}},
    }
    if mga_locked is not None:
        nodes["metacraft-github-actions"]["locked"] = mga_locked
    for input_name, node in (extra_nodes or {}).items():
        nodes[f"n-{input_name}"] = node
        nodes["root"]["inputs"][input_name] = f"n-{input_name}"
    if reprobuild_node:
        nodes["reprobuild"] = {"locked": {"type": "github", "owner": "metacraft-labs", "repo": "reprobuild",
                                          "rev": OLD_REV, "narHash": nar}}
        nodes["root"]["inputs"]["reprobuild"] = "reprobuild"
    Path(root, "flake.lock").write_text(json.dumps({"nodes": nodes, "root": "root", "version": 7}, indent=2))
    Path(root, "nix", "devshell.nix").write_text(devshell)
    Path(root, "flake.nix").write_text(flake)
    for rel, text in (extra_nix or {}).items():
        Path(root, rel).parent.mkdir(parents=True, exist_ok=True)
        Path(root, rel).write_text(text)
    return root


def gh(owner, repo, rev="2" * 40):
    return {"locked": {"type": "github", "owner": owner, "repo": repo, "rev": rev, "narHash": "sha256-" + "D" * 43 + "="},
            "original": {"type": "github", "owner": owner, "repo": repo}}


def url_node(kind, url):
    return {"locked": {"type": kind, "url": url, "rev": "2" * 40, "narHash": "sha256-" + "D" * 43 + "="},
            "original": {"type": kind, "url": url}}


class Cases:
    """Each returns the exit code of the hook's main()."""

    def __init__(self, mod):
        self.mod = mod

    def run(self, *argv: str) -> int:
        import contextlib
        import io
        with contextlib.redirect_stderr(io.StringIO()):
            try:
                return self.mod.main(list(argv))
            except BaseException as e:  # a crash is a wrong answer, not a pass
                return f"crashed: {type(e).__name__}"

    def all(self) -> dict[str, tuple[object, int]]:
        out = {}
        with tempfile.TemporaryDirectory() as tmp:
            repo, old, new = mga_repo(tmp)

            def case(name, want, root, *extra):
                out[name] = (self.run("--root", root, *extra), want)

            def fresh(**kw):
                d = tempfile.mkdtemp(dir=tmp)
                return tree(d, kw.pop("rev", new), **kw)

            case("control: a lock on the current pin passes offline", 0, fresh())
            case("control: a lock on the current pin passes against the org pin", 0, fresh(),
                 "--against-org-pin", "--mga-repo", repo)
            case("control: a lock reached through follows passes against the org pin", 0, fresh(follows=True),
                 "--against-org-pin", "--mga-repo", repo)
            case("RED: a lock on an older metacraft-github-actions is refused against the org pin", 1,
                 fresh(rev=old), "--against-org-pin", "--mga-repo", repo)
            case("a lock carrying a Reprobuild node is refused", 1, fresh(reprobuild_node=True))
            cyc = fresh()
            lk = json.loads(Path(cyc, "flake.lock").read_text())
            lk["nodes"]["root"]["inputs"]["metacraft-github-actions"] = ["nixos-modules", "metacraft-github-actions"]
            lk["nodes"]["nixos-modules"]["inputs"]["metacraft-github-actions"] = ["metacraft-github-actions"]
            Path(cyc, "flake.lock").write_text(json.dumps(lk))
            case("a follows cycle in the lock cannot be checked", 2, cyc)
            bad = fresh()
            Path(bad, "flake.lock").write_text(json.dumps({"nodes": [], "root": "root", "version": 7}))
            case("a malformed lock cannot be checked", 2, bad)
            case("nixos-modules locking its own reprobuild is refused", 1, fresh(nm_reprobuild="reprobuild"))
            case("control: nixos-modules' reprobuild following nothing passes", 0, fresh(nm_reprobuild=[]))
            case("a dev shell that no longer reads the pin is refused", 1,
                 fresh(devshell="{ pkgs, ... }: { packages = [ pkgs.reprobuild ]; }\n"))
            case("metacraft-github-actions locked from another owner is refused", 1, fresh(owner="someone-else"))
            case("metacraft-github-actions locked without a narHash is refused", 1, fresh(nar=""))
            case("control: the dev shell's Reprobuild equal to the engine passes", 0, fresh(),
                 "--engine", ENGINE, "--shell-repro", ENGINE)
            case("a dev shell resolving another Reprobuild than the engine is refused", 1, fresh(),
                 "--engine", ENGINE, "--shell-repro", OTHER)
            case("--engine without a way to find the dev shell's Reprobuild cannot check", 2, fresh(),
                 "--engine", ENGINE)
            # F1: every way a lock can carry a Reprobuild, each isolated to one rule.
            case("a Reprobuild input locked as a git URL is refused", 1,
                 fresh(extra_nodes={"tool": url_node("git", "https://github.com/metacraft-labs/reprobuild.git")}))
            case("a Reprobuild input locked as a tarball is refused", 1,
                 fresh(extra_nodes={"tool": url_node(
                     "tarball", "https://github.com/metacraft-labs/Reprobuild/archive/" + "2" * 40 + ".tar.gz")}))
            case("an input locked to a local path is refused", 1,
                 fresh(extra_nodes={"tool": {"locked": {"type": "path", "path": "/srv/tool", "narHash": NEW_NAR},
                                             "original": {"type": "path", "path": "/srv/tool"}}}))
            case("an input locked to a git+file URL is refused", 1,
                 fresh(extra_nodes={"tool": url_node("git", "file:///srv/tool")}))
            case("a fork under another name, as a `reprobuild` input, is refused", 1,
                 fresh(extra_nodes={"reprobuild": gh("someone", "build-fork")}))
            case("control: unrelated git and tarball inputs pass", 0,
                 fresh(extra_nodes={"zig": url_node("git", "https://codeberg.org/x/zig-overlay.git"),
                                    "nixpkgs": url_node("tarball", "https://releases.nixos.org/x/nixexprs.tar.xz")}))
            # F1: a second Reprobuild in the dev shell, ahead of the pinned one.
            case("a second Reprobuild input ahead of the pin in the dev shell is refused", 1,
                 fresh(devshell=shell_with("    inputs'.reprobuild.packages.repro\n")))
            case("a second Reprobuild by flake reference ahead of the pin is refused", 1,
                 fresh(devshell=shell_with(
                     '    (builtins.getFlake "github:metacraft-labs/reprobuild/' + OLD_REV + '").packages.x86_64-linux.default\n')))
            case("a second Reprobuild inside a string interpolation is refused", 1,
                 fresh(devshell=shell_with('    "${inputs.reprobuild-old.packages.default}"\n')))
            case("a second Reprobuild by URL inside a shell string is refused", 1,
                 fresh(devshell=shell_with("    (pkgs.writeShellScriptBin \"r\" ''\n      exec nix run https://github.com/metacraft-labs/reprobuild#repro\n    '')\n")))
            case("a second Reprobuild under a quoted attribute name is refused", 1,
                 fresh(devshell=shell_with('    inputs\'."reprobuild".packages.default\n')))
            case("a Reprobuild overlay in flake.nix is refused", 1,
                 fresh(flake=FLAKE.replace("outputs = _: { };", "outputs = _: { overlays.default = f: p: { inherit (p) repro; }; };")))
            case("a Reprobuild in another nix/ file is refused", 1,
                 fresh(extra_nix={"nix/tools.nix": "{ pkgs }: [ pkgs.reprobuild ]\n"}))
            case("flake.nix giving nixos-modules a Reprobuild is refused", 1,
                 fresh(flake=FLAKE.replace('inputs.reprobuild.follows = \"\";', 'inputs.reprobuild.follows = \"tools\";')))
            # F1: the pinned line only in a comment.
            case("the pin read only in a line comment is refused", 1,
                 fresh(devshell=shell_with("    pkgs.hello\n", "".join("    # " + l + "\n" for l in PIN_EXPR.splitlines()))))
            case("the pin read only in a block comment is refused", 1,
                 fresh(devshell=shell_with("    pkgs.hello\n", "    /*\n" + PIN_EXPR + "    */\n")))
            case("the pin read only inside a string is refused", 1,
                 fresh(devshell=shell_with("    pkgs.hello\n", "    ''\n" + PIN_EXPR + "    ''\n")))
            case("an unterminated string in the dev shell cannot be checked", 2,
                 fresh(devshell=DEVSHELL.replace("  '';\n", "\n")))
            # LOWs: rev shapes, ancestry, URLs.
            case("a lock without a metacraft-github-actions rev is refused", 1,
                 fresh(mga_locked={"type": "github", "owner": "metacraft-labs", "repo": "metacraft-github-actions",
                                   "narHash": NEW_NAR}), "--against-org-pin", "--mga-repo", repo)
            case("a lock on a short metacraft-github-actions rev is refused", 1, fresh(rev=new[:12]),
                 "--against-org-pin", "--mga-repo", repo)
            git(repo, "checkout", "-q", "-b", "side", old)
            Path(repo, "pins", "reprobuild.json").write_text(json.dumps({"schema": 1, "rev": NEW_REV, "narHash": NEW_NAR}) + "\n")
            git(repo, "-c", "commit.gpgsign=false", "commit", "-q", "-am", "side copy of the pin")
            side = git(repo, "rev-parse", "HEAD").strip()
            git(repo, "checkout", "-q", "dev")
            case("a lock on a revision that is not on the organisation's branch is refused", 1, fresh(rev=side),
                 "--against-org-pin", "--mga-repo", repo)
            case("control: the org pin is fetched from a URL", 0, fresh(),
                 "--against-org-pin", "--mga-repo", "file://" + repo)
            case("an older lock is refused against a URL", 1, fresh(rev=old),
                 "--against-org-pin", "--mga-repo", "file://" + repo)
            case("a side revision is refused against a URL", 1, fresh(rev=side),
                 "--against-org-pin", "--mga-repo", "file://" + repo)
            lookalike = os.path.join(tmp, "https:", "github.com", "metacraft-labs", "metacraft-github-actions")
            os.makedirs(os.path.dirname(lookalike))
            git(tmp, "clone", "-q", repo, lookalike)
            cwd = os.getcwd()
            os.chdir(tmp)
            try:
                case("a URL missing its '//' is never read as a local directory", 2, fresh(),
                     "--against-org-pin", "--mga-repo", "https:/github.com/metacraft-labs/metacraft-github-actions")
                # `file://<repo>` is also the relative path `file:/<repo>`: a look-alike there,
                # whose dev pins the old Reprobuild, must not be what is read.
                shadow = os.path.join(tmp, "file:" + repo)
                os.makedirs(os.path.dirname(shadow), exist_ok=True)
                git(tmp, "clone", "-q", repo, shadow)
                git(shadow, "reset", "-q", "--hard", old)
                case("a URL is never read as a same-named local directory", 0, fresh(),
                     "--against-org-pin", "--mga-repo", "file://" + repo)
            finally:
                os.chdir(cwd)
            # The pin's narHash alone moved (a rebuilt tarball under the same rev).
            Path(repo, "pins", "reprobuild.json").write_text(json.dumps({"schema": 1, "rev": NEW_REV, "narHash": OLD_NAR}))
            git(repo, "-c", "commit.gpgsign=false", "commit", "-q", "-am", "nar only")
            case("a pin whose narHash differs under the same rev is refused", 1, fresh(rev=new),
                 "--against-org-pin", "--mga-repo", repo)
        return out


# Each mutant disables one check; some case must then come out wrong.
# (The follows-cycle depth limit has none: without it, Python's recursion
# limit ends the walk and main() still exits 2. It is there for the message.)
MUTANTS = [
    ("the org-pin comparison compares nothing", '    for key in ("rev", "narHash"):\n', "    for key in ():\n"),
    ("narHash not compared", '    for key in ("rev", "narHash"):\n', '    for key in ("rev",):\n'),
    ("Reprobuild-named inputs accepted", "            if REPRO_NAME.search(input_name) and ref != []:\n", "            if False:\n"),
    ("dev shell reading not checked", "    elif not DEVSHELL_READ.search(shell_code):\n", "    elif False:\n"),
    ("Reprobuild URLs and paths in the lock accepted", "            if hits:\n", "            if False:\n"),
    ("local paths in the lock accepted", "            if is_local(spec):\n", "            if False:\n"),
    ("Reprobuild identifiers in nix sources accepted", "            if REPRO_IDENT.fullmatch(word):\n", "            if False:\n"),
    ("only whole strings read as references", "               for tok in REF_SPLIT.split(text))\n", "               for tok in [text.strip()] if not re.search(r\"\\s\", tok))\n"),
    ("Reprobuild flake references in strings accepted", "            if is_repro_string(text):\n", "            if False:\n"),
    ("comments read as code", '            if c == "#":\n', '            if False:\n'),
    ("block comments read as code", '            if src.startswith("/*", i):\n', "            if False:\n"),
    ("interpolations not read", '        if src.startswith("${", i):\n', "        if False:\n"),
    ("only devshell.nix scanned", "    files = [root / \"flake.nix\", *sorted((root / \"nix\").rglob(\"*.nix\"))]\n", "    files = [root / \"nix\" / \"devshell.nix\"]\n"),
    ("follows = \"\" not required to be empty", '            if not strings[int(m.group(1))] == "":\n', "            if False:\n"),
    ("unterminated strings pass", '        raise CannotCheck(f"{name}: unterminated string or interpolation")\n', '        return "".join(code), strings\n'),
    ("ancestry not checked", "    if not on_branch:\n", "    if False:\n"),
    ("a local directory tried before a URL", "        if not URL_LIKE.match(mga_repo):\n", "        if Path(mga_repo).is_dir():\n"),
    ("input owner not checked", '    if (locked.get("type"), locked.get("owner"), locked.get("repo")) != ("github", MGA_OWNER, MGA_REPO):\n', "    if False:\n"),
    ("narHash presence not checked", '    if not str(locked.get("narHash", "")).startswith("sha256-"):\n', "    if False:\n"),
    ("unexpected errors pass", "    except Exception as e:  # fail closed: an unexpected error is never a pass\n", "    except ArithmeticError as e:\n"),
    ("engine not compared", "    if engine != shell_repro:\n", "    if False:\n"),
    ("--engine passes without a dev shell path", '                raise CannotCheck("--engine needs --shell-repro or --eval")\n', "                return 0\n"),
    ("follows paths not resolved", "        node = lock.get(\"root\", \"root\")\n        for name in ref:\n", "        node = None\n        for name in []:\n"),
]


class HookTest(unittest.TestCase):
    def test_cases(self):
        for name, (got, want) in Cases(load()).all().items():
            with self.subTest(name):
                self.assertEqual(got, want, name)

    def test_git_env_keeps_trust_and_proxy_settings(self):
        mod = load()
        keep = {"SSL_CERT_FILE": "/c/a.pem", "GIT_SSL_CAINFO": "/c/b.pem", "NIX_SSL_CERT_FILE": "/c/n.pem",
                "CURL_CA_BUNDLE": "/c/d.pem", "https_proxy": "http://p:1", "HTTPS_PROXY": "http://p:2",
                "no_proxy": "x", "ALL_PROXY": "socks5://p:3"}
        drop = {"GIT_DIR": "/elsewhere", "GIT_CONFIG_PARAMETERS": "'core.hooksPath'='/x'", "SSH_AUTH_SOCK": "/s"}
        env = mod.git_env({**keep, **drop, "PATH": "/bin"})
        for k, v in keep.items():
            self.assertEqual(env.get(k), v, k)
        for k in drop:
            self.assertNotIn(k, env)

    def test_real_tree_is_consistent(self):
        """The repository's own lock passes the offline check."""
        self.assertEqual(load().offline_problems(ROOT), [])


SCHEME_MUTANT = ("a scheme without // reaches git", '    if URL_LIKE.match(mga_repo) and "://" not in mga_repo:\n', "    if False:\n")


def scheme_refusal(mod) -> str:
    """The message against_org_pin gives for a scheme without '//', before any git call."""
    with tempfile.TemporaryDirectory() as tmp:
        root = tree(tmp, "1" * 40)
        calls = []
        mod.git_run = lambda *a, **k: calls.append(a) or (_ for _ in ()).throw(mod.CannotCheck("git was called"))
        try:
            mod.against_org_pin(Path(root), "https:/github.com/metacraft-labs/metacraft-github-actions", "dev")
        except mod.CannotCheck as e:
            return str(e)
        return "no refusal"


ENV_MUTANT = ("trust and proxy settings dropped", "    for k in KEEP_ENV:\n", "    for k in ():\n")


class MutantTest(unittest.TestCase):
    def test_env_mutant_is_killed(self):
        src = MODULE_PATH.read_text()
        name, old, new = ENV_MUTANT
        self.assertEqual(src.count(old), 1, f"mutation anchor for {name!r}")
        mod = load(src.replace(old, new))
        self.assertNotIn("SSL_CERT_FILE", mod.git_env({"SSL_CERT_FILE": "/c", "PATH": "/bin"}), f"mutant survived: {name}")

    def test_scheme_mutant_is_killed(self):
        self.assertIn("no '://'", scheme_refusal(load()))
        src = MODULE_PATH.read_text()
        name, old, new = SCHEME_MUTANT
        self.assertEqual(src.count(old), 1, f"mutation anchor for {name!r}")
        self.assertNotIn("no '://'", scheme_refusal(load(src.replace(old, new))), f"mutant survived: {name}")

    def test_every_mutant_is_killed(self):
        src = MODULE_PATH.read_text()
        for name, old, new in MUTANTS:
            with self.subTest(name):
                self.assertEqual(src.count(old), 1, f"mutation anchor for {name!r}")
                wrong = [c for c, (got, want) in Cases(load(src.replace(old, new))).all().items() if got != want]
                self.assertTrue(wrong, f"mutant survived: {name}")


if __name__ == "__main__":
    unittest.main()
