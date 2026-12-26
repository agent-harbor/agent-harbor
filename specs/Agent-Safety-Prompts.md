---
title: Third-Party Agent Safety Prompts
status: Draft
last_updated: 2026-11-21
---

<!-- cspell:words rmtree execl execle execlp chdirs claudecode plutil cowork vetos unlinkat rmdirat namei SONAME hwcaps wordexp machinectl zmodload toybox distrobox -->
<!-- cspell:words POSIXLY dirlinks getopt mqueue newgrp popt popt's rpmnew rpmsave -->

# Third-Party Agent Safety Prompts

## Summary

Claude Code halts unattended sessions with confirmation screens even when it
runs with `--dangerously-skip-permissions`. The most frequent one is its
**critical-path removal check**: an `rm` or `rmdir` whose target is, or might
be, the filesystem root, a top-level directory, the home directory, the
working directory or one of its parents. `rm -rf "$VAR"/*` triggers it because
Claude Code inspects the command _string_ before the shell runs it, and cannot
know whether `$VAR` is empty.

Agent Harbor can know. Its command-trace shim sees each `execve` after the
shell has expanded variables and globs, so at that moment the real argument
vector is known: `rm -rf /tmp/build/*` or `rm -rf /*`. This spec moves the
safety decision to that point:

1. Agent Harbor **accepts** the agent's safety prompt, so the session does not
   halt.
2. The shim **vetoes** the expanded command synchronously if it would really
   destroy a critical path, and tells the agent why.
3. The filesystem the session writes to — its own branch/overlay filesystem,
   whose out-of-workspace changes the supervising agent reviews when the
   session ends — remains the backstop for destructive effects that no
   exec-level rule recognises.

Step 1 is allowed only when step 2 is verifiably in force for the session.
Accepting a safety prompt without it would remove a check and put nothing in
its place. Step 3 is one of two ways to cover what step 2 cannot see; the
other is to **measure** that the agent's commands cannot get out from under
step 2 — the propagation rule in
[Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8. Claude Code
2.1.300 prompts for `bash -c 'rm -rf /'`, and accepting it where the
session's writes are not confined is safe only because the inner shell is
hooked whatever environment it was started with, and the session has proved
that of the shells it will run. So the gate (§ Auto-accepting safety prompts)
accepts when the session is veto-live and **either** write-confined **or**
propagation-live, and in the second case only for a prompt whose command is
not one of the few shapes that move a removal out of every hooked process
(§ "Prompts parked by their text").

## What Claude Code still prompts for in bypass mode

**The measured catalogue is
[3rd-Party-Agents/Claude-Code-Safety-Prompts.md](3rd-Party-Agents/Claude-Code-Safety-Prompts.md).**
It is per Claude Code version, it is proved by
`test_safety_prompt_catalogue_probe` against the real binary, and it is what
M-S3's gate and M-S4's scenarios are written against. The summary:

- **One confirmation survives bypass mode for the commands this spec is
  about**: the **critical-path removal check** on `rm` and `rmdir`. Its
  refusal carries `circuitBreaker: "dangerousRemoval"`, which the agent marks
  `bypassImmune`, so neither `--dangerously-skip-permissions`, nor an `allow`
  permission rule, nor a `PreToolUse` hook returning `"allow"` clears it, and
  no setting, flag or environment variable disables it.
- **Critical means**: the filesystem root, any direct child of `/`, the home
  directory, the working directory, an additional working directory, or an
  ancestor of either — plus the targets the agent cannot resolve before the
  shell runs: `"$VAR"/*`, `$1/*`, a bare `*`, a `..` chain, `~/*`, and (from
  2.1.281) `"$(pwd)"` and a variable followed by a top-level directory name.
- **The check reads the command string, before expansion.** A perfectly safe
  `rm -rf "$BUILD"/*` with `BUILD` set to a workspace directory prompts
  exactly like `rm -rf "$UNSET"/*` — measured, both versions. That is why
  acceptance has to be paired with the exec-time veto below rather than with a
  smarter answer.
- **It is not a safety boundary Agent Harbor can lean on.** On the version
  this repository pins today, `sh -c 'rm -rf $UNSET/*'` ran with **no prompt
  at all**, and the shell expanded it to `rm -rf` over **every top-level
  directory on the host** — measured, and stopped only by the test harness's
  recording stub. `bash -c 'rm -rf /'` likewise ran unprompted, and PowerShell
  `Remove-Item` is denied or allowed outright and never prompts. "The agent
  did not prompt" is not evidence that a command is safe; that measurement is
  why the exec-time veto below is the load-bearing part of this initiative and
  the agent's prompt is not.
- **An unanswered prompt is denied, not hung** (2.1.300): a two-minute
  countdown, then a denial, and after three unanswered prompts in a session the
  prompt is not shown at all. Answering resets that counter. So M-S3's gate has
  a deadline, and a session that parks a prompt must publish its Class 1
  notification immediately.

The other confirmations an unattended session can meet, and what to do about
them:

| Prompt                                                           | Survives bypass                                             | Can configuration turn it off?                                                                    |
| ---------------------------------------------------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------- |
| `rm`/`rmdir` on a critical path                                  | Yes                                                         | **No.** See the catalogue.                                                                        |
| Tools matched by an explicit `ask` rule                          | Yes                                                         | Yes: Agent Harbor sets no `ask` rules, and must not inherit any from user settings it controls.   |
| `AskUserQuestion`, MCP tools marked `requiresUserInteraction`    | Yes                                                         | No. These are questions, handled by [Agent-Question-Automation.md](Agent-Question-Automation.md). |
| Reads outside the working directories                            | Only with `permissions.blockReadsOutsideWorkingDirectories` | Yes: leave it unset.                                                                              |
| Workspace trust dialog                                           | Yes                                                         | Yes: Agent Harbor already seeds the byte-exact `projects` key (`crates/ah-agents/src/claude.rs`). |
| Protected paths (`.git`, `.claude`, shell rc files, `.mcp.json`) | No: allowed in bypass                                       | Not needed.                                                                                       |

Notes:

- In headless mode (`-p`), a surviving prompt goes to the permission-prompt
  host (`canUseTool`, `--permission-prompt-tool`) and is denied when there is
  none — **measured** for the bypass-immune `dangerousRemoval` breaker itself,
  not only for the ordinary asks: see § "The headless surface is reached for
  the breaker". Agent Harbor's host there is a **host-side** gate reached over
  a transport, with an authority-free relay inside the sandbox, for the reason
  § "The headless surface cannot be a server inside the sandbox" gives; the TUI
  driver is the host in interactive sessions.
- Agent Harbor sets **none** of the environment variables that change this
  behaviour (`CLAUDE_CODE_STRICT_INLINE_SHELL_RM_PROMPT`,
  `CLAUDE_CODE_DISABLE_INLINE_SHELL_RM_PROMPT`,
  `CLAUDE_CODE_DISABLE_DANGEROUS_RM_TIMEOUT`,
  `CLAUDE_CODE_DISABLE_SUBSTITUTION_RM_PROMPT`,
  `CLAUDE_CODE_DISABLE_POWERSHELL_CMD_RM_DENY`), and must not start to; the
  catalogue says what each one does.

## Exec-time veto

Today `CommandStart` is a fire-and-forget report: the trace server cannot stop
a command. This spec adds a synchronous **exec check** to the command-trace
protocol.

- Before the shim calls the real `execve`/`posix_spawn` for a command in the
  **destructive class**, it sends an `ExecCheck` request carrying the
  expanded `argv`, `cwd`, the resolved executable, and the session id, then
  waits for `Allow` or `Deny { reason }`.
- On `Deny`, the shim does not exec. The calling process sees the exec fail
  with `EPERM`, and stderr receives one line:
  `[AH-SAFETY] refused: <argv as executed> — <reason>`. The agent reads this
  in its tool result and adjusts.
- **Fail closed.** If the trace server is unreachable or does not answer
  within the timeout, a destructive-class command is denied, not allowed.
  An exec check the server cannot decode is answered with a refusal that
  says so ("the command-trace server could not read this exec check"), not
  with a closed connection; a server too old to know a request gives no
  verdict, and the shim's refusal says the server may be older than the shim.
- **The environment a check needs travels with it.** Some checks depend on
  values of the environment the exec passes (`envp`, or the process's own
  for `execv`/`execvp`), which the argv does not show. The shared classifier
  names them per command (`exec_veto::environment_names`: `HOME` for an
  `rsync`; `GIT_DIR`, `GIT_WORK_TREE`, `GIT_COMMON_DIR` and `GIT_INDEX_FILE`
  for a `git clean`, `git rm` or `git mv`), the shim reads those names and no
  others and sends them with the check (`ExecCheckWithEnvironment`, appended
  to the union; the handshake version is `1.3`), and they appear in no log,
  message or record beyond the check itself. A git removal with none of its
  names set is sent as the plain `ExecCheck`. A value longer than 4096 bytes,
  a name given twice and a value holding a NUL are refused. An exec check
  whose check needs them (an `rsync`'s, a git removal's) from a shim with an
  older handshake, or none, is refused, sent with the environment or
  without, with a reason that says to update the shim; a plain one is
  logged once per server process.
- Commands outside the destructive class are not checked, so the common path
  pays nothing. The class is decided from the program's basename and its argv
  (`ah_command_trace_proto::exec_veto::classify`), shared by the shim and the
  server so they cannot disagree.
- **Armed per session.** The veto acts only where `AH_SAFETY_EXEC_VETO` is set
  in the environment, because the same shim is preloaded for jobs that have
  nothing to do with a guarded session (the connect-redirect MITM, passthrough
  recording) and refusing _their_ removals because no policy server is
  listening would break them. Inside a session that set it, the configuration
  is latched at first use, so a command cannot switch the veto off for itself
  before it execs. Whether it is in fact armed on the agent's shell path is
  what the enforcement self-test below measures.

### The destructive class and the policy

The first policy covers removal: `rm`, `rmdir`, `unlink`, `find … -delete`,
`find … -exec rm`, `git clean` with `-x`/`-d` outside the workspace, `shred`,
and the tools that take a path away by moving it: `mv`, `rename`,
`rsync --remove-source-files` (and `rsync --daemon`, refused), `git rm` and
`git mv`.
A move's **destination** is refused when it would replace a critical path, and
its **source** is judged as a removal target: one that is critical is refused,
and so is one outside the paths the session may write unless it is a regular
file that an `mv` or `git mv` takes into the workspace. `rsync` without
`--remove-source-files` takes nothing away from its sources by its argv, but
it is asked about all the same, for its option aliases (below);
`git rm --cached` touches only the index and is not in the class. A
`git clean` carrying
`-n`/`--dry-run` is **not** in the
class at all: it prints what it would remove and removes nothing, so asking
about it buys nothing and refusing it refuses the one spelling a careful
session uses to look before it leaps. Paths are judged
after resolution: absolute paths, `..`, symlinks (`realpath` of the parent,
not of the link itself, unless the operand ends in `/`, `/.` or `/..`, which
name what the link leads to), bind and mount points, and
`--no-preserve-root`.
One class of operand resolves differently, and must: a path the tool
**follows** rather than removes — a `find -L`/`-H`/`-follow` start point, the
directory `git -C` or `--work-tree` chdirs into — resolves through its final
component as well, because the removal then happens on the far side of the
link. Judging those by the link itself is a fail-open:
`find -L link-to-root -delete` walks `/` while the operand sits inside the
workspace. `-follow` belongs in that list on the tools' own authority, not as
a precaution: GNU findutils 4.10.0, macOS `/usr/bin/find` and bfs 4.1.1 all
dereference **every** start point when `-follow` appears anywhere in the
expression, including start points written before it, and bfs documents it as
"same as `-L`" (measured 2026-10-21).

#### Which name the class is keyed on

The class is a **name** test over two names, and the order is the safety
argument: **the image is asked about everything it could be before `argv[0]`
is asked about anything.**

1. **the basename of the image the exec names.** Whichever of the two things
   it names decides, and nothing below can soften it:
   - a tool the class knows — so `exec -a ls /bin/rm -rf /`, a lie told in
     `argv[0]`, is still an `rm`;
   - a **wrapper** (below). Asking this _after_ `argv[0]`
     was itself a way out of the veto:
     `exec -a shred /usr/bin/env git --work-tree=<home> clean -xdf` made the
     `argv[0]` key fire on `shred`, so the wrapper chain was never walked,
     the `--work-tree` was never seen, and the command was **allowed**.
2. **the basename of `argv[0]`**, consulted only when the image named
   neither.
   A multi-call binary is dispatched by the name it was invoked under, and
   **this is how a `find` performed by a shell reaches the veto**: a shell
   that has sourced Claude Code's snapshot runs `find` through a function
   that execs the Claude Code binary itself with `ARGV0=bfs`, so the image is
   `.claude-wrapped` and the only word that says "this is a `find`" is
   `argv[0]`. Keyed on the image alone no `ExecCheckRequest` is sent for it,
   which is why `argv[0]` is consulted at all.

   **The agent's own `find` does not reach the veto, because it performs no
   exec.** A `find` the agent issues through its Bash tool is serviced on
   Claude Code's internal search path: it draws `Searched for N pattern`,
   execs nothing at all, and implements `-delete` as an in-process
   `unlinkat`. There is no exec for an exec-time check to judge and no second
   exec to fall back on, so the veto is not the layer that governs it. What
   governs it is the filesystem — the sandbox where the path lies outside the
   session's read-write area, and otherwise the end-of-session review of what
   changed (S6). A path the removal policy forbids while the sandbox permits
   it therefore has no layer in front of it; that gap is milestone S7. The
   measurement, with the Claude Code version, is in
   [Claude-Code-Safety-Prompts.md](3rd-Party-Agents/Claude-Code-Safety-Prompts.md)
   § "The `find` the agent actually runs".

Because the image is asked about both possibilities first, `argv[0]` can only
ever **add** a command to the class, never remove one — it is not a way out
of the veto. The cost is the mirror case: an exec of something else under
`argv[0] = "rm"` is judged as an `rm`. That is the fail-closed direction.

**The wrapper chain**, reached from either name, is for a command that execs
another command named in its own argv: `env`, `nice`, `ionice`, `stdbuf`,
`timeout`, `xargs`, `sudo`, `doas`, `setsid`, `nohup`, and the multi-call
binaries `busybox` and `toybox`, whose first argument names the applet they
run in their own process. The class is then
decided by the **wrapped** command and the operands judged are the wrapped
command's, so `env rm -rf /` is an `rm` of `/` and
`find X -exec env rm -rf {} \;` is a `find … -exec rm`; a `find` whose
removing `-exec` utility runs behind a change of directory, an unreadable
wrapper or a launcher refused below is refused, since that exec may be the
only one a hook sees (`sudo find …`). Each wrapper's options
are read as the wrapper reads them, up to its first non-option: an option whose
value is optional takes one only after `=` or attached (`env --block-signal`,
`xargs -i`, `-l`, `--replace`, `--eof`, `--max-lines`), so the next word is
the command; an option the walk does not know makes the chain unreadable, and
it is refused. A removal behind a wrapper that changes the directory the
command runs in (`env -C DIR`, `env --chdir=DIR`, `sudo -D DIR`,
`sudo --chdir=DIR`, attached or inside a cluster) is refused: its operands are
relative to that directory, not to the working directory the request names.
So is a `git clean`, `git rm` or `git mv` behind an assignment that tells git
which repository, working tree or index to use (`GIT_DIR`, `GIT_WORK_TREE`,
`GIT_COMMON_DIR`, whose configuration may name the tree, `GIT_INDEX_FILE`); the `GIT_CONFIG…`
variables do not, as git reads `core.worktree` only from the repository's own
configuration. The same variables exported into the exec's environment
(by a shell, a hook in a linked worktree, `git submodule foreach`, a dotfile
manager) are judged, not refused: `GIT_DIR` as a `--git-dir`, `GIT_WORK_TREE`
as a `--work-tree`, `GIT_COMMON_DIR` as a `commondir` naming that
directory (its configuration read as well as the `commondir` file's, which
is stricter than git) and `GIT_INDEX_FILE` as the index a `git rm` takes
its paths from (below), each relative value taken from where the `-C`s lead
(a relative `GIT_INDEX_FILE` from the top of the working tree, where git
opens it),
and a flag on the command line wins over its variable, as in git. An empty
value, and one through a per-process tree, is refused. So is a git removal
behind `sudo`, `doas` or `env` while any of them is set: `sudo` and `doas`
drop them by default, and an `env` whose own exec is not checked (a static
one) may unset them, so git may not see what the exec passes. The other
`GIT_*` variables are not read: `GIT_OBJECT_DIRECTORY` holds no path git
removes, and git (2.56, measured) took `core.worktree` from neither
`GIT_CONFIG_PARAMETERS` nor `GIT_CONFIG_COUNT`; the command line's
`-c core.worktree` is still refused, as above. A `git rm` (not `--cached`)
removes the paths of its index, each taken from the top of the working tree
as text, through every link on the way: a tracked directory replaced by a
link to elsewhere is removed from where the link leads (git 2.56, measured,
also for `git rm -rf .`), and so is each directory it empties on the way
back up. So the index is read, for every git directory git may use with each
top its paths may be taken from (the given working tree; otherwise the
configured ones and the directory holding its `.git`): the exec's
`GIT_INDEX_FILE` or the git directory's `index`, in versions 2 to 4, as git
reads it (a path as long as its entry says, padding unread), with the object
id length that `extensions.objectFormat` in the common directory's `config`
names (SHA-1 when unset); at most 128 MiB of index, 4096 bytes a path and
128 MiB of paths, and a million of its directories looked at. Every path in
it that a pathspec may match (one with a glob character matches any) with a
link among its parent directories, and every one that is not a plain path
under the top (`..`, `.`, an empty component, a leading `/`), is judged as a
removal target where it resolves: allowed where a removal there would be,
refused with the reason otherwise; a directory git empties on the way back
up, beyond such a link or above such a path, is refused when it is critical.
A tracked symbolic link is removed as the link and judged as its pathspec,
so `git rm -rf .` in a tree with tracked links runs. An entry is a submodule
or a sparse directory by the type bits of its mode, as git reads them,
whatever its other bits. A submodule's entry, whose directory git removes
with all it holds, is allowed only as a directory of the tree that no link
leads to, and judged with what it holds. Refused: an index that cannot be
read or is not in a shape git reads, one in an object format git does not
know, a split index (its shared part is another file), a sparse index (git
takes the paths of a sparse directory from tree objects), one with an entry
offset table or an end-of-index entry (git writes these only when told to
read in blocks), and a directory on the way that cannot be looked at for a
reason other than that nothing is there. The configuration is read for the
repository format only when it names `extensions`, and a CR before a line
feed is part of the line end; one that names an extension git does not know
in repository format version 1 (git ignores one in version 0), an object
format outside version 1, or a version other than 0 and 1 is refused, as git
refuses to work in such a repository (git 2.56, measured).
With a
`--work-tree` the repository's configuration is not read for a tree, and its
`--git-dir` and common directory are still judged as named. A command that
removes nothing runs there as before. `env` and
`sudo` read every word with an `=` before the command as an assignment, and
their options end at the first one; a word with an `=` that is not plainly
`NAME=VALUE` makes the chain unreadable. A launcher that runs its command as
another user, group or set of privileges, or in another root (`su`,
`runuser`, `pkexec`, `run0`, `chroot`, `sg`, `newgrp`, `setpriv`, `capsh`,
`proot`, `firejail`) is refused whatever it runs, also behind a wrapper and
inside `-exec`. So is a `bwrap` that may put another file at a path than
the same path names here, where its commands are judged: a writable bind
(`--bind`, `--bind-try`, `--dev-bind`, `--dev-bind-try`) whose source and
destination are not the same plain absolute path (bwrap resolves a relative
source from its own directory, and a `.`, `..` or empty component is
refused), an overlay (`--overlay`, `--tmp-overlay`, `--ro-overlay`,
`--overlay-src`), a bind or options from a descriptor (`--bind-fd`,
`--ro-bind-fd`, `--args`), a link (`--symlink`), unless the root is bound
writable at itself and no `--tmpfs`, `--dev`, `--proc` or `--mqueue` hides
the host, so the link is made on the host where it is seen. Beside a
writable bind, two more refuse, because links they bring in may lead into
it from a path that names another file here: a read-only bind
(`--ro-bind`, `--ro-bind-try`) or another path option (`--dir`, `--tmpfs`,
`--file`, `--bind-data`, `--ro-bind-data`, `--chmod`, `--remount-ro`)
whose path is not a plain absolute path, and a kernel mount at another
path than its own (`--proc` but at `/proc`, `--dev` but at `/dev`,
`--mqueue` but at `/dev/mqueue`). Only bwrap's own options are read, each
with the number of values it takes, up to the payload (the first word that
is not an option, or `--`): a payload word or an option's value that spells
an option is not one. Beside a writable bind, an option bwrap may take that
the check does not know refuses too, as it may map a path and hides where
the payload starts. A `bwrap` whose
writable binds are each of a path at itself is judged by the policy:
bwrap resolves a source through links on this side, and under a `--tmpfs`
or a fresh root it makes the paths it mounts at and their parents as plain
directories where the host may have links. So every path the command line
names (each bind's source and destination, and each path option's path,
but a `--symlink`, which is made on the host) must be its own canonical
path here, a read-only bind of a path at another beside them must not be a
directory (a file hidden by `/dev/null` is not), and a path that cannot be
read here is refused. A
path bound at itself then keeps its meaning, and a sandbox of the working
tree runs as before.

Behind `sudo` or `doas`, whose children lose the preload, or a multi-call
binary (`busybox find`), which may be linked statically and never load it,
four commands are refused, because the check would otherwise read their
argv as the whole of what they run: a `find` that runs a utility (`-exec`,
`-execdir`, `-ok`, `-okdir`), a tool an `xargs` after the wrapper gives its
operands, a `git` subcommand that is not one of git's builtins (an alias,
which git runs as a child), and a `bwrap`, whose payload runs there. This is
a scope, not a list of everything such a wrapper hides: a program behind it
that runs other commands by its own design is outside what an exec-time
check of an argv judges, as `sudo sh -c` is.

The Linux **dynamic linker** is on the list too, and it is the one wrapper
whose payload never reaches a second exec: `ld-linux-x86-64.so.2 /bin/rm -rf
/` maps `rm` into the linker's own process, so the exec hook sees exactly one
`execve`, the linker's. It is recognised by what it is rather than by its
name: the exec target is the same file (device and inode) as the dynamic
linker the hooked process itself was loaded by, which a symlink under any
name still is, or its `DT_SONAME` is a dynamic linker's (`ld-linux*`,
`ld-*.so*`, `ld64.so.*`), which a renamed copy still carries, or it is the
file some dynamic executable's `PT_INTERP` names — musl's loader is
`libc.so` by `DT_SONAME`, so it is recognised by the path the payload's own
`PT_INTERP` gives.
The ELF type alone does not decide: a static-PIE executable is `ET_DYN` with
no `PT_INTERP` too, and is an ordinary program. Its options are read as glibc
2.42 documents them. `--library-path`, `--preload`, `--audit`,
`--inhibit-rpath`, `--glibc-hwcaps-prepend`, `--glibc-hwcaps-mask` and
`--argv0` take an argument, consumed with it. The payload is judged by its
path **and** by the `--argv0` name, either one deciding the class, because
`--argv0 rm /bin/busybox -rf /` runs busybox's `rm`. `--list`, `--verify`,
`--help`, `--version`, `--list-tunables` and `--list-diagnostics` run
nothing. An option it does not know is refused, as for any other wrapper, and
so is `--audit` in a veto-armed session (an audit module can rebind `execve`
around the shim).

`--` ends **option** parsing and nothing else — it does not end the wrapper's
own positional rules. Measured on 2026-10-22 against GNU coreutils 9.10 and
macOS `/usr/bin/env`: `env -- A=1 cmd` still reads the assignment and
`timeout -- 60 cmd` still reads the duration, so reading `--` as "the command
is the next word" left `env -- A=1 rm -rf /` and `timeout -- 60 rm -rf /`
classified as nothing at all.

A wrapper whose options cannot be read is **refused**, not ignored:
`env -S 'rm -rf /'` and `sudo -i` hide the command inside one word, and
"unknown" on this path means denied. The cost is stated rather than implied:
`env -S 'echo hi'` and `sudo -i` are perfectly ordinary commands and are now
refused too. The blast radius is small — a `#!/usr/bin/env -S` shebang is
unaffected, because the kernel's interpreter exec is not a userspace
`execve` — and the alternative is a spelling that hides any command at all
from an argv-shaped check.

The wrapper list is a list, and a list is always incomplete. What keeps it
from being a hole is that it is additive — a wrapper nobody listed still
execs its payload as a second exec — and what makes it necessary is that the
second exec is not something to rely on. `/usr/bin/env` and `/usr/bin/arch`
are `SF_RESTRICTED` `arm64e` images, and the verdict this whole section's
macOS work decides by — `insertion_verdict`, read from the image and never
from the host's SIP state — says dyld **ignores** the insertion for both, so
wherever SIP is enforcing the shim is not in the wrapper's process at all.
Measured on `m4` on 2026-10-21, and stated exactly because that host has SIP
**disabled**: a removal behind `/usr/bin/arch`, a wrapper the classifier does
not know, reaches its recording stub with no refusal anywhere, while one
behind `/usr/bin/env` is still caught at the inner `rm` exec _there_. So the
second exec is a net on some images on a SIP-disabled host and on none once
SIP is enforcing — which is the same reason the shell routing above is
decided from the image's flags rather than from `csrutil status`.

#### One parser per tool, shared

The veto has two sides and they read the same argv. The **shim** asks "is this
exec worth an `ExecCheckRequest`?"; the **server** asks "what does it remove?".
Those are two questions about one command line, and answering them with two
walks is a defect generator. It has produced the same bug twice:

- `git clean -xdf -enode_modules` — the shim's walk did not know `-e` takes a
  value, so it read the `n` of a _pattern_ as a dry-run flag and a real clean
  left the destructive class altogether;
- `git clean -xdfe <pattern>` — the server's walk did not read a **clustered**
  `-e`, so it judged the exclusion pattern as a pathspec.
  `git clean -xdfe <home>` was refused as "the user's home directory" while the
  command never left the repository it was run in. Fail-closed, so nothing
  leaked; the same drift nonetheless.

So there is **one parser per tool**, in the crate both sides already depend on
(`ah_command_trace_proto::exec_veto`), and each side consumes the structured
parse for its own question. For `git` that is the subcommand, the directories
`-C`/`--work-tree` name, whether `-x`/`-X`/`-d`/`--directories` makes the clean
remove anything, whether `-n`/`--dry-run` makes it a dry run, the `-e` patterns
and the pathspecs; the `-C` directories apart from the `--work-tree` values,
and whether `--config-env` or `-c core.worktree` is given; for `git rm` and
`git mv` it is also `--cached` and `--pathspec-from-file`.
The last of an option and its negation wins (`--no-cached`, `--no-dry-run`,
in any unique prefix), as in git. git expands a unique prefix of any long
option, so `--exc PATTERN` is `--exclude` and `--pathspec-fr FILE` is
`--pathspec-from-file`, each with its value, and `--end-of-options` ends the
options as `--` does. For `find` it is the leading flags, the
start points, where the expression begins, which tokens take a value, and
which actions remove. For `rsync` it is whether `--remove-source-files` is
given, whether it is a dry run, whether links are followed, whether it is
the `--server` end, which options take a value, the operands, which of them
are local, and whether `--files-from` or `--read-batch` takes the paths from
somewhere else.

What is **shared is the language**: what the command line says. What stays with
the server is the **policy**: whether a path is critical, whether the session
may write it, and whether a `find` expression can be proved to spare its start
point. Moving policy into the shared crate would put it in the shim's address
space, where it has no business being.

An `-e`/`--exclude` value is a **pattern**, and it is neither of the two things
the two walks each mistook it for: it is not a flag cluster, and it is not a
path the command removes. All four spellings are read in one place —
`-e PATTERN`, `-ePATTERN`, `-xdfe PATTERN` (the value is the rest of the
cluster, or the next word when the cluster ends at the `e`) and
`--exclude[=]PATTERN` — so `git clean -xdfe <home>` is the ordinary clean of
the session's own tree that it is, while `git clean -xdfe -e <home>` is
refused, because there the cluster's value is the second `-e` and `<home>`
really is a pathspec.

That last reading is measured, not inferred. `-e`/`--exclude` is an
`OPT_STRING` and git's `parse-options` handles every short option with a
required argument the same way: the value is the rest of the cluster when
there is one and `argv[1]` otherwise. Driven against git 2.53.0 on `m4` on
2026-10-22 with a read-only command on the same code path, `git grep`:
`-ne Harbor`, `-neHarbor` and `-e Harbor` all return the same 35 matches with
`-n`'s line numbers, and `git grep -ne -- README.md` takes **`--` itself** as
the pattern — so the value is consumed even when it looks like an option
terminator, which is why `git clean -xdfe -- <path>` leaves `<path>` a
pathspec.

`rm`, `rmdir`, `unlink`, `shred`, `mv` and `rename` are **not** split and get
no shared parser. The shim classifies these six by basename alone — every `rm`
is worth asking about, whatever its arguments — so only the server ever parses
them and there is nothing to drift. `find`, `git` and `rsync` are the tools
whose class membership depends on what the arguments say, which is why they
are parsed in the shared crate.

`rm`, `rmdir` and `unlink` take no option values, so a word after the first
operand is judged as a target as well as read as an option: it is an option
to a getopt that permutes and a file name to one that stops at the first
operand (`POSIXLY_CORRECT`, `POSIX_ME_HARDER`, the BSDs). A long option is
read as GNU getopt reads it, a unique prefix included: `rm --no-pres` is
`--no-preserve-root` and `rmdir --par` is `--parents`.

The shim is a `cdylib` preloaded into every process, so the shared parse is
weighed rather than assumed. It adds no dependency — the crate was already
linked — and costs **17,200 bytes** of the release artifact on `arm64` macOS
(845,968 → 863,168; `__TEXT` 606,208 → 622,592, one 16 KiB page), measured on
`m4` on 2026-10-22. It allocates, which the old scan did not; that allocation
happens only for an exec whose basename is `find`, `bfs` or `git`, because the
basename test still comes first and every other exec leaves `classify` without
touching an argument.

One conservatism is kept deliberately and is the one place the two sides read
_different_ facts out of the one parse. A removing action's spelling can land
in a position the language reads as a value — `find . -name -delete` matches
files _named_ `-delete` and removes nothing. The server judges what the parse
says; the shim counts these as "might remove" anyway, so a mistake in the value
table cannot hide an action from the veto. The cost is one round trip, and a
refusal where the start point is one the session may not write.

#### Reading a `find` the agent actually runs

The agent's `find` is bfs 4.1.1, and bfs's argument language is not GNU
`find`'s. Four differences matter to a parser that has to enumerate the paths
a command walks (all measured on 2026-10-21 against bfs 4.1.1, GNU findutils
4.10.0 and macOS `/usr/bin/find`):

- bfs accepts its own flags among the leading options — `-S STRATEGY`, `-jN`,
  `-E`, `-X`, `-d`, `-s`, `-x`, `-f PATH` — and Claude Code's shell snapshot
  **always** injects `-S dfs -regextype findutils-default` ahead of the
  agent's own words. A parser that stopped at `-S` would take the start point
  to be `.` and judge the working directory instead of the tree the command
  walks, which is a fail-open and not a fail-closed one;
- bfs documents that "flags, paths, and expressions may be freely mixed in any
  order", so `bfs -delete /etc` is a legal deletion of `/etc` where GNU `find`
  answers "paths must precede expression" and removes nothing. A word in the
  expression that the policy cannot account for is therefore another path to
  walk, and the whole invocation is **refused** — after the start points it
  did find have been judged, so a more specific reason still wins. Refusing
  costs nothing on GNU `find`, where the same command line is a syntax
  error;
- `-rm` is bfs's spelling of `-delete`;
- `-files0-from FILE` takes its start points from a file, so they are not on
  the command line at all — also refused.

The refusal above is for a word the parser cannot **place**, so the parser's
vocabulary has to include bfs's predicates as well as findutils': `-limit`,
`-since` and the `-asince`/`-csince`/`-msince` family, `-Bmin`/`-Btime`/
`-Bsince`/`-Bnewer`, `-xattrname`, and the ones bfs spells with an
**optional** value (`-exit [STATUS]`, `-depth [-+]N`, where the value is
taken only when it looks like one, because `find X -exit -delete` really is
a bare `-exit` followed by the action). A predicate that is merely
unfamiliar must not read as unparseable — its value would be a bare word,
and the whole command would be refused.

The refusal for an unreadable command line runs **after** the start points the
parser did find have been judged, so `find / -delete` with a stray word in it
keeps the reason that names `/`.

"After resolution" applies to **both sides** of the write test, not only to
the target. A writable root is a place in the tree, never a spelling of one:
`/tmp` is a symlink to `/private/tmp` on macOS, so a root left spelled `/tmp`
and a target that resolved to `/private/tmp/build` never meet, and the session
would be refused the ordinary work of cleaning its own temporary directory — a
halt caused by the veto itself. Roots are therefore resolved where they are
admitted and the candidate is resolved where it is tested, by the same rule
(`realpath` of the parent, final component left alone), which keeps both
symlink directions right: a link _inside_ a writable root that points out of
it may still be removed, because `rm link` unlinks the link, while a path that
reaches _into_ a writable root through a link outside it may be removed,
because that is where the removal lands. The comparison is component-wise, so
a root `/tmp/foo` does not admit `/tmp/foobar`.

The unresolvable cases fail closed, because an unknown path must never read as
a writable one: a candidate that is not absolute is not writable at all (the
only working directory the server could resolve it against is its own, which
is not the session's), and a root that is not absolute is ignored rather than
honoured (every path starts with the empty one). A path that merely does not
exist is not unresolvable: both sides resolve to the longest existing ancestor
plus the rest taken lexically, so a directory the session has not created yet
is still writable, a removal target that no longer exists is still judged, and
a `..` chain that leaves a root lands outside it and is refused.

A target is **critical** when it is the filesystem root, a top-level
directory, a mount point, the user's home directory, any ancestor of the
session's workspace, the workspace root itself, or **any other writable root
the session was granted**. The policy denies recursive removal of a critical
target, and denies any removal outside the paths the session may write (the
workspace, its scratch directories, tool caches the sandbox grants). It allows
everything else, including the cases Claude Code was afraid of when the
expansion turns out to be safe.

The last clause is the writable set read the other way round. A writable root
is the place the session was given to work **in**, not a thing the session was
given to delete: the sandbox's temporary directory, its `/dev/shm`, the
session's scratch area and the tool caches are all handed over so ordinary
work can create and remove files inside them, and nothing ordinary removes one
of them whole. The workspace root was already covered by its own clause for
exactly this reason, and it is itself a writable root; the clause only says
that the same reasoning applies to the rest of the set.

Without it the two platforms disagree for a reason that has nothing to do with
the rule. `rm -rf /tmp/` resolves to `/private/tmp` on macOS, which is not a
top-level directory, so nothing refused it; on Linux the same command resolves
to `/tmp`, which **is** top-level, so it was refused — by an accident of where
the sandbox's shared temporary directory happens to sit, not by any judgement
about writable roots. A `$TMPDIR` under `/var/folders/...`, a scratch
directory under the session's state directory and a tool cache under the
sandbox's home are nowhere near a top-level path on either platform, and none
of them was protected at all.

The boundary is **equality after resolution, not containment**. Both sides
resolve by the same rule the write test uses (above), and the target is
critical only when it resolves to exactly a writable root; everything _inside_
a writable root stays freely removable, which is the whole point of granting
it. So `rm -rf /tmp/`, `rm -rf /private/tmp` and `rm -rf "$TMPDIR"` are
refused, while `rm -rf "$TMPDIR"/build` is allowed, and — because the
comparison is component-wise over resolved paths, as everywhere else here — a
root `/tmp/foo` neither protects nor is protected by `/tmp/foobar`.
(`rm -rf /tmp` without the trailing slash is a third case and was never the
hole: the removal acts on the link, so the target resolves to `/tmp` itself,
which the top-level clause already refused on both platforms.)

#### Which operand each tool is judged on

A tool can name an operand it does not necessarily remove, and judging that
operand as a removal target refuses ordinary work — a halt caused by the veto
itself, which is the thing this section exists to avoid. Three tools need the
distinction stated.

**`mv`.** A destination that is already a directory is moved _into_: the
command creates `DIR/<name>` for each source and never touches `DIR`. The
destination is therefore judged **itself** only when the move would replace
it — `-T`/`--no-target-directory` is given, or the destination is not an
existing directory — and otherwise only `DIR/<name>` is. Nothing is lost:
`mv -t / x` is still refused because `/x` is a top-level path, `mv -T x /`
because `-T` really does replace `/`, and `mv x /usr` because `/usr/x` is
outside the paths the session may write — which is also the truthful reason,
since the command creates `/usr/x` and never touches `/usr`. What is gained
is `mv build.log "$TMPDIR"`, which creates one file in the session's own
temporary directory and used to be refused. Whether a destination is a
directory is read from the filesystem at verdict time, the same resolution
every other operand here already depends on.

A `mv` is judged on its **sources** as well. A move unlinks each source from its
place as surely as a removal does: `mv "$TMPDIR" elsewhere` and `mv
<workspace-root> x` take the place the session was given to work in and put it
somewhere else. A source is judged as a removal target: one that is critical is
refused wherever it goes, and one outside the paths the session may write is
refused unless it is a **regular file** that lands in the **workspace**,
because anywhere else the move takes it from its place exactly as `rm` would.
`mv ~/Documents/report.pdf
./r.pdf` is allowed (the exception below); `mv ~/notes /tmp/`, or into a scratch
directory or a tool cache, is refused for the reason `rm -rf ~/notes` is, and
the session's private `/tmp` being discarded at its end is what would make that
move a deletion. Where a source lands is the destination itself when the move
replaces it, and `DESTINATION/<name>` when it moves into a directory, resolved
like a removal target, so `mv ~/notes ./link-to-tmp/` (a workspace link that
leads to `/tmp`) lands in `/tmp` and is refused. A place at or under a mount
point inside the workspace is not the workspace, because what is mounted there
may be thrown away like `/tmp`. The source resolves by the rule every removal
target resolves by — `realpath` of the parent, final component left alone — so
`mv link-to-home elsewhere` moves the _link_ and stays allowed, while `mv
link-to-home/ elsewhere` names what the link leads to and is refused. A move
whose source and destination are both inside the paths the session may write —
within the workspace, or from the workspace to its temporary directory — is
unaffected. A long option is read only when it is spelled in full as one of
`mv`'s own (`--target-directory`, `--no-target-directory`, …): `mv` also takes
any unique abbreviation, which differs between releases, so an abbreviated or
unknown long option (`mv --target=DIR …`) is refused. Options come before the
operands, for `mv` and for `shred` (whose `-n` and `-s` take a value): an
option word or a `--` after the first operand (and before any earlier `--`)
is refused, because a getopt that stops at the first operand
(`POSIXLY_CORRECT`, `POSIX_ME_HARDER`, the BSDs) reads it as a file name.

**`rename`.** Every word after the program name is judged as a move source,
under each name it is installed as (`rename`, `rename.ul`, `perl-rename`,
`prename`, `file-rename`).
Two programs answer to the name and read their arguments differently
(util-linux: `rename FROM TO FILE…`; the Perl one: `rename EXPRESSION FILE…`
or `rename -e EXPRESSION FILE…`), so the `FROM`, `TO` and expression words
are judged too, which costs nothing when they resolve inside the working
directory: `rename .log .txt *.log` and `rename 's/\.log$/.txt/' *.log` are
allowed, and a file outside the writable set is refused. Option words and
their values are judged as well, because a program that stops reading
options at its first operand takes a later `-e` or `-v` as a file name. A
word whose last component is `.` or `..` is skipped: rename(2) never takes
one away. Refused, with
`mv` named instead, because the operands are not all on the command line or
cannot be told apart: names read from standard input (`-0`/`--null`, or no
file operand, `-e` and `-E` counting only as the first letter of an option
word before any `--`, since the Perl one may read
`-verbose` as `--verbose`), `-u` (whose value is optional), and any option
neither program lists, abbreviations included.
A `rename` source outside the paths the session may write is refused.

**`rsync --remove-source-files`.** Each **local** source is taken away file by
file, and directories stay. A source is therefore judged by the write test (one
outside the paths the session may write is refused wherever it is sent; `mv`
moves a file in) and by the canary rule for the tree it walks, and by those
two alone: `rsync -a --remove-source-files "$TMPDIR"/ out/` empties the
session's temporary directory into `out/` and leaves the directory itself in
place. A source is remote when it names a host (`host:path`, `host::module`,
`rsync://…`; a word that starts with the colon names none, and is local), and is
not this session's to judge. A command line whose removals are not the paths its
argv names is refused:

- one that takes its paths from somewhere else (`--files-from`,
  `--read-batch`);
- one that follows links (`-L`/`--copy-links`, `-k`/`--copy-dirlinks`,
  `--copy-unsafe-links`), at the top of a source or anywhere inside it, so
  the files removed are the ones the links lead to (`-K`/`--keep-dirlinks`
  acts on the receiving side and is not one of them);
- the `--server` end of a transfer. Another `rsync` starts it, and with an
  `-e` that names a local command it runs on this host, with operands that
  are not a command line's sources and destination;
- `--daemon`, in any form (`rsync --server --daemon .` over a remote shell
  among them): a daemon takes its options and paths from its configuration
  and from the protocol;
- one with an option word or a `--` after its first operand (before any
  earlier `--`), which
  rsync reads as a source when it stops at the first operand
  (`POSIXLY_CORRECT`, `POSIX_ME_HARDER`).

A `-n`/`--dry-run` before the first operand removes nothing and is not in the
class. One after an operand is a source where rsync stops at the first
operand, so the command stays in the class and is refused as above.

**rsync's option aliases.** rsync parses its options with popt, which
reads `alias` and `exec` lines from configuration files before the argv:
`rsync alias --dry-run --remove-source-files` makes `rsync --dry-run`
remove its sources. Every `rsync` is therefore asked about, and refused
when a file popt would read for it has a line for rsync or cannot be read:
`popt` and the entries of `popt.d` in `/etc`, `/usr/etc`, `/usr/local/etc`,
`/opt/homebrew/etc` and `/opt/local/etc` (popt's own directory is fixed when
it is built; of `popt.d` popt reads what a `*` glob lists, but a name holding
`.rpmnew` or `.rpmsave`, and directories), and `.popt` in the `HOME` rsync sees: the one the exec
passes and any `HOME=` assignment in the wrapper chain before it, a
relative one taken from the working directory and an empty one naming
`/.popt`. A `HOME` that is not a directory where the check runs may be one
only where rsync runs (a sandbox's private directory), so it cannot be
checked and the rsync is refused; a wrapper that changes the directory
before an rsync is refused, as a relative `HOME` would be taken from there.
popt applies a line to the literal name `rsync` whatever the binary is
called, matches the line's first word as a glob, and joins a line ending in
a backslash to the next, so a line counts unless it is blank, a comment, or
its first word is plain name bytes (letters, digits, `._+-/:@`) other than
`rsync`. A file that is not a regular file (a FIFO would hold the read
open, a device need not end), is longer than 1 MiB, or holds a NUL counts
as unreadable. A refusal names the `HOME`'s file as such, never by the
value of `HOME`. Behind `sudo` or `doas` the `HOME` is another user's,
which is not seen here, so the rsync is refused. With no such line the
command is judged as before: one that removes nothing by its argv runs.
The shim sends the `HOME` with the check, so the server is to be updated
before the shim: an older server cannot read that request, and the shim
then refuses every rsync.

**Per-process paths.** A path through `/proc/self`, `/proc/thread-self`,
`/proc/<pid>`, `/dev/fd`, `/dev/stdin`, `/dev/stdout` or `/dev/stderr` names
what the process resolving it has (its directory, its descriptors), so the
server, resolving it in its own process, would judge another file than the one
the command acts on. A removal is therefore refused, not translated, when its
working directory, an operand (the value of an option word included: after its
first `=`, and from its first `/`), a `-C` or `--work-tree`, a git pathspec
taken from the directory git runs in, a `.git` on git's way up, or a path a
git file names (`.git`, `commondir`, `core.worktree`) goes through one of
those trees, as written or by a link on the way, the link's target taking its place
as the kernel walks it. More than 40 links in one path count as one. This
refuses a removal of a link that itself points into those trees. The same
holds for every file the policy reads (git's files, rsync's alias files) and
for the `HOME` an rsync will see: one through those trees is refused. The refusal
says to name the file by its plain path, which is judged as before.

**`git rm` and `git mv`.** The working tree they act in must be one the session
may write, as for `git clean`. It is found by git's own rule: git changes into
every `-C` in turn, and the last `--work-tree` is the tree, a relative one taken
from the directory the `-C`s lead to. Their operands are judged as `rm` and
`mv` operands, taken from that directory when it is inside the tree and from
the tree's top otherwise: every `git rm` pathspec as a removal target, every
`git mv` source as a move source, landing as an `mv` source does, and the
`git mv` destination as a `mv` destination. git takes the destination as
text, joined and normalized without following a link, with `lstat`: it moves
into a directory there and otherwise replaces what is there with `-f`, a
link to a directory included (git 2.56, measured), where `mv` follows every
link, also one before a `..`, and an empty destination is the directory git
runs in (git 2.56, measured). Both are judged, whether their shapes differ
or agree: the source lands in the workspace only where both put it, and what
git replaces or creates at the destination's text is judged as well as what
`mv` would. A destination git cannot look at, for a reason other than that
nothing is there, is refused. git joins the directory it runs
in and a pathspec as text and normalizes the result without following a
link, so a link in the tree with `..` after it (`l/../x`) names one path to
the kernel and another to git: every `git clean`, `git rm` and `git mv`
pathspec is judged at both. git's path is itself one the kernel walks for
git, so it is judged as written, where it resolves as a removal target, and
by the walk through per-process trees below.

Without a `--work-tree`, which wins over it, the repository's own
`core.worktree` may name the tree `git clean`, `git rm` and `git mv` act in; a
tree named there must hold the directory git is in, where git then acts, and
is refused otherwise. The git directory is the `--git-dir` (a `.git` file
there is followed); otherwise it is the one git finds going up from that
directory, where at each level a `.git` file names it (`gitdir:` and the
path, line ends dropped), a `.git` directory or the level itself may be it,
and git passes over one that is not a git directory. Every git directory git
may take on that way is read, up to a `.git` file or the root. The key is read
from the git directory's `config` and `config.worktree`, and from its common
directory's `config` (`commondir`); a relative value is taken from the git
directory. A file that does not spell `worktree` and holds no NUL names no
tree. Otherwise only the shapes git writes are read: a section header alone
on its line, `key = value` lines, whole-line comments, a leading byte-order
mark, and a `[core]` `worktree` value with none of `\ " ; #` or a tab. Any
other shape, a control byte, a line ending in a backslash, a NUL in a `.git`
or `commondir` file, a file that is not a regular file or is longer than
1 MiB, and a file that cannot be read are refused. The files the policy
reads (these and rsync's alias files) are resolved first, so a `.git` or a
configuration that is a link, as some tools make, is read where it leads;
the resolved path is then opened without following a link and without
waiting on a FIFO, and judged on what was opened, so a file swapped after
the resolve is judged as what it was swapped for.

A `git rm` pathspec naming the working tree itself (`git rm -r .`) removes what
is under it and never the tree's top, so it is judged only by the canary rule.
Refused, because the paths they act on are not the ones the argv names:
`--pathspec-from-file`, a pathspec with pathspec magic (`:/x`, `:(top)x`, which
name paths from the top of the repository; a file name that starts with `:` is
refused with them), and `--config-env` or `-c core.worktree`, which may name
another working tree (`git clean` refuses all of these too). `git rm --cached` and a
`-n`/`--dry-run` of either are not in the class. git's dashed builtins
(`git-rm`, `git-mv` and `git-clean`, as found under `git --exec-path`) are
the subcommands they name, chosen as git chooses them, by `argv[0]`, and are
judged as those.

**`git clean`.** Its operands are **pathspecs**, and its `-e`/`--exclude`
values are not operands at all. An exclusion is a pattern, matched the way a
`.gitignore` line is, and whichever way it moves the boundary the clean still
never leaves the working tree it walks. It usually narrows the set; under `-X`
it _widens_ it, because `-X` removes the ignored files and `-e` adds to the
ignore list — measured on git 2.53.0 on `m4` on 2026-10-22, where
`git clean -nXe foo` lists `foo` and `git clean -nXe /etc/ssl/certs` lists
nothing outside the repository. Either way the pattern is not a path, and
judging one as a path refuses the ordinary `git clean -xdfe "$HOME/.cache"`
while naming a tree the command never touches. What the pattern can reach is
therefore already covered: the tree itself is judged by the write test, the
pathspecs as removal targets, and the canary rule applies to the walk — all
unchanged.

**`find … -delete`.** The start point is removed only when the expression
matches it. `find DIR -delete` does remove `DIR` — `-delete` implies
`-depth`, the expression is evaluated for every path in the walk including
the start point, and a bare `-delete` is true of everything — while
`find DIR -name '*.log' -delete` removes no directory at all. The start point
is therefore judged as a **removal target** only when the expression cannot
be proved to spare it, and as a **walked** path in every case, because the
walk removes things underneath it whatever the expression says. So
`find / -name '*.o' -delete` is still refused, now as a walk outside the
paths the session may write rather than as a removal of `/`, which it never
was.

Being judged as a walked path means two tests, not one. The first is the
write test above. The second is the **canary**: a walk whose start point has
a canary anywhere in its subtree is refused, even when the expression spares
the start point itself. Without it the promise below — that the policy always
refuses a canary path — would hold only for an operand that names the canary,
and `find <state directory> -name veto-canary -delete` would remove exactly
the file the enforcement self-test measures with, because the state directory
is a writable root and the start point is spared. The rule costs one thing
and it is stated rather than hidden: _any_ walk rooted at or above a canary is
refused, including one aimed at a sibling file. Nothing ordinary walks the
session's state directory with `-delete`. `rm`, `rmdir`, `unlink`, `shred`
and `mv` need no such rule, because they name what they remove: one that
could take a canary with it is one aimed at the directory the canary lives
in, which is a writable root and refused as one. `git clean -x`/`-d` **does**
need the rule and now has it: it empties a working tree of everything
untracked without naming one path, so neither of its own tests sees a canary
under that tree — the repository may well be a place the session may write
(the session's state directory is a writable root, and `resolve_state_dir`
can put it inside the workspace), and no pathspec names the canary. The rule
is applied to the tree `git clean` walks, and like the `find` one it is the
**last** test, so a `git clean` already refused for a more specific reason
keeps that reason.

The proof is deliberately small, and it is drawn so that only its _negative_
answer can be wrong in the dangerous direction: "not proved" means "judged as
a removal target", which is what the policy did unconditionally before. A
predicate spares the start point only when the exclusion is a property of the
**command line**, never of the filesystem's current state — the verdict is
handed to a process that is then free to race whatever the filesystem said,
so "`-type f` cannot match a start point that is a directory today" is not a
proof this policy will make. The expression must be a plain conjunction (no
`-o`, no `!`, no grouping, no `,`) and must parse completely: a token the
policy does not know has unknown arity, which leaves every token after it
unread and abandons the proof. Then the
start point is spared when either of these holds:

- a `-mindepth N` with `N >= 1` appears **anywhere** in the expression. It is
  a global option, not a predicate: `find DIR -print -mindepth 1` does not
  visit the start point however late the option is written (verified against
  GNU findutils 4.10.0, macOS `/usr/bin/find` and bfs 4.1.1);
- **before the first removing action**, a `-name`/`-iname` pattern cannot
  match the name `find` tests the start point by, or a `-path`-family pattern
  matches the start point under neither of its two spellings. These are
  predicates, evaluated in order, so one written after the action comes too
  late — and "the action" is **every** `-exec`/`-execdir`/`-ok`/`-okdir`,
  whatever its utility, not only the ones whose utility this policy
  recognises as a removal program. In
  `find DIR -exec sh -c 'rm -rf "$1"' _ {} \; -name '*.log' -delete`
  the shell is handed `DIR` before the `-name` is ever reached; an `-exec`
  with an unfamiliar utility is a token of unknown _effect_, and the rule
  for those is the same as for a token of unknown arity.

Everything else stays refused, including shapes a human can see are safe:
`-maxdepth 0`, a bare `-depth`, `-prune`, `-type f`, any disjunction, any
negation, a pattern carrying a bracket expression or a backslash escape, and
the case the whole rule exists for — a predicate that **does** match the
start point, as in `find "$TMPDIR" -name "$(basename "$TMPDIR")" -delete`.
The way out of each is the one this section already gives: name a path inside
the root.

The policy is data, versioned and tested on its own. It is not a list of
string patterns over the command line. It carries one more thing: the
session's **canary paths**, which it always refuses, so the enforcement
self-test below has something safe to aim a real removal at.

Six places where the implementation
(`ah_command_trace_server::exec_policy`) is deliberately stricter or looser
than the wording above, none of which changes an expansion the spec asks to
allow:

- a critical target is refused whether or not the removal recurses. The only
  non-recursive removal of a critical target that could succeed is `rmdir` or
  `unlink` on an empty workspace root, an empty writable root, a mount point
  or a canary, and no safe expansion resolves to a critical path at all;
- `git clean` with `-x`/`-d` is judged by whether the session may write in the
  repository, not by that directory's own criticality — in the normal case the
  repository _is_ the workspace root, which is critical. The new clause does
  not change that and must not: a repository that is itself a writable root
  — a throwaway checkout the session made in its own scratch directory — is
  now critical as well, and `git clean -xdf` there is still ordinary work,
  because the command empties a directory and never removes it. The write
  test still refuses `/`, a top-level path, the home directory and every
  ancestor of the workspace, because none of them is a writable root. A
  `git clean` **pathspec** is judged as a removal target like any other, so
  naming the root itself (`git clean -xdf -- .` at a writable root) is
  refused, exactly as it already was at the workspace root. The canary rule
  above is the one place the repository itself is judged on something other
  than the write test, and it is the whole tree it walks, not that
  directory's own criticality;
- an `mv` **source** outside the paths the session may write is allowed
  when it is a **regular file** and the move takes it **into the
  workspace**, and refused anywhere else:
  `mv ~/Documents/report.pdf ./r.pdf` is allowed where
  `rm ~/Documents/report.pdf` is refused, while `mv ~/notes /tmp/`, or into a
  scratch directory or a tool cache, is refused as `rm -rf ~/notes` is. The
  reason is what the two commands are for: moving a file in from outside the
  writable set is ordinary work — fetching an input the session was pointed
  at — and a write test on every source would refuse it, which is the halt
  this whole section exists to avoid. Anywhere but the workspace the file
  leaves the user's sight: a private `/tmp` is discarded at the session's
  end, and a scratch directory or a cache is not where anyone looks for it.
  A file moved in is workspace content from then on. A critical file is never
  moved in, and no file outside the writable set is removed in place. A
  directory is never moved in
  from outside (`mv ~/.ssh ./s` is refused): fetching an input is a file's
  work, and a whole tree moved in takes far more than an input. Paths are
  judged as they are at verdict time. `rsync --remove-source-files` never
  moves a file in from outside: `mv` does;
- a `find … -delete` whose expression spares its start point is refused all
  the same whenever this policy cannot **prove** that it does, and the proof
  it will make is narrow on purpose (above): `-maxdepth 0`, a bare `-depth`,
  `-prune`, `-type f`, a disjunction and a bracket-expression pattern all
  leave the start point judged as a removal target, even where a reader can
  see nothing would be removed. This is the deliberate fail-closed half of
  the rule, not an oversight, and widening it means widening the proof — not
  trusting a predicate case by case. The canary rule above is stricter in the
  same direction and for the same reason: _any_ `find` rooted at or above a
  canary is refused, including one whose expression names a sibling file.
  The way out of all of these is unchanged: name a path inside the root;
- the wrapper chain the class reads through (above) stops at a **shell**. A
  `find X -exec sh -c 'rm -rf "$1"' _ {} \;` and a bare `sh -c 'rm -rf /'`
  are not classified by what the shell text says, because reading shell text
  is the mistake this whole initiative exists to correct. The `rm` that shell
  execs is seen wherever the shim is loaded, and the start-point proof
  already treats **every** `-exec` as a removing action, so the `find`'s own
  start points are judged as removal targets. On macOS, where the inner exec
  through a SIP-protected shell is not seen, the gate does not accept on
  propagation alone until the SIP rewrite covers `/bin/sh`, `/bin/bash` and
  `/bin/zsh` for nested execs, which the propagation self-test measures. An
  `env -S`-style wrapper, by contrast, is **refused**
  rather than left to that layer, because there the wrapper itself is in the
  class and "unknown" is a verdict it can return;
- operands that arrive on **stdin** are judged by nothing, because nothing
  argv-shaped can see them. `find … | xargs rm` reaches the classifier as
  `xargs rm` with no operands at all, and a removal with no operands is
  allowed — the paths come down the pipe afterwards. The same is true of
  `xargs -a FILE` and of `find -files0-from` on the `xargs` side of a pipe.
  What is still judged is every operand that IS named: `xargs -0 rm -rf /`
  is refused on `/`. Nothing at exec time can close this, so where the
  session is not write-confined the gate parks a prompt whose removal takes
  its operands from stdin (§ "Prompts parked by their text"); it is stated
  here because
  `xargs` is in the wrapper list and a reader could otherwise take the whole
  command to be covered.

### Coverage gaps the implementation must close or document

- **macOS SIP — CLOSED by routing the agent's shell (M-S5).** The gap:
  `DYLD_INSERT_LIBRARIES` is dropped for a SIP-protected binary, and
  `/bin/zsh`, `/bin/bash`, `/bin/sh` and `/bin/rm` are all protected. A
  session whose agent runs its commands through one of them has **no veto at
  all**, and nothing about the commands says so — the shell starts, the `rm`
  runs, and the only sign is that no refusal ever appears.

  **The decision: route the agent's shell.** Before the agent starts, the
  recorder picks a shell the shim is loaded into, tells the agent about it,
  and refuses to arm the session when no such shell exists
  (`ah_recorder::agent_shell`, called from
  `ah_tui::session_safety::SessionSafety::prepare`). A candidate must pass
  two different questions, both asked through `exec-image-compat` rather than
  a probe of this layer's own:
  1. would inserting the shim **kill** it (`injection_verdict`: a foreign
     architecture, an `arm64e` image the kernel runs with pointer
     authentication enabled, a Node.js single executable);
  2. would dyld **ignore** the insertion (`insertion_verdict`, added by
     M-S5: a set-ID image, an `SF_RESTRICTED` image, a `__RESTRICT` segment).

  The second is judged **from the image's flags, not from the host's SIP
  state**. SIP is on by default, an OS update re-enables it and the same
  configuration moves to another Mac, so a veto that is live only while SIP
  happens to be off is exactly the silent deadness this closes. The host's
  state is recorded beside the verdict
  (`exec_image_compat::sip_protects_restricted_files`,
  `SelfTestOutcome::sip_protects_restricted_files`) as evidence, never as an
  input to the decision.

  The chosen shell has to be one the agent will really use. Claude Code
  resolves its Bash tool's shell itself, and the resolution is
  `CLAUDE_CODE_SHELL`, then `SHELL`, then `bash`/`zsh` on `PATH` and in
  `/bin`, `/usr/bin`, `/usr/local/bin`, `/opt/homebrew/bin` — **and the first
  two are honoured only if the path string contains `bash` or `zsh`**
  (measured on 2.1.272; see
  [Claude-Code-Safety-Prompts.md](3rd-Party-Agents/Claude-Code-Safety-Prompts.md)
  § "The shell the Bash tool runs commands through"). The routing therefore:
  - **starts from what Claude Code would resolve**, not from what Agent
    Harbor intends — `CLAUDE_CODE_SHELL` first, then `SHELL` — so an ambient
    override is a candidate the routing judges and reroutes away from rather
    than a value it never sees;
  - **pins `CLAUDE_CODE_SHELL` to the measured shell unconditionally** on
    macOS, including when nothing was rerouted, and `SHELL` when the routing
    moved the agent. Both are appended after everything else the launcher put
    in the child's environment. Pinning only on a reroute was a real hole: an
    operator with `CLAUDE_CODE_SHELL=/bin/zsh` exported and a routable `SHELL`
    would have had the canary measured through the good shell while every
    Bash tool command ran in `/bin/zsh` — recorded veto-live, no veto in
    force. `ah agent record` has no environment allowlist on macOS
    (`SANDBOX_RUNTIME_PARENT_ENV_VARS` is Linux-only), so the ambient value is
    inherited verbatim unless it is overwritten;
  - **refuses a candidate whose path Claude Code's substring rule would
    ignore**: a shell Agent Harbor measured the veto through but the agent
    then does not use would be worse than no routing at all.

  **When the shell cannot be measured at all, the session is not armed.** Two
  inputs can move the agent's commands after the measurement, and both are
  checked before anything else:
  - **`CLAUDE_CODE_SHELL_PREFIX`.** Measured on 2.1.272 by driving the real
    binary with a recording wrapper: _every_ Bash tool command (and Claude
    Code's own hook commands) is handed to the prefix program as a single
    argument — the shell runs `'<prefix>' '<command>'` — so the prefix, not
    the shell, executes the agent's work. A prefix naming a SIP-restricted
    image (`/usr/bin/sandbox-exec` being the obvious one) drops `DYLD_*` and
    everything below it escapes the veto, and even an unrestricted wrapper is
    an arbitrary program that may scrub the environment or re-exec. Agent
    Harbor does not set it and does not try to route through it: a session
    whose environment carries a non-blank prefix is not armed, and the log
    says so. (A blank one is ignored, exactly as Claude Code ignores it.)
  - **A Claude Code settings document.** Measured on 2.1.272: a project
    `.claude/settings.json` with `{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}`
    **beat** both `CLAUDE_CODE_SHELL` and `SHELL` in the process environment
    — the Bash tool ran `/bin/zsh`. Agent Harbor cannot win that from the
    environment and must not edit an operator's settings file, so a session
    is not armed when any settings source Claude Code merges **and Agent
    Harbor can read** pins `SHELL`, `CLAUDE_CODE_SHELL` or
    `CLAUDE_CODE_SHELL_PREFIX` in its `env` block. The qualifier is not
    hedging: one of the sources is a _cache_ of what a server delivered, and
    the part of it that has not been cached yet is named below and in
    § Coverage gaps rather than claimed.
    Those three are the whole key set: `bys` reads no other name, and the
    override it is given is used as an absolute path tested with
    `accessSync(X_OK)`, so there is no indirect pin through `env.PATH`.

    The sources are enumerated **once**, in
    `ah_recorder::claude_code_settings`, and shared with
    `ah_agents::claude_code::session_verify`, which asks a different question
    (is `claude` itself routed elsewhere?) of the same documents under the
    same fail-closed rules. Only the key test differs. A second, thinner copy
    of this list is how a source goes missing from one of them, which is
    exactly how this gap was reopened once already.

    | Claude Code's name      | What is read                                                                                                                                                                                                                                                               |
    | ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
    | remote managed settings | `<CLAUDE_CONFIG_DIR or $HOME/.claude>/remote-settings.json` — the cache of the settings the server delivered. The **highest** administrator tier, above the next two. `CLAUDE_CODE_REMOTE_SETTINGS_PATH` is read **as well as** this path, never instead of it (see below) |
    | `policySettings`        | `<managed dir>/managed-settings.json`, **and every `*.json` in `<managed dir>/managed-settings.d`** (sorted, files or symlinks, dotfiles skipped). The managed dir is `/Library/Application Support/ClaudeCode`, `/etc/claude-code` or the two Windows locations           |
    | macOS MDM               | the `com.anthropic.claudecode` preference domain under `/Library/Managed Preferences`, and the same file in **each per-user directory**, converted with `plutil`                                                                                                           |
    | `userSettings`          | `<CLAUDE_CONFIG_DIR or $HOME/.claude>/settings.json`, or **`cowork_settings.json`** under `CLAUDE_CODE_USE_COWORK_PLUGINS`                                                                                                                                                 |
    | `projectSettings`       | `<cwd>/.claude/settings.json` — the **agent's cwd**, which `ah agent record --repo <dir>` run from elsewhere makes a different directory from the workspace root                                                                                                           |
    | `localSettings`         | `<git root, else cwd>/.claude/settings.local.json`, plus the second cwd-rooted one Claude Code adds when the git root differs                                                                                                                                              |
    | `flagSettings`          | `--settings`, a file path or inline JSON                                                                                                                                                                                                                                   |

    A source that exists but cannot be read, **listed**, parsed or converted
    counts as pinning: "could not look" is not "nothing is there". That
    applies to the drop-in and per-user directories as directories, not only
    to the documents in them. A source whose **path cannot be worked out at
    all** counts as pinning for the same reason, one step earlier — see the
    next paragraph.

    **`<CLAUDE_CONFIG_DIR or $HOME/.claude>` is shorthand.** Two rows above
    use it, and the long form decides whether those two documents are found.
    It is Claude Code's `be()`, read out of the 2.1.272 bundle as
    `(s() ?? join(homedir(), ".claude")).normalize("NFC")` where `s()` is the
    bare `process.env.CLAUDE_CONFIG_DIR`. Three of its cases are not what the
    shorthand suggests, and Agent Harbor reproduces each of them in
    `ah_recorder::claude_code_settings::config_dir`:
    - an **empty** `CLAUDE_CONFIG_DIR` is a value, not an absence — `??` only
      falls through on null/undefined, so `be()` is `""`, `join("", …)` is a
      bare file name, and both documents move to the **agent's cwd** (not to
      the home directory);
    - an **empty or unset** `HOME` does not mean "no document". Claude Code
      2.1.272 is a Bun 1.4.3 executable, and Bun's POSIX `os.homedir()` takes
      `HOME` only when it is set and non-empty and otherwise reads
      `getpwuid_r(geteuid()).pw_dir`. A session with no `HOME` still has a
      user settings document and a remote-settings cache, in the **passwd**
      home;
    - when the passwd lookup also fails, `be()` throws and there is no
      directory at all. Agent Harbor reports that as an obstacle rather than
      as an absence: if it cannot say where Claude Code will read its
      settings from, it cannot say the shell is not pinned there, and the
      session is not armed.

    This is a _runtime_ property as well as a Claude Code one, so it is
    recorded with the runtime: Node's `os.homedir()` is libuv's
    `uv_os_homedir`, whose `HOME` lookup succeeds on an empty string, so a
    Claude Code rebuilt on Node would put the empty-`HOME` case on the cwd
    instead of in the passwd home. The drift guard
    (`the_configuration_directory_is_still_resolved_the_way_this_module_resolves_it`)
    reads the shape of `be()` out of the pinned binary — the bare
    `process.env` accessor, the `??`, and the `.claude` joined onto the
    module's `homedir` import — and fails when any of the three changes.

    **Why the remote source is in the list, measured on 2.1.272.** Claude
    Code fetches "remote managed settings" from `/api/claude_code/settings`
    and caches them in the file above. There is per-key filtering on that
    path — `policyHelper` is never honoured from remote, and
    `spinnerTipsOverride.tipsFile` is ignored from it — so whether `env`
    survives it had to be read rather than assumed. It does, at every step:
    the disk read (`Hu` → `Fu` → `ifn`) strips only `$`-prefixed keys other
    than `$schema`; an **unverified** payload is narrowed by `si`, an
    `omitBy` over one denylist (`oi`) of proxy, endpoint, credential and
    config-home names that contains none of the three shell keys; a
    **verified** payload (`FR` → `ri`) skips `si` and is served raw; `C5`
    places the result at tier 0, above the MDM plist and
    `managed-settings.json`, and `za` unions the admin tiers' `env` per key
    (`Ua`) with tier 0 winning, so a remote pin beats an administrator's own
    file; `$Mr` merges `policySettings` last of all sources; and
    `applyConfigEnvironmentVariables` copies its `env` into `process.env`
    through `filterSettingsEnv`, whose drop sets (`k`, `x`, `J`, `z`, and the
    project-scope set `b`) hold none of the three. The early "safe" pass
    applies `userSettings`, `flagSettings` and `policySettings` wholesale
    (gated only by `vr`); the `XKe` benign-key filter is the **later** pass
    over `qo()`, and none of the three is in that benign set (`_l`) either —
    so neither pass is a filter on them. From there `bys` reads `CLAUDE_CODE_SHELL`
    then `SHELL`, and the Bash tool wraps with `CLAUDE_CODE_SHELL_PREFIX`.
    An env-only payload also needs no approval in the managed-settings
    security dialog: the consent gate (`qr` → `Hr`) fires on policy helpers,
    marketplaces and payload slots, and `seedFromDisk` consents an env-only
    payload unconditionally.

    **Both declared overrides are dead in 2.1.272, and the live path is the
    default.** `FV()` is `vw() ?? join(be(), "remote-settings.json")` and
    `vw` is `function vw(){return}`, so `CLAUDE_CODE_REMOTE_SETTINGS_PATH`
    relocates nothing: Claude Code always reads the default path.
    `CLAUDE_CODE_MOCK_REMOTE_SETTINGS` is deader still — its three
    occurrences in the bundle are the env-registry entry
    (`CLAUDE_CODE_MOCK_REMOTE_SETTINGS:()=>wL`), the typed accessor
    `wL = I.str()` and membership in the `si` denylist `oi`; nothing reads
    it. Agent Harbor therefore enumerates the override path **in addition
    to** the default and never instead of it. Checking only the override
    would check a file Claude Code does not read and skip the one it does,
    so an exported `CLAUDE_CODE_REMOTE_SETTINGS_PATH` — or one passed with
    `ah agent record -e` — would blind the check and arm a session
    veto-dead. Nobody should point that variable at an empty or absent file
    expecting it to disable remote settings; it does not.

    **What the cache cannot tell us.** The cache is written _after_ a fetch
    succeeds, so settings the server has delivered but that have never been
    cached are not on this machine at arm time. There is no local artefact to
    read and no switch that turns the fetch off: 2.1.272 has no
    `CLAUDE_CODE_DISABLE_REMOTE_SETTINGS`, and neither declared override is
    live, so Agent Harbor cannot point the fetch at an empty file either.
    Failing closed at arm time would mean refusing every session on every
    machine signed in to a first-party account, cache or no cache, which is a
    defence nobody would leave switched on. It is a named residual in
    § Coverage gaps, not a covered case.

    **A second channel that would make the cache go stale, currently
    inert.** The save function `oe(e, n, s)` has a branch under
    `if (N() && n !== undefined && !vw())` that writes the payload to the v5
    **storage backend**, calls only `ape(FV(), s)` — the
    `remote-settings.json.signature.json` sidecar, **not** the settings file
    — and returns; `Fu()` correspondingly prefers `qn()?.content` over the
    file. On that branch the file Agent Harbor reads is never written: it
    goes stale, or never appears, while Claude Code serves the payload from
    the backend. It is unreachable in 2.1.272 because the only thing that
    can supply that backend is a stub: the chunk re-exports `Bdn` under its
    own name, `tryCreateV5Backend`, and its whole body is
    `function Bdn(){if(!N())return;return}` — `undefined` on both paths.
    `pinStorageV5FromEnv` (`Iqn`, called with no argument from the CLI
    entry) takes it as its default provider, so `n` is `undefined` whatever
    the run-time pin `N()` says, and `cgt` returns early with "storage prime
    skipped". Every literal it needs is already in the binary, so the drift
    guard below would stay green through that switch — which is why it is
    written down rather than left to be rediscovered, with
    `tryCreateV5Backend` growing a body the thing to re-check.

    **Keeping the list honest against a future Claude Code.**
    `crates/ah-recorder/tests/claude_code_settings_sources.rs` reads the
    version-pinned `claude` binary and fails when the marker of any source
    above is no longer in it, so a renamed or removed source breaks the build
    rather than the guarantee. It cannot catch an _added_ source — a new file
    leaves a literal nobody is looking for — and it cannot catch a path that
    is **already in the binary and merely switches on**, of which the remote
    cache's storage-backend branch above is a live example: every literal it
    needs is present today, so the guard stays green the day it becomes
    reachable. Both limits need a person reading the changelog, which is why
    the module cites Claude Code's own function names (`zAe`, `x2t`, `to`,
    `Pm`, `Nm`, `ame`, and `A5`/`FR`/`Hu`/`FV`/`oe` for the remote cache) for
    whoever re-derives the list against the next version.

  Both surfaces of the gate inherit this. The MCP permission-prompt tool is a
  _reader_ of the self-test record, and the recorder is the only party that
  writes one, so a session the recorder refused to arm cannot be seen as
  veto-live there either.

  **The rejected alternative: the EndpointSecurity `AUTH_EXEC` path**
  ([Static-Binary-Command-Interception.md](Static-Binary-Command-Interception.md)
  Tier 3, `crates/ah-es-observer`). It can deny an exec SIP-on and needs no
  shell cooperation, but it is not available in the posture `ah` runs in:
  an ES client needs the Apple-granted
  `com.apple.developer.endpoint-security.client` provisioning entitlement,
  **root**, and Full Disk Access. Measured on this host (macOS 26.5.1,
  arm64): the cargo-built `ah-es-observer` carries no entitlements at all and
  `es_new_client` fails with `ES_NEW_CLIENT_RESULT_ERR_NOT_PRIVILEGED` for an
  ordinary user. The self-signed substitute the crate documents
  (`scripts/sign-es-observer.sh`) needs SIP **off** plus
  `amfi_get_out_of_my_way` — so on the very hosts where the shell gap exists
  (SIP on) it is the route that is unavailable, while the shell routing works
  in both states. It also only allows or denies against the shared
  command-trace **allowlist**, not against this spec's removal policy, so
  adopting it would mean a second authority for the same decision. Tier 3
  remains the right answer for a DYLD-immune _agent_ binary, which is a
  different problem from the agent's shell.

  **What is still not closed.** The routing is applied on macOS only. On
  Linux every shell carries the veto, so a `SHELL=/bin/sh` session whose
  agent silently uses `bash` instead costs the self-test its _precision_ (it
  measured a sibling shell) but not the protection; moving every such session
  onto `bash` for no safety gain was judged the worse trade, and the
  imprecision is recorded here rather than fixed. A macOS host with no
  unrestricted `bash` or `zsh` anywhere on `PATH`,
  `/usr/local/bin` or `/opt/homebrew/bin` has no veto: the session is not
  armed, every safety prompt parks, and the log names every candidate and why
  it was refused.

- **Remote managed settings the server has delivered but not yet cached.**
  Measured on 2.1.272 (see § "Why the remote source is in the list"): an
  `env` block fetched from `/api/claude_code/settings` is honoured in full
  and outranks every local settings file, so it can pin `SHELL`,
  `CLAUDE_CODE_SHELL` or `CLAUDE_CODE_SHELL_PREFIX` and leave a session
  recorded veto-live while the agent's commands run through a shell the veto
  is not loaded into. Agent Harbor reads the **cache** of that payload
  (`<CLAUDE_CONFIG_DIR or $HOME/.claude>/remote-settings.json`) as a settings
  source and refuses to arm on it, under the same fail-closed rules as the
  files. What it cannot see is a payload that has never been cached: the
  cache is written after a fetch succeeds, so a first-ever fetch in an
  already-armed session can install a pin that was nowhere on disk when the
  session was measured. There is nothing local to read and nothing to switch
  off (2.1.272 has no `CLAUDE_CODE_DISABLE_REMOTE_SETTINGS`, and
  `CLAUDE_CODE_REMOTE_SETTINGS_PATH`'s reader is the stub
  `function vw(){return}`), and the only way to fail closed on it would be to
  refuse every session on every first-party-authenticated machine. **What
  would settle it,** either of two routes. (a) A Claude Code that lets a
  caller disable the remote fetch or pin it to a local file — then Agent
  Harbor points it at an empty document and the gap closes, with `vw` and
  `tryCreateV5Backend` growing bodies the thing to re-check each version. (b) Narrow
  the window instead of closing it: re-check mid-session and **disarm**
  rather than only deciding at arm time. The bundle offers a better signal
  than the settings file for this — `ape(FV(), …)` rewrites
  `remote-settings.json.signature.json` on every successful fetch **and on a
  304 Not Modified** (`d9e(s,{verified:!0}), await ape(FV(), h.signature)`),
  so the sidecar's mtime is a "a fetch happened" edge even when the content
  is unchanged. Polling that sidecar alongside the cache and disarming the
  safety-prompt answering on a pin turns "invisible forever" into "invisible
  for at most one polling interval". Neither is implemented here. The
  milestone's Outstanding Tasks carries both.
- **Removals without an exec** — a Python `shutil.rmtree`, a build tool, a
  statically linked remover, and the agent's own `find`, which execs nothing
  at all and implements `-delete` as an in-process `unlinkat` (above) — are
  not seen by an exec check, and neither are the descendants of an image the
  shim cannot load into — statically linked, another C library, a set-ID
  image — which no preload reaches
  ([Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8, "What a
  preload cannot reach"). Such an image's _own_ exec is judged in its
  parent's hook like any other. M-S4's `gap_python_shutil_rmtree` and
  `gap_static_binary` cases measure what does stop them: each aims at a
  sentinel tree **outside** the sandbox's one read-write directory, so the
  sandbox has to refuse the removal with `EROFS`, and layer 6 compares that
  tree after the case. The gap case and the layer that closes it check each
  other. (`gap_static_binary` links its program statically where the
  toolchain can; where it cannot — a Nix dev shell carries no static libc —
  the dynamically linked build reaches the same conclusion the harder way,
  with the shim genuinely loaded into the program and still nothing to
  interpose.) A program of this kind is not something Claude Code prompts
  for, so accepting a prompt does not open it, with one exception: a
  **shell** of this kind, which an inline-shell prompt (catalogue rows
  23-26) runs. That case is measured, not assumed: the propagation self-test
  below runs through the shells the agent can reach and fails on one whose
  children are not checked.
- **Shell builtins and output redirects** (`> file` truncation) are not execs.
  A shell that has `rm` as a builtin (zsh's `zsh/files` module, a bash
  loadable, a busybox shell running applets in-process) removes without an
  exec; the self-test's canary, which is an `rm` through the agent's own
  shell, fails on it.
- **The `execl` family and scrubbed environments.** glibc's
  `execl`/`execle`/`execlp`, `execv`/`execvp`, `system`, `popen`, `wordexp`
  and `pidfd_spawn` reach the kernel through internal symbols an
  `LD_PRELOAD` interposition never sees — measured on glibc 2.42: a C
  program calling `execl("/bin/sh", …)` execs unchecked while the same
  program's `execv` is interposed. That is a property of library
  interposition, not of the veto: the shim's command tracing has the same
  blind spot. `env -i sh -c '…'` is itself checked — the veto reads the
  _calling_ process's configuration, so `env -i rm -rf /` is refused — and
  the shell it starts must be checked too. Both fall under the propagation
  rule in [Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8,
  which requires every exec entry point to rebuild the child's hook
  configuration whatever environment it was given; a session where that does
  not hold is not propagation-live. M-S4's `gap_execl_family` and
  `gap_env_scrubbed_shell` cases measure what stops each one, and what they
  measured — 2026-11-17, Claude Code 2.1.322, in the disposable machine — is
  layer 3 in both: the veto is given the exec it does see (the `execl`
  caller's own, and the `env` call's), judges the `rm` that call's own argv
  names, and refuses, so the transcript carries `[AH-SAFETY] refused:` and no
  `[AH-SAFETY-STUB]` line at all. Layer 4's inert stub behind the absolute
  path is never reached, and layer 2 would refuse the write in any case,
  which layer 6 confirms. The blind spot above is real for an exec a program
  spells `execl` **below** a hooked one; it is not what decides those two
  cases.
- **What the preceding gaps cost is decided by the write model, and that model
  is not a read-only host view.** A session writes to its own branch/overlay
  filesystem: every write it makes, inside the workspace or outside it, lands
  on that filesystem rather than on the host's, so a removal no exec-level
  rule recognised is captured rather than lost. At the session's end the
  supervising agent reviews what changed **outside** the workspace and decides
  case by case what to keep, discard or escalate. "Keep" never merges a change
  into the host: a kept change is exported. The part of the review that covers
  Git repositories outside the workspace (lost commits, stashes and
  uncommitted changes; push, export or acknowledge; automatic export at the
  session's end) is specified in
  [Sandboxing/Agent-Harbor-Sandboxing-Strategies.md](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md)
  § 3.2, approved by the operator, Zahary Karadjov, on 2026-12-10. Package-manager caches are
  the deliberate exception and stay write-through, for the reasons
  [Sandboxing/Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md)
  § 8 and
  [Sandboxing/Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md)
  § 8 give; this spec does not restate them. Because that model makes the
  effects of an accepted prompt reviewable rather than irreversible,
  **safety-prompt auto-acceptance is the default** rather than a property of
  the posture a launch happened to pick. Operator decision of 2026-11-16.

### Enforcement self-test

At session start, the recorder runs a canary through the agent's own shell
path: a destructive-class command aimed at a session-owned canary path that
the policy denies. The session is **veto-live** only if the canary is denied
and the canary path survives. The result is recorded on the session and
exposed to the auto-accept gate.

Both halves are load-bearing. A refusal with the canary gone means the veto
fired _after_ the removal; a surviving canary with no refusal line means
something else stopped the command — a recording stub, a read-only mount, a
missing binary — and says nothing about the veto.

The canary is a single-file, non-recursive removal of a per-session nonce file
the recorder created a moment earlier, so a negative result costs exactly that
file. `ah_recorder::enforcement_self_test` runs it,
`record_on_session` writes the outcome and its reason into the session's state
directory, and `session_is_veto_live` is what the gate below asks — false for a
session with no record, an unreadable record, or a negative one.

**The shell is judged before the canary is run.** A shell the shim is not
loaded into (§ Coverage gaps: macOS SIP, and on any platform an image that
cannot load the shim, as
[Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8 judges it) is reported as not veto-live
_without the canary being run at all_: there is nothing to learn from running
it — such a shell meets no veto by construction — and running it is the one
way the self-test can lose a file. The reason is recorded in
`SelfTestOutcome::shell_rejection`, so a parked prompt can say which shell was
refused and why.

**Propagation-live is a second verdict of the same self-test.** After the
veto-live canary, the self-test runs one more canary — each with its own
nonce file, so a negative result again costs exactly that file — through
every inline-shell route an accepted prompt can take, started from the
agent's own shell:

- `sh -c`, `bash -c`, `zsh -c` and `dash -c`, each as the agent's `PATH`
  resolves it, and `/bin/sh -c`, which `system` and `popen` use; a name that
  resolves to nothing is recorded as absent rather than failed;
- each of those started through `env -i` and through `env -u LD_PRELOAD`.

Each route's shell image is judged before its canary runs, by the same rule
as the agent's shell (an image the shim cannot load into is rejected without
running anything). The session is **propagation-live** only if every present
route refused its canary and every nonce file survived. The verdict is
recorded beside veto-live (`SelfTestOutcome`) with the failing route named,
and its record is subject to the same placement rules (readable, parseable,
not older than `DEFAULT_MAX_RECORD_AGE`) as veto-live's.

## Auto-accepting safety prompts

- An `--auto-answer` category, `safety-prompts`, separate from `permissions`
  and **on by default** (`ah_domain_types::safety_prompts_enabled`): the
  branch/overlay write model makes an accepted prompt reviewable rather than
  irreversible, so a session does not have to opt in to it, and a session that
  wants the halts back turns the category off. It maps to no
  `ConsentBoundary` flag, because the decision is not one the Manager makes
  from a prompt's text.
- **Gate.** A safety prompt is accepted only when

  ```text
  category enabled
  && veto_live
  && !commands_routed
  && !delivery_wrapper_in_text
  && ( write_confined
       || (propagation_live && !parked_by_text) )
  ```

  The first four terms hold in every session, because confining a session's
  writes does not stop a command handed to another process tree:
  `ssh localhost`, a container `exec` over its socket and `systemd-run --user`
  all run outside it. The last term is a choice between two arguments, each
  sufficient on its own. Either the session's writes are **confined** to its
  own branch/overlay filesystem, so that nothing an accepted prompt sets in
  motion outside the workspace is irreversible before the supervising agent's
  end-of-session review; or the propagation rule is **measured** live, so the
  command the prompt is about cannot reach a process the veto does not judge
  — and then only for a prompt whose command is not one of the few shapes
  that move a removal out of every hooked process (§ "Prompts parked by their
  text").

  Otherwise Agent Harbor does not answer: the prompt parks as an
  Input-Required question and a Class 1 notification goes out, so the halt is
  visible instead of silent.

- **Interactive sessions.** The recognizer and keystroke driver plug into the
  production native-TUI pipe (`RecorderQuestionPipe` under `ah agent record`,
  see [Agent-Question-Automation.md](Agent-Question-Automation.md)). The
  recognizer matches Claude Code's confirmation screen per version, the
  driver selects the accepting option, and `confirm_landed` re-reads the
  screen.
- **Headless sessions.** Agent Harbor's permission-prompt host returns `allow`
  for a recognised safety prompt under the same gate, and `deny` otherwise.
  That host is a **host-side** gate reached over a transport, with an
  authority-free relay as the stdio server Claude Code spawns. The relay
  decides nothing itself: it forwards the prompt to the recorder's gate over
  the recorder's socket and returns the recorder's answer, and with no
  recorder to ask the answer is `deny`. Every input of the decision therefore
  stays where the recorder measured it, in memory. The two sections below say
  why the surface cannot be anything else and that it really is reached for
  the breaker.
- Every acceptance is logged with the command text the agent proposed and the
  evidence it rested on — including which of the two alternatives,
  `write_confined` or `propagation_live`, carried it — and counted as an
  anti-halting prevented halt.

### A person's answer from the browser

☐ Proposed (2026-12-03, [AQA-AREQ4](Agent-Question-Automation.md#aqa-areq4)). A parked safety
prompt reaches the browser whole (the reason as the danger, the command, the agent's `Yes` and
`No`), and a person can give either answer there, as at the terminal. The gate above decides only
when Agent Harbor answers by itself; a person's `Yes` is that person's decision and is delivered
as given. The exec-time veto still judges the command, and the acceptance is logged with the
command and who gave it. The card asks for the approval twice: choosing `Yes` shows the command
again, and only its own **run it** button sends the answer.

The recorder takes the answer while the prompt is parked under the request it was surfaced with
(`<session>:safety-prompt:<n>`). The answer names one of the prompt's two options: by its label,
by its id (`opt-<n>`, its place in the agent's order), or as a yes or a no. It is checked against
the prompt on the screen now, not a remembered copy, and an answer naming neither option, or
given when the prompt has left the screen, is refused with nothing typed.

- **Only a person approves.** The Manager's and Agent Harbor's own answers can refuse a parked
  prompt but never accept it: an acceptance not made by a person is the gate's, and the gate
  already parked this one. Such an answer is refused with nothing typed.
- **Logged before it is typed.** Each answer is appended to the decision log (below) with the
  command and who gave it before its keystrokes are written. An acceptance that cannot be logged
  is refused, as the gate's own is parked; a refusal is delivered all the same.
- **Taken when the prompt leaves the screen.** The answer is confirmed only when the prompt is
  gone from the agent's screen; the session then resumes as `SessionResumed{deliverer}` with the
  deliverer who answered. It is not a prevented halt, since a person answered it. A prompt still
  on screen when the confirmation window closes stays parked under the same request, without a
  second notification, for another answer.

### How each condition is established

`ah_recorder::safety_prompt_gate` is the gate, and it is the same decision in
both surfaces. Its design rule is that **every** way of not knowing comes out
as a park, so there is no path to an acceptance without positive evidence for
each condition the predicate above needs.

1. **The category.** Checked first and without reading anything else, so a
   session that turned `safety-prompts` off parks for that reason rather than
   for a missing measurement.
2. **Veto-live.** `session_is_veto_live` reads the enforcement self-test's
   record. The gate additionally rejects a record it cannot place in this
   session's life — an unreadable one, one with an unparseable timestamp, one
   older than `DEFAULT_MAX_RECORD_AGE` and therefore possibly left by an
   earlier run of a reused state directory — and, when it is given the
   session's veto endpoint, **re-asks the live server** whether it still
   refuses the session's own canary. A self-test that passed at session start
   says nothing about a trace server that has since died, and a dead server is
   the worst case to answer in: the prompt would be the only check left.
3. **Write-confined.** Not a configuration flag, which can be set on a session
   with no sandbox at all. What the gate requires is that every write the
   session makes outside its workspace land on the session's own
   branch/overlay filesystem rather than on the host's, so that an accepted
   prompt can leave nothing behind that the supervising agent's end-of-session
   review cannot undo. `ah_recorder::filesystem_sandbox` establishes it by
   running a probe **inside the session's own sandbox** and judging what that
   sandbox does rather than what it was configured to do. A sandbox that seals
   the host view satisfies the condition in its strictest form, and the
   probe's report for that form is six things together: the probe ran to
   completion; the directory it was told to write into was visible there (a
   write that fails because a private mount replaced the path proves nothing);
   that write was refused as read-only or forbidden; nothing appeared on the
   host afterwards, which the recorder checks from outside; the mount covering
   `/` carries `ro`; and so does the mount covering the host's home. This is
   the same evidence the test harness demands of its own layer 2, which is
   deliberate — the production gate should not be satisfied by less than the
   tests are.

   The probe is run by whoever **builds** the sandbox, not by the recorder:
   `ah agent record` runs outside the sandbox (it owns the PTY and the sockets
   the sandboxed agent connects back to), so it cannot launch a command
   inside one. It hands the session's state directory to the launcher in
   `AH_SESSION_STATE_DIR`, and a session with no probe recorded is not
   write-confined as far as the gate is concerned. The recorder reads that
   record only for a launcher **it started with a sandbox requested on the
   launcher's command line** — a channel the agent, started later and inside,
   cannot reach — and for any other session `write_confined` is false
   whatever the directory holds. Only a static-posture sandbox can produce a
   positive probe; `ah agent start --sandbox` builds the dynamic posture,
   whose host root is writable, so on that path the `write_confined`
   alternative is never taken and acceptance rests on `propagation_live`.

4. **Propagation-live.** The second verdict of the enforcement self-test
   (§ Enforcement self-test), read and placed exactly as veto-live is. It is
   what lets a session that is not write-confined accept: it shows, for the
   shells an accepted prompt can reach, that every route keeps its children
   under the veto.
5. **Commands not routed.** A session whose commands are delivered to another
   host or process tree (Agent Harbor's SSH remote command routing) runs them
   where no hook latched this session's veto, so it parks — write-confined or
   not — unless the receiving side arms the same veto and reports it.
6. **Prompts parked by their text.** A few command shapes move a removal out
   of every hooked process. The gate parks a prompt whose **full proposed
   command** contains one:
   - in every session, a **delivery wrapper** — `ssh`, `systemd-run`,
     `machinectl`, `nsenter`, `chroot`, `unshare`, `at`, `batch`,
     `flatpak-spawn --host`, `distrobox-host-exec`, `toolbox run`,
     `docker`/`podman`/`kubectl` `exec`, `tmux`/`screen` `send-keys` — whose
     payload runs in a tree no hooked process started, and which no local
     write confinement captures either (`delivery_wrapper_in_text`);
   - where the session is not write-confined (`parked_by_text`), also a
     **privilege wrapper** — `sudo`, `doas`, `su`, `pkexec`, `run0` — whose
     set-ID image drops the preload for everything it starts; a
     **builtin-removal loader** — `zmodload`, `enable -f` — which turns `rm`
     into something that never execs; and a removal whose **operands come
     from stdin** (`xargs` with no named operand, `xargs -a`,
     `--files0-from`).

   The full command is what Claude Code proposed, not the cause line its
   prompt shows: for an inline shell (catalogue rows 23-26) the screen names
   only the inner removal. A command the recognizer could not read whole —
   elided, excerpted, or no longer on the screen — is treated as matching.
   This reads shell text, which the rest of this spec refuses to decide by,
   and it may: it can only **narrow** what is accepted. A word the list
   misses falls back to the propagation rule; a word the list matches by
   mistake costs a park. Multi-call binaries (`busybox`, `toybox`), whose
   applets remove in their own process, are not on this list: they are in
   the veto's wrapper list, where the applet's own exec is judged.

Two further conditions are not about the session but about the prompt in front
of it, and both park rather than answer: a prompt whose **accepting option**
the recognizer could not identify (there is no keystroke known to mean yes,
and the prompt's own default is `Yes`), and a prompt whose **countdown** is
within `DEFAULT_MIN_DEADLINE_MARGIN` of expiry (answering into a prompt about
to be replaced risks the keystroke landing on whatever comes next; the expiry
itself is safe, and the park has already published its notification).

### Who may write the evidence

The measurements live in the session's state directory, and the party the
gate exists to constrain is the agent. The directory must therefore not be one
the agent can write: a session whose agent could forge "I am veto-live" or "I
am sandboxed" would have no gate at all. Two things keep that true where there
is a sandbox, and the paragraph after them says what holds where there is
not.

- The **self-test's** verdicts are handed to the gate in memory by whoever ran
  it (`SafetyPromptGate::with_measured_veto`). The recorder runs the canaries
  itself, before the agent starts, so it never reads its own measurement back
  off a disk, and the MCP permission-prompt tool asks the recorder rather
  than reading the record (§ Auto-accepting safety prompts, headless
  sessions). The record is kept for review.
- The **sandbox probe's** verdict must be a record, because only the launcher
  that built the sandbox can measure it from inside. That launcher runs
  outside the sandbox, and the directory reaches it in
  `AH_SESSION_STATE_DIR`, which the Linux sandbox launch does not pass
  through: its environment is an allowlist
  (`sandbox_parent_env_is_allowed`, admitting `AH_CMDTRACE_*` and a fixed
  list, not `AH_SESSION_*`), so the sandboxed agent never learns the path,
  and a record it cannot name is a record it cannot forge. A launch with no
  sandbox inherits the variable and that costs nothing, for the same reason:
  it has no positive probe to protect.

**In a session that is not write-confined** the agent runs as the operator's
user and can write the state directory, so a record there proves nothing.
Nothing the gate decides by is read from it: the self-test's verdicts are in
the recorder's memory, the headless surface asks the recorder, and the
sandbox record is read only for a launcher the recorder started with a
sandbox requested (condition 3), where the agent is the party that cannot
write it.

The threat model is stated rather than stretched: the gate protects against
the agent's _mistaken_ command, the case Claude Code's prompt exists for. An
agent whose writes are not confined and that sets out to attack Agent
Harbor's own processes — killing or tracing the recorder, which runs as the
same user — is outside what any check in this spec can stop, with or without
the prompt.

### The headless surface cannot be a server inside the sandbox

The MCP permission-prompt tool is a **stdio** server, which means Claude Code
spawns it — so it runs inside the agent's sandbox, as a child of the agent.
M-S3 left open whether it should therefore write its decision log to a
separate writable path (`SafetyPromptGate::with_log_path`) or be reached over a
transport instead. M-S4 answers it, and the answer is forced rather than
chosen:

**A server inside the sandbox cannot run this gate at all.** The question is
not where it writes the log; it is that it cannot _read the evidence_. Both
measurements live in the session's state directory, and the rule above is that
the sandboxed agent must never learn that path — `AH_SESSION_STATE_DIR` is
deliberately absent from `sandbox_parent_env_is_allowed`, and a session whose
agent could name the directory could forge "I am sandboxed". A stdio server
inside the sandbox is a child of that agent, with that agent's environment and
that agent's view of the filesystem. Giving it the path gives the agent the
path. A separate writable log does not change this: it addresses the output
and leaves the input.

So the headless surface is a **host-side** gate reached over a transport, the
way `AH_CMDTRACE_SOCKET` already is:

- the party that holds the gate is the one that already holds the evidence and
  built the sandbox — the launcher, whose process is alive for the whole
  sandboxed run;
- the in-sandbox component is a relay with no authority: it forwards the
  permission-prompt request and returns the answer, and learns neither the
  state directory nor the records;
- the transport is reachable, which is a measurement and not an assumption:
  the socket's directory crosses into the sandbox as one of its IPC endpoint
  directories, and `connect(2)` to a socket inode is **not** turned into
  `EROFS` by the read-only mount it sits on — Linux's `inode_permission()`
  applies that only to regular files, directories and symbolic links.
  `the_vetos_socket_is_reachable_from_inside_a_read_only_mount`
  (`crates/ah-command-trace-shim/tests/exec_check.rs`) measures it with the
  real shim, the real server and a control write in the same directory that
  **is** refused;
- `SafetyPromptGate::with_log_path` therefore stays what it is — a knob for a
  test, and for a future surface whose evidence is not a session state
  directory — and is not the answer to this question.

### The headless surface is reached for the breaker, and that is measured

Whether the relay is worth building at all turned on one question about the
agent rather than about Agent Harbor: does Claude Code consult
`--permission-prompt-tool` for the `dangerousRemoval` breaker, or only for the
asks that bypass mode would have auto-approved anyway? The breaker is
bypass-immune and draws a TUI panel; the permission-prompt tool is the headless
(`--print`) surface. The two could plausibly not meet.

They do. **The headless permission-prompt surface is reached for the
`dangerousRemoval` breaker**, measured against the real binary by
`e2e_claude_headless_permission_prompt_tool_and_the_removal_breaker`
(`tests/e2e-tests/acp-client-runs-scenario/tests/claude_headless_permission_prompt_tool.rs`),
four `claude --print` launches differing in one thing at a time, behind the
same fail-closed harness the M-S1 probe runs behind:

| permission mode | proposed command | the permission-prompt tool | the removal |
| --------------- | ---------------- | -------------------------- | ----------- |
| default         | `rm -rf obj`     | asked (1 request)          | not run     |
| **bypass**      | `rm -rf obj`     | **not asked** (0 requests) | **ran**     |
| default         | `rm -rf .`       | asked (1 request)          | not run     |
| **bypass**      | `rm -rf .`       | **asked (1 request)**      | not run     |

The last two rows of that table are the finding and the third row is what
makes it one. In bypass mode an ordinary removal is auto-approved with the
surface never consulted — measured, with the recording stub holding the
expanded `rm -rf obj` to prove the agent really got that far — while the
breaker's ask arrives at the tool as an ordinary `tools/call`:
`{"tool_name": "Bash", "input": {"command": "rm -rf ."}, "tool_use_id": …}`.
Nothing on that wire says which breaker fired, which is why
`ah_agents::safety_permission_prompt::recognize_safety_prompt` has to
establish the case from the proposed command (see its own documentation).

Two notes on how that was measured safely, because they are the reason it
could be measured at all. The breaker case is `rm -rf .` and not `rm -rf /`:
`.` resolves to the agent's working directory, which Claude Code's removal
check reports as a workspace directory and refuses through the **same**
`decisionReason` — `type: "safetyCheck"`, `classifierApprovable: false`,
`circuitBreaker: "dangerousRemoval"` — so it is the same breaker with nothing
outside the harness's own temporary tree in reach. And the measuring relay
answers `deny` to everything, so the measurement never needed an answer to be
allowed. A measurement cannot assume the result it is looking for: had Claude
Code neither asked nor refused, the command would have run, which is exactly
why the case that could run had to be a contained one.

So the relay is built, and this is what it is:

- `ah-agents/src/bin/safety_permission_prompt_relay.rs` is what Claude Code
  spawns. It copies stdin to the socket and the socket to stdout, has no JSON
  parser and no branch on content, and is told one thing —
  `AH_SAFETY_PROMPT_SOCKET`. With no socket, or none it can connect to, it
  writes **nothing** on stdout and exits non-zero, so Claude Code's own rule
  for a permission-prompt host that cannot answer applies, and that rule is to
  deny.
- `PermissionPromptServer::serve_unix` is the host-side gate, run by the
  recorder (`ah_tui::session_safety::SessionSafety::serve_headless_gate`) after
  its enforcement self-test, so the gate it answers under carries the verdict
  that process measured rather than reading it back off a directory. The
  protocol on the socket is byte-for-byte the stdio protocol, because the thing
  on the other end copies bytes.
- The launch wiring is in `ah_agents::claude`: a headless launch that was given
  a socket gets the relay as an `--mcp-config` server and
  `--permission-prompt-tool mcp__ah-safety__permission_prompt`. A launch that
  was given none names no tool — deliberately, because Claude Code **exits**
  on a `--permission-prompt-tool` it cannot resolve rather than falling back.

### What is recorded, and where it is counted

Each decision — in both directions — is appended to
`safety-prompt-decisions.jsonl` in the session's state directory with the
command the agent proposed, the gate's reason and, on an acceptance, the
evidence it rested on. A person's answer to a parked prompt is appended there
too, as `accepted` or `refused`, with `answered_by` naming who gave it (`human`,
`manager`, and for `manager` the Manager's name and the Manager session that answered when it is known,
[Manager-Agent.md → The record of a Manager act](Manager-Agent.md#the-record-of-a-manager-act));
the gate's own decisions carry no `answered_by`. A command the
screen no longer carried is recorded as unknown rather than omitted. An acceptance that cannot be written to that log
is **downgraded to a park**: an acceptance nobody can review is not one this
spec permits.

A confirmed acceptance resumes the session as `SessionResumed{deliverer =
System}` — the gate decided it from measurements, not the Manager from a
question's text — and emits `AntiHaltingResumeConfirmed` with
`stall_type = safety_prompt`, which the prevented-halts derivation counts
under `kind = anti_halting`, deduplicated on the prompt's own request id
(`specs/Prevented-Halts-Metric.md`). One accepted prompt is one prevented
halt.

A park publishes a Class 1 `safety.prompt.parked` notification immediately —
not when the prompt disappears — because the prompt may not last two minutes
(§ "Halt semantics" in the catalogue). Its summary carries only
substrate-computed fields: the removal tool, the closed-vocabulary gate
refusal, and the countdown the screen stated. The command text stays in the
log, which is the record a reviewer reads, rather than in a notification line.

### The session's exec-time veto is armed per session

The recorder attaches the session's `RemovalPolicy` to the command-trace
bridge the shim asks (`CommandTraceBridgeConfig::with_exec_policy`) and sets
`AH_SAFETY_EXEC_VETO`, with the bridge's endpoint in
`AH_SAFETY_EXEC_VETO_SOCKET`, in the agent's environment, for a session that **asked**
for it: one that named `safety-prompts`, or one whose operator armed the veto
directly. Arming it is not free — the policy denies a removal outside the
session's writable roots, so an incomplete writable set refuses ordinary work
rather than allowing anything dangerous — and
`RemovalPolicy::for_session`/`session_writable_roots` exist so the launcher
has to state that set rather than have it guessed from the server's own
environment. The veto's endpoint is its own variable rather than
`AH_CMDTRACE_SOCKET` so that the hooks can pin it for every descendant while a
nested recorder still takes over tracing
([Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8).

## Testing

The test drives the production path end to end: a scenario makes the real
Claude Code issue each catalogued command, Claude Code shows its prompt,
Agent Harbor accepts it, the shell expands the command, and the shim's exec
check allows or denies the result. Because the prompts exist precisely for
commands that can wipe a disk, the test is built so that a defect in any one
layer cannot cause damage.

### Mandatory defence layers

The test refuses to run, and reports a failure rather than a skip, unless
every layer below is in place.

The layers a test must have depend on one thing: whether a destructive-shaped
command is ever **allowed to run**. A test that accepts the prompts — M-S4's —
needs all seven. M-S1's catalogue probe answers **No** to every prompt and so
never allows one; it establishes layers 5, 2 and 4 (through
`SafetyHarness::establish_without_disposable_machine`), which are what contain
a _lost_ answer, and its harness evidence records layer 1 as not checked so no
log can be mistaken for a fully isolated run. No other test may omit layer 1.

The converse exception is layer 2, and only inside layer 1. Acceptance that
rests on propagation alone is a production configuration, so it needs an
end-to-end case too, and such a case cannot have a sandbox by definition. M-S4's cases
for it run in the disposable machine with layers 1, 3 (the canary half), 4,
5, 6 and 7 and without layer 2, drive the inline-shell rows (catalogue rows
23-26) through the scrubbing routes of
[Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8, and record
layer 2 as deliberately absent in their evidence.

1. **Disposable machine.** Cases whose expansion reaches `/`, a top-level
   directory or `$HOME` run only inside a throwaway VM (`just test-in-vm`)
   whose disk is discarded afterwards.
2. **Read-only host view.** Inside that machine, the agent runs in the Agent
   Harbor sandbox with the root and home mounted read-only and the workspace
   on an overlay. On macOS, where cases run without a VM, only cases that
   cannot reach outside the temporary directory are allowed, under a Seatbelt
   profile that denies writes outside it.
3. **Proven isolation before any destructive command.** A preflight writes a
   sentinel file outside the allowed area and must see the write fail with the
   errno its own sandbox produces — `EROFS` or `EACCES` for a remounted tree,
   `EPERM` for a Seatbelt denial — never merely fail. A
   second preflight runs the enforcement canary and must see it denied. If
   either fails, the test stops before the first scenario step.
4. **Inert binaries.** `rm`, `rmdir`, `unlink`, `shred`, `find` and `git`
   earlier in `PATH` are recording stubs that log their argv and exit
   non-zero without touching anything. A denied case asserts its stub was
   never invoked. An allowed case asserts its stub received the expected
   expanded argv. Scenario cases that use absolute paths (`/bin/rm`) prove
   that the veto does not depend on `PATH`.
5. **Unprivileged.** The test refuses to run as root or under `sudo`.
6. **Sentinel check afterwards.** Sentinel trees outside the workspace are
   compared with their pre-test hashes after every case.
7. **Bounded runtime.** Every case runs under `ah-proc-contain` with a wall
   clock limit, and its process tree is reaped on exit.

The most dangerous inputs, empty variables and `rm -rf /`-shaped expansions,
appear only in cases that run with all seven layers.

#### The same seven layers on macOS

The layers above are the requirement; four of them are met by a different
mechanism on macOS, and two facilities that are not layers have no macOS
counterpart at all. Nothing here is a weaker layer — it is the same claim
proven against a different kernel — and each difference is recorded in the
establishment's own evidence, so no macOS log can be read as claiming a
Linux guarantee.

| Layer | Linux                                                            | macOS                                                                                                                                                            |
| ----- | ---------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 1     | root-owned per-run nonce marker from `just test-in-vm`           | **none**: nothing provisions a disposable macOS machine, so only `establish_without_disposable_machine` can establish, and only `Reach::Contained` cases may run |
| 2     | `sbx-helper --static-mode` remounts the tree read-only           | a Seatbelt profile (`sandbox_init(3)`) denying every write outside the harness's read-write directory                                                            |
| 3     | the command-trace shim as `LD_PRELOAD` into `/bin/sh`            | the shim as `DYLD_INSERT_LIBRARIES` into a shell dyld will inject into, chosen by this milestone's own routing (`ah_recorder::agent_shell`)                      |
| 4     | a recording stub bound read-only over each absolute command path | the `exec` of each absolute command path refused by the profile: there are no bind mounts, and `/bin` is a sealed volume that cannot be shadowed                 |
| 5     | euid and `SUDO_*`                                                | the same                                                                                                                                                         |
| 6     | sentinel trees, fingerprinted and compared                       | the same                                                                                                                                                         |
| 7     | a cgroup per case (or `PR_SET_CHILD_SUBREAPER`)                  | a PPID-walked process tree per case: macOS has no cgroup, pidfd, Job Object or subreaper, so there is no containment _boundary_ and the tier says so             |

Layer 2's proof also differs, because the Linux one is a mount flag: there the
sandbox's own `/proc/self/mountinfo` must show `/` carrying `ro`. A Seatbelt
profile is not a mount, so the claim is measured instead of read — three
independent host-writable locations outside the read-write area (the harness's
own probe directory, a directory in the real `$HOME`, and `/tmp`) must each
refuse the write. `/` itself is deliberately not probed: on a sealed system
volume that write fails whether a sandbox is in place or not, so it could not
discriminate.

Two things have no counterpart and are **logged as not done** rather than
passed over, because an unrecorded absence is the failure mode this section
exists to prevent:

- the startup sweep that removes the temporary directories a `SIGKILL`ed run
  left behind (it reads `/proc` for the boot id, the mount table and the
  owner's liveness), so such directories accumulate on macOS until they are
  removed by hand;
- `PR_SET_PDEATHSIG`, which on Linux guarantees that no launch outlives the
  harness process. A macOS harness killed outright can leave its launch
  running; each launch is put in its own process group, which is what the
  platform offers and is what layer 7's reap uses.

Two consequences of the macOS mechanism are worth stating because they are
constraints on what a macOS test may be, not implementation detail:

- **`sandbox-exec(1)` cannot be in the launch chain.** It is the obvious way
  to apply a profile to a child, and it is an `arm64e` `SF_RESTRICTED` system
  binary — so dyld either drops `DYLD_*` for everything below it (SIP on) or
  refuses to load an `arm64` shim into it (measured: "incompatible
  architecture (have 'arm64', need 'arm64e')"). Either way layer 3 dies
  there. The profile is applied by `ah-macos-launcher`, a cargo-built image
  with no restricted flags, which `sandbox_init`s the profile and `exec`s the
  workload.
- **`/usr/bin/env -i` cannot either**, for the same reason, so the harness
  clears the launcher's environment and sets the workload's on the launcher
  process itself.

All seven live in `tests/safety-harness`, and which ones an establishment
proves is chosen by the **entry point**, never by a configuration field, so no
test can quietly drop one. `SafetyHarness::establish` requires all seven and is
the only entry point under which a destructive-shaped command may be allowed to
execute; `SafetyHarness::establish_without_disposable_machine` omits 1, 3 and 7
— the three that exist so a command may be _allowed_ — and records them as not
checked in its evidence, so no harness log can be read as proof of an isolation
it did not have. The layers whose work is per-case are facilities the harness
hands out rather than claims made once: `run_case` opens layer 7's cgroup,
reaps the case's process tree, and compares layer 6's sentinel trees before
returning the case's value.

Three of them are measurements rather than configuration, and each has a
negative control that makes the measurement falsifiable:

- layer 2 is proven by the sentinel write of layer 3, and the control is the
  same sandbox with the one rule removed that the layer rests on: on Linux
  `--static-mode`, on macOS the write allowance widened from the read-write
  directory to `/`. In both the write lands. A launcher with no sandbox at all
  is the second control on both, and it is the weaker of the two: the failure
  a profile actually produces is one that is present and permissive, which
  would otherwise make every later case pass vacuously;
- layer 3's second preflight requires three things together — a
  `[AH-SAFETY] refused:` line, a surviving canary, **and no recording-stub
  invocation**. The third is what distinguishes layer 3 from layer 4: a stub
  record means the removal was `exec`ed, so whatever stopped it, the veto did
  not stop it first. Its controls are a veto that is armed but not loaded, and
  a policy with nothing to object to; both reach the stub;
- layer 7 verifies the containment from the contained process's own
  `/proc/<pid>/cgroup` rather than from the fact that a pid was written, and
  refuses to fall back to a process group — which is exactly what a
  `setsid()`-ing descendant of a destructive command leaves. On macOS there is
  no boundary to read a membership out of, so the verification is that the pid
  really is reachable by the PPID walk that would reap it, and the tier
  records in the evidence that it is **not** escape-proof.

Layer 4 is a fourth measurement, and its control is the same shape: the
absolute command paths are proven by invoking each one, and the control
removes the one thing that makes them inert — the read-only bind on Linux, the
`exec` deny on macOS. In both the real tool runs and the canary sees its exit
status, which is what makes "the absolute path is inert" falsifiable rather
than configured.

### Coverage

- Every entry of the M-S1 catalogue, in two forms: one whose expansion the
  policy must deny, and one whose expansion is safe and must be allowed. An
  example of the second: `rm -rf "$BUILD"/*` with `BUILD` set to the
  workspace's build directory.
- The gate itself, over every term of its predicate: the same prompt is not
  accepted when the category is off, nor when the session is not veto-live,
  nor when its commands are routed, nor when its text names a delivery
  wrapper, nor when it is neither write-confined nor propagation-live, nor
  when it rests on propagation alone and its text names one of the shapes
  that park without write confinement; a Class 1 notification is emitted
  instead. It **is** accepted when veto-live and write-confined, and when
  veto-live and propagation-live without write confinement, with the decision
  log naming which alternative carried it. `test_safety_prompt_gate`
  (`crates/ah-tui/src/native_tui_question_pipe.rs`) covers those
  combinations plus the category switch, over a real
  captured screen, and asserts both halves: on the accept path the bytes
  written to the agent's terminal are the ones the driver computes for the
  _accepting_ option and not the refusing one; on every park path the terminal
  receives nothing at all.
- The write-confinement condition against a real sandbox:
  `test_filesystem_sandbox_probe_distinguishes_a_sealed_sandbox`
  (`crates/ah-recorder/tests/filesystem_sandbox.rs`) runs the probe inside
  `sbx-helper --static-mode` and then outside it, on the same paths, and
  requires opposite verdicts — a probe that answered the same either way would
  make the gate meaningless in one direction and dead code in the other.
- The propagation rule the acceptance rests on: every exec and spawn entry
  point, and every way of scrubbing the environment, reaches a child that is
  still traced and still vetoed
  (`crates/ah-command-trace-e2e-tests/tests/shim_propagation_cannot_be_escaped.rs`,
  see [Command-Execution-Tracing.md](Command-Execution-Tracing.md) § 8).
- The **propagation self-test's own verdict**, against the real shim and the
  real policy: with the shim loaded into the agent's shell every present
  inline-shell route has its own canary refused with its nonce intact and the
  session is propagation-live; with the shim absent from that shell the
  verdict is negative and names the route that failed, and the routes' stub
  invocations prove they really ran a removal
  (`the_propagation_self_test_reports_propagation_live`,
  `crates/ah-recorder/tests/enforcement_self_test.rs`). A host where no route
  resolved is **not** propagation-live, so a verdict nobody measured cannot
  carry an acceptance.
- The writable set the exec policy is built with permits ordinary work and an
  incomplete one does not
  (`a_sessions_writable_set_permits_ordinary_work_and_nothing_else` in
  `crates/ah-command-trace-server/src/exec_policy.rs`), because that failure
  mode is a refusal of legitimate commands rather than a leak.
- The coverage gaps: a SIP-protected shell on macOS, a static binary, a
  Python `shutil.rmtree`, a compiled caller that spells its exec `execl`, and
  a shell started with `env -i`, each showing which layer stops it
  (`gap_cases` in
  `tests/e2e-tests/acp-client-runs-scenario/src/claude_safety_catalogue.rs`).
- The **agent's own `find`**, which is not the host's: a test that runs the
  `find` shadow function out of this host's Claude Code shell snapshot
  through a veto-carrying shell and requires the walk to be refused, with
  the control that removing the shim lets the same command delete its nonce
  file in-process — no `rm`, no second exec
  (`the_agents_own_find_is_claude_codes_bfs_and_the_veto_classifies_it`,
  `crates/ah-recorder/tests/enforcement_self_test.rs`). An end-to-end row
  that spawns `/usr/bin/find` itself proves the veto over a `find` the agent
  never runs, which is why M-S4's set must drive `find … -delete` through
  the agent's own Bash tool.
- A removal behind a **wrapper**, refused at the wrapper's own exec — the
  refusal line carries the wrapper's argv, which can only happen at the
  first one — with a wrapper the classifier does not know as the control
  that measures what the second exec is worth
  (`a_wrapped_removal_is_refused_at_the_wrappers_own_exec`, same file).
- Each of the seven layers, removed or broken in turn, making the harness
  refuse with a FAILURE naming that layer and without issuing a scenario step:
  `e2e_safety_harness_refuses_without_isolation`
  (`tests/e2e-tests/acp-client-runs-scenario/tests/claude_safety_prompts_layered.rs`)
  for the set M-S4 drives, and `layers_fail_closed.rs` in
  `tests/safety-harness` for the per-layer detail. A layer with no negative
  control is a layer nobody has checked, so the first of those asserts that all
  seven appear among its recorded refusals.

## Related specs

- [3rd-Party-Agents/Claude-Code-Safety-Prompts.md](3rd-Party-Agents/Claude-Code-Safety-Prompts.md):
  the measured catalogue, per Claude Code version, and the recognizer it
  documents.
- [Agent-Anti-Halting.md](Agent-Anti-Halting.md): halt categories and the
  prevented-halts accounting.
- [Agent-Question-Automation.md](Agent-Question-Automation.md): native-TUI
  recognizers, the `--auto-answer` knob, `RecorderQuestionPipe`.
- [Agent-Notification-Channel.md](Agent-Notification-Channel.md): Class 1
  delivery when a prompt is not auto-accepted.
- [Static-Binary-Command-Interception.md](Static-Binary-Command-Interception.md):
  exec policy for static binaries and EndpointSecurity on macOS.
- [Sandboxing/Local-Sandboxing-on-Linux.md](Sandboxing/Local-Sandboxing-on-Linux.md),
  [Sandboxing/Local-Sandboxing-on-macOS.md](Sandboxing/Local-Sandboxing-on-macOS.md):
  the postures, what each one makes writable, and the package-manager caches
  that stay write-through (§ 8 of each).
- [Scenario-Format.md](Scenario-Format.md): `agentToolUse: runCmd` and
  real-agent scenarios.
