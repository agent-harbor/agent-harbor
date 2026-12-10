#!/usr/bin/env python3
# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

r"""Keep repository-wide Rust gates from rewriting cross-platform lockfiles.

`Cargo.lock` in this repository is a *cross-platform* resolution: it carries the
union of the dependency graphs of every supported host target. Any cargo
invocation that resolves the graph without ``--locked`` is free to re-resolve it
for the current host and write the narrowed result back to disk.

That is a correctness problem on its own (it silently drops target-only edges
other platforms need, which is how the detours-rs -> cc edge kept reappearing),
and it is also a *hook* problem: prek snapshots the worktree before the first
hook and re-runs ``git diff`` after every hook, so a gate that rewrites a tracked
lockfile mid-run is reported as ``files were modified by this hook`` on a
checkout the developer never touched.

This guard therefore requires ``--locked`` (or ``--frozen``, which implies it) on
every lock-writing cargo subcommand reachable from a pre-commit hook, in both the
Nix and the Windows hook configurations, including the ``just`` recipes those
hooks delegate to.

Scope note: only hook entries, hook-reachable ``just`` recipes and the Python
scripts a hook entry runs directly (``python3 scripts/hooks/clippy-scope.py``)
are scanned. In a Python script a cargo call is an argv list or tuple literal
whose first element is ``"cargo"``, which is how ``subprocess`` is handed one.
Cargo invocations elsewhere -- notably fixture-scoped ones inside tests, which
operate on throwaway workspaces and legitimately re-resolve -- are none of this
guard's business and are not scanned. For the rare in-scope exception, append the
``# rust-gates-locked: allow`` marker to the offending line together with a
comment explaining why re-resolution is safe there.

"Hook-reachable" means both of Just's delegation edges: a recipe's *header*
dependencies (``lint-rust: prepare``) and the ``just X`` calls in its *body*,
which is this Justfile's dominant idiom (150-plus occurrences). Following only
the first was a hole that read as coverage: one hop through a body call was
invisible. With both edges followed, today's three hook roots reach exactly three
recipes and surface no new violations -- the walk costs nothing and is correct
the moment a hook is pointed at a delegating recipe such as ``ci-lint``.

HOW COMMANDS ARE RECOGNISED
---------------------------
Hook entries and recipe bodies are *shell*, so they are read with a shell lexer
(:mod:`shlex`) rather than with a regular expression over raw text. The
distinction that buys is **command position**: a word only counts as an
invocation when the shell would actually execute it.

A regex cannot draw that line. The previous implementation matched ``cargo``
after a fixed separator class, which simultaneously

* missed ``bash -lc 'cargo build -p ah-cli'`` -- the quote is not a separator, so
  the live Windows ``rustfmt`` hook read as ``NONE DETECTED``; and
* would have flagged ``echo "now run cargo build"``, a heredoc line reading
  ``Try cargo build --release next.``, and ``just test-rust-package cargo test``,
  none of which run cargo at all.

Tokenising fixes both directions at once: ``cargo`` inside a quoted string is one
token among many and is never in command position, while a shell wrapper's script
argument is recursed into deliberately, by name.

Backslashes are the one place where a POSIX reading and a Windows reading of a
hook entry disagree. Unquoted, ``\t`` is an escape whose only effect is to
vanish, so a POSIX lexer reads ``C:\tools\cargo.exe build`` as the program
``C:toolscargo.exe``, while a Windows launcher reads the same word as a path to
cargo. Which one runs depends on what executes the entry (prek on Windows
passes some entries through an outer ``bash -c``, which takes the POSIX
reading), so the guard takes the reading that sees *more*: a deliberate
fail-closed over-read, in line with the quoted and forward-slash spellings of
the same path. Such an *inert* escape (a backslash before a letter, digit,
``.``, ``_`` or ``-``) is kept visible through the lexer, and its meaning is
chosen by the word's role:

* a **command word** shaped like a Windows path -- a drive (``C:\``), a dot
  prefix (``.\``, ``..\``), or a basename carrying an executable suffix
  (``dev-bin\cargo.cmd``, ``\\server\share\cargo.exe``) -- reads ``\`` as a
  path separator, so its basename identifies the program -- unless the POSIX
  reading already names a program the guard acts on (``ca\rgo.exe`` is
  ``cargo``), which keeps that reading, so the Windows reading can only add
  visibility, never remove it;
* every other word reads it exactly as the shell does: ``ca\rgo`` is ``cargo``,
  ``cargo bu\ild`` builds, and a Windows path in *argument* position
  (``echo C:\tools\cargo.exe build``) stays data.

Every meaningful escape -- ``\<newline>``, ``\"``, ``\'``, ``\$``, ``\\``,
``\ `` -- and everything inside quotes is left to the lexer, so the
malformed-input handling (unbalanced quotes, line continuations, suffixed data
words) does not depend on this rule; the test suite pins both sides.

Recursion is driven by three explicit tables -- :data:`_SHELL_RUNNERS` (a ``-c``
argument is a shell *string*), :data:`_SCRIPT_FLAG_WRAPPERS` (a named flag whose
argument is a shell string), and :data:`_ARGV_WRAPPERS` (the wrapper's remaining
argv *is* the wrapped command). That is the guard's one known blind spot: a
wrapper absent from those tables (``somewrapper run cargo build``) hides the call
behind it. Adding the wrapper's name to the right table is the fix; widening the
tables is cheap and is the intended maintenance path.
"""

from __future__ import annotations

import ast
import re
import shlex
import sys
from pathlib import Path
from typing import Callable, NamedTuple

import yaml

_ROOT = Path(__file__).resolve().parent.parent

#: Hook configurations to scan, relative to the repository root.
#:
#: There is one now. Windows used to run a reduced hook file of its own,
#: which is what let the invalid detours-rs -> cc edge be committed from
#: Windows even though the Nix hook rejected it; the Reprobuild dev
#: environment provisions the same tools everywhere, so every platform runs
#: `.pre-commit-config.yaml` and there is no second file to keep in step.
#: `extra_config_text` below stays supported for callers that pass a second
#: configuration explicitly, which is what the focused unit tests do.
_CONFIG_PATHS = (Path(".pre-commit-config.yaml"),)

_JUSTFILE_PATH = Path("Justfile")

#: Cargo subcommands that resolve the *full* dependency graph as a side effect of
#: doing their real job, and consequently rewrite `Cargo.lock` whenever their
#: host-local resolution differs from the committed one. Every one of these
#: accepts the global `--locked` flag, so requiring it is always possible.
#:
#: `nextest` is included because `cargo nextest run` compiles the workspace like
#: `cargo test` does; the flag simply moves after the nextest subcommand
#: (`cargo nextest run --locked`), which this guard's token check still sees.
_LOCK_WRITING_SUBCOMMANDS = frozenset(
    {
        "b",
        "bench",
        "build",
        "c",
        "check",
        "clippy",
        "d",
        "doc",
        "fetch",
        "fix",
        "install",
        "llvm-cov",
        "metadata",
        "nextest",
        "package",
        "publish",
        "r",
        "run",
        "rustc",
        "rustdoc",
        "t",
        "test",
        "tree",
    }
)

#: Cargo subcommands whose entire purpose is to (re)write the lockfile. Demanding
#: `--locked` here is a contradiction -- `cargo update --locked` is an error --
#: so they are exempt. They are still dangerous inside a hook, but that is a
#: deliberate, visible act rather than the silent side effect this guard exists
#: to catch.
_LOCK_OWNING_SUBCOMMANDS = frozenset(
    {
        "add",
        "generate-lockfile",
        "remove",
        "update",
        "vendor",
    }
)

#: Cargo subcommands that provably never write the lockfile, listed so that a
#: reader does not have to wonder why they are absent from the guarded set.
#:
#: `cargo fmt` is the load-bearing entry: cargo-fmt shells out to
#: `cargo metadata --no-deps --format-version 1`, and `--no-deps` skips
#: dependency resolution entirely, so no lockfile is produced. It is also the one
#: subcommand here that *rejects* `--locked` (it is not a real cargo subcommand,
#: it is the separate `cargo-fmt` binary), which is why it cannot simply be
#: folded into the guarded set "to be safe".
#:
#: https://doc.rust-lang.org/cargo/commands/cargo-metadata.html#option-cargo-metadata---no-deps
_LOCK_SAFE_SUBCOMMANDS = frozenset(
    {
        "clean",
        "fmt",
        "help",
        "init",
        "login",
        "logout",
        "new",
        "search",
        "version",
    }
)

#: Flags that pin resolution. `--frozen` is `--locked --offline` in one token.
#: `--offline` alone is deliberately *not* accepted: it forbids network access
#: but still permits re-resolution from the local registry cache.
_PINNING_FLAGS = frozenset({"--locked", "--frozen"})

#: Per-line escape hatch for a reviewed, deliberately unlocked in-scope call.
_ALLOW_MARKER = "rust-gates-locked: allow"

#: What a literal cargo subcommand looks like. Anything else after `cargo` (a
#: shell variable, `"$@"`, a quoted string) is not something this guard can
#: classify, so it is left alone rather than guessed at.
_SUBCOMMAND_SHAPE = re.compile(r"[a-z][a-z0-9-]*")

#: Recipe names in this repository are lowercase words joined by hyphens.
_RECIPE_SHAPE = re.compile(r"[a-z0-9][a-z0-9-]*")

#: A Justfile recipe header: `name:`, `name arg:`, `name *args:`,
#: `name: dep1 dep2`. Recipe headers start at column 0; bodies are indented. The
#: `(?!=)` lookahead is what keeps a variable assignment (`NAME := value`, which
#: also starts at column 0) from being mistaken for a recipe.
_JUST_RECIPE_HEADER = re.compile(
    r"^(?P<name>[a-z0-9][a-z0-9_-]*)(?P<params>[^:\n]*):(?!=)(?P<deps>.*)$"
)

#: Tokens after which the shell starts reading a new command. Redirections
#: (`>`, `>>`, `2>&1`) are deliberately absent: their operand is a *file*, not a
#: command, so treating them as separators would put `/dev/null` in command
#: position. `shlex(punctuation_chars=True)` emits each of these as its own token.
_COMMAND_SEPARATORS = frozenset(
    {";", ";;", ";&", ";;&", "&", "&&", "|", "||", "|&", "(", ")", "{", "}", "!"}
)

#: Shell reserved words that are followed by another command rather than by their
#: own arguments (`if cargo build; then ...`). Terminators are included because
#: what follows them is a new command too.
_SHELL_KEYWORDS = frozenset(
    {
        "case",
        "do",
        "done",
        "elif",
        "else",
        "esac",
        "fi",
        "for",
        "function",
        "if",
        "in",
        "select",
        "then",
        "until",
        "while",
    }
)

#: Programs whose `-c` argument is a shell *string* that must be re-lexed. The
#: flag is matched as a cluster (`-lc`, `-lic`, `-ec`), which is how the hook
#: configs actually spell it.
_SHELL_RUNNERS = frozenset({"ash", "bash", "dash", "ksh", "mksh", "sh", "zsh"})

#: Single-letter shell-runner options that consume the following token, so that
#: `bash -o pipefail -c '...'` still finds the right script argument.
_SHELL_RUNNER_FLAGS_WITH_ARGUMENTS = frozenset({"-o", "+o", "-O", "+O"})

#: Wrappers with a named flag whose argument is a shell *string*.
_SCRIPT_FLAG_WRAPPERS: dict[str, frozenset[str]] = {
    "nix": frozenset({"--run"}),
    "nix-shell": frozenset({"--run"}),
}


class _ArgvWrapper(NamedTuple):
    """How to walk past a wrapper to the command it executes.

    ``flags_with_arguments`` consume the following token; ``positionals`` is the
    number of non-flag operands the wrapper takes *before* the command (``timeout
    300 cargo build``, ``flock /tmp/lock cargo build``); ``abort_flags`` mean the
    wrapper is not executing anything at all (``command -v cargo`` is a PATH
    lookup, not an invocation); ``command_flags`` mean the wrapped command starts
    immediately after that flag rather than after the flag run (``nix develop -c
    cargo build``).
    """

    flags_with_arguments: frozenset[str] = frozenset()
    positionals: int = 0
    abort_flags: frozenset[str] = frozenset()
    command_flags: frozenset[str] = frozenset()
    allows_assignments: bool = False


#: Wrappers whose remaining argv *is* another command. Anything not listed here
#: is treated as a leaf: its arguments are data, which is what keeps
#: `just test-rust-package cargo test` from reading as a cargo invocation.
_ARGV_WRAPPERS: dict[str, _ArgvWrapper] = {
    "chrt": _ArgvWrapper(flags_with_arguments=frozenset({"-p"})),
    # `command -v cargo` / `command -V cargo` print a path; they do not run it.
    "command": _ArgvWrapper(abort_flags=frozenset({"-v", "-V"})),
    "direnv": _ArgvWrapper(positionals=2),  # `direnv exec <dir> <cmd>`
    "doas": _ArgvWrapper(flags_with_arguments=frozenset({"-u", "-C"}), allows_assignments=True),
    "entr": _ArgvWrapper(),
    "env": _ArgvWrapper(flags_with_arguments=frozenset({"-u", "--unset"}), allows_assignments=True),
    "exec": _ArgvWrapper(flags_with_arguments=frozenset({"-a"})),
    "flock": _ArgvWrapper(flags_with_arguments=frozenset({"-w", "--timeout"}), positionals=1),
    "hyperfine": _ArgvWrapper(flags_with_arguments=frozenset({"-w", "--warmup", "-r", "--runs"})),
    "ionice": _ArgvWrapper(flags_with_arguments=frozenset({"-c", "-n", "-p"})),
    "nice": _ArgvWrapper(flags_with_arguments=frozenset({"-n"})),
    # `nix develop -c cargo build`, `nix shell nixpkgs#foo --command cargo build`.
    "nix": _ArgvWrapper(command_flags=frozenset({"-c", "--command"})),
    "nix-develop": _ArgvWrapper(command_flags=frozenset({"-c", "--command"})),
    "nix-shell": _ArgvWrapper(command_flags=frozenset({"-c", "--command"})),
    "nohup": _ArgvWrapper(),
    "pipenv": _ArgvWrapper(positionals=1),  # `pipenv run cargo build`
    "poetry": _ArgvWrapper(positionals=1),  # `poetry run cargo build`
    "retry": _ArgvWrapper(flags_with_arguments=frozenset({"-t", "-d"})),
    "setsid": _ArgvWrapper(),
    "stdbuf": _ArgvWrapper(flags_with_arguments=frozenset({"-i", "-o", "-e"})),
    "sudo": _ArgvWrapper(
        flags_with_arguments=frozenset({"-u", "-g", "-p", "-C", "-h", "-r", "-t"}),
        allows_assignments=True,
    ),
    "taskset": _ArgvWrapper(flags_with_arguments=frozenset({"-c", "-p"}), positionals=1),
    "time": _ArgvWrapper(flags_with_arguments=frozenset({"-f", "-o"})),
    "timeout": _ArgvWrapper(
        flags_with_arguments=frozenset({"-s", "--signal", "-k", "--kill-after"}), positionals=1
    ),
    "unbuffer": _ArgvWrapper(),
    "uv": _ArgvWrapper(positionals=1),  # `uv run cargo build`
    "watchexec": _ArgvWrapper(flags_with_arguments=frozenset({"-w", "-e", "--exts"})),
    "xargs": _ArgvWrapper(
        flags_with_arguments=frozenset({"-I", "-i", "-n", "-P", "-L", "-d", "-E", "-s", "-a"})
    ),
    # This repository's own `"$@"` exec wrappers. `just test-rust` and friends
    # stack three of them in front of `cargo nextest run`, so leaving them out
    # would hide every test recipe's cargo call the moment a hook delegated to
    # one. Matched by basename, so `"{{root-dir}}/scripts/run-test-suite.sh"`
    # and `./scripts/xvfb-run-test.sh` resolve identically.
    "run-test-suite.sh": _ArgvWrapper(),
    "rust-test-binary-env.sh": _ArgvWrapper(),
    "wayland-run-test.sh": _ArgvWrapper(flags_with_arguments=frozenset({"--compositor"})),
    "with-ephemeral-postgres.sh": _ArgvWrapper(),
    "xvfb-run-test.sh": _ArgvWrapper(),
}

#: A word in command position made up *entirely* of expansions this guard cannot
#: evaluate: a shell variable (`${pg_wrapper[@]}`, `$AH_BIN`) or a Just
#: interpolation (`{{CARGO_DEBUG_ENV}}`). All three appear in front of real
#: commands in this repository -- `{{CARGO_DEBUG_ENV}}` expands to environment
#: assignments and `${pg_wrapper[@]}` to an optional wrapper -- so treating the
#: word as transparent, and reading what follows it as the command, is the
#: fail-closed choice: a guard must not lose a call behind an expansion.
#:
#: A word that merely *contains* an expansion (`{{root-dir}}/scripts/run.sh`) is
#: deliberately excluded: that one really is the program name.
_OPAQUE_COMMAND_WORD = re.compile(
    r"(?:\$\{[^{}]*\}|\$[A-Za-z_0-9@*#?!-]+|\{\{[^{}]*\}\})+"
)

#: A shell assignment prefix: `FOO=bar cargo build` runs cargo with `FOO` set.
#: `{{...}}` is allowed on the right-hand side because this Justfile writes
#: `CI_SKIP_TRACKER_WORKSPACE_ROOT="{{root-dir}}" cargo nextest run`.
_ASSIGNMENT_PREFIX = re.compile(r"[A-Za-z_][A-Za-z_0-9]*=")

#: Command substitutions, which the lexer cannot reach when they sit inside a
#: double-quoted token (`FOO="$(cargo metadata --locked)"`). Applied to token
#: *values* rather than to raw text, so that a substitution appearing inside a
#: comment (`#  1. \`cargo build\` writes to $CARGO_TARGET_DIR`) is already gone
#: by the time this runs -- scanning the raw line instead made exactly that
#: comment in the milestone-lint hook read as a live invocation.
#:
#: An *unquoted* backtick substitution is not seen, because the lexer splits it
#: across tokens; the `$(...)` spelling is, in both quoted and unquoted form.
_BACKTICK_SUBSTITUTION = re.compile(r"`([^`]*)`")

#: Conservative fallback for a line the shell lexer refuses (an apostrophe in
#: prose, a `case` pattern the entry never closes). Matching after a quote as
#: well as after a separator is deliberate: on a line this guard could not parse,
#: over-reporting is the safe direction and the `# rust-gates-locked: allow`
#: marker is the documented way out.
#:
#: The optional trailing extension keeps this path in step with `_program_name`:
#: without it `cargo.cmd build` -- the Windows shim -- is invisible on any line
#: the lexer refuses, even though the parsed path sees it. Widening cannot cost
#: coverage (the group is optional, so everything that matched before still
#: matches) and cannot manufacture findings either: the captured word is passed
#: through `_program_name`, which only strips the executable suffixes, so
#: `cargo.toml` stays `cargo.toml` and is discarded.
_CARGO_WORD_FALLBACK = re.compile(
    r"""(?:^|[\s;&|(`'"])(?P<program>[^\s;&|(`'"]*cargo(?:\.[A-Za-z0-9]+)?)(?=\s)"""
)


class Invocation(NamedTuple):
    """One command the shell would actually execute."""

    line: int
    argv: list[str]


class CargoCall(NamedTuple):
    """A cargo invocation, classified."""

    line: int
    subcommand: str
    command: str
    argv: list[str]


#: Suffixes that make a Windows file directly executable, and are therefore not
#: part of the program's identity.
#:
#: `.exe` alone is not enough, and the gap was concrete: `dev-bin/cargo.cmd` is
#: the *intended* cargo intercept on Windows -- both environment scripts prepend
#: `dev-bin` to PATH for exactly that reason (see `repro.nim`)
#: -- so a hook spelled `cargo.cmd build` reads as the program `cargo.cmd`, which
#: is not `cargo`, and the whole invocation becomes invisible to this guard.
#: `.bat` and `.com` are the remaining PATHEXT entries that name a program the
#: same way.
#:
#: `.ps1` is included even though it is absent from the default PATHEXT: a
#: PowerShell hook entry would spell the shim that way, and the direction of the
#: error matters -- stripping a suffix can only make MORE commands visible to the
#: guard, never fewer, and the guard fails closed on what it sees. Nothing is
#: misclassified by it either, because only a basename that equals `cargo` (or
#: `just`) is acted on: `cargo.toml` keeps its suffix and stays inert.
#:
#: https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/path
_EXECUTABLE_SUFFIXES = (".exe", ".cmd", ".bat", ".com", ".ps1")

#: Stands in, between lexing and interpretation, for an unquoted backslash that
#: POSIX would discard as an inert escape (see the module docstring). A
#: Unicode private-use code point: shlex keeps it inside the word, and hook
#: entries and recipe bodies do not contain it. Text that does contain it is
#: not marked at all and is read purely as POSIX, so a literal one can never be
#: mistaken for a mark.
_INERT_ESCAPE = "\ue000"

#: Characters before which an unquoted backslash is an inert escape: POSIX gives
#: them no special meaning, so `\x` and `x` are the same word to the shell. These
#: are also the characters Windows path components are made of. Anything else
#: after a backslash (whitespace, a newline, a quote, `$`, another backslash, an
#: operator) is a real escape and is left to the lexer.
#:
#: https://pubs.opengroup.org/onlinepubs/9699919799/utilities/V3_chap02.html#tag_18_02_01
_INERT_ESCAPED_CHARACTERS = frozenset(
    "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789._-"
)

#: A command word that begins like a Windows path -- a drive (`C:\`) or an
#: explicit relative prefix (`.\`, `..\`) -- written with marked backslashes.
_WINDOWS_PATH_PREFIX = re.compile(rf"(?:[A-Za-z]:|\.\.?){_INERT_ESCAPE}")

#: Programs the callers of the walker act on by name, beyond the walker's own
#: tables: cargo (this guard), just (recipe delegation) and the test runner
#: (scripts/check_test_recipes_use_runner.py). See `_is_recognised_program`.
_RECOGNISED_PROGRAMS = frozenset({"cargo", "just", "run-test-suite.sh"})


def _program_name(token: str) -> str:
    """Return the executable name a command-position token resolves to.

    Both `dev-bin/cargo build` (a wrapper script reached by relative path) and
    `/usr/bin/cargo build` are cargo invocations and are treated as such; the
    basename is the only part that identifies the program. A Windows executable
    suffix is stripped so the Windows hook config reads the same as the Nix one
    -- see `_EXECUTABLE_SUFFIXES`.
    """

    name = token.replace("\\", "/").rsplit("/", 1)[-1]
    lowered = name.lower()
    for suffix in _EXECUTABLE_SUFFIXES:
        if lowered.endswith(suffix) and len(name) > len(suffix):
            return name[: -len(suffix)]
    return name


def _mark_inert_escapes(text: str) -> str:
    """Replace each unquoted inert-escape backslash in ``text`` by a mark.

    Quote tracking follows POSIX and the lexer: nothing escapes inside single
    quotes, and inside double quotes a backslash is skipped together with the
    character after it (so `\"` does not close the string) and is kept
    literally by the lexer anyway. Outside quotes, a backslash before one of
    :data:`_INERT_ESCAPED_CHARACTERS` becomes :data:`_INERT_ESCAPE`; any other
    escape is copied through for the lexer to honour.
    """

    out: list[str] = []
    quote: str | None = None
    index = 0
    while index < len(text):
        character = text[index]
        if quote == "'":
            if character == "'":
                quote = None
            out.append(character)
            index += 1
            continue
        if character == "\\":
            following = text[index + 1 : index + 2]
            if quote is None and following and following in _INERT_ESCAPED_CHARACTERS:
                out.append(_INERT_ESCAPE)
                index += 1
                continue
            out.append(text[index : index + 2])
            index += 2
            continue
        if character == quote:
            quote = None
        elif quote is None and character in "\"'":
            quote = character
        out.append(character)
        index += 1
    return "".join(out)


def _shell_value(token: str) -> str:
    """Return a lexed token's value as the shell sees it: inert escapes vanish."""

    return token.replace(_INERT_ESCAPE, "")


def _command_word(token: str) -> str:
    """Return the program path a command-position token names.

    A token with no inert escape is its own value. One shaped like a Windows
    path -- see :data:`_WINDOWS_PATH_PREFIX` and :data:`_EXECUTABLE_SUFFIXES` --
    keeps its backslashes as written, which :func:`_program_name` reads as
    separators, unless its POSIX reading names a program the guard acts on and
    the Windows reading does not (`ca\\rgo.exe` stays `cargo`). Any other token
    gets the POSIX reading, so `ca\\rgo` is still `cargo` and `\\cargo` (the
    alias bypass) is too.
    """

    if _INERT_ESCAPE not in token:
        return token
    written = token.replace(_INERT_ESCAPE, "\\")
    basename = written.replace("\\", "/").rsplit("/", 1)[-1].lower()
    suffixed = any(
        basename.endswith(suffix) and len(basename) > len(suffix) for suffix in _EXECUTABLE_SUFFIXES
    )
    posix = _shell_value(token)
    if not (suffixed or _WINDOWS_PATH_PREFIX.match(token)):
        return posix
    if _is_recognised_program(_program_name(posix)) and not _is_recognised_program(
        _program_name(written)
    ):
        # The POSIX reading already names a program the guard acts on; the
        # Windows reading would hide it, and it may only ever add visibility.
        return posix
    return written


def _is_recognised_program(name: str) -> bool:
    """Whether the walker or one of its callers acts on a program called ``name``."""

    return (
        name in _RECOGNISED_PROGRAMS
        or name in _SHELL_KEYWORDS
        or name in _SHELL_RUNNERS
        or name in _SCRIPT_FLAG_WRAPPERS
        or name in _ARGV_WRAPPERS
        or bool(_PYTHON_PROGRAM.fullmatch(name))
    )


def strip_shell_comment(line: str) -> str:
    """Remove an unquoted trailing ``#`` comment from one shell line.

    POSIX says ``#`` opens a comment only when it begins a word -- that is, at
    the start of the line or after whitespace -- and only outside quotes.
    ``shlex``'s own ``commenters`` handling is cruder: it cuts at *any* unquoted
    ``#``, which silently truncates a Nix flake reference and hides the command
    behind it (`nix develop .#dev -c cargo build` became `nix develop .`). So the
    lexer's comment handling is turned off and this does the job instead.

    https://pubs.opengroup.org/onlinepubs/9699919799/utilities/V3_chap02.html#tag_18_03
    """

    quote: str | None = None
    escaped = False
    for position, character in enumerate(line):
        if escaped:
            escaped = False
            continue
        if quote is not None:
            # Inside single quotes nothing escapes, not even a backslash.
            if character == "\\" and quote == '"':
                escaped = True
            elif character == quote:
                quote = None
            continue
        if character == "\\":
            escaped = True
            continue
        if character in "\"'":
            quote = character
            continue
        if character == "#" and (position == 0 or line[position - 1] in " \t"):
            return line[:position]
    return line


def _tokenize(text: str) -> list[str]:
    """Lex ``text`` as POSIX shell. Raises ``ValueError`` on an unbalanced quote.

    ``punctuation_chars`` makes the lexer emit `;`, `&&`, `|`, `(` … as their own
    tokens instead of gluing them onto the neighbouring word, which is what lets
    :func:`shell_invocations` find command boundaries. Comments have already been
    removed by :func:`strip_shell_comment`, so the lexer's own -- and less
    accurate -- comment handling is disabled.
    """

    lexer = shlex.shlex(text, posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    lexer.commenters = ""
    # A bare newline is whitespace to the lexer, so a lone "\n" token can only
    # have come from an escaped one -- and `\<newline>` is a line continuation in
    # every POSIX shell, i.e. it produces nothing at all. Leaving it in the
    # stream split `bash -c \` + newline + `'…'` into a command with no script
    # argument, which lost every cargo call inside the continued script.
    return [token for token in lexer if token != "\n"]


def _shell_script_argument(argv: list[str]) -> str | None:
    """Return the shell string a `-c`-style runner will execute, if any.

    The flag is a cluster in practice (`bash -lc '…'`), so membership of ``c`` in
    the cluster is what is tested rather than equality with ``-c``.
    """

    index = 1
    while index < len(argv):
        token = argv[index]
        if token == "--":
            return None
        if token in _SHELL_RUNNER_FLAGS_WITH_ARGUMENTS:
            index += 2
            continue
        if token.startswith("-") and len(token) > 1 and not token.startswith("--"):
            if "c" in token[1:]:
                return argv[index + 1] if index + 1 < len(argv) else None
            index += 1
            continue
        if token.startswith("--"):
            index += 1
            continue
        # A bare operand is a script *file*, not a command string.
        return None
    return None


def _script_flag_argument(argv: list[str], flags: frozenset[str]) -> str | None:
    """Return the argument of the first ``flags`` member found in ``argv``."""

    for index, token in enumerate(argv[1:], start=1):
        if token in flags:
            return argv[index + 1] if index + 1 < len(argv) else None
    return None


def _wrapped_command_index(argv: list[str], wrapper: _ArgvWrapper) -> int | None:
    """Return the argv index at which ``wrapper``'s wrapped command starts."""

    if wrapper.command_flags:
        # The flag can sit anywhere after a subcommand and its own operands
        # (`nix develop .#dev -c cargo build`), so scan rather than walk: the
        # positional-skipping walk below would stop at `develop` and give up.
        # Absent the flag there is no wrapped command at all (`nix build`).
        for index, token in enumerate(argv[1:], start=1):
            if token in wrapper.command_flags:
                return index + 1 if index + 1 < len(argv) else None
        return None

    index = 1
    positionals = wrapper.positionals
    while index < len(argv):
        token = argv[index]
        if token in wrapper.abort_flags:
            return None
        if token == "--":
            index += 1
            break
        if token.startswith("-") and len(token) > 1:
            index += 2 if token in wrapper.flags_with_arguments else 1
            continue
        if wrapper.allows_assignments and "=" in token and not token.startswith("="):
            index += 1
            continue
        if positionals:
            positionals -= 1
            index += 1
            continue
        break
    return index if index < len(argv) else None


def _fallback_invocations(line: str, line_number: int) -> list[Invocation]:
    """Regex-scan one line the shell lexer could not handle.

    Hook entries are not guaranteed to be valid shell (a `>-` fold can split a
    quoted string across two source lines, and prose reaches the scanner through
    heredocs), so a lexer error must not crash the guard. Falling back keeps the
    line covered; it is the fail-closed direction the rest of this module takes.
    """

    found: list[Invocation] = []
    for match in _CARGO_WORD_FALLBACK.finditer(line):
        if _program_name(match.group("program")) != "cargo":
            continue
        # Strip the quote characters the lexer would have consumed, so that a
        # `--locked` glued to a stray quote still reads as the pinning flag.
        argv = [match.group("program")]
        argv.extend(token.strip("'\"") for token in line[match.end() :].split())
        found.append(Invocation(line_number, argv))
    return found


def shell_invocations(
    text: str, line_offset: int = 0, *, leaf_wrappers: frozenset[str] = frozenset()
) -> list[Invocation]:
    """Return every command ``text`` would execute, in command position only.

    Lines are lexed one at a time so that violations report accurate line
    numbers. When a line ends inside an open quote -- the `bash -c '` … `' --`
    idiom both hook configs use -- the following lines are appended until the
    quote closes, which is exactly what the shell does. Line accuracy survives
    that join because the recursion into the quoted script is offset by the
    source line the script's first character sits on.

    ``leaf_wrappers`` names entries of :data:`_ARGV_WRAPPERS` to treat as leaves
    for this scan: the wrapper is reported as the command and nothing behind it
    is. A caller asking "which commands run *outside* wrapper X" passes X here
    (see scripts/check_test_recipes_use_runner.py).
    """

    found: list[Invocation] = []
    buffered: list[str] = []
    start = 1
    for index, raw_line in enumerate(text.splitlines(), start=1):
        if not buffered:
            start = index
        # Comments go first, per source line: it keeps a documented example out
        # of the token stream, and it also removes the apostrophes in prose
        # ("don't") that would otherwise leave the lexer hunting for a closing
        # quote for the rest of the entry.
        buffered.append(strip_shell_comment(raw_line))
        # Inert escapes are marked before lexing so a Windows path survives it;
        # the marked chunk is also what tokens are located in for line numbers.
        chunk = "\n".join(buffered)
        marked = _INERT_ESCAPE not in chunk
        if marked:
            chunk = _mark_inert_escapes(chunk)
        try:
            tokens = _tokenize(chunk)
        except ValueError:
            # Unbalanced quote: maybe the next line closes it.
            continue
        found.extend(
            _invocations_from_tokens(tokens, chunk, start + line_offset, leaf_wrappers, marked)
        )
        buffered = []
    for offset, line in enumerate(buffered):
        # Never balanced, even at end of input: scan what is left conservatively.
        found.extend(_fallback_invocations(line, start + line_offset + offset))

    # Command substitutions can be reached both by the lexer (when unquoted) and
    # by the substitution scan, so identical findings are collapsed. Two truly
    # identical commands on one line are one finding for reporting purposes.
    seen: set[tuple[int, tuple[str, ...]]] = set()
    unique: list[Invocation] = []
    for invocation in found:
        key = (invocation.line, tuple(invocation.argv))
        if key in seen:
            continue
        seen.add(key)
        unique.append(invocation)
    return unique


def _substitution_bodies(token: str) -> list[str]:
    """Return the body of every `$(...)` / backtick substitution in ``token``.

    Parentheses are balanced by counting rather than matched by a regex, because
    the real bodies nest several levels deep -- this Justfile embeds
    ``python3 -c '… print("\\n".join(… for p in d["packages"] …))'`` inside a
    substitution, which any fixed-depth pattern gives up on. The count is
    quote-naive, so a literal `)` inside a quoted string closes the scan early;
    that under-reports rather than mis-reports, and a full shell parser is not
    worth it for a guard over ~20 hook entries.
    """

    bodies: list[str] = []
    position = 0
    while True:
        start = token.find("$(", position)
        if start < 0:
            break
        depth = 0
        for index in range(start + 1, len(token)):
            if token[index] == "(":
                depth += 1
            elif token[index] == ")":
                depth -= 1
                if depth == 0:
                    bodies.append(token[start + 2 : index])
                    position = index + 1
                    break
        else:
            break  # unbalanced from here on; nothing further to find
    bodies.extend(match.group(1) for match in _BACKTICK_SUBSTITUTION.finditer(token))
    return bodies


def _substitution_invocations(
    token: str, positions: _TokenLines, leaf_wrappers: frozenset[str]
) -> list[Invocation]:
    """Scan one token's value for `$(...)` / backtick command substitutions."""

    found: list[Invocation] = []
    for inner in _substitution_bodies(token):
        if not inner.strip():
            continue
        found.extend(
            shell_invocations(inner, positions.line_of_text(inner) - 1, leaf_wrappers=leaf_wrappers)
        )
    return found


class _TokenLines:
    """Map each token back to the source line it was lexed from.

    A chunk spans several source lines whenever a quoted string or a `\\`
    continuation crosses a line boundary -- both hook configs open a script with
    `bash -c '` and close it a dozen lines later. Attributing every finding to
    the line the chunk *started* on would make those reports useless, so tokens
    are located in the chunk by scanning forward: they were lexed in order, so a
    forward-only cursor cannot match the wrong occurrence of a repeated word.

    A token whose source spelling differs from its value (it was quoted, or
    contained an escape) simply is not found; the cursor then holds and the
    previous token's line is reused, which is never worse than the chunk start.
    """

    def __init__(self, chunk: str, base_line: int) -> None:
        self._chunk = chunk
        self._base_line = base_line
        self._cursor = 0
        self._line = base_line

    def line_of(self, token: str) -> int:
        position = self._chunk.find(token, self._cursor)
        if position >= 0:
            self._line = self._base_line + self._chunk.count("\n", 0, position)
            self._cursor = position + len(token)
        return self._line

    def line_of_text(self, text: str) -> int:
        """Line on which an embedded script or substitution starts.

        Searched from the beginning rather than from the cursor: the caller may
        have already walked the whole token stream, and an embedded script's text
        is distinctive enough that the first occurrence is the right one.
        """

        position = self._chunk.find(text)
        if position < 0:
            return self._base_line
        return self._base_line + self._chunk.count("\n", 0, position)


def _invocations_from_tokens(
    tokens: list[str],
    chunk: str,
    base_line: int,
    leaf_wrappers: frozenset[str],
    marked: bool = True,
) -> list[Invocation]:
    """Walk a token stream, recording every command-position invocation.

    When ``marked``, ``tokens`` may carry :data:`_INERT_ESCAPE` marks. Every
    decision is taken on the shell value of a token except the program a command
    word names, which :func:`_command_word` resolves; a recorded argv is that
    program word followed by the shell values of its arguments. Unmarked tokens
    are their own values.
    """

    found: list[Invocation] = []
    values = [_shell_value(token) for token in tokens] if marked else list(tokens)
    #: Tokens handed to a nested shell. They are recursed into in full, so the
    #: substitution sweep below must skip them or every finding is reported twice.
    scripts: set[str] = set()
    positions = _TokenLines(chunk, base_line)
    lines = [positions.line_of(token) for token in tokens]
    index = 0
    at_command_position = True
    while index < len(tokens):
        token = values[index]
        if token in _COMMAND_SEPARATORS:
            at_command_position = True
            index += 1
            continue
        if not at_command_position:
            index += 1
            continue

        program = _command_word(tokens[index]) if marked else token
        name = _program_name(program)
        if name in _SHELL_KEYWORDS:
            # Still a command position: `then cargo build` runs cargo.
            index += 1
            continue
        if _OPAQUE_COMMAND_WORD.fullmatch(token) or _ASSIGNMENT_PREFIX.match(token):
            # An assignment prefix (`FOO=bar cargo build`) or a word that is
            # nothing but an unevaluable expansion (`{{CARGO_DEBUG_ENV}} cargo
            # build`) is not the command; the command is what follows it.
            index += 1
            continue
        if token == "{{":
            # The spaced spelling, `{{ CARGO_DEBUG_ENV }}`, lexes as three
            # tokens. Skip to the closing brace so the command after it is still
            # read as a command.
            index += 1
            while index < len(tokens) and not values[index].endswith("}}"):
                index += 1
            index += 1
            continue

        end = index
        while end < len(tokens) and values[end] not in _COMMAND_SEPARATORS:
            end += 1
        argv = [program, *values[index + 1 : end]]

        # Script flags are tested before the argv-wrapper table because
        # `nix-shell` appears in both: `nix-shell --run 'cargo build'` passes a
        # shell *string*, `nix-shell -c cargo build` passes an argv.
        if name in _SHELL_RUNNERS:
            script = _shell_script_argument(argv)
        elif name in _SCRIPT_FLAG_WRAPPERS:
            script = _script_flag_argument(argv, _SCRIPT_FLAG_WRAPPERS[name])
        else:
            script = None

        if script is None and name in _ARGV_WRAPPERS and name not in leaf_wrappers:
            wrapped = _wrapped_command_index(argv, _ARGV_WRAPPERS[name])
            if wrapped is not None:
                index += wrapped
                continue  # still at a command position
            index = end
            at_command_position = False
            continue

        if script is not None:
            scripts.add(script)
            found.extend(
                shell_invocations(
                    script, positions.line_of_text(script) - 1, leaf_wrappers=leaf_wrappers
                )
            )
            index = end
            at_command_position = False
            continue

        found.append(Invocation(lines[index], argv))
        index = end
        at_command_position = False

    for token in values:
        if token not in scripts and token not in _COMMAND_SEPARATORS:
            found.extend(_substitution_invocations(token, positions, leaf_wrappers))
    return found


def _subcommand_of(argv: list[str]) -> str | None:
    """Return the cargo subcommand in ``argv``, if it is a literal one.

    Skips a `+toolchain` override and any global flags that precede the
    subcommand, so `cargo +nightly -q build` resolves to `build`.
    """

    for token in argv[1:]:
        if token.startswith("+"):  # toolchain override, e.g. `cargo +nightly test`
            continue
        if token.startswith("-"):  # global flag, e.g. `cargo -q build`
            continue
        return token if _SUBCOMMAND_SHAPE.fullmatch(token) else None
    return None


def cargo_commands(text: str, line_offset: int = 0) -> list[CargoCall]:
    """Return every cargo call in ``text``, with its line, subcommand and argv.

    ``line_offset`` shifts the reported numbers so a slice of a larger file can
    report file-absolute lines.
    """

    lines = text.splitlines()
    found: list[CargoCall] = []
    for invocation in shell_invocations(text, line_offset):
        if _program_name(invocation.argv[0]) != "cargo":
            continue
        subcommand = _subcommand_of(invocation.argv)
        if subcommand is None:
            # Not a literal subcommand (`cargo "$@"`, `cargo $CMD`, …).
            # Nothing to classify, and guessing would only add noise.
            continue
        source = invocation.line - line_offset - 1
        command = lines[source].strip() if 0 <= source < len(lines) else " ".join(invocation.argv)
        found.append(CargoCall(invocation.line, subcommand, command, invocation.argv))
    return found


def lock_writing_commands(text: str, line_offset: int = 0) -> list[CargoCall]:
    """Return only the cargo calls whose subcommand rewrites `Cargo.lock`."""

    return [
        call for call in cargo_commands(text, line_offset) if call.subcommand in _LOCK_WRITING_SUBCOMMANDS
    ]


def unclassified_commands(text: str, line_offset: int = 0) -> list[CargoCall]:
    """Return cargo calls whose subcommand this guard has no opinion about.

    Fail-closed: the original guard's bug was silently *not covering* something,
    so a cargo subcommand that appears in a gate without being listed in one of
    the three classification sets is an error rather than an omission. Cargo
    gains subcommands, and third-party ones (`cargo deny`, `cargo udeps`, …) are
    one `pip install`-equivalent away from appearing in a hook.
    """

    known = _LOCK_WRITING_SUBCOMMANDS | _LOCK_OWNING_SUBCOMMANDS | _LOCK_SAFE_SUBCOMMANDS
    return [call for call in cargo_commands(text, line_offset) if call.subcommand not in known]


def _fold_block_lines(lines: list[str]) -> str:
    """Fold the raw lines of a YAML `>` block scalar into one string.

    Implements the folding rule from the YAML 1.2 spec: a single line break
    between two non-empty lines becomes a space, and a run of *n* line breaks
    becomes *n-1* line breaks.

    https://yaml.org/spec/1.2.2/#813-folded-style
    """

    folded = ""
    blanks = 0
    for line in lines:
        stripped = line.strip()
        if not stripped:
            blanks += 1
            continue
        if not folded:
            folded = stripped
        elif blanks:
            folded += "\n" * blanks + stripped
        else:
            folded += " " + stripped
        blanks = 0
    return folded


def _mapping_value(node: yaml.Node, key: str) -> yaml.Node | None:
    """Return the value node for ``key`` in a YAML mapping node."""

    if not isinstance(node, yaml.MappingNode):
        return None
    for key_node, value_node in node.value:
        if isinstance(key_node, yaml.ScalarNode) and key_node.value == key:
            return value_node
    return None


def _entry_text(node: yaml.ScalarNode, source_lines: list[str]) -> str:
    """Return the shell text of a hook ``entry``, comment lines removed.

    A `#` inside a YAML block scalar is *content*, not a YAML comment -- but in a
    **folded** (`>`) scalar the following line is folded onto it, so a hook
    written as

        entry: >-
          # rebuild first
          cargo build -p ah-cli

    collapses to one line beginning with `#`. Line-oriented comment stripping
    then discards the cargo call with it, and the guard reports nothing. Four
    hooks in this repository already use `>-`, so that is not hypothetical.

    Dropping the comment lines *before* folding is what restores visibility. It
    also flags the hook's real bug: as written, the fold makes the shell see one
    comment and run nothing, so either the author meant `|` (and the call runs,
    unlocked) or the call is dead. Both deserve the report.

    The re-fold is only used when a comment line is actually present; otherwise
    PyYAML's own folded value is returned, so the overwhelmingly common case is
    bit-exact rather than approximated.
    """

    if node.style != ">":
        return node.value
    raw = source_lines[node.start_mark.line + 1 : node.end_mark.line]
    if not any(line.strip().startswith("#") for line in raw):
        return node.value
    return _fold_block_lines([line for line in raw if not line.strip().startswith("#")])


def hook_entries(config_text: str) -> list[tuple[str, str]]:
    """Return ``(hook_id, entry)`` for every hook defined in a hook config."""

    document = yaml.compose(config_text)
    source_lines = config_text.splitlines()
    repos = _mapping_value(document, "repos") if document is not None else None
    if not isinstance(repos, yaml.SequenceNode):
        return []
    entries: list[tuple[str, str]] = []
    for repository in repos.value:
        hooks = _mapping_value(repository, "hooks")
        if not isinstance(hooks, yaml.SequenceNode):
            continue
        for hook in hooks.value:
            entry = _mapping_value(hook, "entry")
            if not isinstance(entry, yaml.ScalarNode) or entry.tag != "tag:yaml.org,2002:str":
                continue
            identifier = _mapping_value(hook, "id")
            hook_id = identifier.value if isinstance(identifier, yaml.ScalarNode) else "<unnamed>"
            entries.append((str(hook_id), _entry_text(entry, source_lines)))
    return entries


def just_recipes(justfile_text: str) -> dict[str, tuple[int, list[str], str]]:
    """Index a Justfile as ``name -> (first_body_line, dependencies, body)``.

    Only enough of the Just grammar is parsed to walk from a hook's
    ``just <recipe>`` delegation into the commands that recipe actually runs:
    recipe headers sit at column 0 and their bodies are the indented lines that
    follow. Attributes (`[group(...)]`) and comments above a header are not part
    of the body and are skipped naturally by the column-0 rule.
    """

    lines = justfile_text.splitlines()
    recipes: dict[str, tuple[int, list[str], str]] = {}
    index = 0
    while index < len(lines):
        header = _JUST_RECIPE_HEADER.match(lines[index])
        if header is None:
            index += 1
            continue
        dependencies = header.group("deps").split()
        body_start = index + 1
        body: list[str] = []
        while body_start + len(body) < len(lines):
            candidate = lines[body_start + len(body)]
            if candidate.strip() and not candidate[:1].isspace():
                break
            body.append(candidate)
        # `setdefault`: a duplicate recipe name is a Just error anyway, and
        # keeping the first definition makes this function total.
        recipes.setdefault(header.group("name"), (body_start + 1, dependencies, "\n".join(body)))
        index = body_start + len(body)
    return recipes


def delegated_recipes(text: str) -> list[str]:
    """Return the `just` recipes ``text`` actually runs.

    Command position again: a recipe named in a hook preamble ("run `just
    lint-milestone-status-gate` once …") or passed as an argument to something
    else is prose, not a delegation. Only the first operand is taken, because
    anything after it is that recipe's own arguments.
    """

    names: list[str] = []
    for invocation in shell_invocations(text):
        if _program_name(invocation.argv[0]) != "just":
            continue
        for token in invocation.argv[1:]:
            if token.startswith("-"):
                continue
            if _RECIPE_SHAPE.fullmatch(token):
                names.append(token)
            break
    return names


def _reachable_recipes(roots: list[str], recipes: dict[str, tuple[int, list[str], str]]) -> list[str]:
    """Return ``roots`` plus every recipe they reach, transitively.

    Two edges, because Just has two: a *header* dependency (`lint-rust: prepare`)
    and a *body* delegation (`ci-lint:` whose body runs `just lint-rust`). Body
    delegation is this Justfile's dominant idiom -- 140-plus occurrences -- so a
    walk that followed only header dependencies reported coverage it did not
    have: one level of `just X` from a hook-reachable recipe was invisible.
    """

    seen: list[str] = []
    queue = list(roots)
    while queue:
        name = queue.pop(0)
        if name in seen or name not in recipes:
            continue
        seen.append(name)
        _, dependencies, body = recipes[name]
        queue.extend(dependencies)
        queue.extend(delegated_recipes(body))
    return seen


#: Interpreter names whose first operand, when it is a ``.py`` path, is a script
#: the hook runs. `python3 -m unittest …` and `python3 -c …` run no script file.
_PYTHON_PROGRAM = re.compile(r"python(?:3(?:\.[0-9]+)?)?")


def delegated_python_scripts(text: str) -> list[str]:
    """Return the ``.py`` scripts ``text`` runs with a Python interpreter."""

    scripts: list[str] = []
    for invocation in shell_invocations(text):
        if not _PYTHON_PROGRAM.fullmatch(_program_name(invocation.argv[0])):
            continue
        for token in invocation.argv[1:]:
            if token in ("-m", "-c"):
                break
            if token.startswith("-"):
                continue
            if token.endswith(".py"):
                scripts.append(token)
            break
    return scripts


def python_cargo_commands(text: str) -> list[CargoCall]:
    """Return the cargo argv literals in a Python source, with their lines.

    An element that is not a string literal reads as an opaque word, so a
    non-literal subcommand is left alone exactly as `cargo "$@"` is in shell.
    """

    found: list[CargoCall] = []
    for node in ast.walk(ast.parse(text)):
        if not isinstance(node, (ast.List, ast.Tuple)) or not node.elts:
            continue
        argv = [
            element.value
            if isinstance(element, ast.Constant) and isinstance(element.value, str)
            else "<expr>"
            for element in node.elts
        ]
        if _program_name(argv[0]) != "cargo":
            continue
        subcommand = _subcommand_of(argv)
        if subcommand is None:
            continue
        found.append(CargoCall(node.lineno, subcommand, shlex.join(argv), argv))
    return found


def _check_calls(source: str, calls: list[CargoCall]) -> list[str]:
    """Report the policy violations among ``calls``."""

    errors: list[str] = []
    known = _LOCK_WRITING_SUBCOMMANDS | _LOCK_OWNING_SUBCOMMANDS | _LOCK_SAFE_SUBCOMMANDS
    for call in calls:
        if call.subcommand in _LOCK_WRITING_SUBCOMMANDS:
            if _ALLOW_MARKER in call.command:
                continue
            if _PINNING_FLAGS.isdisjoint(call.argv):
                errors.append(
                    f"{source} {call.line}: cargo {call.subcommand} must use --locked -- it "
                    f"resolves the dependency graph and would rewrite the cross-platform "
                    f"Cargo.lock mid-hook: {call.command}"
                )
        elif call.subcommand not in known:
            errors.append(
                f"{source} {call.line}: cargo {call.subcommand} is not classified by "
                f"scripts/check_rust_gates_locked.py. Decide whether it can rewrite "
                f"Cargo.lock and add it to _LOCK_WRITING_SUBCOMMANDS, "
                f"_LOCK_OWNING_SUBCOMMANDS, or _LOCK_SAFE_SUBCOMMANDS: {call.command}"
            )
    return errors


def _check_commands(source: str, text: str, line_offset: int = 0) -> list[str]:
    """Report the policy violations in one in-scope command body."""

    errors: list[str] = []
    for call in lock_writing_commands(text, line_offset):
        if _ALLOW_MARKER in call.command:
            continue
        if _PINNING_FLAGS.isdisjoint(call.argv):
            errors.append(
                f"{source} {call.line}: cargo {call.subcommand} must use --locked -- it "
                f"resolves the dependency graph and would rewrite the cross-platform "
                f"Cargo.lock mid-hook: {call.command}"
            )
    for call in unclassified_commands(text, line_offset):
        errors.append(
            f"{source} {call.line}: cargo {call.subcommand} is not classified by "
            f"scripts/check_rust_gates_locked.py. Decide whether it can rewrite "
            f"Cargo.lock and add it to _LOCK_WRITING_SUBCOMMANDS, "
            f"_LOCK_OWNING_SUBCOMMANDS, or _LOCK_SAFE_SUBCOMMANDS: {call.command}"
        )
    return errors


def validate_policy(
    config_text: str,
    justfile_text: str,
    extra_config_text: str | None = None,
    read_script: Callable[[str], str | None] | None = None,
) -> list[str]:
    """Return policy violations for unlocked Rust gates.

    ``config_text`` is the Nix hook configuration, ``extra_config_text`` the
    Windows one (optional so callers that only care about the primary config, and
    the focused unit tests, stay readable). ``read_script`` returns the text of a
    repository-relative Python script a hook runs, or None when it does not
    exist; without it, hook scripts are not scanned.
    """

    errors: list[str] = []
    recipes = just_recipes(justfile_text)

    configs: list[tuple[str, str]] = [(".pre-commit-config.yaml", config_text)]
    if extra_config_text is not None:
        configs.append(("<additional hook configuration>", extra_config_text))

    delegated: list[str] = []
    for config_name, text in configs:
        entries = hook_entries(text)

        clippy_entries = [entry for hook_id, entry in entries if hook_id == "clippy"]
        if len(clippy_entries) != 1:
            errors.append(
                f"{config_name} must define exactly one clippy hook; found {len(clippy_entries)}"
            )

        for hook_id, entry in entries:
            errors.extend(
                _check_commands(f"{config_name}: hook {hook_id!r}, entry line", entry)
            )
            delegated.extend(delegated_recipes(entry))
            if read_script is None:
                continue
            for script in delegated_python_scripts(entry):
                text = read_script(script)
                if text is None:
                    errors.append(
                        f"{config_name}: hook {hook_id!r} runs {script}, which does not exist"
                    )
                    continue
                errors.extend(
                    _check_calls(f"{script} (run by hook {hook_id!r}), line", python_cargo_commands(text))
                )

        # The clippy gate is the one that runs over the whole workspace, so it is
        # the one whose absence would silently retire the policy. It may invoke
        # cargo clippy itself or delegate to a `just` recipe that does.
        clippy_sources = list(clippy_entries)
        clippy_sources.extend(
            recipes[name][2]
            for entry in clippy_entries
            for name in _reachable_recipes(delegated_recipes(entry), recipes)
        )
        if clippy_entries and not any(
            call.subcommand == "clippy"
            for source in clippy_sources
            for call in lock_writing_commands(source)
        ):
            errors.append(f"{config_name}: the clippy hook does not invoke cargo clippy")

    unknown = [name for name in delegated if name not in recipes]
    if unknown:
        errors.append(
            "hook entries delegate to Justfile recipes that do not exist: "
            + ", ".join(sorted(set(unknown)))
        )

    for name in _reachable_recipes(delegated, recipes):
        first_line, _, body = recipes[name]
        errors.extend(
            _check_commands(
                f"Justfile (hook-reachable recipe {name!r}), line", body, first_line - 1
            )
        )

    return errors


def main() -> int:
    justfile = (_ROOT / _JUSTFILE_PATH).read_text(encoding="utf-8")
    texts = [(_ROOT / path).read_text(encoding="utf-8") for path in _CONFIG_PATHS]
    # `_CONFIG_PATHS` held two entries while Windows ran a hook file of its
    # own; it holds one now, and indexing past the end was an IndexError
    # rather than a policy result. Pass whatever is there, so adding a second
    # configuration back needs no change here.
    def read_script(relative: str) -> str | None:
        path = _ROOT / relative
        return path.read_text(encoding="utf-8") if path.is_file() else None

    errors = validate_policy(
        texts[0], justfile, texts[1] if len(texts) > 1 else None, read_script
    )
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
