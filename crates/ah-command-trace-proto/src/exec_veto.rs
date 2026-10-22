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
        b"rm" | b"rmdir" | b"unlink" | b"shred" | b"mv" | b"find" | b"bfs" | b"git"
    )
}

/// Classify the command whose own `argv[0]` sits at `index`, given that its
/// basename is `name`.
fn classify_tool(name: &[u8], args: &[Vec<u8>], index: usize) -> Option<Classified> {
    let operands = args.get(index + 1..).unwrap_or(&[]);
    let op = match name {
        b"rm" => RemovalOp::Rm,
        b"rmdir" => RemovalOp::Rmdir,
        b"unlink" => RemovalOp::Unlink,
        b"shred" => RemovalOp::Shred,
        b"mv" => RemovalOp::Mv,
        b"find" | b"bfs" => {
            return find_removes(operands).then_some(Classified::Removal {
                op: RemovalOp::Find,
                argv_offset: index,
            });
        }
        b"git" => {
            return git_cleans(operands).then_some(Classified::Removal {
                op: RemovalOp::GitClean,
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
        _ => return None,
    })
}

/// Every wrapper this module knows, by name — the documentation's list.
pub const WRAPPERS: &[&str] = &[
    "env", "nice", "ionice", "stdbuf", "timeout", "xargs", "sudo", "doas", "setsid", "nohup",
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
        (
            Wrapper::Env,
            b"--unset" | b"--chdir" | b"--block-signal" | b"--default-signal" | b"--ignore-signal",
        ) => OptionArity::Value,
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
        (
            Wrapper::Xargs,
            b"--arg-file"
            | b"--delimiter"
            | b"--eof"
            | b"--replace"
            | b"--max-lines"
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
        (Wrapper::Xargs, b'a' | b'd' | b'E' | b'I' | b'i' | b'L' | b'l' | b'n' | b'P' | b's') => {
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
        match step_over_wrapper(wrapper, args, index + 1) {
            Wrapped::Nothing => return None,
            Wrapped::Opaque => return Some(Classified::OpaqueWrapper { argv_index: index }),
            Wrapped::At(next) => {
                let name = basename(&args[next]);
                if tool_named(name) {
                    return classify_tool(name, args, next);
                }
                match wrapper_named(name) {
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

/// How many wrappers deep a chain may nest before it is refused instead of
/// read. `env nice sudo rm` is three.
const MAX_WRAPPER_DEPTH: usize = 8;

/// Does this `find` argv remove anything? `-delete`/`-rm`, or an
/// `-exec`/`-execdir`/`-ok`/`-okdir` whose utility removes — reading through
/// the wrappers above, so `find X -exec env rm -rf {} \;` is a
/// `find … -exec rm`.
///
/// `-rm` is bfs's spelling of `-delete` (bfs 4.1.1 `-help`: "-delete / -rm /
/// Delete any found files"), and the agent's `find` **is** bfs.
///
/// Conservative in one place on purpose: an `-exec` running a *shell* that
/// removes things (`-exec sh -c 'rm -rf "$1"' _ {} \;`) is not recognised
/// here, because reading it means reading shell text — the thing this whole
/// classifier refuses to do. The `rm` that shell execs is seen wherever the
/// shim is loaded, and the policy's own proof already treats **every**
/// `-exec` as a removing action when it asks whether the start point is
/// spared.
fn find_removes(operands: &[Vec<u8>]) -> bool {
    let mut index = 0;
    while index < operands.len() {
        let word = operands[index].as_slice();
        index += 1;
        match word {
            b"-delete" | b"-rm" => return true,
            b"-exec" | b"-execdir" | b"-ok" | b"-okdir" => {
                // `UTILITY [arg...] ;` or `UTILITY [arg...] {} +`.
                let start = index;
                while index < operands.len() {
                    let word = operands[index].as_slice();
                    if word == b";" || word == b"+" {
                        break;
                    }
                    index += 1;
                }
                if exec_utility_removes(&operands[start..index]) {
                    return true;
                }
                index = (index + 1).min(operands.len());
            }
            _ => {}
        }
    }
    false
}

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

/// Is this `git` argv a `git clean` carrying `-x` or `-d`, and not a dry run?
///
/// `-x`/`-X`/`-d` may be spelled long or bundled into a short cluster
/// (`-xdf`), and the subcommand may sit behind global options (`git -C dir
/// clean -xdf`).
///
/// `-n`/`--dry-run` takes the command out of the class entirely: it prints
/// what it *would* remove and removes nothing, so asking about it buys
/// nothing and refusing it refuses the one spelling a careful session uses
/// to look before it leaps. Bundled too, so `git clean -nxd` is a dry run.
fn git_cleans(operands: &[Vec<u8>]) -> bool {
    let mut words = operands.iter();
    // Find the subcommand, stepping over the global options that take a value.
    let mut subcommand = None;
    while let Some(word) = words.next() {
        match word.as_slice() {
            b"-C" | b"-c" | b"--git-dir" | b"--work-tree" | b"--namespace" | b"--exec-path" => {
                let _ = words.next();
            }
            word if word.starts_with(b"-") => {}
            word => {
                subcommand = Some(word.to_vec());
                break;
            }
        }
    }
    if subcommand.as_deref() != Some(b"clean") {
        return false;
    }
    let rest: Vec<&[u8]> = words.map(Vec::as_slice).collect();
    let mut removing = false;
    let mut index = 0;
    while index < rest.len() {
        let word = rest[index];
        index += 1;
        match word {
            // `git clean` spells -x, -X and -d short only; `--directories`
            // is accepted here because git has grown long spellings before
            // and a false positive costs one round trip, a false negative
            // costs a disk.
            b"--directories" => removing = true,
            b"--dry-run" => return false,
            b"--exclude" => index += 1,
            // Operands follow; a pathspec cannot be a dry-run flag.
            b"--" => break,
            word if word.starts_with(b"--") => {}
            word if word.len() > 1 && word[0] == b'-' => {
                // A short cluster, read left to right. `-e` takes a value —
                // the rest of the cluster, or the next word — and that value
                // is NOT a flag: `git clean -xdf -enode_modules` must not be
                // read as carrying a dry-run `n`.
                for (offset, flag) in word[1..].iter().enumerate() {
                    match flag {
                        b'n' => return false,
                        b'x' | b'X' | b'd' => removing = true,
                        b'e' => {
                            if offset + 2 == word.len() {
                                index += 1;
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    removing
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
            (
                &["git", "clean", "-xdf", "--exclude", "node_modules"],
                clean,
            ),
            (&["git", "clean", "-xdf", "--", "n"], clean),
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
            (&["sudo", "rm", "-rf", "/"], rm_at(1)),
            (&["sudo", "-u", "root", "rm", "-rf", "/"], rm_at(3)),
            (&["doas", "--", "rm", "-rf", "/"], rm_at(2)),
            (&["setsid", "rm", "-rf", "/"], rm_at(1)),
            (&["nohup", "rm", "-rf", "/"], rm_at(1)),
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
