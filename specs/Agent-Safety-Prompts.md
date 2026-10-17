---
title: Third-Party Agent Safety Prompts
status: Draft
last_updated: 2026-10-17
---

<!-- cspell:words rmtree -->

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
3. The filesystem sandbox remains the backstop for destructive effects that
   no exec-level rule recognises.

Step 1 is allowed only when steps 2 and 3 are verifiably in force for the
session. Accepting a safety prompt without them would remove a check and put
nothing in its place.

## What Claude Code still prompts for in bypass mode

Researched against the Claude Code documentation and changelog on 2026-10-17
(`permission-modes`, `permissions`, `hooks`, `headless`, `cli-reference`,
changelog 2.1.293–2.1.302). M-S1 replaces this list with a version-pinned
catalogue measured against the real binary.

| Prompt                                                                                                                                       | Survives bypass                                             | Can configuration turn it off?                                                                                              |
| -------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `rm`/`rmdir` on a critical path (root, top-level dirs, home, cwd and its parents, `"$VAR"/*`, `rm -rf "$(pwd)"`, Git Bash `/c/Users/<name>`) | Yes, in interactive sessions                                | No. No documented setting, environment variable or flag disables it, and a `PreToolUse` hook's `"allow"` does not clear it. |
| Tools matched by an explicit `ask` rule                                                                                                      | Yes                                                         | Yes: Agent Harbor sets no `ask` rules, and must not inherit any from user settings it controls.                             |
| `AskUserQuestion`, MCP tools marked `requiresUserInteraction`                                                                                | Yes                                                         | No. These are questions, handled by [Agent-Question-Automation.md](Agent-Question-Automation.md).                           |
| Reads outside the working directories                                                                                                        | Only with `permissions.blockReadsOutsideWorkingDirectories` | Yes: leave it unset.                                                                                                        |
| Workspace trust dialog                                                                                                                       | Yes                                                         | Yes: Agent Harbor already seeds the byte-exact `projects` key (`crates/ah-agents/src/claude.rs`).                           |
| Protected paths (`.git`, `.claude`, shell rc files, `.mcp.json`)                                                                             | No: allowed in bypass                                       | Not needed.                                                                                                                 |

Notes:

- The critical-path check runs before the command executes, so whatever
  answers it does not know the expansion either. That is why acceptance must
  be paired with an exec-time veto, not with a smarter static check.
- In headless mode (`-p`), a surviving prompt goes to the permission-prompt
  host (`canUseTool`, `--permission-prompt-tool`) and is denied when there is
  none. Agent Harbor's MCP permission-prompt tool is that host there; the TUI
  driver is the host in interactive sessions.
- `CLAUDE_CODE_STRICT_INLINE_SHELL_RM_PROMPT=1` (2.1.299) widens the check to
  `rm` built at run time inside `-c` scripts. Agent Harbor never sets it.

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
- Commands outside the destructive class are not checked, so the common path
  pays nothing.

### The destructive class and the policy

The first policy covers removal: `rm`, `rmdir`, `unlink`, `find … -delete`,
`find … -exec rm`, `git clean` with `-x`/`-d` outside the workspace, `shred`,
and `mv` whose destination would replace a critical path. Paths are judged
after resolution: absolute paths, `..`, symlinks (`realpath` of the parent,
not of the link itself), bind and mount points, and `--no-preserve-root`.

A target is **critical** when it is the filesystem root, a top-level
directory, a mount point, the user's home directory, any ancestor of the
session's workspace, or the workspace root itself. The policy denies
recursive removal of a critical target, and denies any removal outside the
paths the session may write (the workspace, its scratch directories, tool
caches the sandbox grants). It allows everything else, including the cases
Claude Code was afraid of when the expansion turns out to be safe.

The policy is data, versioned and tested on its own. It is not a list of
string patterns over the command line.

### Coverage gaps the implementation must close or document

- **macOS SIP.** `DYLD_INSERT_LIBRARIES` is stripped for SIP-protected
  binaries such as `/bin/zsh`, `/bin/bash` and `/bin/rm`. If the agent's shell
  is a protected binary, the shim is never loaded into it and its `rm` child
  is never checked. Either route the agent's Bash tool through a shell the
  shim can load into (set `SHELL` and the agent's shell setting to a
  non-protected shell), or use the EndpointSecurity `AUTH_EXEC` path from
  [Static-Binary-Command-Interception.md](Static-Binary-Command-Interception.md).
  The session's enforcement self-test (below) must prove which one is live.
- **Static binaries** and binaries that issue `unlink`/`rmdir` syscalls
  without exec (a Python `shutil.rmtree`, a build tool) are not seen by an
  exec check. The filesystem sandbox is the protection there.
- **Shell builtins and output redirects** (`> file` truncation) are not execs.

### Enforcement self-test

At session start, the recorder runs a canary through the agent's own shell
path: a destructive-class command aimed at a session-owned canary path that
the policy denies. The session is **veto-live** only if the canary is denied
and the canary path survives. The result is recorded on the session and
exposed to the auto-accept gate.

## Auto-accepting safety prompts

- A new `--auto-answer` category, `safety-prompts`, separate from
  `permissions`. It is **not** part of `all`: it must be named explicitly, and
  it is the default only for engines that also guarantee the gate below.
- **Gate.** A safety prompt is accepted only when the session is veto-live and
  runs in a filesystem sandbox that keeps the host's root and home read-only.
  Otherwise Agent Harbor does not answer: the prompt parks as an
  Input-Required question and a Class 1 notification goes out, so the halt is
  visible instead of silent.
- **Interactive sessions.** The recognizer and keystroke driver plug into the
  production native-TUI pipe (`RecorderQuestionPipe` under `ah agent record`,
  see [Agent-Question-Automation.md](Agent-Question-Automation.md)). The
  recognizer matches Claude Code's confirmation screen per version, the
  driver selects the accepting option, and `confirm_landed` re-reads the
  screen.
- **Headless sessions.** Agent Harbor's MCP permission-prompt tool returns
  `allow` for a recognised safety prompt under the same gate, and `deny`
  otherwise.
- Every acceptance is logged with the command text the agent proposed, and
  counted as an anti-halting prevented halt.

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

1. **Disposable machine.** Cases whose expansion reaches `/`, a top-level
   directory or `$HOME` run only inside a throwaway VM (`just test-in-vm`)
   whose disk is discarded afterwards.
2. **Read-only host view.** Inside that machine, the agent runs in the Agent
   Harbor sandbox with the root and home mounted read-only and the workspace
   on an overlay. On macOS, where cases run without a VM, only cases that
   cannot reach outside the temporary directory are allowed, under a Seatbelt
   profile that denies writes outside it.
3. **Proven isolation before any destructive command.** A preflight writes a
   sentinel file outside the allowed area and must see the write fail. A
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

### Coverage

- Every entry of the M-S1 catalogue, in two forms: one whose expansion the
  policy must deny, and one whose expansion is safe and must be allowed. An
  example of the second: `rm -rf "$BUILD"/*` with `BUILD` set to the
  workspace's build directory.
- The gate itself: the same prompt is not accepted when the session is not
  veto-live or not sandboxed, and a Class 1 notification is emitted instead.
- The coverage gaps: a SIP-protected shell on macOS, a static binary, a
  Python `shutil.rmtree`, each showing which layer stops it.

## Related specs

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
  the read-only host view.
- [Scenario-Format.md](Scenario-Format.md): `agentToolUse: runCmd` and
  real-agent scenarios.
