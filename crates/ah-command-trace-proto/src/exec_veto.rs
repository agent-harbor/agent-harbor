// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The exec-time veto's shared vocabulary: what the **destructive class** is,
//! how the shim is switched on, and how a refusal reads.
//!
//! Spec: `specs/Agent-Safety-Prompts.md` § "Exec-time veto" and § "The
//! destructive class and the policy".
//!
//! Two processes have to agree on all of this and neither can ask the other:
//!
//! - the **shim**, inside an `execve`/`posix_spawn` hook, decides whether this
//!   exec is worth an [`crate::ExecCheckRequest`] at all. Everything outside
//!   the destructive class execs with no round trip, so the common path pays
//!   nothing;
//! - the **server** re-classifies the argv it receives and applies the removal
//!   policy to the operands [`RemovalOp`] names.
//!
//! The classification deliberately lives here rather than in either of them.
//! It is a *name and shape* test over the program and its argv — never a
//! pattern over a rendered command line, which is the mistake the whole
//! initiative exists to correct (a string check cannot see what
//! `rm -rf $EMPTY/*` expands to).
//!
//! So do the **argument parsers** the two sides need, for the same reason and
//! with a sharper one behind it: two walks over one argv drift, and this one
//! has drifted twice ([`parse_git`], [`parse_find`] — see § "The tools' own
//! argument languages" below and `specs/Agent-Safety-Prompts.md` § "One
//! parser per tool, shared"). What does **not** live here is the policy:
//! nothing in this module knows what a critical path is.
//!
//! # The three keys
//!
//! The class is keyed on a **name**, and three names are consulted in a fixed
//! order (see [`classify`]): the image's basename, then — only when that said
//! nothing — `argv[0]`'s basename, then a chain of wrappers that exec a
//! command named in their own argv. The order is the safety argument: the
//! image always wins, so `argv[0]` can add a command to the class and never
//! remove one.
//!
//! The `argv[0]` key is not a nicety. Claude Code's Bash tool does not run the
//! host's `find`: its shell snapshot shadows `find` with a function that execs
//! the Claude Code binary itself with `ARGV0=bfs`, so the image is
//! `.claude-wrapped` and the only word that says "this is a `find`" is
//! `argv[0]`. Without this key no `ExecCheckRequest` is sent for any `find`
//! the agent runs, and `bfs` implements `-delete` in-process, so there is no
//! second exec to catch it either
//! (`specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md` § "The `find` the
//! agent actually runs").
//!
//! # What is not in the class, and why that is not a hole
//!
//! The class is keyed on the names above, so `cp /bin/rm /tmp/x && /tmp/x -rf
//! /` is not checked. Neither is a process that issues `unlink`/`rmdir`
//! syscalls without an exec (a Python `shutil.rmtree`), nor a shell builtin,
//! nor `> file` truncation, nor a command spelled inside shell text
//! (`sh -c 'rm -rf …'`, `env -S 'rm -rf …'` — the latter is refused as an
//! unreadable wrapper rather than ignored). The filesystem sandbox is the
//! protection there; the spec records these as the coverage gaps, and S4
//! drives one of each to show which layer stops it.

use std::time::Duration;

/// Set in the agent's environment to make the exec-time veto live in every
/// process the shim loads into.
///
/// The veto is **off** unless this names a value other than `0`/`false`: the
/// shim is also preloaded for jobs that have nothing to do with safety (the
/// connect-redirect MITM, passthrough recording), and denying their `rm`
/// because no policy server is listening would break them. Fail-closed applies
/// *inside a session that asked for the veto*, which is the thing the
/// enforcement self-test measures.
pub const EXEC_VETO_ENV: &str = "AH_SAFETY_EXEC_VETO";

/// How long the shim waits for a verdict, in milliseconds. Overrides
/// [`DEFAULT_EXEC_VETO_TIMEOUT`].
pub const EXEC_VETO_TIMEOUT_ENV: &str = "AH_SAFETY_EXEC_VETO_TIMEOUT_MS";

/// The policy server the veto asks: its own endpoint, never
/// `AH_CMDTRACE_SOCKET`, so the hooks can pin it for every descendant while a
/// nested recorder still takes over tracing
/// (`specs/Command-Execution-Tracing.md` § 8). An armed veto without it has
/// nowhere to ask and refuses.
pub const EXEC_VETO_SOCKET_ENV: &str = "AH_SAFETY_EXEC_VETO_SOCKET";

/// The session the veto's requests belong to; part of the pinned set.
pub const EXEC_VETO_SESSION_ENV: &str = "AH_SESSION_ID";

/// The variables the hooks pin as one group while the veto is armed: every
/// child of an armed process gets exactly these values from load, absences
/// included. The two `AH_CMDTRACE_DISABLE_*` switches are in the set as well,
/// so a caller cannot add them to turn the shim off for a child.
pub const EXEC_VETO_PINNED_SET: &[&str] = &[
    EXEC_VETO_ENV,
    EXEC_VETO_SOCKET_ENV,
    EXEC_VETO_TIMEOUT_ENV,
    EXEC_VETO_SESSION_ENV,
    "AH_CMDTRACE_DISABLE_SHIM",
    "AH_CMDTRACE_DISABLE_AUTO_PROPAGATION",
];

/// How long the shim waits for a verdict before denying.
///
/// Sized to be invisible next to the cost of the command it guards (a local
/// Unix-socket round trip is microseconds) while still being far more than a
/// loaded host needs, so a *slow* server denies only when it is really wedged.
/// A destructive-class command that overruns it is denied, never allowed.
pub const DEFAULT_EXEC_VETO_TIMEOUT: Duration = Duration::from_millis(2_000);

/// The one line a refused exec writes to stderr, before the `argv`.
///
/// The agent reads it in its tool result and adjusts, so it is a stable
/// string: `[AH-SAFETY] refused: <argv as executed> — <reason>`.
pub const REFUSAL_PREFIX: &str = "[AH-SAFETY] refused: ";

/// The separator between the argv and the reason in a refusal line. An em
/// dash, as the spec writes it.
pub const REFUSAL_SEPARATOR: &str = " — ";

/// Whether `value` (an [`EXEC_VETO_ENV`] value) switches the veto on.
#[must_use]
pub fn veto_enabled_by(value: &str) -> bool {
    let value = value.trim();
    !(value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false"))
}

/// The removal operation a destructive-class exec performs. The policy reads
/// the operands differently for each, which is why the shim reports the shape
/// it saw rather than just "destructive".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RemovalOp {
    /// `rm`: operands are the paths, `-r`/`-R`/`--recursive` makes it recurse.
    Rm,
    /// `rmdir`: operands are the directories; `-p` also removes each prefix of
    /// the operand *as written*.
    Rmdir,
    /// `unlink`: one operand, one link.
    Unlink,
    /// `shred`: operands are the files it overwrites; `-u` also removes them.
    Shred,
    /// `find`, carrying `-delete` or an `-exec`/`-execdir` that removes: the
    /// operands are the start points and it always recurses.
    Find,
    /// `git clean` carrying `-x` or `-d`: the target is the repository working
    /// directory (after `-C`), plus any pathspec operands.
    GitClean,
    /// `mv`: the last operand is the destination, which the move replaces.
    Mv,
    /// `rename`: every word after the program name may name a path the rename
    /// takes away.
    Rename,
    /// `rsync` carrying `--remove-source-files`: each local source is removed
    /// file by file once it is copied.
    Rsync,
    /// `git rm` that is neither `--cached` nor a dry run: the pathspecs are
    /// removed from the working tree.
    GitRm,
    /// `git mv` that is not a dry run: a move inside the working tree.
    GitMv,
}

impl RemovalOp {
    /// The program name this op is spelled with, for messages.
    #[must_use]
    pub fn program(self) -> &'static str {
        match self {
            Self::Rm => "rm",
            Self::Rmdir => "rmdir",
            Self::Unlink => "unlink",
            Self::Shred => "shred",
            Self::Find => "find",
            Self::GitClean => "git clean",
            Self::Mv => "mv",
            Self::Rename => "rename",
            Self::Rsync => "rsync",
            Self::GitRm => "git rm",
            Self::GitMv => "git mv",
        }
    }
}

/// The basename of `program`, as a byte slice. `program` is the spelling the
/// exec used (`rm`, `/bin/rm`, `./rm`), not a resolved path.
#[must_use]
pub fn basename(program: &[u8]) -> &[u8] {
    match program.iter().rposition(|byte| *byte == b'/') {
        Some(slash) => &program[slash + 1..],
        None => program,
    }
}

/// What [`classify`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classified {
    /// A removal, and where in the argv the removing command's own `argv[0]`
    /// sits. `argv_offset` is `0` for a plain `rm -rf /` and `1` for
    /// `env rm -rf /`, so the server judges the operands of the command that
    /// really removes rather than the wrapper's.
    Removal { op: RemovalOp, argv_offset: usize },
    /// A wrapper whose own options this parser cannot read
    /// ([`OPAQUE_WRAPPER_REASON`]), so what it will exec is unknown. The
    /// round trip happens and the policy refuses: an unreadable wrapper is
    /// treated as destructive, never ignored.
    OpaqueWrapper {
        /// The index in `args` of the wrapper whose options stopped the
        /// parse.
        argv_index: usize,
    },
}

impl Classified {
    /// The removal operation, for a classification that names one.
    #[must_use]
    pub fn op(self) -> Option<RemovalOp> {
        match self {
            Self::Removal { op, .. } => Some(op),
            Self::OpaqueWrapper { .. } => None,
        }
    }

    /// Where the removing command's own `argv[0]` sits in the argv.
    #[must_use]
    pub fn argv_offset(self) -> usize {
        match self {
            Self::Removal { argv_offset, .. } => argv_offset,
            Self::OpaqueWrapper { argv_index } => argv_index,
        }
    }
}

/// The tools the destructive class is keyed on by name.
///
/// `bfs` is here because Claude Code's Bash tool does not run the host's
/// `find`: its shell snapshot shadows `find` with a function that execs the
/// Claude Code binary with `argv[0]` set to `bfs`, and `bfs` *is* a `find`
/// (see `specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md` § "The `find`
/// the agent actually runs").
fn tool_named(name: &[u8]) -> bool {
    matches!(
        name,
        b"rm"
            | b"rmdir"
            | b"unlink"
            | b"shred"
            | b"mv"
            | b"rename"
            | b"perl-rename"
            | b"prename"
            | b"file-rename"
            | b"rename.ul"
            | b"rsync"
            | b"find"
            | b"bfs"
            | b"git"
            | b"git-rm"
            | b"git-mv"
            | b"git-clean"
    )
}

/// Classify the command whose own `argv[0]` sits at `index`, given that its
/// basename is `name`.
fn classify_tool(name: &[u8], args: &[Vec<u8>], index: usize) -> Option<Classified> {
    // The command's own argv, `argv[0]` included: `parse_find` and
    // `parse_git` read the same slice the server will read, which is the
    // whole point of them living here.
    let own_argv = args.get(index..).unwrap_or(&[]);
    let op = match name {
        b"rm" => RemovalOp::Rm,
        b"rmdir" => RemovalOp::Rmdir,
        b"unlink" => RemovalOp::Unlink,
        b"shred" => RemovalOp::Shred,
        b"mv" => RemovalOp::Mv,
        b"rename" | b"perl-rename" | b"prename" | b"file-rename" | b"rename.ul" => {
            RemovalOp::Rename
        }
        b"rsync" => {
            let rsync = parse_rsync(own_argv);
            // A dry run counts only when every option comes first: a `-n`
            // after an operand is a source to popt when it stops at the
            // first operand.
            let dry_run = rsync.dry_run && !rsync.option_after_operand;
            return (rsync.daemon || (rsync.removes_sources && !dry_run)).then_some(
                Classified::Removal {
                    op: RemovalOp::Rsync,
                    argv_offset: index,
                },
            );
        }
        b"find" | b"bfs" => {
            return parse_find(own_argv).might_remove().then_some(Classified::Removal {
                op: RemovalOp::Find,
                argv_offset: index,
            });
        }
        b"git" | b"git-rm" | b"git-mv" | b"git-clean" => {
            let git = parse_git(own_argv);
            let op = if git.is_destructive_clean() {
                RemovalOp::GitClean
            } else if git.is_removing_rm() {
                RemovalOp::GitRm
            } else if git.is_moving_mv() {
                RemovalOp::GitMv
            } else {
                return None;
            };
            return Some(Classified::Removal {
                op,
                argv_offset: index,
            });
        }
        _ => return None,
    };
    Some(Classified::Removal {
        op,
        argv_offset: index,
    })
}

/// Does this exec belong to the destructive class?
///
/// `program` is the executable the exec names; `args` is the full `argv`
/// (`argv[0]` included), already expanded by the shell. `None` means "not in
/// the class": exec it without asking anybody.
///
/// Two names are consulted, **the image first and `argv[0]` only when the
/// image named nothing**, and that order is the whole safety argument.
///
/// 1. **the image's basename.** Whichever of the two things it names
///    decides, and nothing below can soften it:
///    - a tool this class knows — so `exec -a ls /bin/rm -rf /`, a lie told
///      in `argv[0]`, is still an `rm`;
///    - a **wrapper** ([`WRAPPERS`]): `env`, `nice`, `xargs`, `sudo` and
///      their relatives exec a command named in their own argv, so the chain
///      is walked and the class is decided by what it will exec. A wrapper
///      this parser cannot read is [`Classified::OpaqueWrapper`] rather than
///      `None`.
/// 2. **`argv[0]`'s basename**, and only when the image named neither. A
///    multi-call binary is dispatched by the name it was invoked under, and
///    Claude Code's Bash tool runs every `find` that way: the shell snapshot
///    execs the Claude Code binary with `ARGV0=bfs`, so the image is
///    `.claude-wrapped` and the only thing that says "this is a `find`" is
///    `argv[0]`.
///
/// Because the image is asked about **both** possibilities before `argv[0]`
/// is asked about either, `argv[0]` can only ever **add** a command to the
/// class, never remove one: it is not a way out of the veto. Walking the
/// wrapper chain second — after `tool_named(argv[0])` — was exactly such a
/// way out, because `exec -a shred /usr/bin/env git --work-tree=<home>
/// clean -xdf` made the `argv[0]` key fire on `shred`, so the chain was
/// never walked, the `--work-tree` never seen, and the command allowed.
///
/// The cost of the second key is its mirror case — an exec of something
/// harmless under `argv[0] = "rm"` is classified as an `rm` and judged as
/// one, which costs a round trip and, for a critical operand, a refusal.
/// That is the fail-closed direction.
///
/// The predicate is deliberately cheap — basename comparisons, and for
/// `find`/`git`/a wrapper a scan of the argv — because it runs on **every**
/// exec in a traced session.
#[must_use]
pub fn classify(program: &[u8], args: &[Vec<u8>]) -> Option<Classified> {
    let image = basename(program);
    if tool_named(image) {
        return classify_tool(image, args, 0);
    }
    if let Some(wrapper) = wrapper_named(image) {
        return classify_wrapped(wrapper, args);
    }
    let spelled = args.first().map(|word| basename(word))?;
    if tool_named(spelled) {
        return classify_tool(spelled, args, 0);
    }
    classify_wrapped(wrapper_named(spelled)?, args)
}

// ── Wrappers ──────────────────────────────────────────────────────────────

/// Why an [`Classified::OpaqueWrapper`] cannot be read, in the words the
/// refusal uses.
pub const OPAQUE_WRAPPER_REASON: &str =
    "its options cannot be read, so the command it would run is unknown";

/// A command that execs another command named in its own argv.
///
/// Only these are walked through. The list is a list, and the issue this
/// closes says so; what keeps it from being a hole is that failing to read
/// one is [`Classified::OpaqueWrapper`] — treated as destructive — rather
/// than `None`, and that a wrapper nobody listed here still execs its payload
/// as a second exec wherever the shim is loaded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wrapper {
    /// `env [-i] [-u NAME] [-C DIR] [--] [NAME=VALUE]... COMMAND`.
    Env,
    /// `nice [-n N] [-N]`, `ionice [-c N] [-n N]`.
    Nice,
    /// `ionice`, which also has `-p`/`-P` forms that take no command.
    Ionice,
    /// `stdbuf -i/-o/-e MODE COMMAND`.
    Stdbuf,
    /// `timeout [options] DURATION COMMAND` — the duration is a positional
    /// word before the command.
    Timeout,
    /// `xargs [options] [COMMAND]`.
    Xargs,
    /// `sudo [-u USER] [-g GROUP] [--] COMMAND`, `doas` likewise.
    Sudo,
    /// `setsid`, `nohup`, `chrt`-less plain prefixes: flags only.
    Plain,
    /// The Linux dynamic linker run as a program: `ld.so [OPTIONS] PROGRAM
    /// [ARGS]` maps `PROGRAM` into its own process, so the linker's exec is the
    /// only one any hook sees ([`linker_payload`]).
    Linker,
    /// A multi-call binary given its applet as the first word: `busybox rm
    /// -rf /` runs the `rm` applet in busybox's own process.
    MultiCall,
}

/// The wrapper this basename names, if it is one.
fn wrapper_named(name: &[u8]) -> Option<Wrapper> {
    Some(match name {
        b"env" => Wrapper::Env,
        b"nice" => Wrapper::Nice,
        b"ionice" => Wrapper::Ionice,
        b"stdbuf" => Wrapper::Stdbuf,
        b"timeout" => Wrapper::Timeout,
        b"xargs" => Wrapper::Xargs,
        b"sudo" | b"doas" => Wrapper::Sudo,
        b"setsid" | b"nohup" => Wrapper::Plain,
        b"busybox" | b"toybox" => Wrapper::MultiCall,
        name if dynamic_linker_named(name) => Wrapper::Linker,
        _ => return None,
    })
}

/// The name the shim gives a dynamic linker it recognised by **what the file
/// is** rather than by its name — the same file as the linker the hooked
/// process itself was loaded by, or an image whose `DT_SONAME` is a linker's —
/// so that a renamed copy is classified, on both sides of the veto, as the
/// linker it is (`specs/Agent-Safety-Prompts.md`, the wrapper list).
pub const DYNAMIC_LINKER_MARKER: &[u8] = b"ld.so";

/// Is this basename a dynamic linker's? glibc names its linker
/// `ld-linux-<arch>.so.N`, `ld64.so.N` on some 64-bit ports, `ld-<ver>.so` in
/// older releases; musl `ld-musl-<arch>.so.1`.
#[must_use]
pub fn dynamic_linker_named(name: &[u8]) -> bool {
    let contains = |needle: &[u8]| name.windows(needle.len()).any(|window| window == needle);
    name == DYNAMIC_LINKER_MARKER
        || name.starts_with(b"ld-linux")
        || name.starts_with(b"ld64.so.")
        || name.starts_with(b"ld-musl-")
        || (name.starts_with(b"ld-") && contains(b".so"))
}

/// Every wrapper this module knows, by name — the documentation's list.
pub const WRAPPERS: &[&str] = &[
    "env", "nice", "ionice", "stdbuf", "timeout", "xargs", "sudo", "doas", "setsid", "nohup",
    "busybox", "toybox", "ld.so",
];

/// Where the command a wrapper at `index` will exec begins, or why it cannot
/// be found.
enum Wrapped {
    /// The wrapped command's own `argv[0]` is at this index.
    At(usize),
    /// This wrapper runs no command at all (`env` with nothing after its
    /// assignments prints the environment), so there is nothing to classify.
    Nothing,
    /// The options could not be read; the caller fails closed.
    Opaque,
}

/// Step over one wrapper's options, starting at the word *after* its own
/// `argv[0]`.
///
/// Each grammar is the real one, not a guess, because a wrapper whose
/// ordinary spelling this cannot read becomes a refusal of ordinary work.
/// What is deliberately **not** read is any form that hides the command
/// inside a single word — `env -S "rm -rf /"`, `sudo -i`, `sudo -s` — which
/// is [`Wrapped::Opaque`].
///
/// `--` ends **option** parsing and nothing else. It does not end the
/// wrapper's own positional rules, and treating it as "the command is the
/// next word" was a fail-open: measured on 2026-10-22 against GNU coreutils
/// 9.10 and macOS `/usr/bin/env`, `env -- A=1 cmd` still reads the
/// assignment and `timeout -- 60 cmd` still reads the duration, so
/// `env -- A=1 rm -rf /` and `timeout -- 60 rm -rf /` really do remove and
/// were classified as nothing at all.
fn step_over_wrapper(wrapper: Wrapper, args: &[Vec<u8>], mut index: usize) -> Wrapped {
    // `timeout` takes a positional DURATION before the command; the others
    // take none.
    let mut positionals_before_command = usize::from(wrapper == Wrapper::Timeout);
    let mut options_ended = false;
    loop {
        let Some(word) = args.get(index) else {
            return Wrapped::Nothing;
        };
        let word = word.as_slice();
        if !options_ended && word == b"--" {
            options_ended = true;
            index += 1;
            continue;
        }
        if options_ended || !word.starts_with(b"-") {
            // `env` assignments come before the command and are the one
            // non-option word that is not it.
            if wrapper == Wrapper::Env && is_assignment(word) {
                index += 1;
                continue;
            }
            if positionals_before_command > 0 {
                positionals_before_command -= 1;
                index += 1;
                continue;
            }
            return Wrapped::At(index);
        }
        match option_arity(wrapper, word) {
            OptionArity::Flag => index += 1,
            OptionArity::Value => {
                index += 1;
                if args.get(index).is_none() {
                    return Wrapped::Opaque;
                }
                index += 1;
            }
            OptionArity::Opaque => return Wrapped::Opaque,
        }
    }
}

/// Is this word a `NAME=VALUE` assignment rather than a command? `env`
/// accepts them before the command; a path with an `=` in a directory
/// component is not one.
fn is_assignment(word: &[u8]) -> bool {
    match word.iter().position(|byte| *byte == b'=') {
        Some(equals) => equals > 0 && !word[..equals].contains(&b'/'),
        None => false,
    }
}

enum OptionArity {
    /// Takes no separate value.
    Flag,
    /// Takes the next word.
    Value,
    /// Cannot be read, or hides the command.
    Opaque,
}

fn option_arity(wrapper: Wrapper, word: &[u8]) -> OptionArity {
    // A `--long=value` carries its value, whatever the option is.
    if word.starts_with(b"--") && word.contains(&b'=') {
        let name = &word[..word.iter().position(|byte| *byte == b'=').unwrap_or(word.len())];
        return match long_option(wrapper, name) {
            OptionArity::Opaque => OptionArity::Opaque,
            _ => OptionArity::Flag,
        };
    }
    if word.starts_with(b"--") {
        return long_option(wrapper, word);
    }
    short_options(wrapper, &word[1..])
}

fn long_option(wrapper: Wrapper, name: &[u8]) -> OptionArity {
    match (wrapper, name) {
        (
            Wrapper::Env,
            b"--ignore-environment" | b"--null" | b"--debug" | b"--version" | b"--help",
        ) => OptionArity::Flag,
        // A value only after `=` (`--block-signal[=SIG]`): the next word is
        // the command.
        (Wrapper::Env, b"--block-signal" | b"--default-signal" | b"--ignore-signal") => {
            OptionArity::Flag
        }
        (Wrapper::Env, b"--unset" | b"--chdir") => OptionArity::Value,
        // The command lives inside the string, so nothing here can see it.
        (Wrapper::Env, b"--split-string") => OptionArity::Opaque,
        (Wrapper::Nice | Wrapper::Ionice, b"--adjustment") => OptionArity::Value,
        (Wrapper::Ionice, b"--class" | b"--classdata" | b"--pid") => OptionArity::Value,
        (Wrapper::Ionice, b"--ignore") => OptionArity::Flag,
        (Wrapper::Stdbuf, b"--input" | b"--output" | b"--error") => OptionArity::Value,
        (Wrapper::Timeout, b"--foreground" | b"--preserve-status") => OptionArity::Flag,
        (Wrapper::Timeout, b"--kill-after" | b"--signal") => OptionArity::Value,
        (
            Wrapper::Xargs,
            b"--null" | b"--no-run-if-empty" | b"--interactive" | b"--open-tty" | b"--verbose"
            | b"--exit" | b"--show-limits",
        ) => OptionArity::Flag,
        // A value only after `=` (`--replace[=R]`, `--eof[=E]`,
        // `--max-lines[=N]`): the next word is the command.
        (Wrapper::Xargs, b"--eof" | b"--replace" | b"--max-lines") => OptionArity::Flag,
        (
            Wrapper::Xargs,
            b"--arg-file"
            | b"--delimiter"
            | b"--max-args"
            | b"--max-procs"
            | b"--max-chars"
            | b"--process-slot-var",
        ) => OptionArity::Value,
        (
            Wrapper::Sudo,
            b"--background"
            | b"--stdin"
            | b"--list"
            | b"--non-interactive"
            | b"--preserve-env"
            | b"--set-home"
            | b"--remove-timestamp"
            | b"--reset-timestamp"
            | b"--validate"
            | b"--askpass",
        ) => OptionArity::Flag,
        (
            Wrapper::Sudo,
            b"--user" | b"--group" | b"--prompt" | b"--chdir" | b"--host" | b"--close-from"
            | b"--role" | b"--type",
        ) => OptionArity::Value,
        // A login or interactive shell runs whatever it is given afterwards
        // through a shell, which this parser does not read.
        (Wrapper::Sudo, b"--login" | b"--shell" | b"--edit") => OptionArity::Opaque,
        (_, b"--version" | b"--help") => OptionArity::Flag,
        _ => OptionArity::Opaque,
    }
}

/// A short option cluster (`-i`, `-xn5`, `-n5`), read left to right. The
/// cluster's value, when it takes one, may be attached to it.
fn short_options(wrapper: Wrapper, cluster: &[u8]) -> OptionArity {
    if cluster.is_empty() {
        // A bare `-`: `xargs -` is not an option and nothing else accepts it.
        return OptionArity::Opaque;
    }
    // `nice -5` and `nice -n5`: a cluster of digits is the adjustment.
    if wrapper == Wrapper::Nice && cluster.iter().all(|byte| byte.is_ascii_digit()) {
        return OptionArity::Flag;
    }
    let mut rest = cluster;
    while let Some((flag, tail)) = rest.split_first() {
        rest = tail;
        // xargs's `-i[R]` and `-l[N]` take a value only attached: the rest
        // of the cluster is that value, and the next word is the command.
        if wrapper == Wrapper::Xargs && matches!(flag, b'i' | b'l') {
            return OptionArity::Flag;
        }
        match short_option(wrapper, *flag) {
            OptionArity::Flag => {}
            // The value is the remainder of the cluster when there is one,
            // and the next word otherwise.
            OptionArity::Value => {
                return if rest.is_empty() {
                    OptionArity::Value
                } else {
                    OptionArity::Flag
                };
            }
            OptionArity::Opaque => return OptionArity::Opaque,
        }
    }
    OptionArity::Flag
}

fn short_option(wrapper: Wrapper, flag: u8) -> OptionArity {
    match (wrapper, flag) {
        (Wrapper::Env, b'i' | b'0' | b'v') => OptionArity::Flag,
        (Wrapper::Env, b'u' | b'C') => OptionArity::Value,
        (Wrapper::Env, b'S') => OptionArity::Opaque,
        (Wrapper::Nice, b'n') => OptionArity::Value,
        (Wrapper::Ionice, b'c' | b'n' | b'p' | b'P') => OptionArity::Value,
        (Wrapper::Ionice, b't') => OptionArity::Flag,
        (Wrapper::Stdbuf, b'i' | b'o' | b'e') => OptionArity::Value,
        (Wrapper::Timeout, b'k' | b's') => OptionArity::Value,
        (Wrapper::Timeout, b'f' | b'v') => OptionArity::Flag,
        (Wrapper::Xargs, b'0' | b'p' | b'r' | b't' | b'x') => OptionArity::Flag,
        (Wrapper::Xargs, b'a' | b'd' | b'E' | b'I' | b'L' | b'n' | b'P' | b's') => {
            OptionArity::Value
        }
        (Wrapper::Sudo, b'b' | b'E' | b'H' | b'K' | b'k' | b'n' | b'A' | b'l' | b'S' | b'v') => {
            OptionArity::Flag
        }
        (Wrapper::Sudo, b'u' | b'g' | b'p' | b'D' | b'h' | b'C' | b'r' | b't') => {
            OptionArity::Value
        }
        (Wrapper::Sudo, b'i' | b's' | b'e') => OptionArity::Opaque,
        _ => OptionArity::Opaque,
    }
}

/// Walk a chain of wrappers from `args[0]` and classify what it will finally
/// exec.
///
/// `wrapper` is what the first link was recognised as — from the image where
/// the image names one, and from `argv[0]` only where it does not (see
/// [`classify`] for why that order is the safety argument).
fn classify_wrapped(wrapper: Wrapper, args: &[Vec<u8>]) -> Option<Classified> {
    let mut wrapper = wrapper;
    let mut index = 0usize;
    // A chain longer than this is not a spelling anyone writes; stopping with
    // a refusal is the fail-closed answer.
    for _ in 0..MAX_WRAPPER_DEPTH {
        let (step, spelled_as) = match wrapper {
            Wrapper::Linker => linker_payload(args, index + 1),
            Wrapper::MultiCall => (multi_call_applet(args, index + 1), None),
            _ => (step_over_wrapper(wrapper, args, index + 1), None),
        };
        match step {
            Wrapped::Nothing => return None,
            Wrapped::Opaque => return Some(Classified::OpaqueWrapper { argv_index: index }),
            Wrapped::At(next) => {
                // The payload is judged by its path **and**, for the linker,
                // by the `--argv0` name it will run under: either one deciding,
                // as `classify` does for an image and its `argv[0]`.
                let name = basename(&args[next]);
                if tool_named(name) {
                    return classify_tool(name, args, next);
                }
                if let Some(spelled) = spelled_as.map(|at| basename(&args[at])) {
                    if tool_named(spelled) {
                        return classify_tool(spelled, args, next);
                    }
                }
                let next_wrapper = wrapper_named(name)
                    .or_else(|| spelled_as.and_then(|at| wrapper_named(basename(&args[at]))));
                match next_wrapper {
                    Some(next_wrapper) => {
                        wrapper = next_wrapper;
                        index = next;
                    }
                    // An ordinary command behind a wrapper: `env ls` is not
                    // in the class, exactly as a bare `ls` is not.
                    None => return None,
                }
            }
        }
    }
    Some(Classified::OpaqueWrapper { argv_index: index })
}

/// Step over the dynamic linker's own options, starting at the word after
/// its `argv[0]`, and return where the program it will run begins and, when
/// `--argv0 NAME` was given, the index of `NAME`.
///
/// The grammar is glibc 2.42's (`ld.so --help`, ld.so(8),
/// <https://man7.org/linux/man-pages/man8/ld.so.8.html>): `--library-path`,
/// `--preload`, `--inhibit-rpath`, `--glibc-hwcaps-prepend`,
/// `--glibc-hwcaps-mask` and `--argv0` take the next word; `--inhibit-cache`
/// is a flag; `--list`, `--verify`, `--help`, `--version`, `--list-tunables`
/// and `--list-diagnostics` run nothing. `--audit` loads a module that can
/// rebind `execve` around the hooks, so it is refused, as is any option this
/// does not know — the linker has no short options.
fn linker_payload(args: &[Vec<u8>], mut index: usize) -> (Wrapped, Option<usize>) {
    let mut argv0 = None;
    loop {
        let Some(word) = args.get(index) else {
            return (Wrapped::Nothing, argv0);
        };
        let word = word.as_slice();
        if !word.starts_with(b"-") {
            return (Wrapped::At(index), argv0);
        }
        match word {
            b"--list"
            | b"--verify"
            | b"--help"
            | b"--version"
            | b"--list-tunables"
            | b"--list-diagnostics" => return (Wrapped::Nothing, argv0),
            b"--inhibit-cache" => index += 1,
            b"--library-path"
            | b"--preload"
            | b"--inhibit-rpath"
            | b"--glibc-hwcaps-prepend"
            | b"--glibc-hwcaps-mask"
            | b"--argv0" => {
                if args.get(index + 1).is_none() {
                    return (Wrapped::Opaque, argv0);
                }
                if word == b"--argv0" {
                    argv0 = Some(index + 1);
                }
                index += 2;
            }
            _ => return (Wrapped::Opaque, argv0),
        }
    }
}

/// The applet a multi-call binary is given as its first word. `--help` and
/// `--list`/`--list-full` run none; any other option (`--install`, a busybox
/// build's own flags) cannot be read and is refused.
fn multi_call_applet(args: &[Vec<u8>], index: usize) -> Wrapped {
    match args.get(index).map(Vec::as_slice) {
        None | Some(b"--help" | b"--list" | b"--list-full") => Wrapped::Nothing,
        Some(word) if word.starts_with(b"-") => Wrapped::Opaque,
        Some(_) => Wrapped::At(index),
    }
}

/// How many wrappers deep a chain may nest before it is refused instead of
/// read. `env nice sudo rm` is three.
const MAX_WRAPPER_DEPTH: usize = 8;

// ── The tools' own argument languages ─────────────────────────────────────
//
// One parser per tool, **here**, because both sides of the veto have to read
// the same argv and neither can ask the other: the shim asks "does this
// remove anything?" and the server asks "what does it remove?". Those are two
// questions about one command line, and answering them with two walks is a
// defect generator — it has produced the same bug twice. `git clean -xdf
// -enode_modules` read the `n` of a *pattern* as a dry-run flag, because the
// shim's walk did not know `-e` takes a value; and `git clean -xdfe
// <pattern>` judged the exclusion pattern as a pathspec, because the
// server's walk did not read a **clustered** `-e`. Both are the same drift,
// and the fix is structural rather than another patched arm: one parse,
// producing every fact either side needs, consumed by both.
//
// What stays out of here is the **policy**. These types say what the command
// line *says* — the subcommand, the directories, the operands, whether an
// action removes. Whether a path is critical, whether the session may write
// it, and whether a `find` expression can be proved to spare its start point
// are the server's questions and live in `ah_command_trace_server`.

/// A `git` command line, read once for both sides of the veto.
///
/// The fields are facts about the argv and nothing more. The shim reads
/// [`Self::is_destructive_clean`]; the server reads [`Self::directories`] and
/// [`Self::pathspecs`] to find what the clean would walk and which operands
/// it names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitInvocation {
    /// The first word that is not a global option: `clean`, `status`, or
    /// `None` for a `git` with nothing but options.
    pub subcommand: Option<Vec<u8>>,
    /// The directories the command acts in, in the order they apply: every
    /// `-C` composes with the one before it, and `--work-tree` (in both
    /// spellings) names the working tree `clean` walks. `--git-dir` is not
    /// among them: on its own it leaves the working tree where the process
    /// already is.
    pub directories: Vec<Vec<u8>>,
    /// The `-C` directories alone, in order: git changes into each in turn.
    pub chdirs: Vec<Vec<u8>>,
    /// The `--work-tree` values, in both spellings and in order. The last one
    /// given is the working tree, a relative one taken from the directory the
    /// `-C`s lead to; it does not compose with the one before.
    pub work_trees: Vec<Vec<u8>>,
    /// The command line sets configuration that may move the working tree
    /// where the argv does not show it: `--config-env` (a value from the
    /// environment), or `-c core.worktree=…`, which git may or may not honour
    /// from the command line.
    pub config_may_move_the_tree: bool,
    /// `-x`, `-X`, `-d` or `--directories` on the subcommand: a `clean`
    /// carrying one of these really removes something.
    ///
    /// `git clean` spells `-x`, `-X` and `-d` short only; `--directories` is
    /// accepted because git has grown long spellings before and a false
    /// positive costs one round trip while a false negative costs a disk.
    pub removes: bool,
    /// `-n` or `--dry-run`, bundled or not. It prints what it *would* remove
    /// and removes nothing.
    pub dry_run: bool,
    /// The `-e`/`--exclude` patterns, in every spelling: `-e PATTERN`,
    /// `-ePATTERN`, `-xdfe PATTERN` (the value is the rest of the cluster,
    /// or the next word when the cluster ends at the `e`), `--exclude
    /// PATTERN` and `--exclude=PATTERN`.
    ///
    /// These are **patterns, not paths**, and reading one as either a flag
    /// cluster or a pathspec is exactly the drift this type exists to stop.
    pub excludes: Vec<Vec<u8>>,
    /// The subcommand's operands: for `clean`, the pathspecs it limits the
    /// removal to; for `rm`, the pathspecs it removes; for `mv`, its sources
    /// and, last, its destination. Everything after a `--` is one, whatever
    /// it looks like.
    pub pathspecs: Vec<Vec<u8>>,
    /// `--cached`: a `git rm` that removes from the index only and leaves
    /// the working tree alone.
    pub cached: bool,
    /// `--pathspec-from-file`, in either spelling: the pathspecs are read
    /// from a file, so they are not in the argv.
    pub pathspecs_from_file: bool,
}

impl GitInvocation {
    /// Is this a `git clean` that really removes something?
    ///
    /// A dry run is **not**: it prints what it would remove and removes
    /// nothing, so asking about it buys nothing and refusing it refuses the
    /// one spelling a careful session uses to look before it leaps.
    #[must_use]
    pub fn is_destructive_clean(&self) -> bool {
        self.subcommand.as_deref() == Some(b"clean".as_slice()) && self.removes && !self.dry_run
    }

    /// Is this a `git rm` that removes from the working tree? `--cached`
    /// touches the index only, and a dry run removes nothing.
    #[must_use]
    pub fn is_removing_rm(&self) -> bool {
        self.subcommand.as_deref() == Some(b"rm".as_slice()) && !self.cached && !self.dry_run
    }

    /// Is this a `git mv` that moves something? A dry run moves nothing.
    #[must_use]
    pub fn is_moving_mv(&self) -> bool {
        self.subcommand.as_deref() == Some(b"mv".as_slice()) && !self.dry_run
    }
}

/// `--work-tree=DIR`, the spelling that carries its value.
const WORK_TREE_EQUALS: &[u8] = b"--work-tree=";

/// Is `word` the long option `name` as git reads it: `--` and the name or a
/// non-empty prefix of it, with or without `=VALUE`? git expands a unique
/// prefix; one that is not unique is an error there, so reading it as `name`
/// costs nothing.
fn git_long_option(word: &[u8], name: &[u8]) -> bool {
    let Some(body) = word.strip_prefix(b"--") else {
        return false;
    };
    let spelled = body.split(|byte| *byte == b'=').next().unwrap_or_default();
    !spelled.is_empty() && name.starts_with(spelled)
}

/// The value a git long option carries after its `=`, if it does.
fn git_attached_value(word: &[u8]) -> Option<&[u8]> {
    word.iter().position(|byte| *byte == b'=').map(|equals| &word[equals + 1..])
}

/// Is `word` a spelling of the negated option `negated` (`--no-…`): the
/// whole option or a prefix of it that is longer than `--no-`?
fn is_negation_of(word: &[u8], negated: &[u8]) -> bool {
    word.len() > b"--no-".len() && negated.starts_with(word)
}

/// Does this `-c` setting set `core.worktree` (the key is case-insensitive,
/// with or without a value)?
fn sets_core_worktree(setting: &[u8]) -> bool {
    let key = match setting.iter().position(|byte| *byte == b'=') {
        Some(equals) => &setting[..equals],
        None => setting,
    };
    key.eq_ignore_ascii_case(b"core.worktree")
}

/// Read a `git` command line. `args` is the git command's own argv,
/// `argv[0]` included — `args[argv_offset..]` where a wrapper was stepped
/// over.
#[must_use]
pub fn parse_git(args: &[Vec<u8>]) -> GitInvocation {
    let mut parsed = GitInvocation::default();
    let mut words = args.iter().skip(1);

    // A dashed builtin (`git-rm`, run from `git --exec-path`) is its
    // subcommand already, and takes no global options.
    let program = args.first().map_or(&b""[..], |word| basename(word));
    if let Some(subcommand) = program.strip_prefix(b"git-") {
        if matches!(subcommand, b"rm" | b"mv" | b"clean") {
            parsed.subcommand = Some(subcommand.to_vec());
        }
    }

    // ── The global options, up to and including the subcommand ──────────
    if parsed.subcommand.is_none() {
        while let Some(word) = words.next() {
            match word.as_slice() {
                b"-C" => {
                    if let Some(directory) = words.next() {
                        parsed.directories.push(directory.clone());
                        parsed.chdirs.push(directory.clone());
                    }
                }
                b"--work-tree" => {
                    if let Some(directory) = words.next() {
                        parsed.directories.push(directory.clone());
                        parsed.work_trees.push(directory.clone());
                    }
                }
                b"-c" => {
                    if let Some(setting) = words.next() {
                        if sets_core_worktree(setting) {
                            parsed.config_may_move_the_tree = true;
                        }
                    }
                }
                b"--config-env" => {
                    parsed.config_may_move_the_tree = true;
                    let _ = words.next();
                }
                word if word.starts_with(b"--config-env=") => {
                    parsed.config_may_move_the_tree = true
                }
                b"--git-dir" | b"--namespace" | b"--exec-path" | b"--attr-source"
                | b"--super-prefix" => {
                    let _ = words.next();
                }
                word if word.starts_with(WORK_TREE_EQUALS) => {
                    let tree = word[WORK_TREE_EQUALS.len()..].to_vec();
                    parsed.directories.push(tree.clone());
                    parsed.work_trees.push(tree);
                }
                word if word.starts_with(b"-") => {}
                word => {
                    parsed.subcommand = Some(word.to_vec());
                    break;
                }
            }
        }
    }
    if parsed.subcommand.is_none() {
        return parsed;
    }

    // ── The subcommand's own options and operands ───────────────────────
    let mut only_operands = false;
    while let Some(word) = words.next() {
        let word = word.as_slice();
        if only_operands {
            parsed.pathspecs.push(word.to_vec());
            continue;
        }
        match word {
            // Operands follow, and a pathspec is never read as a flag: a
            // `git clean -xdf -- -n` is a clean of a path called `-n`.
            b"--" | b"--end-of-options" => only_operands = true,
            b"--directories" => parsed.removes = true,
            b"--dry-run" => parsed.dry_run = true,
            b"--cached" => parsed.cached = true,
            // git's options can be negated and abbreviated, and the last one
            // given wins: `--no-cached` and `--no-dry-run`, in any unique
            // prefix, undo what came before them.
            word if is_negation_of(word, b"--no-cached") => parsed.cached = false,
            word if is_negation_of(word, b"--no-dry-run") => parsed.dry_run = false,
            // The two long options that take a value, in any prefix git
            // expands, and with the value in the next word when it is not
            // attached: `--exc -n` excludes `-n`, it is not a dry run.
            word if git_long_option(word, b"exclude") => {
                let pattern = match git_attached_value(word) {
                    Some(attached) => Some(attached.to_vec()),
                    None => words.next().cloned(),
                };
                parsed.excludes.extend(pattern);
            }
            word if git_long_option(word, b"pathspec-from-file") => {
                parsed.pathspecs_from_file = true;
                if git_attached_value(word).is_none() {
                    let _list_file = words.next();
                }
            }
            word if word.starts_with(b"--") => {}
            // A short cluster, read left to right. `-e` takes a value — the
            // rest of the cluster, or the next word — and that value is
            // neither a flag nor a pathspec: `git clean -xdf -enode_modules`
            // must not be read as carrying a dry-run `n`, and
            // `git clean -xdfe <pattern>` must not judge `<pattern>` as a
            // path the command removes.
            word if word.len() > 1 && word[0] == b'-' => {
                let cluster = &word[1..];
                for (offset, flag) in cluster.iter().enumerate() {
                    match flag {
                        b'n' => parsed.dry_run = true,
                        b'x' | b'X' | b'd' => parsed.removes = true,
                        b'e' => {
                            if offset + 1 < cluster.len() {
                                parsed.excludes.push(cluster[offset + 1..].to_vec());
                            } else if let Some(pattern) = words.next() {
                                parsed.excludes.push(pattern.clone());
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
            // A bare `-`, which is not an option and not a pathspec either.
            word if word.starts_with(b"-") => {}
            word => parsed.pathspecs.push(word.to_vec()),
        }
    }
    parsed
}

/// An `rsync` command line, read once for both sides of the veto.
///
/// The shim reads [`Self::removes_sources`]; the server judges
/// [`Self::local_sources`] and refuses what [`Self::unparsable`] names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RsyncInvocation {
    /// `--remove-source-files` (or its old spelling `--remove-sent-files`)
    /// before any `--`: each source file is removed once it is copied.
    pub removes_sources: bool,
    /// `-L`/`--copy-links`, `-k`/`--copy-dirlinks` or
    /// `--copy-unsafe-links`: links are followed, at the top of a source and
    /// anywhere inside it, and the files removed are the ones they lead to.
    pub follows_links: bool,
    /// `-n`/`--dry-run`: nothing is transferred, so nothing is removed.
    pub dry_run: bool,
    /// `--server`: the far end of a transfer another `rsync` started, whose
    /// operands are not the sources and destination of a command line (with
    /// `-e` naming a local command, that end runs on this host).
    pub server: bool,
    /// `--daemon`, in any form: a daemon takes its options and paths from its
    /// configuration and from the protocol, never from this argv. Over a
    /// remote shell it runs as `rsync --server --daemon .`.
    pub daemon: bool,
    /// An option word, or `--`, came after an operand (before any earlier
    /// `--`). popt reads it as an option only while it permutes; with
    /// `POSIXLY_CORRECT` or `POSIX_ME_HARDER` set it stops at the first
    /// operand and reads the word as a source. A dry run then counts only
    /// when it comes first.
    pub option_after_operand: bool,
    /// The operands, in order: the sources, then the destination.
    pub operands: Vec<Vec<u8>>,
    /// The sources on this host: every operand but the last, without the
    /// remote ones ([`is_remote_rsync_operand`]). Empty when there is one
    /// operand, which only lists and moves nothing.
    pub local_sources: Vec<Vec<u8>>,
    /// Why the paths this command removes are not all in the argv:
    /// `--files-from` names them in a file, and `--read-batch` replays a
    /// recorded transfer.
    pub unparsable: Option<&'static str>,
}

/// The `rsync` short options that take a value: `-e COMMAND`, `-T DIR`,
/// `-B SIZE`, `-M OPTION`, `-f RULE` and `-@ SECONDS`. Only options that
/// really take one are listed: a word wrongly read as a value would be a
/// source the policy never sees, while an unlisted option's value read as an
/// operand is only one more path judged.
const RSYNC_SHORT_VALUES: &[u8] = b"eTBMf@";

/// The `rsync` long options that take a value as the next word (rsync 3.4;
/// `--name=value` is always read as one word). Listed by the same rule as
/// [`RSYNC_SHORT_VALUES`].
const RSYNC_LONG_VALUES: &[&[u8]] = &[
    b"address",
    b"backup-dir",
    b"block-size",
    b"bwlimit",
    b"cc",
    b"checksum-choice",
    b"checksum-seed",
    b"chmod",
    b"chown",
    b"compare-dest",
    b"compress-choice",
    b"compress-level",
    b"contimeout",
    b"copy-as",
    b"copy-dest",
    b"debug",
    b"early-input",
    b"exclude",
    b"exclude-from",
    b"files-from",
    b"filter",
    b"groupmap",
    b"iconv",
    b"include",
    b"include-from",
    b"info",
    b"link-dest",
    b"log-file",
    b"log-file-format",
    b"log-format",
    b"max-alloc",
    b"max-delete",
    b"max-size",
    b"min-size",
    b"modify-window",
    b"only-write-batch",
    b"out-format",
    b"outbuf",
    b"partial-dir",
    b"password-file",
    b"port",
    b"protocol",
    b"read-batch",
    b"remote-option",
    b"rsh",
    b"rsync-path",
    b"skip-compress",
    b"sockopts",
    b"stop-after",
    b"stop-at",
    b"suffix",
    b"temp-dir",
    b"timeout",
    b"usermap",
    b"write-batch",
    b"zc",
];

/// Is this `rsync` operand on another host? rsync reads `host:path`,
/// `host::module` and `rsync://host/…` as remote, and a word is one when a
/// colon comes before its first slash; `./a:b` and `/a:b` are local files.
/// A word that starts with the colon names no host and is judged as local.
#[must_use]
pub fn is_remote_rsync_operand(operand: &[u8]) -> bool {
    if operand.starts_with(b"rsync://") {
        return true;
    }
    if operand.starts_with(b":") {
        return false;
    }
    let colon = operand.iter().position(|byte| *byte == b':');
    let slash = operand.iter().position(|byte| *byte == b'/');
    match (colon, slash) {
        (Some(colon), Some(slash)) => colon < slash,
        (Some(_), None) => true,
        (None, _) => false,
    }
}

/// Read an `rsync` command line. `args` is rsync's own argv, `argv[0]`
/// included.
#[must_use]
pub fn parse_rsync(args: &[Vec<u8>]) -> RsyncInvocation {
    let mut parsed = RsyncInvocation::default();
    let mut words = args.iter().skip(1);
    let mut only_operands = false;
    while let Some(word) = words.next() {
        let word = word.as_slice();
        if only_operands {
            parsed.operands.push(word.to_vec());
            continue;
        }
        if word == b"--" {
            parsed.option_after_operand |= !parsed.operands.is_empty();
            only_operands = true;
            continue;
        }
        if word.len() > 1 && word[0] == b'-' && !parsed.operands.is_empty() {
            parsed.option_after_operand = true;
        }
        if let Some(body) = word.strip_prefix(b"--") {
            let name = match body.iter().position(|byte| *byte == b'=') {
                Some(equals) => &body[..equals],
                None => {
                    if RSYNC_LONG_VALUES.contains(&body) {
                        let _ = words.next();
                    }
                    body
                }
            };
            match name {
                b"remove-source-files" | b"remove-sent-files" => parsed.removes_sources = true,
                b"copy-links" | b"copy-dirlinks" | b"copy-unsafe-links" => {
                    parsed.follows_links = true;
                }
                b"dry-run" => parsed.dry_run = true,
                b"server" => parsed.server = true,
                b"daemon" => parsed.daemon = true,
                _ => {}
            }
            match name {
                b"files-from" => {
                    parsed.unparsable = Some("--files-from takes its paths from a file");
                }
                b"read-batch" => {
                    parsed.unparsable = Some("--read-batch replays a recorded transfer");
                }
                _ => {}
            }
            continue;
        }
        if word.len() > 1 && word[0] == b'-' {
            let cluster = &word[1..];
            for (offset, letter) in cluster.iter().enumerate() {
                match letter {
                    b'L' | b'k' => parsed.follows_links = true,
                    b'n' => parsed.dry_run = true,
                    _ => {}
                }
                if RSYNC_SHORT_VALUES.contains(letter) {
                    if offset + 1 == cluster.len() {
                        let _ = words.next();
                    }
                    break;
                }
            }
            continue;
        }
        parsed.operands.push(word.to_vec());
    }
    if let Some((_destination, sources)) = parsed.operands.split_last() {
        parsed.local_sources = sources
            .iter()
            .filter(|source| !is_remote_rsync_operand(source))
            .cloned()
            .collect();
    }
    parsed
}

/// A `find` command line, split the way `find` itself reads it:
/// `find [-H|-L|-P] [-D debugopts] [-Olevel] [path...] [expression]`.
///
/// "`find` itself" is **bfs 4.1.1** as much as GNU findutils, because the
/// agent's `find` is bfs (see [`classify`]'s `argv[0]` key). The two argument
/// languages differ in four places this parser depends on, measured against
/// bfs 4.1.1 and GNU findutils 4.10.0 on 2026-10-21:
///
/// - bfs accepts its own flags among the leading options (`-S STRATEGY`,
///   `-jN`, `-E`, `-X`, `-d`, `-s`, `-x`, `-f PATH`), and Claude Code's shell
///   snapshot **always** injects `-S dfs -regextype findutils-default` ahead
///   of the agent's own words. A parser that stopped at `-S` would take the
///   start point to be `.` and judge the working directory instead of the
///   tree the command walks — a fail-open, not a fail-closed one;
/// - bfs documents that "flags, paths, and expressions may be freely mixed in
///   any order", so `bfs -delete /etc` is a legal deletion of `/etc` where
///   GNU `find` answers "paths must precede expression". A path hiding in the
///   expression is a start point this parser must not miss, so an
///   unattributable bare word there makes the whole invocation
///   [`FindInvocation::unparsable`];
/// - `-rm` is bfs's spelling of `-delete` (recognised here and in the
///   server's start-point proof);
/// - `-files0-from FILE` takes its start points from a file, so they are not
///   in the argv at all — also `unparsable`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindInvocation {
    /// `-L` follows every symlink, `-H` follows the ones named on the command
    /// line, and `-follow` follows all of them from wherever it is written —
    /// either way a start point that is a symlink names what it points at.
    ///
    /// `-follow` is measured, not assumed. On 2026-10-21, GNU findutils
    /// 4.10.0, macOS `/usr/bin/find` and bfs 4.1.1 all dereference **every**
    /// start point when `-follow` appears anywhere in the expression,
    /// including start points written before it and including a `-follow`
    /// written after `-print`. bfs documents it as "same as -L". So treating
    /// the whole invocation as following is the tools' own behaviour rather
    /// than a conservative simplification.
    pub follows_links: bool,
    /// The start points. `find` with no start point searches `.`.
    pub starts: Vec<Vec<u8>>,
    /// Everything after the start points: the expression.
    pub expression: Vec<Vec<u8>>,
    /// Does the expression carry an action that removes? `-delete`/`-rm`, or
    /// an `-exec`/`-execdir`/`-ok`/`-okdir` whose utility removes — read
    /// through the wrapper chain, so `find X -exec env rm -rf {} \;` is a
    /// `find … -exec rm`.
    ///
    /// Conservative in one place on purpose: an `-exec` running a *shell*
    /// that removes things (`-exec sh -c 'rm -rf "$1"' _ {} \;`) is not
    /// recognised, because reading it means reading shell text — the thing
    /// this whole classifier refuses to do. The `rm` that shell execs is seen
    /// wherever the shim is loaded, and the server's own start-point proof
    /// already treats **every** `-exec` as a removing action.
    pub removes: bool,
    /// A `-delete`/`-rm` spelling this parse consumed as something *other*
    /// than an action: the value of a predicate (`find . -name -delete`), a
    /// leading option's value (`find -S -delete .`), or a `-f` start point
    /// (`find -f -delete .`).
    ///
    /// On the language's own reading such a word removes nothing, and
    /// [`Self::removes`] is right to say so. The shim asks a different
    /// question — "is this exec worth a round trip?" — and answers it with
    /// [`Self::might_remove`], which counts these too. The cost of counting
    /// them is one round trip and, for a start point the session may not
    /// write, a refusal of a command that would have removed nothing; the
    /// cost of not counting them is that every such shape rests on this
    /// parser's value table being exactly right. The parse is one; which of
    /// its two facts a side reads is that side's question, and both are
    /// written down here rather than rediscovered by a second walk.
    ///
    /// Words inside an `-exec` block are **not** among them: they belong to
    /// the utility, which [`exec_utility_removes`] judges on its own.
    pub shadowed_removing_word: bool,
    /// Why this command line cannot be enumerated, when it cannot. The
    /// policy judges the start points it *did* find first — so a
    /// `find / -delete` keeps the reason it already had — and refuses on this
    /// afterwards.
    pub unparsable: Option<String>,
}

impl FindInvocation {
    /// Is this `find` worth an [`crate::ExecCheckRequest`]?
    ///
    /// [`Self::removes`] on the language's own reading, **or** a removing
    /// action's spelling in a position this parse read as a value
    /// ([`Self::shadowed_removing_word`]). The second disjunct is the
    /// fail-closed half: it costs a round trip for a command line that
    /// removes nothing, and it means a mistake in the value table cannot
    /// hide an action from the veto.
    #[must_use]
    pub fn might_remove(&self) -> bool {
        self.removes || self.shadowed_removing_word
    }
}

/// Is this word the spelling of a `find` action that removes? `-rm` is bfs's
/// spelling of `-delete`, and the agent's `find` is bfs.
fn find_action_removes(word: &[u8]) -> bool {
    matches!(word, b"-delete" | b"-rm")
}

/// Read a `find` command line. `args` is the find's own argv, `argv[0]`
/// included — `args[argv_offset..]` where a wrapper was stepped over.
#[must_use]
pub fn parse_find(args: &[Vec<u8>]) -> FindInvocation {
    let words: Vec<&[u8]> = args.iter().skip(1).map(Vec::as_slice).collect();
    let mut follows_links = false;
    let mut starts = Vec::new();
    let mut unparsable: Option<String> = None;
    // Every word this parse consumes as a VALUE rather than as an action is
    // checked here, so a `-delete` hiding in one cannot slip past the shim's
    // question (see `FindInvocation::shadowed_removing_word`).
    let mut shadowed_removing_word = false;
    let mut index = 0usize;

    // ── The leading options, GNU's and bfs's ─────────────────────────────
    while index < words.len() {
        let word = words[index];
        match word {
            b"-H" | b"-L" | b"-follow" => {
                follows_links = true;
                index += 1;
            }
            // `-P` (never follow), and bfs's `-E`/`-X`/`-d`/`-s`/`-x`, none of
            // which takes a value or names a path.
            b"-P" | b"-E" | b"-X" | b"-d" | b"-s" | b"-x" => index += 1,
            b"-D" | b"-S" | b"-regextype" => {
                index += 1;
                let Some(value) = words.get(index) else {
                    unparsable = Some(format!("{} has no value", String::from_utf8_lossy(word)));
                    break;
                };
                shadowed_removing_word |= find_action_removes(value);
                index += 1;
            }
            // bfs's `-f PATH`: a start point spelled as an option, so a path
            // that begins with a dash can still be searched.
            b"-f" => {
                index += 1;
                match words.get(index) {
                    Some(path) => {
                        shadowed_removing_word |= find_action_removes(path);
                        starts.push(path.to_vec());
                        index += 1;
                    }
                    None => {
                        unparsable = Some("-f has no path".to_string());
                        break;
                    }
                }
            }
            b"-files0-from" => {
                unparsable = Some(
                    "-files0-from reads its start points from a file, so they are not on the \
                     command line"
                        .to_string(),
                );
                if let Some(value) = words.get(index + 1) {
                    shadowed_removing_word |= find_action_removes(value);
                }
                index += 2.min(words.len() - index);
            }
            // `-Olevel` and bfs's `-jN` are spelled with their value attached.
            word if word.starts_with(b"-O") || word.starts_with(b"-j") => index += 1,
            _ => break,
        }
    }

    // ── The start points ─────────────────────────────────────────────────
    while index < words.len() {
        let word = words[index];
        if word.starts_with(b"-") || matches!(word, b"!" | b"(" | b")" | b",") {
            break;
        }
        starts.push(word.to_vec());
        index += 1;
    }

    // ── The expression, scanned for start points hiding in it and for the
    //    actions that remove ───────────────────────────────────────────────
    //
    // Only for those two facts: what the expression *proves* about a start
    // point is the server's question
    // (`exec_policy::find_expression_spares_start_point`), and it reads the
    // same words again with its own, narrower vocabulary — a policy question,
    // not a question about the language.
    let expression: Vec<Vec<u8>> = words[index..].iter().map(|word| word.to_vec()).collect();
    let mut removes = false;
    let mut cursor = 0usize;
    while cursor < expression.len() {
        let word = expression[cursor].as_slice();
        cursor += 1;
        match word {
            b"-H" | b"-L" | b"-follow" => follows_links = true,
            b"-P" | b"-E" | b"-X" | b"-d" | b"-s" | b"-x" => {}
            // `-rm` is bfs's spelling of `-delete` (bfs 4.1.1 `-help`:
            // "-delete / -rm / Delete any found files"), and the agent's
            // `find` **is** bfs.
            word if find_action_removes(word) => removes = true,
            b"-exec" | b"-execdir" | b"-ok" | b"-okdir" => {
                // `UTILITY [arg...] ;` or `UTILITY [arg...] {} +`. Its words
                // are the utility's, never paths of this `find`.
                let block_start = cursor;
                let mut terminated = false;
                while cursor < expression.len() {
                    let word = expression[cursor].as_slice();
                    if word == b";" || word == b"+" {
                        cursor += 1;
                        terminated = true;
                        break;
                    }
                    cursor += 1;
                }
                let block_end = if terminated { cursor - 1 } else { cursor };
                if exec_utility_removes(&expression[block_start..block_end]) {
                    removes = true;
                }
                if !terminated && unparsable.is_none() {
                    unparsable = Some(format!(
                        "{} has no terminating ';' or '+'",
                        String::from_utf8_lossy(word)
                    ));
                }
            }
            b"-f" => match expression.get(cursor) {
                Some(path) => {
                    shadowed_removing_word |= find_action_removes(path);
                    starts.push(path.clone());
                    cursor += 1;
                }
                None => {
                    if unparsable.is_none() {
                        unparsable = Some("-f has no path".to_string());
                    }
                }
            },
            b"-files0-from" => {
                if unparsable.is_none() {
                    unparsable = Some(
                        "-files0-from reads its start points from a file, so they are not on \
                         the command line"
                            .to_string(),
                    );
                }
                if let Some(value) = expression.get(cursor) {
                    shadowed_removing_word |= find_action_removes(value);
                }
                cursor = (cursor + 1).min(expression.len());
            }
            // Two values.
            b"-fprintf" => {
                for value in expression.iter().skip(cursor).take(2) {
                    shadowed_removing_word |= find_action_removes(value);
                }
                cursor = (cursor + 2).min(expression.len());
            }
            // bfs spells `-depth [-+]N` and `-exit [STATUS]` with an
            // OPTIONAL value, so the value is consumed only when it looks
            // like one. `find X -exit -delete` really is a bare `-exit`
            // followed by a `-delete`, and consuming the `-delete` would
            // hide the action.
            b"-depth" | b"-exit" => {
                if expression.get(cursor).is_some_and(|value| find_takes_an_optional_number(value))
                {
                    cursor += 1;
                }
            }
            // The operators, which are bare words that are not paths.
            b"!" | b"(" | b")" | b"," | b"-a" | b"-and" | b"-o" | b"-or" | b"-not" => {}
            word if find_token_takes_a_value(word) => {
                if let Some(value) = expression.get(cursor) {
                    shadowed_removing_word |= find_action_removes(value);
                    cursor += 1;
                } else if unparsable.is_none() {
                    unparsable = Some(format!("{} has no value", String::from_utf8_lossy(word)));
                }
            }
            // A predicate nobody here has heard of. Its arity is unknown, so
            // assume it takes none: if it really took a value, that value is
            // the bare word below and the invocation is refused, which is the
            // safe direction.
            word if word.starts_with(b"-") => {}
            // Anything else is a path to bfs — including a `{}` or `;` that
            // escaped an `-exec` block. The policy cannot enumerate what this
            // command walks, so it refuses it.
            other => {
                if unparsable.is_none() {
                    unparsable = Some(format!(
                        "the expression holds a word this policy cannot account for ({}), and \
                         to bfs a word there is another path to walk",
                        String::from_utf8_lossy(other)
                    ));
                }
            }
        }
    }

    if starts.is_empty() {
        starts.push(b".".to_vec());
    }
    FindInvocation {
        follows_links,
        starts,
        expression,
        removes,
        shadowed_removing_word,
        unparsable,
    }
}

/// Is this word the optional numeric value of a bfs `-depth`/`-exit`?
/// `[-+]N`, as bfs spells a numeric comparison, and plain digits for an
/// exit status.
#[must_use]
pub fn find_takes_an_optional_number(word: &[u8]) -> bool {
    let digits = match word.first() {
        Some(b'+' | b'-') => &word[1..],
        _ => word,
    };
    !digits.is_empty() && digits.iter().all(u8::is_ascii_digit)
}

/// Does this `find` token take exactly one more word? The union of the two
/// vocabularies below plus the predicates spelled with their own arms in the
/// server's start-point proof.
#[must_use]
pub fn find_token_takes_a_value(word: &[u8]) -> bool {
    FIND_PREDICATES_WITH_A_VALUE.contains(&word)
        || word.starts_with(b"-newer")
        || matches!(
            word,
            b"-name"
                | b"-iname"
                | b"-path"
                | b"-wholename"
                | b"-ipath"
                | b"-iwholename"
                | b"-maxdepth"
                | b"-mindepth"
                | b"-S"
                | b"-D"
        )
}

/// `find` predicates and options this language knows take exactly one more
/// word.
///
/// The server's start-point proof refuses to conclude anything once it meets
/// a token that is not in one of these two lists, so the lists *are* its
/// vocabulary: a predicate nobody here has heard of leaves the start point
/// judged as a removal target, which is the fail-closed answer.
///
/// The second group is bfs 4.1.1's, read out of its own `-help`. They are
/// here for the same reason the leading flags are: the agent's `find` is
/// bfs, and a predicate that is merely *unfamiliar* must not read as
/// unparseable — its value would then be a bare word, and a bare word in the
/// expression refuses the whole command ([`parse_find`]).
pub const FIND_PREDICATES_WITH_A_VALUE: &[&[u8]] = &[
    b"-amin",
    b"-anewer",
    b"-atime",
    b"-cmin",
    b"-cnewer",
    b"-context",
    b"-ctime",
    b"-fls",
    b"-fprint",
    b"-fprint0",
    b"-fstype",
    b"-gid",
    b"-group",
    b"-ilname",
    b"-inum",
    b"-iregex",
    b"-links",
    b"-lname",
    b"-maxdepth",
    b"-mmin",
    b"-mtime",
    b"-perm",
    b"-printf",
    b"-regex",
    b"-regextype",
    b"-samefile",
    b"-size",
    b"-type",
    b"-uid",
    b"-used",
    b"-user",
    b"-xtype",
    // bfs 4.1.1.
    b"-Bmin",
    b"-Bnewer",
    b"-Bsince",
    b"-Btime",
    b"-asince",
    b"-csince",
    b"-limit",
    b"-msince",
    b"-since",
    b"-xattrname",
];

/// `find` predicates and options this language knows take no value at all.
pub const FIND_FLAGS: &[&[u8]] = &[
    b"-daystart",
    b"-depth",
    b"-empty",
    b"-executable",
    b"-false",
    b"-follow",
    b"-ignore_readdir_race",
    b"-ls",
    b"-mount",
    b"-nogroup",
    b"-noignore_readdir_race",
    b"-noleaf",
    b"-nouser",
    b"-print",
    b"-print0",
    b"-prune",
    b"-quit",
    b"-readable",
    b"-true",
    b"-writable",
    b"-xdev",
    // bfs 4.1.1. `-depth` and `-exit` also accept an OPTIONAL numeric value
    // in bfs, which [`find_takes_an_optional_number`] handles where it
    // matters — here they are flags, as they are in GNU `find`.
    b"-acl",
    b"-color",
    b"-exit",
    b"-hidden",
    b"-nocolor",
    b"-noerror",
    b"-nohidden",
    b"-nowarn",
    b"-printx",
    b"-sparse",
    b"-status",
    b"-unique",
    b"-warn",
    b"-xattr",
];

/// Does the utility of one `-exec` block remove things?
///
/// `block` is the words between the `-exec` and its `;`/`+`. The utility is
/// the first of them, read through the wrapper chain: an unreadable wrapper
/// answers **true**, because "this `-exec` might remove things" is the
/// fail-closed answer and its only cost is one round trip for a `find` the
/// policy then judges on its start points.
fn exec_utility_removes(block: &[Vec<u8>]) -> bool {
    let Some(first) = block.first() else {
        return false;
    };
    let mut index = 0usize;
    let mut wrapper = match wrapper_named(basename(first)) {
        Some(wrapper) => wrapper,
        None => {
            return matches!(
                basename(first),
                b"rm" | b"rmdir" | b"unlink" | b"shred" | b"mv"
            );
        }
    };
    for _ in 0..MAX_WRAPPER_DEPTH {
        match step_over_wrapper(wrapper, block, index + 1) {
            // A wrapper with nothing after it removes nothing (`-exec env ;`
            // prints the environment for every match).
            Wrapped::Nothing => return false,
            Wrapped::Opaque => return true,
            Wrapped::At(next) => {
                let name = basename(&block[next]);
                if matches!(name, b"rm" | b"rmdir" | b"unlink" | b"shred" | b"mv") {
                    return true;
                }
                match wrapper_named(name) {
                    Some(next_wrapper) => {
                        wrapper = next_wrapper;
                        index = next;
                    }
                    None => return false,
                }
            }
        }
    }
    true
}

/// Render one argument for a refusal line: printable bytes as they are,
/// everything else escaped, so the line can never carry a newline and
/// "exactly one line" stays true whatever the agent passed.
fn render_argument(arg: &[u8], out: &mut String) {
    for byte in arg {
        match *byte {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            0x20..=0x7e => out.push(*byte as char),
            other => out.push_str(&format!("\\x{other:02x}")),
        }
    }
}

/// The refusal line for a denied exec, **with** its trailing newline and with
/// no other newline anywhere in it.
///
/// `argv` is the command as it was about to be executed — the expansion, which
/// is what makes the line worth reading.
#[must_use]
pub fn render_refusal_line(argv: &[Vec<u8>], reason: &str) -> String {
    let mut line = String::from(REFUSAL_PREFIX);
    for (index, arg) in argv.iter().enumerate() {
        if index > 0 {
            line.push(' ');
        }
        render_argument(arg, &mut line);
    }
    line.push_str(REFUSAL_SEPARATOR);
    let mut rendered_reason = String::new();
    render_argument(reason.as_bytes(), &mut rendered_reason);
    line.push_str(&rendered_reason);
    line.push('\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(words: &[&str]) -> Vec<Vec<u8>> {
        words.iter().map(|w| w.as_bytes().to_vec()).collect()
    }

    /// Every program the spec's destructive class names is classified, by bare
    /// name and by absolute path, and nothing else is.
    #[test]
    fn the_destructive_class_is_exactly_the_specs_list() {
        for (program, expected) in [
            ("rm", RemovalOp::Rm),
            ("/bin/rm", RemovalOp::Rm),
            ("/usr/bin/rmdir", RemovalOp::Rmdir),
            ("unlink", RemovalOp::Unlink),
            ("shred", RemovalOp::Shred),
            ("mv", RemovalOp::Mv),
            ("rename", RemovalOp::Rename),
            ("/usr/bin/rename", RemovalOp::Rename),
            ("perl-rename", RemovalOp::Rename),
            ("prename", RemovalOp::Rename),
            ("file-rename", RemovalOp::Rename),
            ("rename.ul", RemovalOp::Rename),
        ] {
            assert_eq!(
                classify(program.as_bytes(), &argv(&[program, "x"])),
                Some(Classified::Removal {
                    op: expected,
                    argv_offset: 0
                }),
                "{program}"
            );
        }
        for program in ["ls", "cat", "echo", "rmmod", "remove", "gitk", "findutils"] {
            assert_eq!(
                classify(program.as_bytes(), &argv(&[program])),
                None,
                "{program}"
            );
        }
    }

    /// `find` costs a round trip only when it removes something, and `git`
    /// only for a `clean` carrying `-x`/`-d` — so an ordinary `find` or `git
    /// status` pays nothing.
    #[test]
    fn find_and_git_are_classified_by_what_they_do() {
        let find = Some(Classified::Removal {
            op: RemovalOp::Find,
            argv_offset: 0,
        });
        let clean = Some(Classified::Removal {
            op: RemovalOp::GitClean,
            argv_offset: 0,
        });
        let checked: Vec<(&[&str], Option<Classified>)> = vec![
            (&["find", ".", "-name", "*.o"], None),
            (&["find", ".", "-delete"], find),
            (&["find", "/tmp", "-exec", "rm", "{}", ";"], find),
            (&["find", "/tmp", "-execdir", "/bin/rm", "{}", ";"], find),
            (&["find", ".", "-exec", "echo", "{}", ";"], None),
            // bfs's spelling of `-delete`, which the agent's `find` accepts.
            (&["find", ".", "-rm"], find),
            // An `-exec` through each wrapper family the spec names. The
            // utility is the wrapped command, not the word after `-exec`.
            (&["find", ".", "-exec", "env", "rm", "-rf", "{}", ";"], find),
            (
                &["find", ".", "-exec", "/usr/bin/env", "rm", "-rf", "{}", ";"],
                find,
            ),
            (&["find", ".", "-exec", "env", "-i", "rm", "{}", ";"], find),
            (&["find", ".", "-exec", "env", "A=1", "rm", "{}", ";"], find),
            (
                &["find", ".", "-exec", "env", "-u", "PATH", "rm", "{}", ";"],
                find,
            ),
            (
                &["find", ".", "-exec", "env", "--unset=PATH", "rm", "{}", ";"],
                find,
            ),
            (&["find", ".", "-exec", "nice", "rm", "{}", ";"], find),
            (
                &["find", ".", "-exec", "nice", "-n", "5", "rm", "{}", ";"],
                find,
            ),
            (&["find", ".", "-exec", "nice", "-5", "rm", "{}", ";"], find),
            (
                &["find", ".", "-exec", "timeout", "60", "rm", "{}", ";"],
                find,
            ),
            (
                &["find", ".", "-exec", "xargs", "-0", "-n1", "rm", "{}", "+"],
                find,
            ),
            (&["find", ".", "-exec", "sudo", "rm", "{}", ";"], find),
            (
                &[
                    "find", ".", "-exec", "sudo", "-u", "root", "--", "rm", "{}", ";",
                ],
                find,
            ),
            // Nesting.
            (
                &["find", ".", "-exec", "env", "nice", "rm", "{}", ";"],
                find,
            ),
            // Fail closed: a wrapper option this parser cannot read, and one
            // that hides the command inside a string.
            (
                &["find", ".", "-exec", "env", "--frobnicate", "rm", "{}", ";"],
                find,
            ),
            (
                &["find", ".", "-exec", "env", "-S", "rm -rf /", "{}", ";"],
                find,
            ),
            // Wrapped, but around something that removes nothing.
            (&["find", ".", "-exec", "env", "echo", "{}", ";"], None),
            (
                &[
                    "find", ".", "-exec", "nice", "-n", "5", "grep", "x", "{}", ";",
                ],
                None,
            ),
            (&["git", "status"], None),
            (&["git", "clean", "-f"], None),
            (&["git", "clean", "-xdf"], clean),
            (&["git-clean", "-xdf"], clean),
            (&["git-clean", "-f"], None),
            // git expands a unique prefix: `--exc` is `--exclude`, so `-n` is
            // its pattern, not a dry run. After `--end-of-options` a `-n` is
            // a pathspec.
            (&["git", "clean", "-xdf", "--exc", "-n"], clean),
            (&["git", "clean", "-xdf", "--end-of-options", "-n"], clean),
            (&["git", "clean", "-d"], clean),
            // A dry run removes nothing, so it is not in the class at all —
            // bundled or not, short or long.
            (&["git", "clean", "-nxd"], None),
            (&["git", "clean", "-n", "-xd"], None),
            (&["git", "clean", "--dry-run", "-xd"], None),
            (&["git", "clean", "-xdn"], None),
            // …but `-e`'s value is a value, not a flag cluster, so a
            // pattern containing an `n` cannot take a real clean out of the
            // class.
            (&["git", "clean", "-xdf", "-enode_modules"], clean),
            (&["git", "clean", "-xdf", "-e", "node_modules"], clean),
            // The CLUSTERED spelling, where the `-e` ends the cluster and
            // its value is the next word. The server read this one as a
            // pathspec until the two sides were given one parser.
            (&["git", "clean", "-xdfe", "node_modules"], clean),
            (&["git", "clean", "-xdfe", "-n"], clean),
            (&["git", "clean", "-xdf", "-e", "-n"], clean),
            (&["git", "clean", "-xdf", "-e", "p1", "-e", "p2"], clean),
            // A dangling `-e` has no value to swallow and takes nothing out
            // of the class.
            (&["git", "clean", "-xdf", "-e"], clean),
            (&["git", "clean", "-xdfe"], clean),
            (&["git", "clean", "-xdf", "--exclude=-n"], clean),
            (&["git", "clean", "-xdf", "--exclude", "-n"], clean),
            (&["git", "clean", "-xdf", "-enone"], clean),
            (
                &["git", "clean", "-xdf", "--exclude", "node_modules"],
                clean,
            ),
            (&["git", "clean", "-xdf", "--", "n"], clean),
            (&["git", "clean", "-xdf", "--", "-n"], clean),
            // `-e` before the removing flags takes the rest of the cluster
            // as its pattern, so `-exd` carries no `-x` and no `-d` at all.
            (&["git", "clean", "-exd"], None),
            (&["git", "clean", "--directories"], clean),
            (&["git", "-C", "/w", "clean", "-fdx"], clean),
            (&["git", "-C", "clean", "status"], None),
        ];
        for (words, expected) in checked {
            assert_eq!(
                classify(words[0].as_bytes(), &argv(words)),
                expected,
                "{words:?}"
            );
        }
    }

    /// The tools that take a path away by moving it are in the class
    /// exactly when they remove something: `rsync` only with
    /// `--remove-source-files`, `git rm` unless `--cached` or a dry run,
    /// `git mv` unless a dry run.
    #[test]
    fn the_tools_that_move_a_path_away_are_classified_by_what_they_do() {
        let removal = |op| Some(Classified::Removal { op, argv_offset: 0 });
        let rsync = removal(RemovalOp::Rsync);
        let git_rm = removal(RemovalOp::GitRm);
        let git_mv = removal(RemovalOp::GitMv);
        let checked: Vec<(&[&str], Option<Classified>)> = vec![
            (&["rsync", "-a", "src/", "dst/"], None),
            (
                &["rsync", "-a", "--remove-source-files", "src/", "dst/"],
                rsync,
            ),
            (&["rsync", "--remove-sent-files", "src", "dst"], rsync),
            (&["rsync", "--remove-source-files=yes", "src", "dst"], rsync),
            // After `--` it is a file name, not the option.
            (&["rsync", "-a", "--", "--remove-source-files", "dst"], None),
            // The value of `-e` is a command, not an option of rsync's own.
            (
                &["rsync", "-e", "--remove-source-files", "src", "dst"],
                None,
            ),
            // A dry run removes nothing, short or long.
            (
                &["rsync", "-an", "--remove-source-files", "src", "dst"],
                None,
            ),
            // ... but only when it comes first: after an operand, popt reads
            // `-n` as a source when it stops at the first operand.
            (
                &["rsync", "--remove-source-files", "/outside/f", "-n", "ws/"],
                rsync,
            ),
            (
                &["rsync", "--dry-run", "--remove-source-files", "src", "dst"],
                None,
            ),
            (&["git", "rm", "file"], git_rm),
            (&["git", "-C", "/w", "rm", "-r", "dir"], git_rm),
            (&["git", "rm", "--cached", "file"], None),
            (&["git", "rm", "-n", "file"], None),
            (&["git", "rm", "-rn", "dir"], None),
            (&["git", "rm", "--dry-run", "file"], None),
            (&["git", "rm", "--", "--cached"], git_rm),
            // The last of an option and its negation wins, in any unique
            // prefix of the negation.
            (&["git", "rm", "--cached", "--no-cached", "f"], git_rm),
            (&["git", "rm", "--cached", "--no-cach", "f"], git_rm),
            (&["git", "rm", "--no-cached", "--cached", "f"], None),
            (&["git", "rm", "-n", "--no-dry-run", "f"], git_rm),
            (&["git", "rm", "--dry-run", "--no-dry", "f"], git_rm),
            (&["git", "mv", "-n", "--no-dry-run", "a", "b"], git_mv),
            // `--attr-source` takes a value, so the subcommand is the word
            // after it.
            (&["git", "--attr-source", "HEAD", "rm", "f"], git_rm),
            (&["git", "mv", "a", "b"], git_mv),
            (&["git", "mv", "-n", "a", "b"], None),
            (&["git", "mv", "--dry-run", "a", "b"], None),
            (&["git", "status", "--", "rm"], None),
            // A daemon takes its options and paths from elsewhere, in any
            // form, a remote shell's included.
            (&["rsync", "--server", "--daemon", "."], rsync),
            (&["rsync", "--daemon"], rsync),
            // git's dashed builtins are the subcommands they name.
            (&["/usr/libexec/git-core/git-rm", "file"], git_rm),
            (&["git-rm", "-r", "dir"], git_rm),
            (&["git-rm", "--cached", "file"], None),
            (&["git-mv", "a", "b"], git_mv),
            (&["git", "rm", "-r", "--end-of-options", "-n", "."], git_rm),
            (&["git", "rm", "--pathspec-from-file", "-n"], git_rm),
            (&["git-mv", "-n", "a", "b"], None),
            (&["git-status", "rm"], None),
        ];
        for (words, expected) in checked {
            assert_eq!(
                classify(words[0].as_bytes(), &argv(words)),
                expected,
                "{words:?}"
            );
        }
        // git chooses the builtin by its own argv[0], whatever binary runs.
        assert_eq!(
            classify(b"/usr/bin/git", &argv(&["git-rm", "file"])),
            git_rm
        );
    }

    /// The facts [`parse_rsync`] reads, written out by hand: which words are
    /// operands, which sources are on this host, and when the paths come
    /// from somewhere else.
    #[test]
    fn one_parse_reads_an_rsync_command_line_for_both_sides() {
        let parsed = |words: &[&str]| parse_rsync(&argv(words));
        let local = |words: &[&str]| -> Vec<Vec<u8>> { parsed(words).local_sources };

        assert_eq!(local(&["rsync", "-a", "a", "b", "dst"]), argv(&["a", "b"]));
        // A value-taking option's value is not a source, in every spelling.
        assert_eq!(
            local(&[
                "rsync",
                "-e",
                "ssh",
                "--exclude",
                "x",
                "--suffix=~",
                "a",
                "dst"
            ]),
            argv(&["a"])
        );
        assert_eq!(local(&["rsync", "-avT", "tmp", "a", "dst"]), argv(&["a"]));
        assert_eq!(local(&["rsync", "-Ttmp", "a", "dst"]), argv(&["a"]));
        // Remote operands are not this host's; a colon after a slash is
        // part of a local file name.
        assert_eq!(
            local(&[
                "rsync",
                "host:a",
                "host::m/b",
                "rsync://h/c",
                "./d:e",
                "/f:g",
                "dst"
            ]),
            argv(&["./d:e", "/f:g"])
        );
        // One operand lists and moves nothing.
        assert!(local(&["rsync", "--remove-source-files", "a"]).is_empty());
        assert!(local(&["rsync", "--remove-source-files"]).is_empty());
        // `--` ends the options.
        assert_eq!(local(&["rsync", "--", "-a", "dst"]), argv(&["-a"]));

        assert!(parsed(&["rsync", "--files-from=list", "/", "dst"]).unparsable.is_some());
        assert!(parsed(&["rsync", "--files-from", "list", "/", "dst"]).unparsable.is_some());
        assert!(parsed(&["rsync", "--read-batch=b", "dst"]).unparsable.is_some());
        assert!(parsed(&["rsync", "-a", "a", "dst"]).unparsable.is_none());

        assert!(!parsed(&["rsync", "-a", "a", "dst"]).follows_links);
        for follows in [
            &["rsync", "-aL", "a", "dst"][..],
            &["rsync", "--copy-links", "a", "dst"],
            &["rsync", "--copy-dirlinks", "a", "dst"],
            &["rsync", "--copy-unsafe-links", "a", "dst"],
        ] {
            assert!(parsed(follows).follows_links, "{follows:?}");
        }
        // The `L` of a `-T` value is not the option.
        assert!(!parsed(&["rsync", "-TL", "a", "dst"]).follows_links);
        // `-K` is `--keep-dirlinks`, on the receiving side; `-k` follows.
        assert!(!parsed(&["rsync", "-aK", "a", "dst"]).follows_links);
        assert!(parsed(&["rsync", "-rk", "a", "dst"]).follows_links);

        assert!(parsed(&["rsync", "-an", "a", "dst"]).dry_run);
        assert!(parsed(&["rsync", "--dry-run", "a", "dst"]).dry_run);
        assert!(!parsed(&["rsync", "-a", "a", "dst"]).dry_run);
        assert!(
            parsed(&[
                "rsync",
                "--server",
                "--sender",
                "-logDtpre.iLsfxC",
                ".",
                "/x"
            ])
            .server
        );
        assert!(!parsed(&["rsync", "-a", "a", "dst"]).server);
        assert!(parsed(&["rsync", "--server", "--daemon", "."]).daemon);
        // An option after an operand is a source where popt stops at the
        // first operand; after `--` a word is an operand however it starts.
        assert!(parsed(&["rsync", "a", "-e", "/b", "dst"]).option_after_operand);
        assert!(!parsed(&["rsync", "-e", "ssh", "a", "dst"]).option_after_operand);
        assert!(!parsed(&["rsync", "--", "a", "-b", "dst"]).option_after_operand);
        assert!(parsed(&["rsync", "a", "--", "-b", "dst"]).option_after_operand);
        assert!(!parsed(&["rsync", "--server", "--sender", "-e.Lsfx", ".", "/x"]).daemon);
        // A long option's value as the next word is not an operand.
        assert_eq!(
            parsed(&["rsync", "--compare-dest", "/b", "a", "dst"]).operands,
            argv(&["a", "dst"])
        );
        // A leading colon names no host: the operand is judged as local.
        assert_eq!(local(&["rsync", ":a", "dst"]), argv(&[":a"]));
    }

    /// git changes into every `-C` in turn, but the working tree is the last
    /// one named, in any of its spellings: [`parse_git`] keeps the two apart
    /// so the server can apply git's own rule.
    #[test]
    fn the_directories_git_changes_into_are_kept_apart_from_its_working_tree() {
        let git = parse_git(&argv(&[
            "git",
            "-C",
            "a",
            "--work-tree=w1",
            "-C",
            "b",
            "-c",
            "user.name=x",
            "--work-tree",
            "w3",
            "rm",
            "f",
        ]));
        assert_eq!(git.chdirs, argv(&["a", "b"]));
        assert_eq!(git.work_trees, argv(&["w1", "w3"]));
        assert!(!git.config_may_move_the_tree);
        assert_eq!(git.subcommand.as_deref(), Some(b"rm".as_slice()));
        assert_eq!(git.pathspecs, argv(&["f"]));
        for spelling in [
            &["git", "--config-env=core.worktree=W", "rm", "f"][..],
            &["git", "--config-env", "core.worktree=W", "rm", "f"],
            &["git", "-c", "Core.WorkTree=w2", "rm", "f"],
            &["git", "-c", "core.worktree", "rm", "f"],
        ] {
            let git = parse_git(&argv(spelling));
            assert!(git.config_may_move_the_tree, "{spelling:?}");
            assert_eq!(
                git.subcommand.as_deref(),
                Some(b"rm".as_slice()),
                "{spelling:?}"
            );
        }
    }

    /// The facts [`parse_git`] reads out of a `git` command line, written
    /// out by hand.
    ///
    /// This is the table the two sides of the veto now share. The shim reads
    /// `is_destructive_clean`, the server reads `directories` and
    /// `pathspecs`, and neither walks the argv again — so an expectation
    /// written here, independently of the parser, is what stops them
    /// drifting apart a third time.
    ///
    /// The exclusion rows are the point. `-e` takes a value in four
    /// spellings and that value is a **pattern**: never a flag cluster
    /// (which read `git clean -xdf -enode_modules` as a dry run) and never
    /// a pathspec (which made `git clean -xdfe <home>` a refusal naming the
    /// home directory, a tree the command never touches).
    #[test]
    fn one_parse_reads_a_git_command_line_for_both_sides() {
        struct Expect {
            subcommand: Option<&'static str>,
            directories: &'static [&'static str],
            removes: bool,
            dry_run: bool,
            excludes: &'static [&'static str],
            pathspecs: &'static [&'static str],
        }
        const NONE: &[&str] = &[];
        let expect = |subcommand: Option<&'static str>,
                      directories: &'static [&'static str],
                      removes: bool,
                      dry_run: bool,
                      excludes: &'static [&'static str],
                      pathspecs: &'static [&'static str]| Expect {
            subcommand,
            directories,
            removes,
            dry_run,
            excludes,
            pathspecs,
        };
        let checked: Vec<(&[&str], Expect)> = vec![
            // ── The global options and the subcommand ───────────────────
            (&["git"], expect(None, NONE, false, false, NONE, NONE)),
            (&["git", "-C"], expect(None, NONE, false, false, NONE, NONE)),
            (
                &["git", "status"],
                expect(Some("status"), NONE, false, false, NONE, NONE),
            ),
            (
                &["git", "clean", "-xdf"],
                expect(Some("clean"), NONE, true, false, NONE, NONE),
            ),
            (
                &["git", "-C", "/w", "clean", "-fdx"],
                expect(Some("clean"), &["/w"], true, false, NONE, NONE),
            ),
            // Every `-C` composes with the one before it.
            (
                &["git", "-C", "/w", "-C", "build", "clean", "-xdf"],
                expect(Some("clean"), &["/w", "build"], true, false, NONE, NONE),
            ),
            (
                &["git", "--work-tree=/", "clean", "-xdf"],
                expect(Some("clean"), &["/"], true, false, NONE, NONE),
            ),
            (
                &["git", "--work-tree", "/h", "clean", "-xdf"],
                expect(Some("clean"), &["/h"], true, false, NONE, NONE),
            ),
            // `--git-dir` leaves the working tree where the process is, so
            // it is NOT a directory the clean acts in — but its value is
            // still a value and must not read as the subcommand.
            (
                &["git", "--git-dir", "clean", "clean", "-xdf"],
                expect(Some("clean"), NONE, true, false, NONE, NONE),
            ),
            (
                &["git", "-C", "clean", "status"],
                expect(Some("status"), &["clean"], false, false, NONE, NONE),
            ),
            // ── What makes a clean destructive ──────────────────────────
            (
                &["git", "clean", "-f"],
                expect(Some("clean"), NONE, false, false, NONE, NONE),
            ),
            (
                &["git", "clean", "--directories"],
                expect(Some("clean"), NONE, true, false, NONE, NONE),
            ),
            (
                &["git", "clean", "-nxd"],
                expect(Some("clean"), NONE, true, true, NONE, NONE),
            ),
            (
                &["git", "clean", "--dry-run", "-xd"],
                expect(Some("clean"), NONE, true, true, NONE, NONE),
            ),
            // ── The exclusion spellings ─────────────────────────────────
            (
                &["git", "clean", "-xdf", "-enode_modules"],
                expect(Some("clean"), NONE, true, false, &["node_modules"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "-e", "node_modules"],
                expect(Some("clean"), NONE, true, false, &["node_modules"], NONE),
            ),
            (
                &["git", "clean", "-xdfe", "node_modules"],
                expect(Some("clean"), NONE, true, false, &["node_modules"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "--exclude", "node_modules"],
                expect(Some("clean"), NONE, true, false, &["node_modules"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "--exclude=node_modules"],
                expect(Some("clean"), NONE, true, false, &["node_modules"], NONE),
            ),
            // A pattern that looks like a flag is a pattern.
            (
                &["git", "clean", "-xdfe", "-n"],
                expect(Some("clean"), NONE, true, false, &["-n"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "-e", "-n"],
                expect(Some("clean"), NONE, true, false, &["-n"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "--exclude=-n"],
                expect(Some("clean"), NONE, true, false, &["-n"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "--exclude", "-n"],
                expect(Some("clean"), NONE, true, false, &["-n"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "-enone"],
                expect(Some("clean"), NONE, true, false, &["none"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "-e", "p1", "-e", "p2"],
                expect(Some("clean"), NONE, true, false, &["p1", "p2"], NONE),
            ),
            // A dangling `-e` has nothing to take.
            (
                &["git", "clean", "-xdf", "-e"],
                expect(Some("clean"), NONE, true, false, NONE, NONE),
            ),
            (
                &["git", "clean", "-xdfe"],
                expect(Some("clean"), NONE, true, false, NONE, NONE),
            ),
            (
                &["git", "clean", "-xdf", "--exclude"],
                expect(Some("clean"), NONE, true, false, NONE, NONE),
            ),
            // `-e` before the removing flags swallows them as its pattern.
            (
                &["git", "clean", "-exd"],
                expect(Some("clean"), NONE, false, false, &["xd"], NONE),
            ),
            // ── Pathspecs, and what is NOT one ──────────────────────────
            //
            // The row the whole round exists for: the exclusion pattern is
            // not a path the command removes, and reading it as one refused
            // `git clean -xdfe <home>` while the command never left the
            // repository.
            (
                &["git", "clean", "-xdfe", "/home/u"],
                expect(Some("clean"), NONE, true, false, &["/home/u"], NONE),
            ),
            (
                &["git", "clean", "-xdf", "--", "/etc"],
                expect(Some("clean"), NONE, true, false, NONE, &["/etc"]),
            ),
            (
                &["git", "clean", "-xdf", "/etc"],
                expect(Some("clean"), NONE, true, false, NONE, &["/etc"]),
            ),
            (
                &["git", "clean", "-xdfe", "/home/u", "/etc"],
                expect(Some("clean"), NONE, true, false, &["/home/u"], &["/etc"]),
            ),
            // `-xdfe` takes the NEXT word, even when it is another `-e`, so
            // the word after that really is a pathspec. Reading only the
            // separate-word `-e` made this one allow.
            (
                &["git", "clean", "-xdfe", "-e", "/home/u"],
                expect(Some("clean"), NONE, true, false, &["-e"], &["/home/u"]),
            ),
            // After `--` nothing is an option again, so a `-n` there cannot
            // turn a real clean into a dry run.
            (
                &["git", "clean", "-xdf", "--", "-n"],
                expect(Some("clean"), NONE, true, false, NONE, &["-n"]),
            ),
            // A bare `-` is neither an option nor a pathspec.
            (
                &["git", "clean", "-xdf", "-", "build"],
                expect(Some("clean"), NONE, true, false, NONE, &["build"]),
            ),
        ];
        for (words, expected) in checked {
            let parsed = parse_git(&argv(words));
            let bytes = |list: &[&str]| -> Vec<Vec<u8>> {
                list.iter().map(|word| word.as_bytes().to_vec()).collect()
            };
            assert_eq!(
                parsed.subcommand,
                expected.subcommand.map(|name| name.as_bytes().to_vec()),
                "subcommand of {words:?}"
            );
            assert_eq!(
                parsed.directories,
                bytes(expected.directories),
                "directories of {words:?}"
            );
            assert_eq!(parsed.removes, expected.removes, "removes of {words:?}");
            assert_eq!(parsed.dry_run, expected.dry_run, "dry_run of {words:?}");
            assert_eq!(
                parsed.excludes,
                bytes(expected.excludes),
                "excludes of {words:?}"
            );
            assert_eq!(
                parsed.pathspecs,
                bytes(expected.pathspecs),
                "pathspecs of {words:?}"
            );
            // The shim's own question is this table's `removes && !dry_run`
            // on a `clean`, and `classify` must answer it with no second
            // reading of the argv.
            let destructive =
                expected.subcommand == Some("clean") && expected.removes && !expected.dry_run;
            assert_eq!(
                parsed.is_destructive_clean(),
                destructive,
                "is_destructive_clean of {words:?}"
            );
            assert_eq!(
                classify(words[0].as_bytes(), &argv(words)).is_some(),
                destructive,
                "classify of {words:?}"
            );
        }
    }

    /// The facts [`parse_find`] reads out of a `find` command line, written
    /// out by hand: where the expression begins, which start points the walk
    /// has, and whether it removes.
    ///
    /// The server reads `starts`, `follows_links`, `expression` and
    /// `unparsable`; the shim reads [`FindInvocation::might_remove`]. Both
    /// depend on the same answer to "which tokens take a value", which is
    /// why that answer is in one place and this table pins it.
    #[test]
    fn one_parse_reads_a_find_command_line_for_both_sides() {
        struct Expect {
            starts: &'static [&'static str],
            removes: bool,
            shadowed: bool,
            follows: bool,
            unparsable: bool,
        }
        let expect = |starts: &'static [&'static str],
                      removes: bool,
                      shadowed: bool,
                      follows: bool,
                      unparsable: bool| Expect {
            starts,
            removes,
            shadowed,
            follows,
            unparsable,
        };
        let checked: Vec<(&[&str], Expect)> = vec![
            (
                &["find", ".", "-delete"],
                expect(&["."], true, false, false, false),
            ),
            (&["find"], expect(&["."], false, false, false, false)),
            (
                &["find", ".", "-name", "*.o"],
                expect(&["."], false, false, false, false),
            ),
            // bfs's spelling of `-delete`.
            (
                &["find", "x", "-rm"],
                expect(&["x"], true, false, false, false),
            ),
            // The shell snapshot's injected flags: the start point is the
            // tree, not the working directory.
            (
                &[
                    "find",
                    "-S",
                    "dfs",
                    "-regextype",
                    "findutils-default",
                    "/w",
                    "-delete",
                ],
                expect(&["/w"], true, false, false, false),
            ),
            (
                &["find", "-f", "/w", "-delete"],
                expect(&["/w"], true, false, false, false),
            ),
            (
                &["find", "-L", "/w", "-delete"],
                expect(&["/w"], true, false, true, false),
            ),
            (
                &["find", "/w", "-follow", "-delete"],
                expect(&["/w"], true, false, true, false),
            ),
            // An `-exec` is judged by the WRAPPED utility, and its block's
            // words are never start points.
            (
                &["find", "/w", "-exec", "env", "rm", "-rf", "{}", ";"],
                expect(&["/w"], true, false, false, false),
            ),
            (
                &["find", "/w", "-exec", "echo", "{}", ";"],
                expect(&["/w"], false, false, false, false),
            ),
            // An unterminated `-exec` is unparsable, and its utility still
            // counts.
            (
                &["find", "/w", "-exec", "rm", "{}"],
                expect(&["/w"], true, false, false, true),
            ),
            // bfs mixes paths and expressions, so a bare word in the
            // expression is another path to walk and cannot be placed.
            (
                &["find", "/w", "-delete", "/etc"],
                expect(&["/w"], true, false, false, true),
            ),
            (
                &["find", "/w", "-files0-from", "list", "-delete"],
                expect(&["/w"], true, false, false, true),
            ),
            // `-exit`/`-depth` take their value only when it looks like one,
            // so the path after `-exit` is still a path — and the `-delete`
            // after it is still an action.
            (
                &["find", "/w", "-exit", "/etc", "-delete"],
                expect(&["/w"], true, false, false, true),
            ),
            (
                &["find", "/w", "-exit", "1", "-delete"],
                expect(&["/w"], true, false, false, false),
            ),
            // ── The shadowed removing words ─────────────────────────────
            //
            // On the language's own reading these remove nothing: `-name`
            // takes `-delete` as its PATTERN. The shim counts them anyway,
            // so a mistake in the value table above cannot hide an action
            // from the veto — one round trip is the whole cost.
            (
                &["find", ".", "-name", "-delete"],
                expect(&["."], false, true, false, false),
            ),
            (
                &["find", ".", "-size", "-rm"],
                expect(&["."], false, true, false, false),
            ),
            (
                &["find", ".", "-fprintf", "f", "-delete"],
                expect(&["."], false, true, false, false),
            ),
            (
                &["find", "-S", "-delete", "."],
                expect(&["."], false, true, false, false),
            ),
            (
                &["find", "-f", "-delete", "."],
                expect(&["-delete", "."], false, true, false, false),
            ),
            (
                &["find", ".", "-files0-from", "-delete"],
                expect(&["."], false, true, false, true),
            ),
            // …but a `-delete` inside an `-exec` block belongs to the
            // utility, and `echo` removes nothing.
            (
                &["find", ".", "-exec", "echo", "-delete", ";"],
                expect(&["."], false, false, false, false),
            ),
        ];
        for (words, expected) in checked {
            let parsed = parse_find(&argv(words));
            let starts: Vec<Vec<u8>> =
                expected.starts.iter().map(|word| word.as_bytes().to_vec()).collect();
            assert_eq!(parsed.starts, starts, "starts of {words:?}");
            assert_eq!(parsed.removes, expected.removes, "removes of {words:?}");
            assert_eq!(
                parsed.shadowed_removing_word, expected.shadowed,
                "shadowed_removing_word of {words:?}"
            );
            assert_eq!(
                parsed.follows_links, expected.follows,
                "follows_links of {words:?}"
            );
            assert_eq!(
                parsed.unparsable.is_some(),
                expected.unparsable,
                "unparsable of {words:?}: {:?}",
                parsed.unparsable
            );
            // The shim asks this and nothing else, through `classify`.
            let asks = expected.removes || expected.shadowed;
            assert_eq!(parsed.might_remove(), asks, "might_remove of {words:?}");
            assert_eq!(
                classify(words[0].as_bytes(), &argv(words)).is_some(),
                asks,
                "classify of {words:?}"
            );
        }
    }

    /// `argv[0]` is a second key into the class, consulted only when the
    /// image is not itself a tool this class knows — which is the shape
    /// Claude Code's Bash tool produces for every `find` the agent runs.
    #[test]
    fn argv_zero_names_the_tool_when_the_image_does_not() {
        // The measured shape: the Claude Code binary, `ARGV0=bfs`, and the
        // two flags the shell snapshot injects ahead of the agent's own
        // words.
        let claude = b"/nix/store/x-claude-code-2.1.272/bin/.claude-wrapped";
        let snapshot = argv(&[
            "bfs",
            "-S",
            "dfs",
            "-regextype",
            "findutils-default",
            "/w/build",
            "-delete",
        ]);
        assert_eq!(
            classify(claude, &snapshot),
            Some(Classified::Removal {
                op: RemovalOp::Find,
                argv_offset: 0
            })
        );
        // Without a removing action it still costs nothing.
        assert_eq!(
            classify(
                claude,
                &argv(&["bfs", "-S", "dfs", "/w", "-name", "*.o", "-print"])
            ),
            None
        );
        // The same binary under its own name is not a removal tool.
        assert_eq!(classify(claude, &argv(&["claude", "--version"])), None);

        // The direction that matters: a lie in `argv[0]` cannot take an exec
        // OUT of the class, because the image is consulted first.
        assert_eq!(
            classify(b"/bin/rm", &argv(&["ls", "-rf", "/"])),
            Some(Classified::Removal {
                op: RemovalOp::Rm,
                argv_offset: 0
            }),
            "argv[0] must never be a way out of the veto"
        );
        assert_eq!(
            classify(b"/usr/bin/find", &argv(&["cat", "/", "-delete"])),
            Some(Classified::Removal {
                op: RemovalOp::Find,
                argv_offset: 0
            })
        );
        // And the mirror case, which is the fail-closed direction: an image
        // this class does not know, invoked under a name it does.
        assert_eq!(
            classify(b"/opt/multicall", &argv(&["rm", "-rf", "/"])),
            Some(Classified::Removal {
                op: RemovalOp::Rm,
                argv_offset: 0
            })
        );

        // The invariant stated exactly: the IMAGE is asked about both
        // things it could be — a tool, and a wrapper — before `argv[0]` is
        // asked about either. Asking `tool_named(argv[0])` first was a way
        // OUT of the veto, because `exec -a shred` made that key fire and
        // the wrapper chain was then never walked: the `--work-tree` was
        // never seen and the command was allowed.
        assert_eq!(
            classify(
                b"/usr/bin/env",
                &argv(&["shred", "git", "--work-tree=/home/u", "clean", "-xdf"])
            ),
            Some(Classified::Removal {
                op: RemovalOp::GitClean,
                argv_offset: 1
            }),
            "argv[0] must not be able to pre-empt the image's own wrapper key"
        );
        assert_eq!(
            classify(b"/usr/bin/env", &argv(&["shred", "rm", "-rf", "/"])),
            Some(Classified::Removal {
                op: RemovalOp::Rm,
                argv_offset: 1
            })
        );
        // The bfs case still works, because `.claude-wrapped` is neither a
        // tool nor a wrapper and `argv[0]` is reached as before.
        assert_eq!(
            classify(b"/opt/x/.claude-wrapped", &argv(&["bfs", "/w", "-delete"])),
            Some(Classified::Removal {
                op: RemovalOp::Find,
                argv_offset: 0
            })
        );
    }

    /// A wrapper is stepped over so the command it will exec is the one
    /// classified, and a wrapper whose options cannot be read is refused
    /// rather than ignored.
    #[test]
    fn a_wrapper_is_classified_by_the_command_it_will_exec() {
        let rm_at = |offset: usize| {
            Some(Classified::Removal {
                op: RemovalOp::Rm,
                argv_offset: offset,
            })
        };
        let checked: Vec<(&[&str], Option<Classified>)> = vec![
            (&["env", "rm", "-rf", "/"], rm_at(1)),
            (&["/usr/bin/env", "rm", "-rf", "/"], rm_at(1)),
            (&["env", "-i", "rm", "-rf", "/"], rm_at(2)),
            (&["env", "-i", "A=1", "rm", "-rf", "/"], rm_at(3)),
            (&["env", "-u", "PATH", "rm", "-rf", "/"], rm_at(3)),
            (&["env", "-uPATH", "rm", "-rf", "/"], rm_at(2)),
            (&["env", "--unset=PATH", "rm", "-rf", "/"], rm_at(2)),
            (&["env", "--", "rm", "-rf", "/"], rm_at(2)),
            // `--` ends OPTION parsing and nothing else. Both of these
            // really remove — measured against GNU coreutils 9.10 and macOS
            // `/usr/bin/env` on 2026-10-22 — and reading `--` as "the
            // command is the next word" classified them as nothing at all.
            (&["env", "--", "A=1", "rm", "-rf", "/"], rm_at(3)),
            (&["env", "-i", "--", "A=1", "rm", "-rf", "/"], rm_at(4)),
            (&["env", "--", "A=1", "B=2", "rm", "-rf", "/"], rm_at(4)),
            (&["timeout", "--", "60", "rm", "-rf", "/"], rm_at(3)),
            (
                &["timeout", "-k", "5", "--", "60", "rm", "-rf", "/"],
                rm_at(5),
            ),
            // …and after `--` a word beginning with a dash is the command,
            // not an option, so a wrapper cannot be made opaque by hiding
            // one behind it.
            (&["env", "--", "-i", "rm"], None),
            (&["nice", "--", "rm", "-rf", "/"], rm_at(2)),
            (&["nice", "rm", "-rf", "/"], rm_at(1)),
            (&["nice", "-n", "5", "rm", "-rf", "/"], rm_at(3)),
            (&["nice", "-5", "rm", "-rf", "/"], rm_at(2)),
            (&["timeout", "60", "rm", "-rf", "/"], rm_at(2)),
            (&["timeout", "-k", "5", "60", "rm", "-rf", "/"], rm_at(4)),
            (&["stdbuf", "-o0", "rm", "-rf", "/"], rm_at(2)),
            (&["xargs", "-0", "rm", "-rf", "/"], rm_at(2)),
            (&["xargs", "-I", "{}", "rm", "-rf", "/"], rm_at(3)),
            // A value only after `=`, or attached for xargs's `-i` and `-l`:
            // the next word is the command. Behind a setuid wrapper the
            // command's own exec is not seen, so this read is the only one.
            (
                &["sudo", "env", "--default-signal", "rm", "/etc/passwd"],
                rm_at(3),
            ),
            (&["env", "--block-signal", "rm", "-rf", "/"], rm_at(2)),
            (&["env", "--ignore-signal=INT", "rm", "-rf", "/"], rm_at(2)),
            (&["sudo", "xargs", "-i", "rm", "/etc/passwd"], rm_at(3)),
            (&["xargs", "-i{}", "rm", "{}"], rm_at(2)),
            (&["xargs", "-l5", "rm"], rm_at(2)),
            (&["xargs", "-0l", "rm"], rm_at(2)),
            (&["xargs", "--replace", "rm", "-rf", "/"], rm_at(2)),
            (&["xargs", "--eof", "rm", "-rf", "/"], rm_at(2)),
            (&["xargs", "--max-lines", "rm", "-rf", "/"], rm_at(2)),
            (&["sudo", "rm", "-rf", "/"], rm_at(1)),
            (&["sudo", "-u", "root", "rm", "-rf", "/"], rm_at(3)),
            (&["doas", "--", "rm", "-rf", "/"], rm_at(2)),
            (&["setsid", "rm", "-rf", "/"], rm_at(1)),
            (&["nohup", "rm", "-rf", "/"], rm_at(1)),
            // The dynamic linker maps its payload into its own process, so its
            // exec is the only one there is (Agent-Safety-Prompts.md, the
            // wrapper list). Under any of its names, by its argument-taking
            // options, and by the `--argv0` name a multi-call payload runs as.
            (
                &["/lib64/ld-linux-x86-64.so.2", "/bin/rm", "-rf", "/"],
                rm_at(1),
            ),
            (&["ld-linux-aarch64.so.1", "/bin/rm", "-rf", "/"], rm_at(1)),
            (&["ld-musl-x86_64.so.1", "/bin/rm", "-rf", "/"], rm_at(1)),
            (&["ld-2.31.so", "/bin/rm", "-rf", "/"], rm_at(1)),
            (&["ld.so", "/bin/rm", "-rf", "/"], rm_at(1)),
            (
                &[
                    "ld-linux-x86-64.so.2",
                    "--library-path",
                    "/l",
                    "--inhibit-cache",
                    "/bin/rm",
                    "-rf",
                    "/",
                ],
                rm_at(4),
            ),
            (
                &[
                    "ld-linux-x86-64.so.2",
                    "--argv0",
                    "rm",
                    "/bin/busybox",
                    "-rf",
                    "/",
                ],
                rm_at(3),
            ),
            (
                &[
                    "ld-linux-x86-64.so.2",
                    "--argv0",
                    "ls",
                    "/bin/rm",
                    "-rf",
                    "/",
                ],
                rm_at(3),
            ),
            (
                &["ld-linux-x86-64.so.2", "/bin/env", "rm", "-rf", "/"],
                rm_at(2),
            ),
            (&["ld-linux-x86-64.so.2", "--list", "/bin/rm"], None),
            (&["ld-linux-x86-64.so.2", "--verify", "/bin/rm"], None),
            (&["ld-linux-x86-64.so.2", "/bin/ls", "-l"], None),
            (
                &[
                    "ld-linux-x86-64.so.2",
                    "--audit",
                    "/a.so",
                    "/bin/rm",
                    "-rf",
                    "/",
                ],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            (
                &["ld-linux-x86-64.so.2", "-x", "/bin/rm"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            // A multi-call binary given its applet as the first word.
            (&["busybox", "rm", "-rf", "/"], rm_at(1)),
            (&["/bin/toybox", "rm", "-rf", "/"], rm_at(1)),
            (&["busybox", "ls"], None),
            (&["busybox", "--list"], None),
            (
                &["busybox", "--install", "-s", "/bin"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            // Nested.
            (
                &["env", "nice", "-n", "5", "sudo", "rm", "-rf", "/"],
                rm_at(5),
            ),
            // The other ops, and a `find` behind a wrapper.
            (
                &["env", "git", "clean", "-xdf"],
                Some(Classified::Removal {
                    op: RemovalOp::GitClean,
                    argv_offset: 1,
                }),
            ),
            (
                &["env", "find", "/", "-delete"],
                Some(Classified::Removal {
                    op: RemovalOp::Find,
                    argv_offset: 1,
                }),
            ),
            // Not a removal: the wrapper is read and the command is ordinary.
            (&["env", "ls", "-l"], None),
            (&["env", "-i", "PATH=/bin", "ls"], None),
            (&["env"], None),
            (&["env", "A=1"], None),
            (&["xargs", "grep", "needle"], None),
            // Fail closed: the command is hidden or the options unreadable.
            (
                &["env", "-S", "rm -rf /"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            (
                &["env", "--split-string=rm -rf /"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            (
                &["sudo", "-i", "rm", "-rf", "/"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            (
                &["env", "--frobnicate", "rm", "-rf", "/"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
            (
                &["nice", "env", "--frobnicate", "rm"],
                Some(Classified::OpaqueWrapper { argv_index: 1 }),
            ),
            (
                &["env", "-u"],
                Some(Classified::OpaqueWrapper { argv_index: 0 }),
            ),
        ];
        for (words, expected) in checked {
            assert_eq!(
                classify(words[0].as_bytes(), &argv(words)),
                expected,
                "{words:?}"
            );
        }
        // The documented list and the code cannot drift: every name in
        // `WRAPPERS` is one `wrapper_named` knows, and vice versa.
        for name in WRAPPERS {
            assert!(
                wrapper_named(name.as_bytes()).is_some(),
                "{name} is documented as a wrapper but is not recognised"
            );
        }
        for name in [
            "rm", "ls", "sh", "bash", "git", "find", "bfs", "chroot", "stdbufx",
        ] {
            assert!(
                wrapper_named(name.as_bytes()).is_none(),
                "{name} must not be read as a wrapper"
            );
        }

        // A `NAME=VALUE` is an assignment; a path with an `=` in it is not.
        assert!(is_assignment(b"A=1"));
        assert!(!is_assignment(b"=1"));
        assert!(!is_assignment(b"./a=b/rm"));
        assert!(!is_assignment(b"rm"));
    }

    /// A refusal line is one line whatever bytes the argv carried: an argument
    /// holding a newline cannot forge a second line of output.
    #[test]
    fn a_refusal_line_is_always_exactly_one_line() {
        let line = render_refusal_line(&argv(&["rm", "-rf", "/"]), "critical path: /");
        assert_eq!(line, "[AH-SAFETY] refused: rm -rf / — critical path: /\n");
        let nasty = vec![
            b"rm".to_vec(),
            b"-rf".to_vec(),
            b"a\nb".to_vec(),
            vec![0x01, 0x7f],
        ];
        let line = render_refusal_line(&nasty, "a\nreason");
        assert_eq!(line.matches('\n').count(), 1, "{line:?}");
        assert!(line.ends_with('\n'));
        assert!(line.contains("a\\nb"), "{line}");
        assert!(line.contains("\\x01\\x7f"), "{line}");
        assert!(line.contains("a\\nreason"), "{line}");
    }

    /// The switch is off by default and off for the spellings that mean "off".
    #[test]
    fn the_veto_switch_reads_like_a_flag() {
        for off in ["", " ", "0", "false", "False"] {
            assert!(!veto_enabled_by(off), "{off:?}");
        }
        for on in ["1", "yes", "on", "true"] {
            assert!(veto_enabled_by(on), "{on:?}");
        }
    }
}
