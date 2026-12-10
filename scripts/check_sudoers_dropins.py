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
scripts/manage-bpf-debug-sudoers.sh; ``render`` prints them) must pass:

* every ``NOPASSWD`` command is an absolute path under a root-owned system
  directory or under the installed-copies prefix
  (/usr/local/libexec/agent-harbor/), and never inside a repository root,
  a build directory, $HOME, /tmp, /var/tmp or /dev/shm (``--repo-root``,
  ``--forbid``);
* no ``Defaults`` entry keeps or sets environment variables (``env_keep``,
  ``setenv``, ``!env_reset``, ``env_file``, ``env_delete``), and no rule has
  the ``SETENV`` tag;
* no ``NOPASSWD`` entry for an interpreter, shell, file reader or writer,
  tracer or command runner (``GENERAL_PURPOSE``) has open arguments: it must
  list them literally, or forbid them with ``""``;
* any other ``NOPASSWD`` command lists its arguments too, except that an
  installed helper under the prefix may end its literal subcommand with a
  wildcard (``helper install *``), since it validates the rest itself;
* no ``NOPASSWD`` entry is ``ALL``, ``sudoedit``, a directory or a wildcard
  path, and no fragment includes other files.

The parser covers the sudoers grammar these fragments use (aliases, sticky
tags, escapes, line continuations), not every corner of sudoers(5):
https://www.sudo.ws/docs/man/sudoers.man/ ("SUDOERS FILE FORMAT").

Usage: check_sudoers_dropins.py [--repo-root DIR]... [--forbid DIR]... FILE...
Exit status 0 when every file passes, 1 when any is refused, 2 on bad usage.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
from dataclasses import dataclass, field

INSTALL_PREFIX = "/usr/local/libexec/agent-harbor/"

# Directories a NOPASSWD command may live in. All are root-owned on a sane
# host; the installers additionally check ownership when they resolve a tool.
TRUSTED_COMMAND_DIRS = (
    INSTALL_PREFIX,
    "/usr/bin/",
    "/usr/sbin/",
    "/bin/",
    "/sbin/",
    "/run/current-system/sw/bin/",
    "/run/wrappers/bin/",
    "/nix/store/",
)

ALWAYS_FORBIDDEN_DIRS = ("/tmp/", "/var/tmp/", "/dev/shm/")

# Tools that, given open arguments, run other programs, read or write any
# file, or load kernel programs. Matched on the command's basename.
GENERAL_PURPOSE = frozenset(
    """
    sh bash dash zsh ksh mksh csh tcsh fish busybox env
    python python2 python3 perl ruby node nodejs deno bun lua php tclsh
    awk gawk mawk nawk sed ed ex vi vim nvim view emacs nano less more most man pager
    git make cmake ninja cargo gdb lldb strace ltrace valgrind
    perf bpftrace bpftool trace-cmd bcc stap
    systemd-run systemctl nsenter unshare chroot setpriv runuser su sudo doas pkexec
    nice ionice timeout nohup xargs find tar cpio zip unzip rsync scp ssh
    script expect flock watch stdbuf taskset chrt prlimit choom
    cat tac head tail ls dir stat od xxd hexdump strings base64 base32 nl cut
    sort uniq grep egrep fgrep rg dmesg journalctl file diff cmp dd
    cp mv install tee ln chmod chown chgrp rm rmdir mkdir touch truncate mount umount
    """.split()
)

ENV_DEFAULTS = re.compile(r"(^|[\s,!])(env_keep|setenv|env_reset|env_file|env_delete)\b")
TAG = re.compile(
    r"^(NOPASSWD|PASSWD|SETENV|NOSETENV|NOEXEC|EXEC|FOLLOW|NOFOLLOW|"
    r"LOG_INPUT|NOLOG_INPUT|LOG_OUTPUT|NOLOG_OUTPUT|MAIL|NOMAIL|INTERCEPT|NOINTERCEPT)\s*:\s*"
)
OPTION = re.compile(r"^(ROLE|TYPE|PRIVS|LIMITPRIVS|NOTBEFORE|NOTAFTER|TIMEOUT|CWD|CHROOT|APPARMOR_PROFILE)=\S+\s*")
ALIAS_NAME = re.compile(r"^[A-Z][A-Z0-9_]*$")


@dataclass
class Command:
    """One command of a rule: its path and argument specification."""

    text: str
    path: str
    # None: no argument list (any arguments allowed); []: `""` (none allowed).
    args: list[str] | None
    negated: bool = False


@dataclass
class Fragment:
    """What the checks need from one sudoers fragment."""

    cmnd_aliases: dict[str, list[str]] = field(default_factory=dict)
    # (line number, command text, effective NOPASSWD, SETENV)
    rule_commands: list[tuple[int, str, bool, bool]] = field(default_factory=list)
    problems: list[tuple[int, str]] = field(default_factory=list)


def logical_lines(text: str):
    """Yield (first line number, line) with comments removed and `\\` continuations joined."""
    buf, start = "", 0
    for number, raw in enumerate(text.splitlines(), 1):
        line = strip_comment(raw)
        if not buf:
            start = number
        if line.endswith("\\") and not line.endswith("\\\\"):
            buf += line[:-1] + " "
            continue
        buf += line
        if buf.strip():
            yield start, buf.strip()
        buf = ""
    if buf.strip():
        yield start, buf.strip()


def strip_comment(line: str) -> str:
    """Drop a `#` comment; keep `#include`/`#includedir` lines and `#<uid>` user ids."""
    stripped = line.lstrip()
    if stripped.startswith("#include"):
        return line
    lead = len(line) - len(stripped)
    escaped = False
    for i, ch in enumerate(line):
        if escaped:
            escaped = False
        elif ch == "\\":
            escaped = True
        elif ch == "#" and (i == 0 or line[i - 1].isspace()):
            if i == lead and line[i + 1 : i + 2].isdigit():
                continue  # `#1000 ALL=...`: a uid, not a comment
            return line[:i]
    return line


def split_unescaped(text: str, sep: str) -> list[str]:
    """Split on `sep` where it is neither backslash-escaped nor inside double quotes."""
    parts, cur, escaped, quoted = [], "", False, False
    for ch in text:
        if escaped:
            cur += "\\" + ch
            escaped = False
        elif ch == "\\":
            escaped = True
        elif ch == '"':
            quoted = not quoted
            cur += ch
        elif ch == sep and not quoted:
            parts.append(cur)
            cur = ""
        else:
            cur += ch
    parts.append(cur + ("\\" if escaped else ""))
    return parts


def unescape(word: str) -> str:
    return re.sub(r"\\(.)", r"\1", word)


def parse_command(text: str) -> Command:
    text = text.strip()
    negated = False
    while text.startswith("!"):
        negated = not negated
        text = text[1:].lstrip()
    # The path ends at the first unescaped white space.
    match = re.match(r"((?:\\.|[^\s\\])+)\s*(.*)$", text)
    if not match:
        return Command(text, "", None, negated)
    path, rest = unescape(match.group(1)), match.group(2).strip()
    if rest == "":
        args = None
    elif rest == '""':
        args = []
    else:
        args = [unescape(a) for a in re.findall(r'(?:\\.|[^\s\\])+', rest)]
    return Command(text, path, args, negated)


def parse_fragment(text: str) -> Fragment:
    frag = Fragment()
    for number, line in logical_lines(text):
        if re.match(r"^(@include|#include)", line):
            frag.problems.append((number, f"includes another file: {line}"))
            continue
        defaults = re.match(r"^Defaults([:@>!]\S+)?\s+(.*)$", line)
        if defaults:
            if ENV_DEFAULTS.search(defaults.group(2)):
                frag.problems.append(
                    (number, f"keeps, sets or stops resetting environment variables: {line}")
                )
            continue
        alias = re.match(r"^(Cmnd_Alias|Cmd_Alias|User_Alias|Runas_Alias|Host_Alias)\s+(.*)$", line)
        if alias:
            if alias.group(1) in ("Cmnd_Alias", "Cmd_Alias"):
                for definition in split_unescaped(alias.group(2), ":"):
                    name, _, value = definition.partition("=")
                    frag.cmnd_aliases[name.strip()] = [
                        c.strip() for c in split_unescaped(value, ",") if c.strip()
                    ]
            continue
        parse_user_spec(frag, number, line)
    return frag


TAG_NAMES = frozenset(
    "NOPASSWD PASSWD SETENV NOSETENV NOEXEC EXEC FOLLOW NOFOLLOW LOG_INPUT NOLOG_INPUT "
    "LOG_OUTPUT NOLOG_OUTPUT MAIL NOMAIL INTERCEPT NOINTERCEPT".split()
)


def spec_items(rest: str) -> list[tuple[str, int]]:
    """Split `cmnd_spec, ... : hosts = cmnd_spec, ...` into (item, section index).

    An unescaped `:` after a tag name (`NOPASSWD:`) belongs to the item; any
    other unescaped `:` starts a new host section, whose `hosts =` is skipped.
    """
    items, cur, section = [], "", 0
    escaped = skipping_hosts = False
    for ch in rest:
        if escaped:
            cur += "\\" + ch
            escaped = False
        elif ch == "\\":
            escaped = True
        elif skipping_hosts:
            skipping_hosts = ch != "="
        elif ch == ",":
            items.append((cur, section))
            cur = ""
        elif ch == ":":
            words = re.split(r"[\s()]+", cur.strip())
            if words and words[-1] in TAG_NAMES:
                cur += ":"
            else:
                items.append((cur, section))
                cur, section, skipping_hosts = "", section + 1, True
        else:
            cur += ch
    items.append((cur, section))
    return [(item.strip(), sec) for item, sec in items if item.strip()]


def parse_user_spec(frag: Fragment, number: int, line: str) -> None:
    """`users hosts = (runas) TAGS: cmnd, cmnd : hosts = ...`; tags are sticky per section."""
    _head, sep, rest = line.partition("=")
    if not sep:
        frag.problems.append((number, f"unrecognised line: {line}"))
        return
    nopasswd = setenv = False
    current = 0
    for item, section in spec_items(rest):
        if section != current:
            nopasswd = setenv = False
            current = section
        item = re.sub(r"^\([^)]*\)\s*", "", item)  # runas list
        while True:
            tag = TAG.match(item)
            option = OPTION.match(item)
            if tag:
                name = tag.group(1)
                if name == "NOPASSWD":
                    nopasswd = True
                elif name == "PASSWD":
                    nopasswd = False
                elif name == "SETENV":
                    setenv = True
                elif name == "NOSETENV":
                    setenv = False
                item = item[tag.end() :]
            elif option:
                item = item[option.end() :]
            else:
                break
        frag.rule_commands.append((number, item.strip(), nopasswd, setenv))


def under(path: str, prefixes) -> bool:
    return any(path == p.rstrip("/") or path.startswith(p.rstrip("/") + "/") for p in prefixes)


def check_command(cmd: Command, forbidden: list[str]) -> list[str]:
    """Reasons a NOPASSWD command is refused; empty when it passes."""
    path = cmd.path
    if path in ("ALL", "sudoedit") or path.startswith("sudoedit"):
        return [f"grants {path}"]
    if not path.startswith("/"):
        return [f"is not an absolute path: {cmd.text}"]
    if path.endswith("/") or re.search(r"[*?\[\]]", path) or path.startswith("^"):
        return [f"names a directory or a wildcard path: {cmd.text}"]
    reasons = []
    if under(path, forbidden) or under(path, ALWAYS_FORBIDDEN_DIRS):
        reasons.append(f"points into a directory the developer can write: {cmd.text}")
    elif not under(path, TRUSTED_COMMAND_DIRS):
        reasons.append(
            f"is outside the root-owned command directories ({', '.join(TRUSTED_COMMAND_DIRS)}): {cmd.text}"
        )
    base = os.path.basename(path)
    wild = cmd.args is not None and any(re.search(r"[*?\[\]]", a) or a.startswith("^") for a in cmd.args)
    if base in GENERAL_PURPOSE and not under(path, (INSTALL_PREFIX,)):
        if cmd.args is None or wild:
            reasons.append(f"lets a general-purpose tool ({base}) take open arguments: {cmd.text}")
    elif under(path, (INSTALL_PREFIX,)):
        if cmd.args is None:
            reasons.append(f"lists no arguments for an installed helper: {cmd.text}")
        elif cmd.args and re.search(r"[*?\[\]]", cmd.args[0]):
            reasons.append(f"has no literal subcommand before its wildcard: {cmd.text}")
    elif cmd.args is None or wild:
        reasons.append(f"has open arguments: {cmd.text}")
    if cmd.args:
        for arg in cmd.args:
            if arg.startswith("/") and (under(arg, forbidden) or under(arg, ALWAYS_FORBIDDEN_DIRS)):
                reasons.append(f"passes a path the developer can write ({arg}): {cmd.text}")
    return reasons


def expand(frag: Fragment, text: str, seen=()) -> list[str]:
    name = text.lstrip("!").strip()
    if ALIAS_NAME.match(name) and name != "ALL":
        if name in seen or name not in frag.cmnd_aliases:
            return [text]
        out = []
        for member in frag.cmnd_aliases[name]:
            out.extend(expand(frag, member, seen + (name,)))
        return out
    return [text]


def check_text(text: str, forbidden: list[str]) -> list[tuple[int, str]]:
    frag = parse_fragment(text)
    problems = list(frag.problems)
    for number, item, nopasswd, setenv in frag.rule_commands:
        if setenv:
            problems.append((number, f"SETENV lets the caller pass environment variables: {item}"))
        if not nopasswd:
            continue
        for member in expand(frag, item):
            cmd = parse_command(member)
            if cmd.negated:
                continue
            if ALIAS_NAME.match(cmd.path) and cmd.path != "ALL":
                problems.append((number, f"names an undefined command alias: {cmd.path}"))
                continue
            for reason in check_command(cmd, forbidden):
                problems.append((number, f"NOPASSWD {reason}"))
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
