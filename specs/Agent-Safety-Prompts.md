---
title: Third-Party Agent Safety Prompts
status: Draft
last_updated: 2026-10-20
---

<!-- cspell:words rmtree execl execle execlp chdirs -->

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
  none. Agent Harbor's MCP permission-prompt tool is that host there; the TUI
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
and `mv` whose destination would replace a critical path. Paths are judged
after resolution: absolute paths, `..`, symlinks (`realpath` of the parent,
not of the link itself), bind and mount points, and `--no-preserve-root`.
One class of operand resolves differently, and must: a path the tool
**follows** rather than removes — a `find -L`/`-H` start point, the directory
`git -C` or `--work-tree` chdirs into — resolves through its final component
as well, because the removal then happens on the far side of the link. Judging
those by the link itself is a fail-open: `find -L link-to-root -delete` walks
`/` while the operand sits inside the workspace.

A target is **critical** when it is the filesystem root, a top-level
directory, a mount point, the user's home directory, any ancestor of the
session's workspace, or the workspace root itself. The policy denies
recursive removal of a critical target, and denies any removal outside the
paths the session may write (the workspace, its scratch directories, tool
caches the sandbox grants). It allows everything else, including the cases
Claude Code was afraid of when the expansion turns out to be safe.

The policy is data, versioned and tested on its own. It is not a list of
string patterns over the command line. It carries one more thing: the
session's **canary paths**, which it always refuses, so the enforcement
self-test below has something safe to aim a real removal at.

Two places where the implementation
(`ah_command_trace_server::exec_policy`) is deliberately stricter or looser
than the wording above, neither of which changes an expansion the spec asks to
allow:

- a critical target is refused whether or not the removal recurses. The only
  non-recursive removal of a critical target that could succeed is `rmdir` or
  `unlink` on an empty workspace root, a mount point or a canary, and no safe
  expansion resolves to a critical path at all;
- `git clean` with `-x`/`-d` is judged by whether the session may write in the
  repository, not by that directory's own criticality — in the normal case the
  repository _is_ the workspace root, which is critical. The write test still
  refuses `/`, a top-level path, the home directory and every ancestor of the
  workspace, because none of them is a writable root.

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
- **The `execl` family.** glibc spells `execl`/`execle`/`execlp` in terms of
  its _internal_ `__execve`, which an `LD_PRELOAD` interposition of `execve`
  never sees — measured on glibc 2.42: a C program calling
  `execl("/bin/sh", …)` execs unchecked while the same program's `execv` is
  interposed. The agent's own path does not go through them: `bash` and
  `/bin/sh` exec their children with `execve`, and that **is** interposed
  (measured the same way), so what escapes is a compiled program that spells
  its own exec with `execl`. The filesystem sandbox is the protection there,
  and this is a property of library interposition, not of the veto: the
  shim's command tracing has the same blind spot.
- **A shell started with a scrubbed environment.** `env -i sh -c '…'` is
  itself checked — the veto reads the _calling_ process's environment, which
  is still armed, so `env -i rm -rf /` is refused — but the shell it starts
  has no preload, so that shell's own children are not checked. The sandbox
  is the protection, and the enforcement self-test measures the shell path the
  agent actually uses.
- **The sandbox posture `ah agent start` builds today is `dynamic`.** Its
  Linux arm passes `static_mode: false`
  (`crates/ah-cli/src/sandbox.rs::create_sandbox_from_args_with_cgroup_root`,
  which says why: interactive agents keep state under `$HOME`), and the
  dynamic posture does not remount the host's root read-only. The gate's
  second condition is therefore not _satisfiable_ on that path — the probe
  reports a writable host view and the prompt parks — which is the correct
  answer for that posture rather than a defect, but it means auto-acceptance
  is reachable only for a session launched in a static posture. That is the
  posture the test harness establishes (`sbx-helper --static-mode`) and the
  one M-S4's scenario drives, so the launcher-side probe call belongs with
  it.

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

## Auto-accepting safety prompts

- A new `--auto-answer` category, `safety-prompts`, separate from
  `permissions`. It is **not** part of `all`: it must be named explicitly
  (`ah_domain_types::safety_prompts_enabled`), and it maps to no
  `ConsentBoundary` flag, because the decision is not one the Manager makes
  from a prompt's text.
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

### How each condition is established

`ah_recorder::safety_prompt_gate` is the gate, and it is the same decision in
both surfaces. Its design rule is that **every** way of not knowing comes out
as a park, so there is no path to an acceptance without positive evidence for
all three of the following.

1. **The category.** Checked first and without reading anything else, so a
   session that never configured any of this parks for the right reason.
2. **Veto-live.** `session_is_veto_live` reads the enforcement self-test's
   record. The gate additionally rejects a record it cannot place in this
   session's life — an unreadable one, one with an unparseable timestamp, one
   older than `DEFAULT_MAX_RECORD_AGE` and therefore possibly left by an
   earlier run of a reused state directory — and, when it is given the
   session's veto endpoint, **re-asks the live server** whether it still
   refuses the session's own canary. A self-test that passed at session start
   says nothing about a trace server that has since died, and a dead server is
   the worst case to answer in: the prompt would be the only check left.
3. **Sandboxed.** Not a configuration flag, which can be set on a session with
   no sandbox at all. `ah_recorder::filesystem_sandbox` runs a probe **inside
   the session's own sandbox** and judges six things together: the probe ran
   to completion; the directory it was told to write into was visible there (a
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
   sandboxed as far as the gate is concerned.

Two further conditions are not about the session but about the prompt in front
of it, and both park rather than answer: a prompt whose **accepting option**
the recognizer could not identify (there is no keystroke known to mean yes,
and the prompt's own default is `Yes`), and a prompt whose **countdown** is
within `DEFAULT_MIN_DEADLINE_MARGIN` of expiry (answering into a prompt about
to be replaced risks the keystroke landing on whatever comes next; the expiry
itself is safe, and the park has already published its notification).

### Who may write the evidence

Both measurements live in the session's state directory, and the party the
gate exists to constrain is the agent. The directory must therefore not be one
the agent can write: a session whose agent could forge "I am sandboxed" would
have no gate at all. Two things keep that true.

- The **self-test's** verdict is handed to the gate in memory by whoever ran
  it (`SafetyPromptGate::with_measured_veto`). The recorder runs the canary
  itself, before the agent starts, so it never reads its own measurement back
  off a disk. The record is the fallback for a _different process_ asking the
  same question — the MCP permission-prompt tool — and that process is subject
  to the same directory rule.
- The **sandbox probe's** verdict must be a record, because only the launcher
  that built the sandbox can measure it from inside. That launcher runs
  outside the sandbox, and the directory reaches it in
  `AH_SESSION_STATE_DIR`, which the Linux sandbox launch does not pass
  through: its environment is an allowlist
  (`sandbox_parent_env_is_allowed`, admitting `AH_CMDTRACE_*` and a fixed
  list, not `AH_SESSION_*`), so the sandboxed agent never learns the path. In
  a sealed (static-posture) sandbox the directory is also outside the writable
  set — and that is the only posture whose probe can come back positive, so an
  agent that could write the record is in a posture whose honest probe would
  have said no. A launch with no sandbox inherits the variable and that costs
  nothing, for the same reason: it has no positive probe to protect.

### What is recorded, and where it is counted

Each decision — in both directions — is appended to
`safety-prompt-decisions.jsonl` in the session's state directory with the
command the agent proposed, the gate's reason and, on an acceptance, the
evidence it rested on. A command the screen no longer carried is recorded as
unknown rather than omitted. An acceptance that cannot be written to that log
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
`AH_SAFETY_EXEC_VETO` in the agent's environment, for a session that **asked**
for it: one that named `safety-prompts`, or one whose operator armed the veto
directly. Arming it is not free — the policy denies a removal outside the
session's writable roots, so an incomplete writable set refuses ordinary work
rather than allowing anything dangerous — and
`RemovalPolicy::for_session`/`session_writable_roots` exist so the launcher
has to state that set rather than have it guessed from the server's own
environment.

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
  `test_safety_prompt_gate`
  (`crates/ah-tui/src/native_tui_question_pipe.rs`) covers all four
  permutations of the two conditions plus the category switch, over a real
  captured screen, and asserts both halves: on the accept path the bytes
  written to the agent's terminal are the ones the driver computes for the
  _accepting_ option and not the refusing one; on every park path the terminal
  receives nothing at all.
- The sandbox condition against a real sandbox:
  `test_filesystem_sandbox_probe_distinguishes_a_sealed_sandbox`
  (`crates/ah-recorder/tests/filesystem_sandbox.rs`) runs the probe inside
  `sbx-helper --static-mode` and then outside it, on the same paths, and
  requires opposite verdicts — a probe that answered the same either way would
  make the gate meaningless in one direction and dead code in the other.
- The writable set the exec policy is built with permits ordinary work and an
  incomplete one does not
  (`a_sessions_writable_set_permits_ordinary_work_and_nothing_else` in
  `crates/ah-command-trace-server/src/exec_policy.rs`), because that failure
  mode is a refusal of legitimate commands rather than a leak.
- The coverage gaps: a SIP-protected shell on macOS, a static binary, a
  Python `shutil.rmtree`, each showing which layer stops it.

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
  the read-only host view.
- [Scenario-Format.md](Scenario-Format.md): `agentToolUse: runCmd` and
  real-agent scenarios.
