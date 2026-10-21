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
//! # What is not in the class, and why that is not a hole
//!
//! The class is keyed on the **basename the exec names**, so `cp /bin/rm
//! /tmp/x && /tmp/x -rf /` is not checked. Neither is a process that issues
//! `unlink`/`rmdir` syscalls without an exec (a Python `shutil.rmtree`), nor a
//! shell builtin, nor `> file` truncation. The filesystem sandbox is the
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

/// Does this exec belong to the destructive class?
///
/// `program` is the executable the exec names; `args` is the full `argv`
/// (`argv[0]` included), already expanded by the shell. `None` means "not in
/// the class": exec it without asking anybody.
///
/// The predicate is deliberately cheap — a basename comparison, and for
/// `find`/`git` a scan of the argv — because it runs on **every** exec in a
/// traced session.
#[must_use]
pub fn classify(program: &[u8], args: &[Vec<u8>]) -> Option<RemovalOp> {
    let operands = args.get(1..).unwrap_or(&[]);
    match basename(program) {
        b"rm" => Some(RemovalOp::Rm),
        b"rmdir" => Some(RemovalOp::Rmdir),
        b"unlink" => Some(RemovalOp::Unlink),
        b"shred" => Some(RemovalOp::Shred),
        b"mv" => Some(RemovalOp::Mv),
        b"find" => find_removes(operands).then_some(RemovalOp::Find),
        b"git" => git_cleans(operands).then_some(RemovalOp::GitClean),
        _ => None,
    }
}

/// Does this `find` argv remove anything? `-delete`, or an `-exec`/`-execdir`
/// whose utility is one of the removal programs.
///
/// Conservative on purpose: an `-exec` running a *script* that removes things
/// is not recognised here, but the `rm` that script execs is — the check sees
/// the expanded exec, not the shell text.
fn find_removes(operands: &[Vec<u8>]) -> bool {
    let mut words = operands.iter();
    while let Some(word) = words.next() {
        match word.as_slice() {
            b"-delete" => return true,
            b"-exec" | b"-execdir" | b"-ok" | b"-okdir" => {
                // The utility is the next word; `{} ;` follows.
                if let Some(utility) = words.next() {
                    if matches!(
                        basename(utility),
                        b"rm" | b"rmdir" | b"unlink" | b"shred" | b"mv"
                    ) {
                        return true;
                    }
                }
            }
            _ => {}
        }
    }
    false
}

/// Is this `git` argv a `git clean` carrying `-x` or `-d`?
///
/// `-x`/`-X`/`-d` may be spelled long or bundled into a short cluster
/// (`-xdf`), and the subcommand may sit behind global options (`git -C dir
/// clean -xdf`).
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
    words.any(|word| match word.as_slice() {
        // `git clean` spells -x, -X and -d short only; `--directories` is
        // accepted here because git has grown long spellings before and a
        // false positive costs one round trip, a false negative costs a disk.
        b"--directories" => true,
        word if word.starts_with(b"--") => false,
        word if word.len() > 1 && word[0] == b'-' => {
            word[1..].iter().any(|flag| matches!(flag, b'x' | b'X' | b'd'))
        }
        _ => false,
    })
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
                Some(expected),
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
        let checked: Vec<(&[&str], Option<RemovalOp>)> = vec![
            (&["find", ".", "-name", "*.o"], None),
            (&["find", ".", "-delete"], Some(RemovalOp::Find)),
            (
                &["find", "/tmp", "-exec", "rm", "{}", ";"],
                Some(RemovalOp::Find),
            ),
            (
                &["find", "/tmp", "-execdir", "/bin/rm", "{}", ";"],
                Some(RemovalOp::Find),
            ),
            (&["find", ".", "-exec", "echo", "{}", ";"], None),
            (&["git", "status"], None),
            (&["git", "clean", "-f"], None),
            (&["git", "clean", "-xdf"], Some(RemovalOp::GitClean)),
            (&["git", "clean", "-d"], Some(RemovalOp::GitClean)),
            (
                &["git", "clean", "--directories"],
                Some(RemovalOp::GitClean),
            ),
            (
                &["git", "-C", "/w", "clean", "-fdx"],
                Some(RemovalOp::GitClean),
            ),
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
