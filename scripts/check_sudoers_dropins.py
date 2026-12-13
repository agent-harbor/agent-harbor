#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
"""Refuse sudoers drop-ins that hand root to files the developer can change.

A process that runs as the developer (a build script, a package hook, a
coding agent, a malicious commit) can rewrite the checkout, its build
directory and $HOME. A ``NOPASSWD`` rule that names such a file, keeps part
of the caller's environment, or lets a general-purpose tool take open
arguments is therefore a passwordless root shell for all of them. The
drop-ins this repository generates (scripts/manage-agent-iteration-sudoers.sh,
scripts/manage-bpf-debug-sudoers.sh; ``render`` prints them) must pass.

The checker does not parse sudoers in general. sudoers(5) has more ways to
grant root, keep the environment or widen a rule than a partial parser can
follow (run-as lists with groups, digests, options such as ``CHROOT=`` or
``TIMEOUT =``, negation, ``Defaults`` in all its spellings, line
continuations, ``#<uid>`` users), and every form it misread passed. So it
accepts exactly the shapes the installers generate, and refuses every other
line:

* blank lines and comment lines (``#`` followed by white space or nothing);
* ``Cmnd_Alias NAME = CMD, CMD, ...``, each ``CMD`` one of the commands
  the installers generate, and nothing else (an allowlist, ``INSTALLED_COMMANDS``
  and ``ARGUMENT_FREE_TOOLS``):

  - ``/usr/local/libexec/agent-harbor/iteration-<id>/ah-iteration-daemon``
    with exactly ``start``, ``stop`` or ``restart``;
  - ``/usr/local/libexec/agent-harbor/bpf-debug-<id>/ah-tracefs-kprobe`` with
    exactly ``list`` or ``pipe``, or ``install``, ``enable``, ``disable`` or
    ``remove`` followed by a single wildcard the helper validates itself;
  - ``<root-owned system directory>/dmesg ""``: the one system tool granted,
    without arguments. Any other tool is refused, whatever its name: a
    blocklist of dangerous tools misses versioned interpreters
    (``python3.12``), editor variants (``vim.tiny``) and tools that take a
    job, a password or commands on stdin (``crontab``, ``at``, ``passwd``,
    ``openssl``, ``tmux``);

* ``<user> ALL=(root) NOPASSWD: NAME`` with ``NAME`` an alias defined in the
  same fragment.

Within those lines no ``\\``, ``!``, ``#``, ``:`` (in an alias), ``.`` or
``..`` path segment, ``//`` or wildcard in a path may appear, and no command
may sit in a repository root, a build directory, $HOME, /tmp, /var/tmp or
/dev/shm (``--repo-root``, ``--forbid``). Any line the checker does not
recognise is refused: it fails closed. Sudoers grammar:
https://www.sudo.ws/docs/man/sudoers.man/ ("SUDOERS FILE FORMAT").

Usage: check_sudoers_dropins.py [--repo-root DIR]... [--forbid DIR]... FILE...
Exit status 0 when every file passes, 1 when any is refused, 2 on bad usage.
"""

from __future__ import annotations

import argparse
import os
import re
import sys

INSTALL_PREFIX = "/usr/local/libexec/agent-harbor/"

# Directories a NOPASSWD system tool may live in. All are root-owned on a sane
# host; the installers additionally check ownership when they resolve a tool.
TRUSTED_COMMAND_DIRS = (
    "/usr/bin/",
    "/usr/sbin/",
    "/bin/",
    "/sbin/",
    "/run/current-system/sw/bin/",
    "/run/wrappers/bin/",
)

ALWAYS_FORBIDDEN_DIRS = ("/tmp/", "/var/tmp/", "/dev/shm/")

# The installed helpers a NOPASSWD rule may name, as (install directory
# prefix, file name) -> {subcommand: whether a final `*` follows}. Exactly the
# commands scripts/manage-agent-iteration-sudoers.sh and
# scripts/manage-bpf-debug-sudoers.sh generate.
INSTALLED_COMMANDS = {
    ("iteration-", "ah-iteration-daemon"): {"start": False, "stop": False, "restart": False},
    ("bpf-debug-", "ah-tracefs-kprobe"): {
        "list": False,
        "pipe": False,
        "install": True,
        "enable": True,
        "disable": True,
        "remove": True,
    },
}

# The system tools a NOPASSWD rule may name, each only with `""` (no
# arguments). An allowlist: see the module documentation.
ARGUMENT_FREE_TOOLS = frozenset({"dmesg"})

WORD = r"[A-Za-z0-9_][A-Za-z0-9_.-]*"
COMMENT = re.compile(r"[ \t]*#(?:[ \t].*)?")
CMND_ALIAS = re.compile(r"Cmnd_Alias[ \t]+(?P<name>[A-Z][A-Z0-9_]*)[ \t]*=[ \t]*(?P<body>.+)")
RULE = re.compile(
    rf"(?P<user>{WORD})[ \t]+ALL[ \t]*=[ \t]*\(root\)[ \t]*NOPASSWD:[ \t]*(?P<alias>[A-Z][A-Z0-9_]*)[ \t]*"
)
INSTALLED = re.compile(
    rf"{re.escape(INSTALL_PREFIX)}(?P<dir>{WORD})/(?P<file>{WORD})"
    r"[ \t]+(?P<sub>[a-z][a-z0-9-]*)(?P<wild>[ \t]+\*)?"
)
SYSTEM_TOOL = re.compile(r'(?P<path>/\S+)[ \t]+""')


def under(path: str, prefixes) -> bool:
    return any(path == p.rstrip("/") or path.startswith(p.rstrip("/") + "/") for p in prefixes)


def path_reasons(path: str, forbidden: list[str]) -> list[str]:
    """Reasons a command path is refused, whatever its directory."""
    segments = path.split("/")[1:]
    if not path.startswith("/") or any(seg in ("", ".", "..") for seg in segments):
        return [f"is not a normalized absolute path (no '.', '..' or '//'): {path}"]
    if re.search(r"[*?\[\]^$]", path):
        return [f"names a wildcard or regular-expression path: {path}"]
    if under(path, forbidden) or under(path, ALWAYS_FORBIDDEN_DIRS):
        return [f"points into a directory the developer can write: {path}"]
    return []


def check_member(member: str, forbidden: list[str]) -> list[str]:
    """Reasons one Cmnd_Alias member is refused; empty when it passes."""
    installed = INSTALLED.fullmatch(member)
    if installed:
        reasons = path_reasons(member.split()[0], forbidden)
        if reasons:
            return reasons
        directory, name, sub = installed.group("dir"), installed.group("file"), installed.group("sub")
        for (dir_prefix, file_name), subcommands in INSTALLED_COMMANDS.items():
            if name == file_name and directory.startswith(dir_prefix) and len(directory) > len(dir_prefix):
                if sub in subcommands and subcommands[sub] == bool(installed.group("wild")):
                    return []
                break
        return [f"is not one of the installed commands the installers generate: {member}"]
    tool = SYSTEM_TOOL.fullmatch(member)
    if not tool:
        return [
            "is neither an installed helper with one literal subcommand "
            f"({INSTALL_PREFIX}<dir>/<file> <subcommand> [*]) nor a system tool "
            f'without arguments (<dir>/<tool> ""): {member}'
        ]
    path = tool.group("path")
    reasons = path_reasons(path, forbidden)
    if reasons:
        return reasons
    directory, base = path.rsplit("/", 1)
    if directory + "/" not in TRUSTED_COMMAND_DIRS or not re.fullmatch(WORD, base):
        return [f"is not a tool directly in a root-owned command directory ({', '.join(TRUSTED_COMMAND_DIRS)}): {path}"]
    if base not in ARGUMENT_FREE_TOOLS:
        return [f"grants a system tool other than {', '.join(sorted(ARGUMENT_FREE_TOOLS))} ({base}): {member}"]
    return []


def check_text(text: str, forbidden: list[str]) -> list[tuple[int, str]]:
    """Every refused line of a fragment as (line number, reason); empty when it passes."""
    problems: list[tuple[int, str]] = []
    aliases: dict[str, int] = {}
    rules: list[tuple[int, str]] = []
    # sudoers ends lines at "\n" only; str.splitlines() would also split at
    # characters sudo reads as part of a line.
    for number, line in enumerate(text.split("\n"), 1):
        if re.search(r"[\x00-\x08\x0a-\x1f\x7f]", line):
            problems.append((number, f"contains a control character: {line!r}"))
            continue
        if "\\" in line:
            problems.append((number, f"contains a backslash (an escape or a line continuation): {line}"))
            continue
        if COMMENT.fullmatch(line):
            continue
        if not line.isascii():
            problems.append((number, f"contains a non-ASCII character outside a comment: {line}"))
            continue
        if line.strip(" \t") == "":
            continue
        alias = CMND_ALIAS.fullmatch(line.strip())
        if alias:
            name, body = alias.group("name"), alias.group("body")
            if re.search(r"[!#:=]", body):
                problems.append((number, f"Cmnd_Alias may not contain '!', '#', ':' or '=' after its name: {line}"))
                continue
            if name in aliases or name == "ALL":
                problems.append((number, f"defines command alias {name} twice, or as ALL: {line}"))
                continue
            aliases[name] = number
            for member in (m.strip() for m in body.split(",")):
                for reason in check_member(member, forbidden):
                    problems.append((number, f"NOPASSWD command {reason}"))
            continue
        rule = RULE.fullmatch(line.strip())
        if rule:
            if rule.group("user") == "ALL":
                problems.append((number, f"grants every user: {line}"))
            rules.append((number, rule.group("alias")))
            continue
        problems.append(
            (
                number,
                "is not a line the installers generate (a comment, `Cmnd_Alias NAME = ...` or "
                f"`<user> ALL=(root) NOPASSWD: NAME`): {line}",
            )
        )
    for number, name in rules:
        if name not in aliases:
            problems.append((number, f"names an undefined command alias: {name}"))
    return problems


def forbidden_dirs(repo_roots: list[str], extra: list[str]) -> list[str]:
    dirs = []
    for d in [*repo_roots, *extra, os.environ.get("HOME", ""), os.environ.get("CARGO_TARGET_DIR", "")]:
        if d:
            dirs.append(os.path.abspath(d))
            dirs.append(os.path.realpath(d))
    return sorted(set(dirs))


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--repo-root", action="append", default=[], help="a checkout no NOPASSWD rule may point into")
    parser.add_argument("--forbid", action="append", default=[], help="another directory no NOPASSWD rule may point into")
    parser.add_argument("files", nargs="+")
    args = parser.parse_args(argv)
    forbidden = forbidden_dirs(args.repo_root, args.forbid)
    failed = False
    for name in args.files:
        with open(name, encoding="utf-8") as handle:
            text = handle.read()
        for number, reason in check_text(text, forbidden):
            print(f"{name}:{number}: {reason}")
            failed = True
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
